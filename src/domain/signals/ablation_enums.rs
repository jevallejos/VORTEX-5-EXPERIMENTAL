use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ArmId {
    #[serde(rename = "EXP_00_CTRL", alias = "Exp00Ctrl")]
    Exp00Ctrl,
    #[serde(rename = "EXP_01_SLOTS_12", alias = "Exp01Slots12")]
    Exp01Slots12,
    #[serde(rename = "EXP_02_E6_CAP4", alias = "Exp02E6Cap4")]
    Exp02E6Cap4,
    #[serde(rename = "EXP_03_FIFOCAP_1K", alias = "Exp03Fifocap1k")]
    Exp03Fifocap1k,
    #[serde(rename = "EXP_04_CPE_1HZ", alias = "Exp04Cpe1hz")]
    Exp04Cpe1hz,
    #[serde(rename = "EXP_05_DIR_DRIFT", alias = "Exp05DirDrift")]
    Exp05DirDrift,
    #[serde(rename = "EXP_06_HEAT_HALFCLIP", alias = "Exp06HeatHalfclip")]
    Exp06HeatHalfclip,
}

impl ArmId {
    pub const ALL: [Self; 7] = [
        Self::Exp00Ctrl,
        Self::Exp01Slots12,
        Self::Exp02E6Cap4,
        Self::Exp03Fifocap1k,
        Self::Exp04Cpe1hz,
        Self::Exp05DirDrift,
        Self::Exp06HeatHalfclip,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        [
            "EXP_00_CTRL",
            "EXP_01_SLOTS_12",
            "EXP_02_E6_CAP4",
            "EXP_03_FIFOCAP_1K",
            "EXP_04_CPE_1HZ",
            "EXP_05_DIR_DRIFT",
            "EXP_06_HEAT_HALFCLIP",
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
    DirDrift,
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
    CpeCombo1Hz,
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
    #[serde(default)]
    pub dir_drift: u64,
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
            VetoLayer::DirDrift => self.dir_drift += 1,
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
            + self.dir_drift
            + self.btc_guard
            + self.slot_cap
    }
}

struct I128Visitor;

impl serde::de::Visitor<'_> for I128Visitor {
    type Value = i128;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("integer for i128")
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<i128, E> {
        Ok(i128::from(v))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<i128, E> {
        Ok(i128::from(v))
    }

    fn visit_i128<E: serde::de::Error>(self, v: i128) -> Result<i128, E> {
        Ok(v)
    }

    fn visit_u128<E: serde::de::Error>(self, v: u128) -> Result<i128, E> {
        i128::try_from(v).map_err(|_| E::custom("u128 out of i128 range"))
    }
}

pub(crate) fn de_i128<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i128, D::Error> {
    d.deserialize_any(I128Visitor)
}
