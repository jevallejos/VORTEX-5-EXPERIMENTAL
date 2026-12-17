use serde::{Deserialize, Serialize};

use crate::domain::signals::ablation_types::{CLIP_DEN, CLIP_NUM};

pub const SINKING_FUND_MID_BPS: i128 = 175;
pub const SINKING_FUND_MAX_BPS: i128 = 350;

/// Capital phase in Option A+ treasury evolution.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreasuryPhase {
    Payback,
    HouseMoney,
    FifoCap,
}

impl TreasuryPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Payback => "Payback",
            Self::HouseMoney => "HouseMoney",
            Self::FifoCap => "FifoCap",
        }
    }
}

/// Current waterfall arming/overflow step for `sinking_fund_e8`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreasuryStep {
    Step1Arming,
    Step2Consolidation,
    Step3Overflow,
}

/// Option A+ treasury configuration parameterized strictly in exact `i128` E8 units.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreasuryConfig {
    pub w0_e8: i128,
    pub w_cap_e8: Option<i128>,
    pub min_sweep_lot_e8: i128,
}

impl TreasuryConfig {
    /// Constructs Option A+ config with proportional `1.0% * W_0` discrete sweep lot.
    #[must_use]
    pub const fn option_a_plus(w0_e8: i128, w_cap_e8: Option<i128>) -> Self {
        let min_sweep_lot_e8 = if w0_e8 >= 100 { w0_e8 / 100 } else { 1 };
        Self {
            w0_e8,
            w_cap_e8,
            min_sweep_lot_e8,
        }
    }
}

/// Emitted whenever MTM-gated funds are irreversibly swept into `vault_locked_e8`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreasurySweepEvent {
    pub ts_ns: i64,
    pub amount_e8: i128,
    pub op_wallet_after_e8: i128,
    pub vault_pending_after_e8: i128,
    pub vault_locked_after_e8: i128,
    pub phase_after: TreasuryPhase,
}

/// Point-in-time read-only view of Option A+ treasury buckets and phase.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreasurySnapshot {
    pub sinking_fund_e8: i128,
    pub vault_pending_e8: i128,
    pub vault_locked_e8: i128,
    pub compound_e8: i128,
    pub deficit_e8: i128,
    pub w_op_e8: i128,
    pub effective_clip_e8: i128,
    pub phase: TreasuryPhase,
    pub step: TreasuryStep,
    pub sweeps_count: u64,
}

/// Pure Option A+ accounting state maintaining exact zero drift in `i128` E8.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreasuryState {
    pub config: TreasuryConfig,
    pub deficit_e8: i128,
    pub compound_e8: i128,
    pub sinking_fund_e8: i128,
    pub vault_pending_e8: i128,
    pub vault_locked_e8: i128,
    pub sweeps_count: u64,
}

impl TreasuryState {
    #[must_use]
    pub const fn new(config: TreasuryConfig) -> Self {
        Self {
            config,
            deficit_e8: 0,
            compound_e8: 0,
            sinking_fund_e8: 0,
            vault_pending_e8: 0,
            vault_locked_e8: 0,
            sweeps_count: 0,
        }
    }

    #[must_use]
    pub const fn for_w0(w0_e8: i128, w_cap_e8: Option<i128>) -> Self {
        Self::new(TreasuryConfig::option_a_plus(w0_e8, w_cap_e8))
    }

    /// Operational capital base `W_op = W_0 + compound_e8`.
    #[must_use]
    pub const fn w_op_e8(&self) -> i128 {
        self.config.w0_e8.saturating_add(self.compound_e8)
    }

    /// Mid arming threshold `B_mid = 1.75% * W_op`.
    #[must_use]
    pub const fn b_mid_e8(&self) -> i128 {
        self.w_op_e8().saturating_mul(SINKING_FUND_MID_BPS) / 10_000
    }

    /// Overflow threshold `B_max = 3.50% * W_op`.
    #[must_use]
    pub const fn b_max_e8(&self) -> i128 {
        self.w_op_e8().saturating_mul(SINKING_FUND_MAX_BPS) / 10_000
    }

    /// Dynamic target notional clip `(W_0 + compound_e8) * 21 / 64`.
    #[must_use]
    pub const fn effective_clip_e8(&self) -> i128 {
        self.w_op_e8().saturating_mul(CLIP_NUM) / CLIP_DEN
    }

    #[must_use]
    pub fn at_fifo_cap(&self) -> bool {
        self.config
            .w_cap_e8
            .is_some_and(|cap| self.w_op_e8() >= cap)
    }

    #[must_use]
    pub fn phase(&self) -> TreasuryPhase {
        if self.at_fifo_cap() {
            TreasuryPhase::FifoCap
        } else if self.vault_locked_e8 >= self.config.w0_e8 {
            TreasuryPhase::HouseMoney
        } else {
            TreasuryPhase::Payback
        }
    }

