use std::error::Error;

use vortex_alfa::domain::arms::m3_sprt_bounded::{SprtTracker, TAU_MAX_NS};
use vortex_alfa::domain::arms::universes::{HIVOL_12, STANDARD_12, UNIVERSE_18};
use vortex_alfa::domain::arms::{
    active_arm_registry, policy_for, ArmPolicy, ArmSpec, EntryVeto, ExitMode, SymbolMask,
    TpPlacementMode,
};
use vortex_alfa::domain::cycle_flush::CycleFlushVariant;
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, EntrySignal, ExitReason, QueueAbortReason, VetoLayer,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};

type TestResult = Result<(), Box<dyn Error>>;
const E8: i64 = SCALE_E8 as i64;

fn check(cond: bool, msg: &str) -> TestResult {
    if !cond {
        return Err(msg.into());
    }
    Ok(())
}

fn check_close(actual: f64, expected: f64, tol: f64, label: &str) -> TestResult {
    if !actual.is_finite() || (actual - expected).abs() > tol {
        return Err(format!("{label}: actual={actual}, expected={expected}, tol={tol}").into());
    }
    Ok(())
}

fn check_opt_close(
    actual: Option<f64>,
    expected: Option<f64>,
    tol: f64,
    label: &str,
) -> TestResult {
    match (actual, expected) {
        (None, None) => Ok(()),
        (Some(a), Some(e)) => check_close(a, e, tol, label),
        _ => Err(format!("{label}: actual={actual:?}, expected={expected:?}").into()),
    }
}

fn clean_sig(side: Side, score_3f: f64) -> EntrySignal {
    EntrySignal {
        symbol: "SOLUSDT".to_string(),
        side,
        score_3f,
        ofi_l1: side.sign_f64() * 0.5,
        tfi_5s: side.sign_f64() * 0.5,
        l2_geom: side.sign_f64() * 0.5,
        u_bps: 0.0,
        binance_tfi_5s: 0.0,
        eta_t: 0.2,
        deta_dt: 0.0,
        r_signed: 0.0,
        spread_bps: 1.0,
        sigma_60s_bps: 15.0,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 100 * E8,
        ask_e8: 100 * E8 + 1_000_000,
        bid_qty_e8: 10 * E8,
        ask_qty_e8: 10 * E8,
    }
}

#[test]
fn symbol_mask_bounds_and_shift_overflow_safety() -> TestResult {
    check(
        (0..12).all(|idx| SymbolMask::ALL_12.contains(idx)),
        "ALL_12 indices 0..12 must be true",
    )?;
    check(
        (12..64).all(|idx| !SymbolMask::ALL_12.contains(idx)),
        "ALL_12 indices 12..64 must be false",
    )?;
    for &oob in &[64usize, 65, 100, usize::MAX] {
        check(
            !SymbolMask::ALL_12.contains(oob),
            &format!("ALL_12 out-of-bounds index {oob} must be false"),
        )?;
    }
    check(
        SymbolMask::ALL_12.count() == 12,
        "ALL_12 count must equal 12",
    )?;
    check(!SymbolMask::ALL_12.is_empty(), "ALL_12 must not be empty")?;
    check(
        SymbolMask::default() == SymbolMask::ALL_12,
        "SymbolMask::default() must equal ALL_12",
    )?;
    check(
        SymbolMask::EMPTY.is_empty()
            && SymbolMask::EMPTY.count() == 0
            && SymbolMask::EMPTY.raw() == 0,
        "SymbolMask::EMPTY must be empty with 0 count and 0 raw bits",
    )?;

    let m0 = SymbolMask::from_count(0);
    check(
        m0.is_empty() && m0 == SymbolMask::EMPTY && m0.count() == 0,
        "from_count(0) must equal EMPTY",
    )?;

    let m18 = SymbolMask::from_count(18);
    check(
        (0..18).all(|idx| m18.contains(idx)),
        "from_count(18) indices 0..18 must be true",
    )?;
    check(
        (18..64).all(|idx| !m18.contains(idx)),
        "from_count(18) indices 18..64 must be false",
    )?;
    check(
        !m18.contains(64) && !m18.contains(usize::MAX),
        "from_count(18) out-of-bounds indices must be false",
    )?;
    check(m18.count() == 18, "from_count(18) count must equal 18")?;

    let m64 = SymbolMask::from_count(64);
    check(
        m64.raw() == u64::MAX && m64.count() == 64,
        "from_count(64) must equal u64::MAX with count 64",
    )?;
    check(
        (0..64).all(|idx| m64.contains(idx)) && !m64.contains(64) && !m64.contains(usize::MAX),
        "from_count(64) bounds check failed",
    )?;

    let m100 = SymbolMask::from_count(100);
    check(
        m100.raw() == u64::MAX && m100.count() == 64 && m100 == m64,
        "from_count(100) must safely clamp to u64::MAX",
    )?;
    check(
        SymbolMask::from_count(usize::MAX).raw() == u64::MAX,
        "from_count(usize::MAX) must safely clamp to u64::MAX",
    )?;

    let custom = SymbolMask::EMPTY
        .with_index(0)
        .with_index(17)
        .with_index(63);
    check(
        custom.count() == 3
            && custom.contains(0)
            && custom.contains(17)
            && custom.contains(63)
            && !custom.contains(1)
            && !custom.contains(12)
            && !custom.contains(18)
            && !custom.contains(62),
        "with_index(0, 17, 63) must enable exact bits only",
    )?;

    let custom_oob = custom
        .with_index(64)
        .with_index(65)
        .with_index(100)
        .with_index(usize::MAX);
    check(
        custom_oob == custom
            && !custom_oob.contains(64)
            && !custom_oob.contains(65)
            && !custom_oob.contains(100)
            && !custom_oob.contains(usize::MAX),
        "with_index >= 64 must be a safe no-op without overflow",
    )?;

    Ok(())
}

