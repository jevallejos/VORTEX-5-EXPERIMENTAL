use crate::domain::arms::common_layers::{check_anti_loss_layers, is_imbalance_penalty_veto};
use crate::domain::signals::ablation_types::{EntrySignal, LiveEvent, VetoLayer, ORACLE_SYMBOL};
use crate::domain::types::{Side, BPS_PER_UNIT};
use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};
pub const BASE_3F_THRESHOLD: f64 = 0.35;
pub const BASELINE_TAU_SEC: f64 = 120.0;
pub const HAWKES_BETA: f64 = 2.0;
pub const HAWKES_ALPHA: f64 = 1.0;
pub const HAWKES_CRIT_ETA: f64 = 0.65;
pub const ORACLE_EWMA_TAU_SEC: f64 = 60.0;
pub const MAX_SPREAD_BPS: f64 = 10.0;
pub const MIN_SIGMA_60S_BPS: f64 = 12.0;
const OFI_NS: i64 = 2_000_000_000;
const TFI_NS: i64 = 5_000_000_000;
const BTC_NS: i64 = 10_000_000_000;
type FlowQ = VecDeque<(i64, f64, f64)>;
type VlRes = Result<(), VetoLayer>;
fn fin(v: f64) -> f64 {
    [0.0, v][usize::from(v.is_finite())]
}
fn mid(b: i64, a: i64) -> Option<f64> {
    (b > 0 && a >= b).then_some((b as f64 + a as f64) * 5e-9)
}
fn l2_bbo(b: &[[i64; 2]], a: &[[i64; 2]]) -> Option<(i64, i64, i64, i64, f64)> {
    let (&[bp, bq], &[ap, aq]) = (b.first()?, a.first()?);
    Some((bp, ap, bq, aq, mid(bp, ap).filter(|_| bq > 0 && aq > 0)?))
}
fn pq(q: &mut FlowQ, ts: i64, win: i64, s: f64, a: f64) {
    while q.front().is_some_and(|x| x.0 < ts.saturating_sub(win)) {
        q.pop_front();
    }
    if s.is_finite() && a.is_finite() && a > 0.0 {
        (q.len() >= 2048).then(|| q.pop_front());
        q.push_back((ts, s, a));
    }
}
fn tr(q: &mut FlowQ, ts: i64, s: Side, qty: i64) {
    pq(q, ts, TFI_NS, s.sign_f64() * (qty as f64), qty as f64);
}
fn qr(q: &FlowQ) -> f64 {
    let (n, d) = q.iter().fold((0.0, 0.0), |a, x| (a.0 + x.1, a.1 + x.2));
    fin(n / d).clamp(-1.0, 1.0)
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CausalHawkesState {
    pub m_base: f64,
    pub i_base: f64,
    pub mu_hat: f64,
    pub r_exc: f64,
    pub r_signed: f64,
    pub eta_t: f64,
    pub deta_dt: f64,
    pub last_trade_ns: Option<i64>,
}
impl CausalHawkesState {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn on_trade(&mut self, t: i64, side: Side) {
        let dt = t.saturating_sub(self.last_trade_ns.unwrap_or(t)).max(0) as f64 * 1e-9;
        let (db, de) = ((-dt / BASELINE_TAU_SEC).exp(), (-HAWKES_BETA * dt).exp());
        self.m_base = self.m_base * db + 1.0;
        self.i_base = self.i_base * db + BASELINE_TAU_SEC * (1.0 - db);
        self.mu_hat = (self.m_base / self.i_base.max(1.0)).max(1e-6);
        self.r_exc = self.r_exc * de + 1.0;
        self.r_signed = self.r_signed * de + side.sign_f64();
        let a = HAWKES_ALPHA * self.r_exc;
        let eta = fin(a / (self.mu_hat + a)).clamp(0.0, 1.0);
        self.deta_dt = fin((eta - self.eta_t) / if dt > 0.0 { dt } else { 1.0 });
        self.eta_t = eta;
        self.last_trade_ns = Some(self.last_trade_ns.map_or(t, |p| p.max(t)));
    }
    pub fn snapshot_at(&self, now: i64) -> (f64, f64, f64) {
        let Some(last) = self.last_trade_ns.filter(|&l| now > l) else {
            return (self.eta_t, self.deta_dt, self.r_signed);
        };
        let el = now.saturating_sub(last);
        let dec = (-HAWKES_BETA * (el as f64 * 1e-9)).exp();
        let a = HAWKES_ALPHA * self.r_exc * dec;
        let eta = fin(a / (self.mu_hat.max(1e-6) + a)).clamp(0.0, 1.0);
        let de = [self.deta_dt, -HAWKES_BETA * eta * (1.0 - eta)][usize::from(el >= 50_000_000)];
        (eta, de, self.r_signed * dec)
    }
}

#[derive(Clone, Debug, Default)]
pub struct BtcGlobalOracleState {
    mids: VecDeque<(i64, f64)>,
    seen_bybit_book: bool,
    tfi: [FlowQ; 2],
    seen_binance_trades: bool,
    latest_recv_ns: i64,
}
impl BtcGlobalOracleState {
    pub fn new() -> Self {
        Self::default()
    }
    fn push_mid(&mut self, ts: i64, m: Option<f64>, bybit: bool) {
        let Some(m) = m else { return };
        let r = (!bybit && self.seen_bybit_book)
            || (self.seen_bybit_book == bybit && self.mids.back().is_some_and(|b| ts < b.0));
        if r {
            return;
        }
        let q = &mut self.mids;
        (bybit && !std::mem::replace(&mut self.seen_bybit_book, true)).then(|| q.clear());
        while q.front().is_some_and(|x| x.0 < ts.saturating_sub(BTC_NS)) {
            q.pop_front();
        }
        let d = 50_000_000;
        q.back()
            .is_some_and(|x| ts.div_euclid(d) == x.0.div_euclid(d))
            .then(|| q.pop_back());
        (q.len() >= 256).then(|| q.pop_front());
        q.push_back((ts, m));
    }
    pub fn u_btc_10s_bps(&self, now: i64) -> f64 {
        let cut = now.saturating_sub(BTC_NS);
        match (self.mids.back(), self.mids.iter().find(|x| x.0 >= cut)) {
            (Some(&(nt, nm)), Some(&(ot, om))) if now.saturating_sub(nt) <= BTC_NS && nt > ot => {
                fin(BPS_PER_UNIT * (nm / om).ln())
            }
            _ => 0.0,
        }
    }
    pub fn tfi_btc_5s(&self) -> f64 {
        qr(&self.tfi[usize::from(self.seen_binance_trades)])
    }
}

#[derive(Clone, Debug, Default)]
pub struct SymbolMicroState {
    latest_bbo: Option<(i64, i64, i64, i64)>,
    last_binance_mid: Option<f64>,
    b_hat: f64,
    last_ewma_ns: Option<i64>,
    u_bps: f64,
    l2_geom: f64,
    flows: [FlowQ; 3],
    mid_buckets_60s: VecDeque<(i64, f64)>,
    hawkes: CausalHawkesState,
    ofi_10s_buckets: [(i64, f64, f64); 10],
    last_mark_e8: i64,
    last_index_e8: i64,
}
impl SymbolMicroState {
    fn u_bin(&mut self, ts: i64, bin_mid: Option<f64>) {
        self.last_binance_mid = bin_mid.or(self.last_binance_mid);
        let sy = self.latest_bbo.and_then(|x| mid(x.0, x.1));
        if let (Some(sb), Some(sy)) = (self.last_binance_mid, sy) {
            self.u_bps = fin(BPS_PER_UNIT * ((sb * (-self.b_hat).exp()) / sy).ln());
            let dt = ts.saturating_sub(self.last_ewma_ns.unwrap_or(ts)).max(0) as f64 * 1e-9;
            let l = 1.0 - (-dt / ORACLE_EWMA_TAU_SEC).exp();
            self.b_hat = fin((1.0 - l) * self.b_hat + l * (sb / sy).ln());
            self.last_ewma_ns = Some(self.last_ewma_ns.map_or(ts, |p| p.max(ts)));
        }
    }
    pub fn on_bybit_book(&mut self, ts: i64, bids: &[[i64; 2]], asks: &[[i64; 2]]) {
        for (i, w) in [(0, OFI_NS), (1, TFI_NS), (2, TFI_NS)] {
            pq(&mut self.flows[i], ts, w, 0.0, 0.0);
        }
        let Some((bid, ask, bq, aq, m)) = l2_bbo(bids, asks) else {
            return;
        };
        let sec = ts.div_euclid(1_000_000_000);
        if let Some((pb, pa, qb, qa)) = self.latest_bbo {
            let cks = |o, c: i64, p: i64| match o {
                Ordering::Less => -(p as f64),
                Ordering::Greater => c as f64,
                _ => (c as i128 - p as i128) as f64,
            };
            let dw = cks(bid.cmp(&pb), bq, qb) - cks(pa.cmp(&ask), aq, qa);
            pq(&mut self.flows[0], ts, OFI_NS, dw, dw.abs());
            let b = &mut self.ofi_10s_buckets[(sec.rem_euclid(10)) as usize];
            (b.0 != sec).then(|| *b = (sec, 0.0, 0.0));
            dw.is_finite()
                .then(|| (b.1, b.2) = (b.1 + dw, b.2 + dw.abs()));
        }
        let [bw, aw] = [bids, asks].map(|ls| {
            ls.iter()
                .zip([1.0, 0.5, 0.25, 0.125, 0.0625])
                .fold(0.0, |s, (l, w)| s + w * l[1].max(0) as f64)
        });
        self.l2_geom = fin((bw - aw) / (bw + aw)).clamp(-1.0, 1.0);
        self.latest_bbo = Some((bid, ask, bq, aq));
        self.u_bin(ts, None);
        let q = &mut self.mid_buckets_60s;
        if q.back().is_none_or(|b| sec >= b.0) {
            q.back().is_some_and(|b| b.0 == sec).then(|| q.pop_back());
            q.push_back((sec, m));
            while q.front().is_some_and(|x| x.0 < sec - 60 || q.len() > 61) {
                q.pop_front();
            }
        }
    }
    pub fn on_bybit_trade(&mut self, ts: i64, side: Side, qty: i64) {
        pq(&mut self.flows[0], ts, OFI_NS, 0.0, 0.0);
        pq(&mut self.flows[2], ts, TFI_NS, 0.0, 0.0);
        tr(&mut self.flows[1], ts, side, qty);
        self.hawkes.on_trade(ts, side);
    }
    pub const fn latest_bbo(&self) -> Option<(i64, i64, i64, i64)> {
        self.latest_bbo
    }
    pub fn ofi_l1(&self) -> f64 {
        qr(&self.flows[0])
    }
    pub const fn u_bps(&self) -> f64 {
        self.u_bps
    }
    pub fn binance_tfi_5s(&self) -> f64 {
        qr(&self.flows[2])
    }
    pub fn sigma_60s_bps(&self) -> f64 {
        let q = &self.mid_buckets_60s;
        if q.len() < 2 {
            return 0.0;
        }
        let sq = (1..q.len()).fold(0.0, |s, i| s + fin((q[i].1 / q[i - 1].1).ln()).powi(2));
        let sp = (q[q.len() - 1].0.saturating_sub(q[0].0) as f64).clamp(1.0, 60.0);
        fin((sq * (60.0 / sp)).sqrt() * BPS_PER_UNIT)
    }
    pub fn spread_bps(&self) -> f64 {
        self.latest_bbo.map_or(0.0, |(b, a, _, _)| {
            fin(2e4 * (a as f64 - b as f64) / (a as f64 + b as f64))
        })
    }
    #[must_use]
    pub fn hawkes_rho_at(&self, now_ns: i64) -> f64 {
        self.hawkes.snapshot_at(now_ns).0
    }
    pub fn ofi_10s_at(&self, now_ns: i64) -> f64 {
        let ns = now_ns.div_euclid(1_000_000_000);
        let (n, d) = self
            .ofi_10s_buckets
            .iter()
            .fold((0.0, 0.0), |(n, d), &(s, x, y)| {
                [(n, d), (n + x, d + y)]
                    [usize::from(s <= ns && ns.saturating_sub(s) < 10 && y > 0.0)]
            });
        fin(n / d).clamp(-1.0, 1.0)
    }
    pub fn last_basis_bps(&self) -> f32 {
        let (m, i) = (self.last_mark_e8, self.last_index_e8);
        let b = ((m as f64 - i as f64) / (i.max(1) as f64)) * BPS_PER_UNIT;
        [0.0, b as f32][usize::from(m > 0 && i > 0 && b.is_finite() && (b as f32).is_finite())]
    }
    pub fn on_funding(&mut self, mark_px_e8: i64, index_px_e8: i64) {
        self.last_mark_e8 = [self.last_mark_e8, mark_px_e8][usize::from(mark_px_e8 > 0)];
        self.last_index_e8 = [self.last_index_e8, index_px_e8][usize::from(index_px_e8 > 0)];
    }
}

#[derive(Clone, Debug, Default)]
pub struct SignalEngine {
    states: BTreeMap<String, SymbolMicroState>,
    btc_oracle: BtcGlobalOracleState,
}
impl SignalEngine {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn on_event(&mut self, ev: &LiveEvent) -> Option<EntrySignal> {
        use LiveEvent::*;
        let (ts, sym, bo) = (ev.recv_ns(), ev.symbol(), &mut self.btc_oracle);
        if ts > bo.latest_recv_ns {
            bo.latest_recv_ns = ts;
            bo.tfi.iter_mut().for_each(|q| pq(q, ts, TFI_NS, 0.0, 0.0));
        }
        if sym == ORACLE_SYMBOL {
            match ev {
                OracleBbo { bid_e8, ask_e8, .. } => bo.push_mid(ts, mid(*bid_e8, *ask_e8), false),
                OracleTrade { side, qty_e8, .. } => {
                    bo.seen_binance_trades = true;
                    tr(&mut bo.tfi[1], ts, *side, *qty_e8);
                }
                BookL2 { bids, asks, .. } => bo.push_mid(ts, l2_bbo(bids, asks).map(|x| x.4), true),
                Trade { side, qty_e8, .. } => tr(&mut bo.tfi[0], ts, *side, *qty_e8),
                _ => {}
            }
            return None;
        }
        (!sym.is_empty()).then_some(())?;
        let st = self.states.entry(sym.to_owned()).or_default();
        let emit = match ev {
            OracleBbo { bid_e8, ask_e8, .. } => (st.u_bin(ts, mid(*bid_e8, *ask_e8)), false).1,
            OracleTrade { side, qty_e8, .. } => (tr(&mut st.flows[2], ts, *side, *qty_e8), false).1,
            BookL2 { bids, asks, .. } => (st.on_bybit_book(ts, bids, asks), true).1,
            Trade { side, qty_e8, .. } => (st.on_bybit_trade(ts, *side, *qty_e8), true).1,
            FundingTick {
                mark_price_e8: m,
                index_price_e8: i,
                ..
            } => {
                st.on_funding(*m, *i);
                false
            }
            _ => false,
        };
        emit.then_some(())?;
        let (bid_e8, ask_e8, bid_qty_e8, ask_qty_e8) = st.latest_bbo()?;
        let (ofi_l1, tfi_5s, l2_geom) = (st.ofi_l1(), qr(&st.flows[1]), st.l2_geom);
        let score_3f = 0.40 * ofi_l1 + 0.35 * tfi_5s + 0.25 * l2_geom;
        (score_3f.is_finite() && score_3f.abs() >= BASE_3F_THRESHOLD).then_some(())?;
        let (eta_t, deta_dt, r_signed) = st.hawkes.snapshot_at(ts);
        Some(EntrySignal {
            symbol: sym.to_owned(),
            side: [Side::Short, Side::Long][usize::from(score_3f >= 0.0)],
            score_3f,
            ofi_l1,
            tfi_5s,
            l2_geom,
            u_bps: st.u_bps,
            binance_tfi_5s: st.binance_tfi_5s(),
            eta_t,
            deta_dt,
            r_signed,
            spread_bps: st.spread_bps(),
            sigma_60s_bps: st.sigma_60s_bps(),
            u_btc_10s_bps: bo.u_btc_10s_bps(ts),
            tfi_btc_5s: bo.tfi_btc_5s(),
            bid_e8,
            ask_e8,
            bid_qty_e8,
            ask_qty_e8,
        })
    }
    pub fn is_imbalance_penalty_veto(sig: &EntrySignal, n_long: usize, n_short: usize) -> bool {
        is_imbalance_penalty_veto(sig, n_long, n_short)
    }
    pub fn check_anti_loss_entry(&self, e: &EntrySignal, nl: usize, ns: usize, b: bool) -> VlRes {
        check_anti_loss_layers(e, nl, ns, b).map_err(|v| v.layer)
    }
    pub fn symbol_state(&self, symbol: &str) -> Option<&SymbolMicroState> {
        self.states.get(symbol)
    }
    pub const fn btc_oracle(&self) -> &BtcGlobalOracleState {
        &self.btc_oracle
    }
}
