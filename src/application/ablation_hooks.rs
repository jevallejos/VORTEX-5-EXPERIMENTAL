use std::collections::BTreeMap;

use crate::application::ablation_fifo::*;
pub use crate::application::ablation_forensics::*;
use crate::application::ablation_ledger::PortfolioLedger;
use crate::application::ablation_telemetry::OpenPosition;
use crate::domain::arms::{ArmPolicy, TpPlacementMode};
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_exits::can_amend_resting_order;
use crate::domain::signals::ablation_signals::SymbolMicroState;
use crate::domain::signals::ablation_types::*;
use crate::domain::types::{Side, BPS_PER_UNIT, SCALE_E8};
use ExitReason::TakeProfitSv;
use OrderIntent::{Entry, Exit};
use TpPlacementMode::{PerFill, UnifiedReplace};

type Fifo = FifoDualClockEngine;
type Bbo = Option<(i64, i64)>;
type SpecOpt<'a> = Option<&'a InstrumentSpecE8>;
type Gtp = BTreeMap<String, (u64, f64)>;
type Ts = (i64, i64);
type Rt<'a> = (&'a mut Fifo, &'a mut Gtp, &'a mut ForensicTracker);
type Cx<'a> = (f64, Bbo, SpecOpt<'a>, Ts);
type ExOpt = Option<(ExitReason, u8)>;
type Qf = (i64, Option<f64>);