#[test]
fn registry_order_and_disjoint_arm_isolation() -> TestResult {
    let registry = active_arm_registry();
    let expected_order = [
        ArmId::M1Ref,
        ArmId::M1CycleV1,
        ArmId::M1CycleV2,
        ArmId::M1FortressV3,
        ArmId::M3Ref,
        ArmId::M3CycleV1,
        ArmId::M3CycleV2,
        ArmId::M4Ref,
        ArmId::M4CycleV1,
        ArmId::M4CycleV2,
        ArmId::M4FortressV3,
    ];
    check(
        registry.len() == expected_order.len(),
        "active_arm_registry must contain exactly 11 V4.2 arms",
    )?;
    let observed_order: Vec<ArmId> = registry.iter().map(|p| p.spec().id).collect();
    check(
        observed_order == expected_order,
        "active_arm_registry order must match V4.2 11-arm M1 -> M3 -> M4 order",
    )?;
    for (idx, &arm_id) in expected_order.iter().enumerate() {
        check(
            policy_for(arm_id).spec() == registry[idx].spec(),
            "policy_for(arm) must match registry entry spec",
        )?;
    }

    // M1_REF: HIVOL_12 universe, all V1.3 hooks + Option A+ + surgical pruning + M1_Ref vault
    let m1 = policy_for(ArmId::M1Ref);
    check(
        m1.spec().name == "M1_REF"
            && m1.allowed_symbols() == HIVOL_12
            && m1.vault_dir_name() == "M1_Ref",
        "M1Ref must expose M1_REF, HIVOL_12, and M1_Ref vault",
    )?;
    let mut m1_zero_oracle = clean_sig(Side::Long, 0.50);
    m1_zero_oracle.u_bps = 0.0;
    m1_zero_oracle.binance_tfi_5s = 0.20;
    check(
        m1.check_entry(&m1_zero_oracle, 0, 0, false)
            == Err(EntryVeto {
                layer: VetoLayer::Oracle,
                is_imbalance_penalty: false,
            }),
        "M1Ref must veto u_bps=0.0 as Oracle",
    )?;
    let mut m1_low_score = clean_sig(Side::Long, 0.40);
    m1_low_score.u_bps = 1.5;
    m1_low_score.binance_tfi_5s = 0.15;
    check(
        m1.check_entry(&m1_low_score, 0, 0, false)
            == Err(EntryVeto {
                layer: VetoLayer::Friction,
                is_imbalance_penalty: false,
            }),
        "M1Ref must veto score=0.40 with positive oracle as Friction",
    )?;
    let mut m1_imb_veto = clean_sig(Side::Long, 0.50);
    m1_imb_veto.u_bps = 1.5;
    m1_imb_veto.binance_tfi_5s = 0.15;
    check(
        m1.check_entry(&m1_imb_veto, 3, 0, false)
            == Err(EntryVeto {
                layer: VetoLayer::SlotCap,
                is_imbalance_penalty: true,
            }),
        "M1Ref enforces C01 imbalance threshold 0.576 at (3, 0)",
    )?;
    let mut m1_imb_pass = clean_sig(Side::Long, 0.60);
    m1_imb_pass.u_bps = 1.5;
    m1_imb_pass.binance_tfi_5s = 0.15;
    check(
        m1.check_entry(&m1_imb_pass, 3, 0, false).is_ok(),
        "M1Ref allows 4th Long with loose V4 cap when score >= 0.576",
    )?;
    check(
        m1.uses_queue_abort()
            && m1.funding_indexed_tp()
            && m1.cancel_resting_entry_on_close()
            && (m1.min_entry_clip_ratio() - 0.50).abs() < 1e-12
            && m1.uses_treasury_option_a_plus()
            && m1.uses_surgical_pruning_v13()
            && m1.uses_emergency_pruning_2a_2b()
            && m1.cycle_flush_variant().is_none()
            && m1.max_entry_sigma_60s_bps().is_none(),
        "M1Ref V1.3.1 hooks, Option A+, surgical+emergency pruning must be active with no CycleFlush",
    )?;
    check(
        m1.should_abort_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0)
            == Some(QueueAbortReason::OracleToxic),
        "M1Ref must abort resting queue on u_bps=-0.6",
    )?;
    check_opt_close(
        m1.resolve_tp_bps(20.0, None),
        Some(12.0),
        1e-12,
        "M1Ref resolve_tp_bps(20.0, None)",
    )?;
    check_opt_close(
        m1.resolve_tp_bps(30.0, Some(12.0)),
        Some(12.0),
        1e-12,
        "M1Ref resolve_tp_bps(30.0, Some(12.0)) retains entry TP",
    )?;
    check(
        m1.tp_placement_mode() == Some(TpPlacementMode::UnifiedReplace),
        "M1Ref tp_placement_mode must be UnifiedReplace",
    )?;

    // M3_REF: V4.1 reference 12-pair arm on STANDARD_12
    let m3 = policy_for(ArmId::M3Ref);
    check(
        m3.allowed_symbols() == STANDARD_12 && m3.symbol_mask() == SymbolMask::all_standard_12(),
        "M3Ref allowed_symbols and symbol_mask must stay pinned to STANDARD_12",
    )?;
    check(
        m3.spec().exit_mode == ExitMode::PassiveTp(TpPlacementMode::UnifiedReplace)
            && m3.spec().name == "M3_REF",
        "M3Ref exit_mode must be PassiveTp(UnifiedReplace) with name M3_REF",
    )?;
    check(
        m3.tp_placement_mode() == Some(TpPlacementMode::UnifiedReplace),
        "M3Ref tp_placement_mode must be UnifiedReplace",
    )?;
    check_opt_close(
        m3.resolve_tp_bps(20.0, None),
        Some(12.0),
        1e-12,
        "M3Ref resolve_tp_bps(20.0, None)",
    )?;
    check_opt_close(
        m3.resolve_tp_bps(30.0, Some(12.0)),
        Some(12.0),
        1e-12,
        "M3Ref resolve_tp_bps(30.0, Some(12.0))",
    )?;
    check(
        m3.funding_indexed_tp()
            && m3.cancel_resting_entry_on_close()
            && (m3.min_entry_clip_ratio() - 0.50).abs() < 1e-12
            && m3.uses_treasury_option_a_plus()
            && m3.uses_surgical_pruning_v13()
            && m3.uses_emergency_pruning_2a_2b()
            && m3.cycle_flush_variant().is_none()
            && m3.max_entry_sigma_60s_bps().is_none()
            && m3.vault_dir_name() == "M3_Ref",
        "M3Ref V1.3.1 hooks, Option A+, pruning, and M3_Ref vault_dir_name must all be active",
    )?;
    check(
        m3.check_entry(&m1_zero_oracle, 0, 0, false)
            == Err(EntryVeto {
                layer: VetoLayer::Oracle,
                is_imbalance_penalty: false,
            }),
        "M3Ref must reject u_bps=0.0 as Oracle",
    )?;
    check(
        m3.should_abort_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0)
            == Some(QueueAbortReason::OracleToxic),
        "M3Ref must abort queue on u_bps=-0.6",
    )?;

    // M4_REF + Cycle arms: Option A+ disabled & L2A/L2B emergency pruning disabled on Cycle arms
    let m4 = policy_for(ArmId::M4Ref);
    check(
        m4.spec().name == "M4_REF"
            && m4.allowed_symbols() == UNIVERSE_18
            && m4.vault_dir_name() == "M4_Ref"
            && m4.uses_treasury_option_a_plus()
            && m4.uses_emergency_pruning_2a_2b()
            && m4.cycle_flush_variant().is_none()
            && m4.max_entry_sigma_60s_bps().is_none(),
        "M4Ref must expose UNIVERSE_18, Option A+, emergency pruning, and M4_Ref vault",
    )?;
    let mut hi_vol_sig = m1_imb_pass.clone();
    hi_vol_sig.sigma_60s_bps = 121.0;
    check(
        m3.check_entry(&hi_vol_sig, 0, 0, false).is_ok(),
        "M3Ref has no Cycle VolCap at sigma=121.0",
    )?;
    for (arm, dir, expected_var, syms) in [
        (
            ArmId::M1CycleV1,
            "M1_CycleV1",
            CycleFlushVariant::V1,
            &HIVOL_12[..],
        ),
        (
            ArmId::M1CycleV2,
            "M1_CycleV2",
            CycleFlushVariant::V2,
            &HIVOL_12[..],
        ),
        (
            ArmId::M1FortressV3,
            "M1_FortressV3",
            CycleFlushVariant::V1,
            &HIVOL_12[..],
        ),
        (
            ArmId::M3CycleV1,
            "M3_CycleV1",
            CycleFlushVariant::V1,
            &STANDARD_12[..],
        ),
        (
            ArmId::M3CycleV2,
            "M3_CycleV2",
            CycleFlushVariant::V2,
            &STANDARD_12[..],
        ),
        (
            ArmId::M4CycleV1,
            "M4_CycleV1",
            CycleFlushVariant::V1,
            &UNIVERSE_18[..],
        ),
        (
            ArmId::M4CycleV2,
            "M4_CycleV2",
            CycleFlushVariant::V2,
            &UNIVERSE_18[..],
        ),
        (
            ArmId::M4FortressV3,
            "M4_FortressV3",
            CycleFlushVariant::V1,
            &UNIVERSE_18[..],
        ),
    ] {
        let p = policy_for(arm);
        let exp_shield = matches!(arm, ArmId::M1FortressV3 | ArmId::M4FortressV3);
        check(
            p.vault_dir_name() == dir
                && p.allowed_symbols() == syms
                && p.cycle_flush_variant() == Some(expected_var)
                && p.uses_storm_shield_a24() == exp_shield
                && !p.uses_treasury_option_a_plus()
                && p.uses_surgical_pruning_v13()
                && !p.uses_emergency_pruning_2a_2b()
                && p.max_entry_sigma_60s_bps() == Some(120.0)
                && p.check_entry(&m1_imb_pass, 3, 0, false).is_ok()
                && p.check_entry(&hi_vol_sig, 0, 0, false)
                    == Err(EntryVeto {
                        layer: VetoLayer::VolCap,
                        is_imbalance_penalty: false,
                    }),
            &format!(
                "{arm:?} must keep L0/L1+C01+VolCap(120), disable Option A+/2A-2B, and match {dir}"
            ),
        )?;
        if matches!(arm, ArmId::M3CycleV1 | ArmId::M3CycleV2) {
            check(
                p.symbol_mask() == SymbolMask::all_standard_12() && p.symbol_mask().count() == 12,
                &format!("{arm:?} symbol_mask must be SymbolMask::all_standard_12() (12 pairs)"),
            )?;
        }
    }

    let mut sprt_abort = SprtTracker::new();
    check(
        sprt_abort.evaluate(-11.0, 10.0, 1_000_000_000, 1_000_000_000)
            == Some(ExitReason::SprtAbort),
        "SprtTracker unit check: SprtAbort",
    )?;
    check(
        SprtTracker::new().evaluate(1.0, 20.0, TAU_MAX_NS, TAU_MAX_NS)
            == Some(ExitReason::Timeout180s),
        "SprtTracker unit check: Timeout180s",
    )?;
    check(
        m3.telemetry_sl_bps(&SprtTracker::new(), 20.0).is_none(),
        "M3Ref passive TP has no SPRT telemetry SL",
    )?;

    Ok(())
}

