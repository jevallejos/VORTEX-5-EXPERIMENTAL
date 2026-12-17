use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ArmId {
    M1Ref,
    M1CycleV1,
    M1CycleV2,
    M1FortressV3,
    M3Ref,
    M3CycleV1,
    M3CycleV2,
    M4Ref,
    M4CycleV1,
    M4CycleV2,
    M4FortressV3,
}

impl ArmId {
    pub const ALL: [Self; 11] = [
        Self::M1Ref,
        Self::M1CycleV1,
        Self::M1CycleV2,
        Self::M1FortressV3,
        Self::M3Ref,
        Self::M3CycleV1,
        Self::M3CycleV2,
        Self::M4Ref,
        Self::M4CycleV1,
        Self::M4CycleV2,
        Self::M4FortressV3,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        [
            "M1_REF",
            "M1_CYCLE_V1",
            "M1_CYCLE_V2",
            "M1_FORTRESS_V3",
            "M3_REF",
            "M3_CYCLE_V1",
            "M3_CYCLE_V2",
            "M4_REF",
            "M4_CYCLE_V1",
            "M4_CYCLE_V2",
            "M4_FORTRESS_V3",
        ][self as usize]
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VetoLayer {
    Oracle,
    Hawkes,
    Friction,
    VolCap,
    StormShield,
    BtcGuard,
    SlotCap,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum QueueAbortReason {
    OracleToxic,
    AdverseQueueDepletion,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ExitReason {
    TakeProfitSv,
    SprtAbort,
    DynamicStop,
    Timeout180s,
    TrailingMfe,
    PruneAntiStub,
    PruneEmergency,
    IsolatedLiquidation,
    EndOfStreamMtm,
    CycleFlushV1,
    CycleFlushV2,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VetoCounts {
    pub oracle: u64,
    pub hawkes: u64,
    pub friction: u64,
    #[serde(default)]
    pub vol_cap: u64,
    #[serde(default)]
    pub storm_shield: u64,
    pub btc_guard: u64,
    pub slot_cap: u64,
    pub imbalance_penalty: u64,
}

impl VetoCounts {
    pub fn increment(&mut self, layer: VetoLayer) {
        match layer {
            VetoLayer::Oracle => self.oracle += 1,
            VetoLayer::Hawkes => self.hawkes += 1,
            VetoLayer::Friction => self.friction += 1,
            VetoLayer::VolCap => self.vol_cap += 1,
            VetoLayer::StormShield => self.storm_shield += 1,
            VetoLayer::BtcGuard => self.btc_guard += 1,
            VetoLayer::SlotCap => self.slot_cap += 1,
        }
    }

    #[must_use]
    pub const fn total(&self) -> u64 {
        self.oracle
            + self.hawkes
            + self.friction
            + self.vol_cap
            + self.storm_shield
            + self.btc_guard
            + self.slot_cap
    }
}
