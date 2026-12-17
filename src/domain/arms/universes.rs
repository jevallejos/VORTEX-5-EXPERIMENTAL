use std::collections::BTreeSet;

use crate::domain::arms::SymbolMask;
pub use crate::domain::signals::ablation_types::InstrumentSpecE8 as SymbolSpec;

/// Dedicated global oracle symbol (`BTCUSDT`), never operable by any arm.
pub const ORACLE_SYMBOL: &str = "BTCUSDT";

/// Frozen V1.2/V1.3 12-pair standard operable universe (sorted alphabetically).
pub const STANDARD_12: [&str; 12] = [
    "ADAUSDT",
    "AVAXUSDT",
    "DOGEUSDT",
    "DOTUSDT",
    "LINKUSDT",
    "NEARUSDT",
    "PENDLEUSDT",
    "SOLUSDT",
    "SUIUSDT",
    "UNIUSDT",
    "XLMUSDT",
    "XRPUSDT",
];

/// Ex-ante 5-gate HiVol 12-pair universe frozen at `2026-12-09T23:50:25Z` (`DOCS/v13_hivol_universe_ex_ante.json`).
///
/// Selection criteria (Bybit V5 Linear + Binance USDT-M Futures, ordered by 7d 1h realized vol):
/// 1. Dual-venue `TRADING` USDT perpetual, exact symbol match, `!= BTCUSDT`, non-stablecoin.
/// 2. Binance 24h quote volume `>= $50,000,000`.
/// 3. Small-tier quantization: Bybit `minNotionalValue <= $5.50` AND `qtyStep * markPrice <= $5.50`.
/// 4. 1-tick aligned BBO spreads: `spread_bin <= min(4.0, max(2.0, 1.05 * tick_bps_bin))` AND `spread_byb <= 4.0` bps.
/// 5. Maker tick width: Bybit `tick_bps` in `[0.5, 4.0]` bps.
pub const HIVOL_12: [&str; 12] = [
    "ZETAUSDT",
    "IOTXUSDT",
    "STRKUSDT",
    "RIVERUSDT",
    "EDENUSDT",
    "ALGOUSDT",
    "NMRUSDT",
    "ENAUSDT",
    "1000PEPEUSDT",
    "FILUSDT",
    "UNIUSDT",
    "DOGEUSDT",
];

/// Ex-ante 5-gate Bybit-liquidity Extra-6 universe frozen at `2026-12-10T00:50:03Z` (`DOCS/v13_extra6_universe_ex_ante.json`).
pub const EXTRA_6: [&str; 6] = [
    "EDENUSDT",
    "ENAUSDT",
    "STRKUSDT",
    "1000PEPEUSDT",
    "AAVEUSDT",
    "ALGOUSDT",
];

/// Concatenated 18-pair M4 universe (`STANDARD_12` + `EXTRA_6`), strictly excluding `ORACLE_SYMBOL`.
pub const UNIVERSE_18: [&str; 18] = [
    "ADAUSDT",
    "AVAXUSDT",
    "DOGEUSDT",
    "DOTUSDT",
    "LINKUSDT",
    "NEARUSDT",
    "PENDLEUSDT",
    "SOLUSDT",
    "SUIUSDT",
    "UNIUSDT",
    "XLMUSDT",
    "XRPUSDT",
    "EDENUSDT",
    "ENAUSDT",
    "STRKUSDT",
    "1000PEPEUSDT",
    "AAVEUSDT",
    "ALGOUSDT",
];

/// Returns the sorted, deduplicated union of all V1.3 operable universes, excluding `ORACLE_SYMBOL`.
#[must_use]
pub fn all_v13_tradeable_union() -> Vec<&'static str> {
    STANDARD_12
        .iter()
        .chain(HIVOL_12.iter())
        .chain(EXTRA_6.iter())
        .copied()
        .filter(|&s| s != ORACLE_SYMBOL)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Returns `true` iff `symbol` is permitted by `allowed` and is never `ORACLE_SYMBOL`.
#[must_use]
pub fn is_symbol_allowed(symbol: &str, allowed: &[&str]) -> bool {
    symbol != ORACLE_SYMBOL && allowed.contains(&symbol)
}

/// Builds a per-arm `SymbolMask` over registered `specs` indices, strictly excluding `ORACLE_SYMBOL`.
#[must_use]
pub fn build_mask_for_list(specs: &[SymbolSpec], allowed: &[&str]) -> SymbolMask {
    let mut mask = SymbolMask::EMPTY;
    for (idx, spec) in specs.iter().enumerate() {
        if is_symbol_allowed(spec.symbol.as_str(), allowed) {
            mask = mask.with_index(idx);
        }
    }
    mask
}