struct MockM4Policy;

impl ArmPolicy for MockM4Policy {
    fn spec(&self) -> ArmSpec {
        ArmSpec {
            id: ArmId::M3Ref,
            name: "M4_18_PAIRS_MOCK",
            symbol_mask: SymbolMask::from_count(18),
            exit_mode: ExitMode::PassiveTp(TpPlacementMode::UnifiedReplace),
            uses_anti_loss_entry: true,
            uses_green_opt: true,
            uses_sprt_exit: false,
        }
    }

    fn check_entry(
        &self,
        sig: &EntrySignal,
        n_long: usize,
        n_short: usize,
        busy: bool,
    ) -> Result<(), EntryVeto> {
        policy_for(ArmId::M3Ref).check_entry(sig, n_long, n_short, busy)
    }

    fn should_abort_queue(
        &self,
        side: Side,
        q_ahead_e8: i64,
        q_init_e8: i64,
        ofi_l1: f64,
        u_bps: f64,
        bin_tfi_5s: f64,
    ) -> Option<QueueAbortReason> {
        policy_for(ArmId::M3Ref)
            .should_abort_queue(side, q_ahead_e8, q_init_e8, ofi_l1, u_bps, bin_tfi_5s)
    }

    fn resolve_tp_bps(&self, sigma_60s_bps: f64, existing_tp_bps: Option<f64>) -> Option<f64> {
        policy_for(ArmId::M3Ref).resolve_tp_bps(sigma_60s_bps, existing_tp_bps)
    }