    #[must_use]
    pub const fn step(&self) -> TreasuryStep {
        if self.sinking_fund_e8 < self.b_mid_e8() {
            TreasuryStep::Step1Arming
        } else if self.sinking_fund_e8 < self.b_max_e8() {
            TreasuryStep::Step2Consolidation
        } else {
            TreasuryStep::Step3Overflow
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> TreasurySnapshot {
        TreasurySnapshot {
            sinking_fund_e8: self.sinking_fund_e8,
            vault_pending_e8: self.vault_pending_e8,
            vault_locked_e8: self.vault_locked_e8,
            compound_e8: self.compound_e8,
            deficit_e8: self.deficit_e8,
            w_op_e8: self.w_op_e8(),
            effective_clip_e8: self.effective_clip_e8(),
            phase: self.phase(),
            step: self.step(),
            sweeps_count: self.sweeps_count,
        }
    }

    /// Allocates realized cashflow `delta_e8` across HWM deficit, sinking fund, vault pending, and compound.
    pub fn on_realized_pnl(&mut self, delta_e8: i128) {
        if delta_e8 == 0 {
            return;
        }
        if delta_e8 < 0 {
            let mut loss = delta_e8.saturating_neg();
            let take_sf = loss.min(self.sinking_fund_e8);
            self.sinking_fund_e8 -= take_sf;
            loss -= take_sf;
            let take_vp = loss.min(self.vault_pending_e8);
            self.vault_pending_e8 -= take_vp;
            loss -= take_vp;
            let take_comp = loss.min(self.compound_e8);
            self.compound_e8 -= take_comp;
            loss -= take_comp;
            self.deficit_e8 = self.deficit_e8.saturating_add(loss);
            return;
        }
        let mut rem = delta_e8;
        let pay_def = rem.min(self.deficit_e8);
        self.deficit_e8 -= pay_def;
        rem -= pay_def;
        if rem == 0 {
            return;
        }
        let b_mid = self.b_mid_e8();
        let b_max = self.b_max_e8();
        if self.sinking_fund_e8 < b_mid {
            let fill = rem.min(b_mid - self.sinking_fund_e8);
            self.sinking_fund_e8 += fill;
            rem -= fill;
        }
        if rem > 0 && self.sinking_fund_e8 < b_max {
            let need_sf = b_max - self.sinking_fund_e8;
            let tranche = rem.min(need_sf.saturating_mul(2));
            let mut d_vp = tranche.saturating_mul(35) / 100;
            let mut d_comp = tranche.saturating_mul(15) / 100;
            let mut d_sf = tranche - d_vp - d_comp;
            if d_sf > need_sf {
                let ex = d_sf - need_sf;
                d_sf = need_sf;
                d_vp += ex;
            }
            if let Some(cap) = self.config.w_cap_e8 {
                let room = cap.saturating_sub(self.w_op_e8()).max(0);
                if d_comp > room {
                    d_vp += d_comp - room;
                    d_comp = room;
                }
            }
            self.sinking_fund_e8 += d_sf;
            self.vault_pending_e8 += d_vp;
            self.compound_e8 += d_comp;
            rem -= tranche;
        }
        if rem > 0 {
            let mut d_comp = match self.phase() {
                TreasuryPhase::FifoCap => 0,
                TreasuryPhase::Payback => rem / 2,
                TreasuryPhase::HouseMoney => rem.saturating_mul(65) / 100,
            };
            if let Some(cap) = self.config.w_cap_e8 {
                let room = cap.saturating_sub(self.w_op_e8()).max(0);
                d_comp = d_comp.min(room);
            }
            let d_vp = rem - d_comp;
            self.vault_pending_e8 += d_vp;
            self.compound_e8 += d_comp;
        }
    }

    /// MTM-gated sweep moving `vault_pending_e8` -> `vault_locked_e8` when safe & lot >= `min_sweep_lot_e8`.
    pub fn try_sweep_vault(
        &mut self,
        op_wallet_e8: i128,
        upnl_open_e8: i128,
        ts_ns: i64,
    ) -> Option<TreasurySweepEvent> {
        if self.deficit_e8 > 0 || op_wallet_e8 < self.config.w0_e8 || self.vault_pending_e8 <= 0 {
            return None;
        }
        let avail = op_wallet_e8
            .saturating_add(upnl_open_e8)
            .saturating_sub(self.w_op_e8())
            .max(0);
        let transfer = self.vault_pending_e8.min(avail);
        if transfer < self.config.min_sweep_lot_e8 {
            return None;
        }
        self.vault_pending_e8 -= transfer;
        self.vault_locked_e8 = self.vault_locked_e8.saturating_add(transfer);
        self.sweeps_count = self.sweeps_count.saturating_add(1);
        Some(TreasurySweepEvent {
            ts_ns,
            amount_e8: transfer,
            op_wallet_after_e8: op_wallet_e8.saturating_sub(transfer),
            vault_pending_after_e8: self.vault_pending_e8,
            vault_locked_after_e8: self.vault_locked_e8,
            phase_after: self.phase(),
        })
    }

    /// Returns maximum absolute drift in E8 across both accounting conservation identities (must be 0).
    #[must_use]
    pub fn assert_invariants(&self, op_wallet_e8: i128, realized_net_e8: i128) -> i128 {
        let id1 = op_wallet_e8
            .saturating_add(self.vault_locked_e8)
            .saturating_sub(self.config.w0_e8)
            .saturating_sub(realized_net_e8)
            .saturating_abs();
        let exp_op = self
            .config
            .w0_e8
            .saturating_sub(self.deficit_e8)
            .saturating_add(self.compound_e8)
            .saturating_add(self.sinking_fund_e8)
            .saturating_add(self.vault_pending_e8);
        let id2 = op_wallet_e8.saturating_sub(exp_op).saturating_abs();
        id1.max(id2)
    }
}
