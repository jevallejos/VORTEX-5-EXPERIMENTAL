use std::collections::{BTreeMap, BTreeSet};

use crate::application::ablation_cycle_flush::submit_taker_close;
use crate::application::ablation_fifo::{FifoDualClockEngine, OrderIntent, WireAction};
use crate::application::ablation_forensics::SpecRegistry;
use crate::application::ablation_hooks::{
    compute_funded_tp_px, funding_tp_shift_e8, lim_exit_px, opp, put_order, ForensicTracker,
};
use crate::application::ablation_ledger::{OpenPosition, PortfolioLedger};
use crate::application::ablation_pruning_state::{calc_pos_risk, mk_ev, pos_total_fill_ratio};
pub use crate::application::ablation_pruning_state::{
    compute_max_stub_cost_e8, PositionPruneState, PruneEvent, PruneRule, PruningTracker,
    BREAKEVEN_MIN_AGE_NS, BREAKEVEN_MIN_MAE_BPS, BREAKEVEN_TP_BPS, EMERGENCY_COOLDOWN_NS,
    EMERGENCY_MAX_DIST_LIQ_PCT, EMERGENCY_MIN_AGE_NS, EMERGENCY_MIN_MAE_BPS,
    EMERGENCY_SYMBOL_COOLDOWN_NS, HYPER_WOP_CAP_DENOM, STUB_FILL_RATIO_MAX,
    STUB_MAKER_EVICT_TIMEOUT_NS, STUB_MIN_AGE_NS,
};
use crate::domain::arms::ArmPolicy;
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_types::{ExitReason, InstrumentSpecE8};
use crate::domain::types::Side;

type BboMap = BTreeMap<String, (i64, i64)>;
type SpecMap = BTreeMap<String, InstrumentSpecE8>;
type Fifo = FifoDualClockEngine;
type Bbo = Option<(i64, i64)>;
type SpecOpt<'a> = Option<&'a InstrumentSpecE8>;
type PruneVals = (i128, f64, f64, f64, f64, i128);
type EmgCand = (f64, String, Side, i64, PruneVals);
pub(crate) type PruneRt<'a> = (
    &'a mut Fifo,
    &'a mut BTreeMap<String, (u64, f64)>,
    &'a mut BTreeSet<String>,
    &'a mut ForensicTracker,
    &'a mut PruningTracker,
);

pub(crate) struct PruneCtx<'a> {
    pub policy: &'static dyn ArmPolicy,
    pub ledger: &'a PortfolioLedger,
    pub fifo: &'a mut Fifo,
    pub green_tp: &'a mut BTreeMap<String, (u64, f64)>,
    pub taker_sent: &'a mut BTreeSet<String>,
    pub forensics: &'a mut ForensicTracker,
    pub pruning: &'a mut PruningTracker,
    pub spec_reg: &'a SpecRegistry,
    pub cycle_flushing_syms: &'a BTreeSet<String>,
}

fn current_tp_px(
    p: &OpenPosition,
    fifo: &Fifo,
    green_tp: &BTreeMap<String, (u64, f64)>,
    bbo: Bbo,
    sp: SpecOpt<'_>,
) -> Option<i64> {
    let is_tp = |i: OrderIntent| {
        matches!(
            i,
            OrderIntent::Exit {
                reason: ExitReason::TakeProfitSv,
                ..
            }
        )
    };
    if let Some(o) = fifo
        .resting_orders()
        .find(|o| o.symbol == p.symbol && is_tp(o.intent))
    {
        return Some(o.price_e8);
    }
    if let Some(px) = fifo.in_flight().iter().find_map(|c| match &c.action {
        WireAction::Place(r) if r.symbol == p.symbol && is_tp(r.intent) => Some(r.price_e8),
        _ => None,
    }) {
        return Some(px);
    }
    green_tp.get(&p.symbol).map(|&(_, tp_bps)| {
        let sh = funding_tp_shift_e8(p.funding_cost_e8, p.qty_e8);
        compute_funded_tp_px(p.side, p.entry_px_e8, tp_bps, sh, bbo, sp)
    })
}

fn cancel_evict(fifo: &mut Fifo, sym: &str, ts: (i64, i64)) {
    let _ = fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
    let _ = fifo.cancel_all_for_symbol(sym, true, ts.0, ts.1);
}

fn eval_pos_metrics(
    ledger: &PortfolioLedger,
    p: &OpenPosition,
    books: &BboMap,
    ts_ns: i64,
    eff_clip: i128,
    sf_e8: i128,
) -> Result<(i64, i64, PruneVals), DomainError> {
    let (mark_px, upnl_e8) = ledger.position_mtm_e8(p, books)?;
    let cost_e8 = (-upnl_e8).max(0);
    let age_ns = ts_ns.saturating_sub(p.entry_ts_ns).max(0);
    let fr = pos_total_fill_ratio(p, eff_clip);
    let (_, mae_bps, dist_liq) = calc_pos_risk(p, mark_px);
    let vals = (
        cost_e8,
        fr,
        (age_ns as f64) * 1e-9,
        mae_bps,
        dist_liq,
        sf_e8,
    );
    Ok((mark_px, age_ns, vals))
}

