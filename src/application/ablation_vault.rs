use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use crate::application::{
    ablation_flight_recorder::FlightRecorder, ablation_hooks::ClosedTradeBundle, ablation_io::*,
    ablation_market_1m::*, ablation_markout_queue::TradeMarkoutQueue, ablation_metrics::*,
    ablation_post_close::*, ablation_shield_veto::ShieldVetoDedup, ablation_vault_types::*,
};
use crate::domain::arms::{universes::build_mask_for_list, ArmPolicy, SymbolMask};
use crate::domain::error::DomainError;
use crate::domain::signals::{ablation_signals::SignalEngine, ablation_types::*};
use crate::domain::treasury::TreasurySnapshot;
use crate::domain::types::SCALE_E8;

pub(super) struct ArmVault {
    pub(super) arm_id: ArmId,
    dname: &'static str,
    mask: SymbolMask,
    next_id: u64,
    pub(super) writers: [BufWriter<File>; 4],
    markouts: TradeMarkoutQueue,
    tier_fills: BTreeMap<CapitalTier, FillRatioAccum>,
    by_sym: BTreeMap<String, SymbolTradeAccum>,
    pub(super) tier_prunes: BTreeMap<CapitalTier, [u64; 3]>,
    pub(super) veto_dedup: SlotVetoDedup,
}

/// Isolated per-arm forensic vault hub writing append-only JSONL logs and atomic JSON summaries.
pub struct AblationVaultHub {
    root_dir: PathBuf,
    run_id: Option<String>,
    last_pulse_written: bool,
    spec_syms: Vec<String>,
    pub(super) arm_vaults: Vec<ArmVault>,
    post_close: Option<PostCloseTracker>,
    pub(super) market_1m: MarketBar1mTracker,
    market_writer: BufWriter<File>,
    pub(super) flight_recorder: FlightRecorder,
    pub(super) shield_dedup: ShieldVetoDedup,
}

const BAD_IDX: DomainError = DomainError::InvalidStatParam("vault_arm_idx");
type Res<T = ()> = Result<T, DomainError>;
fn fin(v: f64) -> f64 {
    [0.0, v][usize::from(v.is_finite())]
}
fn write_slot(avs: &mut [ArmVault], syms: &[String], s: &PostCloseSlot, ts: i64, ok: bool) -> Res {
    let av = avs.get_mut(s.arm_idx as usize).ok_or(BAD_IDX)?;
    let sym = syms.get(s.sym_idx as usize).map_or("", String::as_str);
    write_post_close_slot(&mut av.writers[1], av.arm_id, sym, s, ts, ok)
}