pub fn funding_tp_shift_e8(accrued_funding_cost_e8: i128, qty_e8: i64) -> i64 {
    let (a, q) = (accrued_funding_cost_e8, i128::from(qty_e8).max(1));
    let n = a.saturating_mul(SCALE_E8).saturating_add(q - 1);
    let s = (n / q).clamp(0, i128::from(i64::MAX)) as i64;
    [0, s][usize::from(a > 0 && qty_e8 > 0)]
}
pub(crate) fn opp(s: Side) -> Side {
    [Side::Short, Side::Long][usize::from(s != Side::Long)]
}
pub(crate) fn clamp_post_only(c: Side, mut px: i64, bbo: Bbo, sp: SpecOpt<'_>) -> i64 {
    if let Some((b, a)) = bbo {
        let t = sp.map_or(1, |s| s.tick_size_e8).max(1);
        px = [px, a.max(b.saturating_add(t))][usize::from(c == Side::Short && px <= b)];
        px = [px, b.min(a.saturating_sub(t).max(t))][usize::from(c == Side::Long && px >= a)];
    }
    px.max(1)
}
pub fn compute_funded_tp_px(s: Side, b: i64, tp: f64, sh: i64, bbo: Bbo, sp: SpecOpt<'_>) -> i64 {
    let r = ((b as f64) * (1.0 + s.sign_f64() * tp / BPS_PER_UNIT)).round() as i64;
    let d = [r.saturating_sub(sh).max(1), r.saturating_add(sh)][usize::from(s == Side::Long)];
    let p = [r, d][usize::from(sh > 0)];
    let q = sp.map_or(p, |x| x.quantize_price(p, s == Side::Long));
    clamp_post_only(opp(s), q, bbo, sp)
}
pub(crate) fn put_order(ff: &mut Fifo, s: &str, o: (Side, i64, i64), ex: ExOpt, ts: Ts) -> u64 {
    let intent = ex.map_or(Entry, |(reason, tranche_idx)| Exit {
        reason,
        tranche_idx,
    });
    let (symbol, (side, price_e8, qty_e8), post_only) = (s.to_owned(), o, true);
    let req = OrderRequest {
        symbol,
        side,
        price_e8,
        qty_e8,
        post_only,
        intent,
    };
    ff.submit(WireAction::Place(req), ts.0, ts.1)
}
pub(crate) fn tp_set(a: &dyn ArmPolicy, p: &OpenPosition, qe: Qf, rt: Rt<'_>, cx: Cx<'_>) {
    if let Some(tp) = a.resolve_tp_bps(cx.0, qe.1) {
        let (fc, q0) = (p.funding_cost_e8, p.qty_e8);
        let sh = [0, funding_tp_shift_e8(fc, q0)][usize::from(a.funding_indexed_tp())];
        let tpx = compute_funded_tp_px(p.side, p.entry_px_e8, tp, sh, cx.1, cx.2);
        let (x, e) = ((opp(p.side), tpx, qe.0), Some((TakeProfitSv, 0)));
        let oid = put_order(rt.0, &p.symbol, x, e, cx.3);
        rt.2.on_tp_placed(&p.symbol, cx.3 .0);
        if a.tp_placement_mode() == Some(UnifiedReplace) {
            rt.1.insert(p.symbol.clone(), (oid, tp));
        }
    }
}
fn cancel_and_tp(a: &dyn ArmPolicy, p: &OpenPosition, rt: Rt<'_>, cx: Cx<'_>, ex: Option<f64>) {
    let t = cx.3;
    rt.0.cancel_all_for_symbol(&p.symbol, false, t.0, t.1);
    tp_set(a, p, (p.qty_e8, ex), rt, cx);
}
pub(crate) fn requote_tp_for_funding(a: &dyn ArmPolicy, p: &OpenPosition, rt: Rt<'_>, cx: Cx<'_>) {
    if let Some(m) = a.tp_placement_mode().filter(|_| a.funding_indexed_tp()) {
        let u = m == UnifiedReplace;
        let ex = u.then(|| rt.1.get(&p.symbol).map(|x| x.1)).flatten();
        let ok = p.funding_cost_e8 > 0 && p.qty_e8 > 0 && p.escape_started_ns.is_none();
        if ok && a.resolve_tp_bps(cx.0, ex).is_some() {
            cancel_and_tp(a, p, rt, cx, ex);
        }
    }
}
pub(crate) fn on_closed_hardened(policy: &dyn ArmPolicy, fifo: &mut Fifo, sym: &str, ts: Ts) {
    if policy.cancel_resting_entry_on_close() {
        fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
        fifo.cancel_all_for_symbol(sym, true, ts.0, ts.1);
    } else {
        fifo.cancel_exits_for_symbol(sym, ts.0, ts.1);
    }
}
pub(crate) fn place_entry_tp(a: &dyn ArmPolicy, p: &OpenPosition, fq: i64, rt: Rt<'_>, cx: Cx<'_>) {
    let (m, t) = (a.tp_placement_mode(), cx.3);
    if m == Some(UnifiedReplace) {
        let prev = rt.1.get(&p.symbol).copied();
        if a.cancel_resting_entry_on_close() {
            rt.0.cancel_all_for_symbol(&p.symbol, false, t.0, t.1);
        } else if let Some((id, _)) = prev {
            rt.0.submit(WireAction::Cancel { order_id: id }, t.0, t.1);
        }
        tp_set(a, p, (p.qty_e8, prev.map(|x| x.1)), rt, cx);
    } else if m == Some(PerFill) {
        tp_set(a, p, (fq, None), rt, cx);
    }
}
pub(crate) fn sync_unified_tp_after_partial_exit(
    a: &dyn ArmPolicy,
    p: &OpenPosition,
    rt: Rt<'_>,
    cx: Cx<'_>,
) {
    let u = a.tp_placement_mode() == Some(UnifiedReplace);
    let ex = rt.1.get(&p.symbol).map(|x| x.1);
    if a.cancel_resting_entry_on_close() && u && p.qty_e8 > 0 && p.escape_started_ns.is_none() {
        cancel_and_tp(a, p, rt, cx, ex);
    }
}
pub fn passes_min_entry_clip(free: i128, clip: i128, ratio: f64) -> bool {
    let c = ((clip as f64) * ratio).ceil();
    let ok = c.is_finite() && c < (i128::MAX as f64);
    !ratio.is_finite() || ratio <= 0.0 || (ok && free.saturating_mul(LEVERAGE_X) >= (c as i128))
}
pub(crate) fn cancel_ex(pol: &dyn ArmPolicy, fifo: &mut Fifo, sym: &str, ts: Ts) {
    if pol.cancel_resting_entry_on_close() {
        let _ = fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
    } else {
        let _ = fifo.cancel_exits_for_symbol(sym, ts.0, ts.1);
    }
}
pub(crate) fn lim_exit_px(psd: Side, base: i64, tp: Option<f64>, bbo: Bbo, sp: SpecOpt<'_>) -> i64 {
    match tp {
        Some(b) => compute_funded_tp_px(psd, base, b, 0, bbo, sp),
        None => {
            let c = opp(psd);
            let px = bbo.map_or(base, |(b, a)| if c == Side::Short { a } else { b });
            clamp_post_only(c, px, bbo, sp)
        }
    }
}
pub(crate) fn entry_exp(f: &Fifo) -> (usize, usize, i128) {
    let (mut l, mut s, mut m) = (0usize, 0usize, 0i128);
    let in_fl = f.in_flight().iter().filter_map(|c| match &c.action {
        WireAction::Place(p) if p.intent == Entry => Some((p.side, p.price_e8, p.qty_e8)),
        _ => None,
    });
    let rest = f
        .resting_orders()
        .filter(|o| o.intent == Entry)
        .map(|o| (o.side, o.price_e8, o.rem_qty_e8));
    for (sd, px, q) in rest.chain(in_fl) {
        l += usize::from(sd == Side::Long);
        s += usize::from(sd == Side::Short);
        m = m.saturating_add(InstrumentSpecE8::notional_e8(px, q) / LEVERAGE_X);
    }
    (l, s, m)
}
pub(crate) fn gross_e8(sd: Side, epx: i64, xpx: i64, q: i64) -> Result<i128, DomainError> {
    let prod = sd
        .sign_i128()
        .checked_mul(i128::from(xpx) - i128::from(epx))
        .and_then(|v| v.checked_mul(i128::from(q)));
    Ok(prod.ok_or(DomainError::ArithmeticOverflow("gross_pnl_e8"))? / SCALE_E8)
}
pub(crate) fn bbo_px(books: &BTreeMap<String, (i64, i64)>, p: &OpenPosition) -> i64 {
    let (bid, ask) = books
        .get(&p.symbol)
        .copied()
        .unwrap_or((p.entry_px_e8, p.entry_px_e8));
    [ask, bid][usize::from(p.side == Side::Long)].max(1)
}
pub(crate) fn ret_bps(sd: Side, epx: i64, px: i64) -> f64 {
    sd.sign_f64() * ((px as f64 - epx as f64) / epx as f64) * BPS_PER_UNIT
}
pub(crate) fn cancel_stale_entries_if_needed(fifo: &mut Fifo, sym: &str, bbo: Bbo, ts: Ts) {
    if let Some((bid, ask)) = bbo {
        let bh = |s: Side, px: i64| (s == Side::Long && px < bid) || (s == Side::Short && px > ask);
        if fifo.resting_for_symbol(sym).into_iter().any(|o| {
            o.intent == Entry
                && bh(o.side, o.price_e8)
                && can_amend_resting_order(o.placed_ns, ts.0)
        }) {
            let _ = fifo.cancel_entries_for_symbol(sym, ts.0, ts.1);
        }
    }
}
pub(crate) fn abort_resting_queue_if_needed(
    pol: &dyn ArmPolicy,
    fifo: &mut Fifo,
    ledger: &mut PortfolioLedger,
    s: &str,
    st: Option<&SymbolMicroState>,
    ts: Ts,
) -> Option<(QueueAbortReason, u64)> {
    let st = st.filter(|_| pol.uses_queue_abort())?;
    let (ofi, u, bt) = (st.ofi_l1(), st.u_bps(), st.binance_tfi_5s());
    let reason = fifo.resting_for_symbol(s).into_iter().find_map(|o| {
        (o.intent == Entry)
            .then(|| pol.should_abort_queue(o.side, o.q_ahead_e8, o.q_init_e8, ofi, u, bt))
            .flatten()
    })?;
    let cancelled = fifo.cancel_entries_for_symbol(s, ts.0, ts.1) as u64;
    if cancelled == 0 {
        return None;
    }
    ledger.queue_aborts_count += cancelled;
    Some((reason, cancelled))
}