fn send_stub_maker(
    fifo: &mut Fifo,
    p: &OpenPosition,
    mpx: i64,
    mkt: (Bbo, SpecOpt<'_>),
    ts: (i64, i64),
) {
    let px = lim_exit_px(p.side, mpx, None, mkt.0, mkt.1);
    let _ = put_order(
        fifo,
        &p.symbol,
        (opp(p.side), px, p.qty_e8),
        Some((ExitReason::PruneAntiStub, 2)),
        ts,
    );
}

fn trigger_emergency_close(
    ctx: &mut PruneCtx<'_>,
    ts: (i64, i64),
    cand: EmgCand,
    action: &'static str,
    arm_symbol_cooldown: bool,
    events: &mut Vec<PruneEvent>,
) {
    let (_, sym, side, qty_e8, vals) = cand;
    let st = ctx.pruning.positions.entry(sym.clone()).or_default();
    st.emergency_sent = true;
    st.stub_evict_start_ns = None;
    ctx.pruning.last_emergency_prune_ns = Some(ts.0);
    if arm_symbol_cooldown {
        if let Some(si) = ctx.spec_reg.index_of(&sym) {
            ctx.pruning.arm_emergency_cooldown(si, ts.0);
        }
    }
    cancel_evict(ctx.fifo, &sym, ts);
    let ord = (opp(side), qty_e8, ExitReason::PruneEmergency);
    submit_taker_close(ctx.fifo, ctx.taker_sent, &sym, ord, ts);
    events.push(mk_ev(ts.0, sym, side, PruneRule::Emergency, action, vals));
}

pub(crate) fn evaluate_surgical_pruning(
    ctx: &mut PruneCtx<'_>,
    ts: (i64, i64),
    books: &BboMap,
    specs: &SpecMap,
) -> Result<Vec<PruneEvent>, DomainError> {
    if !ctx.policy.uses_surgical_pruning_v13() || ctx.ledger.positions.is_empty() {
        return Ok(Vec::new());
    }
    let mut events = Vec::new();
    let syms: Vec<String> = ctx.ledger.positions.keys().cloned().collect();
    let sf_e8 = ctx.ledger.treasury.map_or(0, |t| t.sinking_fund_e8);
    let eff_clip = ctx.ledger.effective_clip_e8();
    let avg_win = if ctx.ledger.wins > 0 {
        ctx.ledger.sum_wins_e8 / i128::from(ctx.ledger.wins)
    } else {
        eff_clip.saturating_mul(8) / 10_000
    };
    let max_stub_cost = compute_max_stub_cost_e8(
        avg_win,
        ctx.ledger.w_op_e8(),
        ctx.policy.stub_hyper_cap_wop_scaled(),
    );

    // Level 2A: unconditional survival evacuation (ignores SF, realized_net, and global cooldown).
    if ctx.policy.uses_emergency_pruning_2a_2b() {
        let mut level2a_cands: Vec<EmgCand> = Vec::new();
        for sym in &syms {
            if ctx.taker_sent.contains(sym) || ctx.pruning.is_emergency_sent(sym) {
                continue;
            }
            let Some(p) = ctx.ledger.positions.get(sym) else {
                continue;
            };
            let (_, _, vals) = eval_pos_metrics(ctx.ledger, p, books, ts.0, eff_clip, sf_e8)?;
            if vals.4 <= EMERGENCY_MAX_DIST_LIQ_PCT {
                level2a_cands.push((vals.4, sym.clone(), p.side, p.qty_e8, vals));
            }
        }
        level2a_cands.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for cand in level2a_cands {
            trigger_emergency_close(ctx, ts, cand, "emergency_taker_close", true, &mut events);
        }
    }

    // Level 0 (Anti-Stub, total entry qty vs effective clip) and Level 1 (Breakeven-Decay >= 8h).
    for sym in &syms {
        if ctx.taker_sent.contains(sym)
            || ctx.pruning.is_emergency_sent(sym)
            || ctx.cycle_flushing_syms.contains(sym)
        {
            continue;
        }
        let Some(p) = ctx.ledger.positions.get(sym) else {
            continue;
        };
        let (bbo, sp) = (books.get(sym).copied(), specs.get(sym));
        let (mark_px, age_ns, vals) =
            eval_pos_metrics(ctx.ledger, p, books, ts.0, eff_clip, sf_e8)?;
        let (cost_e8, fr, mae_bps) = (vals.0, vals.1, vals.3);
        let st = ctx.pruning.positions.entry(sym.clone()).or_default();
        if let Some(start_ns) = st.stub_evict_start_ns {
            if fr >= STUB_FILL_RATIO_MAX {
                st.stub_evict_start_ns = None;
                let _ = ctx.fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
            } else {
                if ts.0.saturating_sub(start_ns) >= STUB_MAKER_EVICT_TIMEOUT_NS
                    && !ctx.taker_sent.contains(sym)
                {
                    cancel_evict(ctx.fifo, sym, ts);
                    submit_taker_close(
                        ctx.fifo,
                        ctx.taker_sent,
                        sym,
                        (opp(p.side), p.qty_e8, ExitReason::PruneAntiStub),
                        ts,
                    );
                    events.push(mk_ev(
                        ts.0,
                        sym.clone(),
                        p.side,
                        PruneRule::AntiStub,
                        "taker_fallback_close",
                        vals,
                    ));
                } else if !ctx.fifo.has_exit_activity(sym) && !ctx.taker_sent.contains(sym) {
                    send_stub_maker(ctx.fifo, p, mark_px, (bbo, sp), ts);
                }
                continue;
            }
        }
        if p.partial_exit.closed_qty_e8 == 0
            && fr < STUB_FILL_RATIO_MAX
            && age_ns > STUB_MIN_AGE_NS
            && cost_e8 <= max_stub_cost
        {
            st.stub_evict_start_ns = Some(ts.0);
            cancel_evict(ctx.fifo, sym, ts);
            send_stub_maker(ctx.fifo, p, mark_px, (bbo, sp), ts);
            events.push(mk_ev(
                ts.0,
                sym.clone(),
                p.side,
                PruneRule::AntiStub,
                "maker_bbo_evict",
                vals,
            ));
            continue;
        }
        if !st.breakeven_decay_active
            && age_ns > BREAKEVEN_MIN_AGE_NS
            && mae_bps > BREAKEVEN_MIN_MAE_BPS
        {
            let sh = funding_tp_shift_e8(p.funding_cost_e8, p.qty_e8);
            let tgt = compute_funded_tp_px(p.side, p.entry_px_e8, BREAKEVEN_TP_BPS, sh, bbo, sp);
            let cur = current_tp_px(p, ctx.fifo, ctx.green_tp, bbo, sp);
            let improves = cur.is_none_or(|c| {
                (p.side == Side::Long && tgt < c) || (p.side == Side::Short && tgt > c)
            });
            if improves {
                let _ = ctx.fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
                let oid = put_order(
                    ctx.fifo,
                    sym,
                    (opp(p.side), tgt, p.qty_e8),
                    Some((ExitReason::TakeProfitSv, 0)),
                    ts,
                );
                ctx.green_tp.insert(sym.clone(), (oid, BREAKEVEN_TP_BPS));
                ctx.forensics.on_tp_placed(sym, ts.0);
                st.breakeven_decay_active = true;
                let (rl, ac) = (PruneRule::BreakevenDecay, "requote_breakeven_tp");
                events.push(mk_ev(ts.0, sym.clone(), p.side, rl, ac, vals));
            }
        }
    }

    // Level 2B: chronic hygiene (age >= 24h && MAE >= 600 bps) keeping SF, net > 0, 1-to-1, and 15m cooldown.
    let cool = ctx.pruning.last_emergency_prune_ns;
    let cool_ok = cool.is_none_or(|t| ts.0.saturating_sub(t) >= EMERGENCY_COOLDOWN_NS);
    if ctx.policy.uses_emergency_pruning_2a_2b() && cool_ok && ctx.ledger.treasury.is_some() {
        let net_e8 = ctx.ledger.realized_net_e8()?;
        let mut best: Option<EmgCand> = None;
        for sym in &syms {
            if ctx.taker_sent.contains(sym) || ctx.pruning.is_evicting(sym) {
                continue;
            }
            let Some(p) = ctx.ledger.positions.get(sym) else {
                continue;
            };
            let (_, age_ns, vals) = eval_pos_metrics(ctx.ledger, p, books, ts.0, eff_clip, sf_e8)?;
            let (cost_e8, mae_bps, dist_liq) = (vals.0, vals.3, vals.4);
            if mae_bps >= EMERGENCY_MIN_MAE_BPS
                && age_ns >= EMERGENCY_MIN_AGE_NS
                && cost_e8 <= sf_e8
                && net_e8.saturating_sub(cost_e8) > 0
                && best.as_ref().is_none_or(|b| dist_liq < b.0)
            {
                best = Some((dist_liq, sym.clone(), p.side, p.qty_e8, vals));
            }
        }
        if let Some(cand) = best {
            trigger_emergency_close(ctx, ts, cand, "chronic_taker_close", false, &mut events);
        }
    }
    Ok(events)
}

pub(crate) fn run_arm_pruning(
    policy: &'static dyn ArmPolicy,
    ledger: &PortfolioLedger,
    rt: PruneRt<'_>,
    sr: (&SpecRegistry, &BTreeSet<String>),
    env: ((i64, i64), &BboMap, &SpecMap),
) -> Result<Vec<PruneEvent>, DomainError> {
    let mut ctx = PruneCtx {
        policy,
        ledger,
        fifo: rt.0,
        green_tp: rt.1,
        taker_sent: rt.2,
        forensics: rt.3,
        pruning: rt.4,
        spec_reg: sr.0,
        cycle_flushing_syms: sr.1,
    };
    evaluate_surgical_pruning(&mut ctx, env.0, env.1, env.2)
}