    fn evaluate_active_exit(
        &self,
        sprt: &mut SprtTracker,
        ret_bps: f64,
        sigma_60s_bps: f64,
        held_ns: i64,
        now_ns: i64,
    ) -> Option<ExitReason> {
        policy_for(ArmId::M3Ref).evaluate_active_exit(sprt, ret_bps, sigma_60s_bps, held_ns, now_ns)
    }

    fn telemetry_sl_bps(&self, sprt: &SprtTracker, sigma_60s_bps: f64) -> Option<f64> {
        policy_for(ArmId::M3Ref).telemetry_sl_bps(sprt, sigma_60s_bps)
    }
}

#[test]
fn future_m4_18_pairs_plugin_readiness() -> TestResult {
    let m4_impl = MockM4Policy;
    let m4: &dyn ArmPolicy = &m4_impl;
    let mask = m4.symbol_mask();

    check(mask.count() == 18, "M4 symbol mask must cover 18 symbols")?;
    check(
        (0..18).all(|idx| mask.contains(idx)),
        "M4 symbol_mask must contain indices 0..18",
    )?;
    check(
        mask.contains(17),
        "M4 symbol_mask().contains(17) must be true",
    )?;
    check(
        !mask.contains(18),
        "M4 symbol_mask().contains(18) must be false",
    )?;

    for &policy in active_arm_registry() {
        let arm_mask = policy.symbol_mask();
        check(
            (0..12).all(|idx| arm_mask.contains(idx)),
            "all registered arms must allow indices 0..12",
        )?;
        match policy.spec().id {
            ArmId::M4Ref | ArmId::M4CycleV1 | ArmId::M4CycleV2 | ArmId::M4FortressV3 => check(
                (0..18).all(|idx| arm_mask.contains(idx)) && !arm_mask.contains(18),
                "M4 family must allow indices 0..18 and reject 18 in O(1)",
            )?,
            ArmId::M1Ref
            | ArmId::M1CycleV1
            | ArmId::M1CycleV2
            | ArmId::M1FortressV3
            | ArmId::M3Ref
            | ArmId::M3CycleV1
            | ArmId::M3CycleV2 => {
                check(
                    (12..18).all(|idx| !arm_mask.contains(idx)),
                    "M1/M3 families must reject indices 12..18 in O(1)",
                )?;
            }
        }
    }

    let mut sig = clean_sig(Side::Long, 0.50);
    sig.u_bps = 1.5;
    sig.binance_tfi_5s = 0.15;
    check(
        m4.spec().name == "M4_18_PAIRS_MOCK"
            && m4.check_entry(&sig, 0, 0, false).is_ok()
            && m4.max_entry_sigma_60s_bps().is_none(),
        "MockM4Policy trait dispatch must remain functional with default max_entry_sigma_60s_bps() == None",
    )?;
    check(
        m4.should_abort_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0)
            == Some(QueueAbortReason::OracleToxic),
        "MockM4Policy should_abort_queue trait dispatch",
    )?;
    check_opt_close(
        m4.resolve_tp_bps(20.0, None),
        Some(12.0),
        1e-12,
        "MockM4Policy resolve_tp_bps",
    )?;
    let mut sprt = SprtTracker::new();
    check(
        m4.evaluate_active_exit(&mut sprt, -10.0, 20.0, 1_000_000_000, 1_000_000_000)
            .is_none()
            && m4.telemetry_sl_bps(&sprt, 20.0).is_none(),
        "MockM4Policy passive TP arm has no active SPRT exit",
    )?;

    Ok(())
}
