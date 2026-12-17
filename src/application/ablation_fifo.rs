use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::domain::signals::ablation_exits::can_amend_resting_order;
use crate::domain::signals::ablation_types::ExitReason;
use crate::domain::types::Side;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderIntent {
    Entry,
    Exit { reason: ExitReason, tranche_idx: u8 },
}
/// Order request (`Side::Long` = BUY, `Side::Short` = SELL).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRequest {
    pub symbol: String,
    pub side: Side,
    pub price_e8: i64,
    pub qty_e8: i64,
    pub post_only: bool,
    pub intent: OrderIntent,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestingOrder {
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub price_e8: i64,
    pub qty_e8: i64,
    pub rem_qty_e8: i64,
    pub q_ahead_e8: i64,
    pub q_init_e8: i64,
    pub placed_ns: i64,
    pub post_only: bool,
    pub intent: OrderIntent,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillReport {
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub price_e8: i64,
    pub qty_e8: i64,
    pub is_taker: bool,
    pub fill_recv_ns: i64,
    pub fill_exch_ns: i64,
    pub intent: OrderIntent,
}
/// Wire action (`TakerClose.side`: `Short` closes `Long` at bid, `Long` closes `Short` at ask).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireAction {
    Place(OrderRequest),
    Cancel {
        order_id: u64,
    },
    Amend {
        order_id: u64,
        new_price_e8: i64,
        new_qty_e8: i64,
    },
    TakerClose {
        symbol: String,
        side: Side,
        qty_e8: i64,
        reason: ExitReason,
        tranche_idx: u8,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlightCmd {
    pub seq: u64,
    pub release_recv_ns: i64,
    pub release_exch_ns: i64,
    pub action: WireAction,
}
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SymbolBookSnapshot {
    pub bid_e8: i64,
    pub ask_e8: i64,
    pub bid_qty_e8: i64,
    pub ask_qty_e8: i64,
    pub bids: Vec<[i64; 2]>,
    pub asks: Vec<[i64; 2]>,
}
use WireAction::{Amend, Cancel, Place, TakerClose};
type Fills = Vec<FillReport>;
fn b_cross(b: &SymbolBookSnapshot, s: Side, px: i64) -> bool {
    (s == Side::Long && b.ask_e8 > 0 && px >= b.ask_e8)
        || (s == Side::Short && b.bid_e8 > 0 && px <= b.bid_e8)
}
fn depths(b: &SymbolBookSnapshot, s: Side, px: i64) -> (i64, Option<i64>) {
    let (bbo, bq, lvls, ord) = match s {
        Side::Long => (b.bid_e8, b.bid_qty_e8.max(0), &b.bids, Ordering::Greater),
        Side::Short => (b.ask_e8, b.ask_qty_e8.max(0), &b.asks, Ordering::Less),
    };
    let mut s128 = 0i128;
    lvls.iter()
        .filter(|x| x[0] == px || x[0].cmp(&px) == ord)
        .for_each(|x| s128 += i128::from(x[1].max(0)));
    let ahead = [s128.min(i128::from(i64::MAX)) as i64, bq][usize::from(lvls.is_empty())];
    match px.cmp(&bbo) {
        c if c == ord => (0, Some(0)),
        Ordering::Equal => (bq, Some(bq)),
        _ => (ahead, lvls.iter().find(|x| x[0] == px).map(|x| x[1].max(0))),
    }
}
fn f_rep(a: (u64, String, Side, i64, i64), b: (bool, i64, i64, OrderIntent)) -> FillReport {
    FillReport {
        order_id: a.0,
        symbol: a.1,
        side: a.2,
        price_e8: a.3,
        qty_e8: a.4,
        is_taker: b.0,
        fill_recv_ns: b.1,
        fill_exch_ns: b.2,
        intent: b.3,
    }
}
macro_rules! fifo_api {
    ($s:ident; $(ro $n:ident($($a:ident: $t:ty),*) -> $r:ty { $b:expr }),+ , $(rw $mn:ident($($ma:ident: $mt:ty),*) -> $mr:ty { $mb:expr }),+ $(,)?) => {
        $(pub fn $n(&$s, $($a: $t),*) -> $r { $b })+
        $(pub fn $mn(&mut $s, $($ma: $mt),*) -> $mr { $mb })+
    };
}
/// Dual-clock RTT wire queue and conservative L1 FIFO queue simulator.
#[derive(Clone, Debug, Default)]
pub struct FifoDualClockEngine {
    rtt_ns: i64,
    next_id: u64,
    in_flight: VecDeque<InFlightCmd>,
    resting: BTreeMap<u64, RestingOrder>,
    books: BTreeMap<String, SymbolBookSnapshot>,
}
impl FifoDualClockEngine {
    pub fn new(rtt_ms: f64) -> Self {
        let ms = [0.0, rtt_ms.clamp(0.0, 60_000.0)][usize::from(rtt_ms.is_finite())];
        Self {
            rtt_ns: (ms * 1e6).round() as i64,
            next_id: 1,
            ..Self::default()
        }
    }
    pub fn submit(&mut self, action: WireAction, r_ns: i64, e_ns: i64) -> u64 {
        let seq = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let cmd = InFlightCmd {
            seq,
            release_recv_ns: r_ns.saturating_add(self.rtt_ns),
            release_exch_ns: e_ns.saturating_add(self.rtt_ns),
            action,
        };
        self.in_flight.push_back(cmd);
        seq
    }
    pub fn on_book(&mut self, s: &str, r: i64, e: i64, b: &[[i64; 2]], a: &[[i64; 2]]) -> Fills {
        if let (Some(&[bp, bq]), Some(&[ap, aq])) = (b.first(), a.first()) {
            if bp > 0 && ap >= bp && bq > 0 && aq > 0 {
                let sb = self.books.entry(s.to_owned()).or_default();
                (sb.bid_e8, sb.ask_e8, sb.bid_qty_e8, sb.ask_qty_e8) = (bp, ap, bq, aq);
                (sb.bids, sb.asks) = (b.to_vec(), a.to_vec());
            }
        }
        let mut fills = Vec::new();
        self.release_eligible(r, e, &mut fills);
        if let Some(b) = self.books.get(s) {
            for o in self.resting.values_mut().filter(|o| o.symbol == s) {
                o.q_ahead_e8 = depths(b, o.side, o.price_e8)
                    .1
                    .map_or(o.q_ahead_e8, |q| o.q_ahead_e8.min(q));
            }
        }
        fills
    }
    pub fn on_trade(&mut self, s: &str, r: i64, e: i64, sd: Side, px: i64, q: i64) -> Fills {
        let (mut fills, mut rem) = (Vec::new(), q.max(0));
        self.release_eligible(r, e, &mut fills);
        if rem <= 0 || px <= 0 {
            return fills;
        }
        self.resting.retain(|&oid, o| {
            if o.symbol != s || rem <= 0 {
                return true;
            }
            let cross = (o.side == Side::Long && px < o.price_e8)
                || (o.side == Side::Short && px > o.price_e8);
            if !cross && !(px == o.price_e8 && o.side != sd) {
                return true;
            }
            let c = [o.q_ahead_e8.min(rem), o.q_ahead_e8][usize::from(cross)];
            o.q_ahead_e8 -= c;
            rem -= c * i64::from(!cross);
            let fq = o.rem_qty_e8.min(rem);
            if fq > 0 {
                o.rem_qty_e8 -= fq;
                rem -= fq;
                let a = (oid, o.symbol.clone(), o.side, o.price_e8, fq);
                fills.push(f_rep(a, (false, r, e, o.intent)));
            }
            o.rem_qty_e8 > 0
        });
        fills
    }
    fn release_eligible(&mut self, r: i64, e: i64, fills: &mut Fills) {
        for _ in 0..self.in_flight.len() {
            let Some(cmd) = self.in_flight.pop_front() else {
                break;
            };
            let wait = matches!(&cmd.action, Cancel { order_id } | Amend { order_id, .. }
                if self.in_flight.iter().any(|p| p.seq == *order_id && matches!(p.action, Place(_))));
            if r >= cmd.release_recv_ns && e >= cmd.release_exch_ns && !wait {
                self.exec_cmd(cmd, r, e, fills);
            } else {
                self.in_flight.push_back(cmd);
            }
        }
    }
    fn exec_cmd(&mut self, cmd: InFlightCmd, r_ns: i64, e_ns: i64, fills: &mut Fills) {
        match cmd.action {
            Place(r) if r.qty_e8 > 0 && r.price_e8 > 0 => {
                let b_opt = self.books.get(&r.symbol);
                if r.post_only && b_opt.is_some_and(|b| b_cross(b, r.side, r.price_e8)) {
                    return;
                }
                let qa = b_opt.map_or(0, |b| depths(b, r.side, r.price_e8).0);
                let ro = RestingOrder {
                    order_id: cmd.seq,
                    symbol: r.symbol,
                    side: r.side,
                    price_e8: r.price_e8,
                    qty_e8: r.qty_e8,
                    rem_qty_e8: r.qty_e8,
                    q_ahead_e8: qa,
                    q_init_e8: qa.max(1),
                    placed_ns: r_ns,
                    post_only: r.post_only,
                    intent: r.intent,
                };
                self.resting.insert(cmd.seq, ro);
            }
            Cancel { order_id } => _ = self.resting.remove(&order_id),
            Amend {
                order_id: i,
                new_price_e8: p,
                new_qty_e8: q,
            } => self.amend(i, p, q, r_ns),
            TakerClose {
                symbol: s,
                side: sd,
                qty_e8: q,
                reason: rs,
                tranche_idx: t,
            } if q > 0 => {
                let Some(b) = self.books.get(&s) else { return };
                let px = [b.bid_e8, b.ask_e8][usize::from(sd == Side::Long)];
                let intent = OrderIntent::Exit {
                    reason: rs,
                    tranche_idx: t,
                };
                if px > 0 {
                    fills.push(f_rep((cmd.seq, s, sd, px, q), (true, r_ns, e_ns, intent)));
                }
            }
            _ => {}
        }
    }
    fn amend(&mut self, id: u64, npx: i64, nq: i64, r_ns: i64) {
        let Some(o) = self.resting.get_mut(&id) else {
            return;
        };
        let b_opt = self.books.get(&o.symbol);
        let cross = o.post_only && b_opt.is_some_and(|b| b_cross(b, o.side, npx));
        if npx <= 0 || nq <= 0 || cross || !can_amend_resting_order(o.placed_ns, r_ns) {
            return;
        }
        let rem = (nq - (o.qty_e8 - o.rem_qty_e8)).max(0);
        if rem == 0 {
            _ = self.resting.remove(&id);
            return;
        }
        let (da, dl) = b_opt.map_or((0, None), |b| depths(b, o.side, npx));
        if npx != o.price_e8 || nq > o.qty_e8 {
            (o.q_ahead_e8, o.q_init_e8, o.placed_ns) = (da, da.max(1), r_ns);
        } else if let Some(q) = dl {
            o.q_ahead_e8 = o.q_ahead_e8.min(q);
        }
        (o.price_e8, o.qty_e8, o.rem_qty_e8) = (npx, nq, rem);
    }
    fifo_api!(
        self;
        ro resting_orders() -> impl ExactSizeIterator<Item = &RestingOrder> { self.resting.values() },
        ro resting_for_symbol(s: &str) -> Vec<&RestingOrder> { self.resting.values().filter(|o| o.symbol == s).collect() },
        ro resting_entry_count() -> usize { self.resting.values().filter(|o| o.intent == OrderIntent::Entry).count() },
        ro in_flight_len() -> usize { self.in_flight.len() },
        ro in_flight() -> &VecDeque<InFlightCmd> { &self.in_flight },
        ro book(s: &str) -> Option<&SymbolBookSnapshot> { self.books.get(s) },
        ro has_entry_activity(s: &str) -> bool { self.has_act(s, true) },
        ro has_exit_activity(s: &str) -> bool { self.has_act(s, false) },
        rw cancel_entries_for_symbol(s: &str, r: i64, e: i64) -> usize { self.cancel_int(s, true, false, r, e) },
        rw cancel_exits_for_symbol(s: &str, r: i64, e: i64) -> usize { self.cancel_int(s, false, false, r, e) },
        rw cancel_all_for_symbol(s: &str, ent: bool, r: i64, e: i64) -> usize { self.cancel_int(s, ent, true, r, e) },
    );
    fn has_act(&self, sym: &str, ent: bool) -> bool {
        self.resting
            .values()
            .any(|o| o.symbol == sym && (o.intent == OrderIntent::Entry) == ent)
            || self.in_flight.iter().any(|c| match &c.action {
                Place(r) => r.symbol == sym && (r.intent == OrderIntent::Entry) == ent,
                TakerClose { symbol, .. } => !ent && symbol == sym,
                _ => false,
            })
    }
    fn cancel_int(&mut self, s: &str, ent: bool, include_in_flight: bool, r: i64, e: i64) -> usize {
        let has_c = |id| {
            self.in_flight
                .iter()
                .any(|c| matches!(c.action, Cancel { order_id } if order_id == id))
        };
        let mut ids: Vec<u64> = self
            .resting
            .iter()
            .filter(|(&id, o)| {
                o.symbol == s && (o.intent == OrderIntent::Entry) == ent && !has_c(id)
            })
            .map(|(&id, _)| id)
            .collect();
        if include_in_flight {
            for c in &self.in_flight {
                if let Place(req) = &c.action {
                    if req.symbol == s && (req.intent == OrderIntent::Entry) == ent && !has_c(c.seq)
                    {
                        ids.push(c.seq);
                    }
                }
            }
        }
        ids.iter()
            .for_each(|&id| _ = self.submit(Cancel { order_id: id }, r, e));
        ids.len()
    }
}