impl AblationVaultHub {
    pub fn create(dir: &Path, policies: &[&'static dyn ArmPolicy]) -> Res<Self> {
        Self::create_with_options(dir, policies, true)
    }
    pub fn create_with_options(dir: &Path, pol: &[&'static dyn ArmPolicy], pc: bool) -> Res<Self> {
        fs::create_dir_all(dir)
            .map_err(|e| DomainError::Io(format!("mkdir {}: {e}", dir.display())))?;
        let market_writer = open_jsonl(&dir.join("market_1m.jsonl"))?;
        let mut arm_vaults = Vec::with_capacity(pol.len());
        for &p in pol {
            let dname = p.vault_dir_name();
            arm_vaults.push(ArmVault {
                arm_id: p.spec().id,
                dname,
                mask: SymbolMask::EMPTY,
                next_id: 0,
                writers: open_vault_writers(&dir.join(dname))?,
                markouts: TradeMarkoutQueue::new(),
                tier_fills: BTreeMap::new(),
                by_sym: BTreeMap::new(),
                tier_prunes: BTreeMap::new(),
                veto_dedup: SlotVetoDedup::new(),
            });
        }
        Ok(Self {
            root_dir: dir.into(),
            run_id: None,
            last_pulse_written: false,
            spec_syms: Vec::new(),
            arm_vaults,
            post_close: pc.then(PostCloseTracker::new),
            market_1m: MarketBar1mTracker::new(),
            market_writer,
            flight_recorder: FlightRecorder::new(),
            shield_dedup: ShieldVetoDedup::new(),
        })
    }
    #[must_use]
    pub fn has_post_close_telemetry(&self) -> bool {
        self.post_close.is_some()
    }
    pub fn sync_masks(
        &mut self,
        sp: &[InstrumentSpecE8],
        syms: &[String],
        pol: &[&'static dyn ArmPolicy],
    ) {
        self.spec_syms = syms.to_vec();
        self.arm_vaults.iter_mut().zip(pol).for_each(|(v, &p)| {
            v.mask = build_mask_for_list(sp, p.allowed_symbols());
        });
    }
    pub fn observe_event_ts(&mut self, ts_ns: i64) {
        if self.run_id.is_none() && ts_ns > 0 {
            self.run_id = Some(format!("v5_run_{ts_ns}"));
        }
    }
    fn run_id_str(&self) -> &str {
        self.run_id.as_deref().unwrap_or("v5_run_0")
    }
    pub(super) fn vmut(&mut self, i: usize) -> Res<&mut ArmVault> {
        self.arm_vaults.get_mut(i).ok_or(BAD_IDX)
    }
    pub fn on_trade_closed(
        &mut self,
        ai: usize,
        sym_idx: Option<usize>,
        bundle: &ClosedTradeBundle,
        liq_px: Option<i64>,
    ) -> Res {
        self.observe_event_ts(bundle.forensics.close_ts_ns);
        let run_id = self.run_id_str().to_string();
        let (r, f) = (&bundle.record, &bundle.forensics);
        let pos = self.spec_syms.iter().position(|s| s == &r.symbol);
        let rsi = pos.or(sym_idx).filter(|&i| i < MAX_TRACKED_SYMS);
        let v = self.vmut(ai)?;
        if r.arm != v.arm_id {
            return Err(DomainError::InvalidStatParam("vault_arm_mismatch"));
        }
        v.next_id = v.next_id.saturating_add(1);
        let tid = v.next_id;
        let tr = VaultTradeRecord::from_bundle(run_id, tid, bundle);
        write_jsonl_buffered(&mut v.writers[0], &tr, "trade")?;
        v.tier_fills.entry(r.tier).or_default().record(f.fill_ratio);
        let bs = v.by_sym.entry(r.symbol.clone()).or_default();
        bs.record(r, f.is_stub_fill, f.fill_ratio);
        if r.exit_reason == ExitReason::IsolatedLiquidation {
            let liq = build_liq_event(tid, bundle, liq_px);
            write_jsonl_buffered(&mut v.writers[1], &liq, "liq")?;
            self.emit_liq_blackbox(ai, rsi, r, f.close_ts_ns, liq_px, f.mae_bps)?;
        }
        let v = self.vmut(ai)?;
        if let Some(ev) = v.markouts.push_closed(rsi, tid, r, f.close_ts_ns) {
            write_jsonl_buffered(&mut v.writers[1], &ev, "evicted_mk")?;
        }
        if r.exit_reason == ExitReason::TakeProfitSv {
            if let (Some(si), Some(pc)) = (rsi, self.post_close.as_mut()) {
                let tu =
                    (r.tier.initial_wallet_e8() / SCALE_E8).clamp(1, i128::from(u32::MAX)) as u32;
                let (ts, px, sd, a8) = (
                    f.close_ts_ns,
                    r.markout_ref_px_e8(),
                    r.side,
                    u8::try_from(ai).map_err(|_| BAD_IDX)?,
                );
                if let Some(ev) = pc.push_slot((a8, si, tu), tid, sd, ts, px) {
                    let (avs, syms) = (&mut self.arm_vaults, &self.spec_syms);
                    write_slot(avs, syms, &ev, ts.max(ev.close_ts_ns), false)?;
                }
            }
        }
        Ok(())
    }
    pub fn on_book_l2(&mut self, si: usize, bid: (i64, i64), ask: (i64, i64)) {
        self.on_book_l2_with_l5(si, bid, ask, (0, 0));
    }
    pub fn on_book_l2_with_l5(
        &mut self,
        si: usize,
        bid: (i64, i64),
        ask: (i64, i64),
        l5: (i128, i128),
    ) {
        self.market_1m.on_book_l2_with_l5(si, bid, ask, l5);
    }
    pub fn on_book_mid(&mut self, si: usize, mid_e8: i64, now_ns: i64) -> Res {
        for v in &mut self.arm_vaults {
            if v.mask.contains(si) {
                for ev in v.markouts.on_book_mid(si, mid_e8, now_ns) {
                    write_jsonl_buffered(&mut v.writers[1], &ev, "markout")?;
                }
            }
        }
        if let Some(pc) = self.post_close.as_mut() {
            let (avs, syms) = (&mut self.arm_vaults, &self.spec_syms);
            pc.on_book_mid(si, mid_e8, now_ns, |s, ts, ok| {
                write_slot(avs, syms, s, ts, ok)
            })?;
        }
        Ok(())
    }
    pub(super) fn log_ev(&mut self, ai: usize, ts: i64, ev: &VaultEventRecord, ctx: &str) -> Res {
        self.observe_event_ts(ts);
        write_jsonl_buffered(&mut self.vmut(ai)?.writers[1], ev, ctx)
    }
    pub fn on_pulse(
        &mut self,
        seq: u64,
        pulse: &AblationPulse,
        se: &SignalEngine,
        bsp: &BTreeMap<String, f64>,
        trs: &BTreeMap<(ArmId, CapitalTier), TreasurySnapshot>,
        snaps_15m: Option<&[OpenSnap15mRecord]>,
    ) -> Res {
        self.observe_event_ts(pulse.ts_ns);
        let btc_u_bps = fin(se.btc_oracle().u_btc_10s_bps(pulse.ts_ns));
        let (sn, ts_ns) = (&pulse.snapshots, pulse.ts_ns);
        let (m, syms) = ((seq, ts_ns, btc_u_bps), &self.spec_syms);
        self.market_1m
            .write_pulse(&mut self.market_writer, m, syms, se, bsp)?;
        for (ai, v) in self.arm_vaults.iter_mut().enumerate() {
            let arm = v.arm_id;
            let tiers = sn
                .iter()
                .filter(|s| s.arm == arm)
                .map(|s| VaultRegimeTier::from_snapshot(s, trs.get(&(arm, s.tier)).copied()))
                .collect();
            let rec = VaultRegimeRecord {
                pulse_seq: seq,
                ts_ns,
                arm,
                tiers,
                btc_u_bps,
            };
            write_jsonl_buffered(&mut v.writers[2], &rec, "regime_1m")?;
            if seq > 0 && seq.is_multiple_of(15) {
                if let Some(snap) = snaps_15m.and_then(|s| s.get(ai)) {
                    write_jsonl_buffered(&mut v.writers[3], snap, "open_snap_15m")?;
                }
            }
            flush_writers(&mut v.writers)?;
        }
        let dr = sn.iter().fold(0, |a, s| a.max(s.max_abs_drift_e8));
        let (rid, ed) = (self.run_id_str().into(), (pulse.events_processed, dr));
        write_latest_state(
            &self.root_dir,
            rid,
            (seq, ts_ns),
            ed,
            sn,
            &pulse.open_positions,
        )?;
        self.last_pulse_written = true;
        Ok(())
    }
    pub fn finish(
        mut self,
        sum: &AblationSummary,
        eof_ns: i64,
        trs: &BTreeMap<(ArmId, CapitalTier), TreasurySnapshot>,
    ) -> Res {
        if let Some(pc) = self.post_close.as_mut() {
            let (avs, syms) = (&mut self.arm_vaults, &self.spec_syms);
            pc.drain_eof(eof_ns, |s, ts, ok| write_slot(avs, syms, s, ts, ok))?;
        }
        flush_writers(std::slice::from_mut(&mut self.market_writer))?;
        let (run_id, sp) = (self.run_id_str().to_string(), &sum.portfolios);
        let mut arm_vaults = Vec::with_capacity(self.arm_vaults.len());
        for v in &mut self.arm_vaults {
            for ev in v.markouts.drain_eof(eof_ns) {
                write_jsonl_buffered(&mut v.writers[1], &ev, "eof_mk")?;
            }
            flush_writers(&mut v.writers)?;
            let m = (run_id.clone(), v.arm_id, v.dname);
            let arm_sum = build_arm_summary(m, sp, &v.tier_fills, &v.by_sym, trs, &v.tier_prunes);
            write_json_pretty_atomic(&self.root_dir.join(v.dname).join("summary.json"), &arm_sum)?;
            arm_vaults.push(arm_sum);
        }
        let all = VaultSummaryAll {
            run_id,
            global_max_abs_drift_e8: sum.global_max_abs_drift_e8,
            arm_vaults,
            summary: sum.clone(),
        };
        write_json_pretty_atomic(&self.root_dir.join("summary_all.json"), &all)?;
        if !self.last_pulse_written {
            let (rd, rid) = (&self.root_dir, self.run_id_str().into());
            let ed = (sum.events_total, sum.global_max_abs_drift_e8);
            write_latest_state(rd, rid, (0, eof_ns), ed, sp, &[])?;
        }
        Ok(())
    }
}
