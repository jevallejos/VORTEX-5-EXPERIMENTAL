"""V4.2 Cycle-Flush & Fortress V3 Web Observatory constants, universes, and strict arm/tier resolution."""
from __future__ import annotations

from typing import Any

E8, E8_F = 100_000_000, 100_000_000.0
CLASSIFICATION, M_CUM_V4, T_CRIT_V4 = "DIAGNOSTIC_ABLATION_ONLY", 329, 4.1705
GOAL_START_USD, GOAL_TARGET_USD = 100.0, 150.0
TIER100_W0_E8, TARGET_150_E8 = 100 * E8, 150 * E8

V4_ARMS: tuple[tuple[str, str, str, str, bool, str, str], ...] = (
    ("M1Ref", "M1_Ref", "M1Ref", "M1Ref - HiVol 12 Ref (2A+2B+OptA+)", True, "HIVOL_12", ""),
    ("M1CycleV1", "M1_CycleV1", "M1-V1", "M1CycleV1 - HiVol Cycle V1 (15%->35% + H1200)", False, "HIVOL_12", "V1"),
    ("M1CycleV2", "M1_CycleV2", "M1-V2", "M1CycleV2 - HiVol Cycle V2 (10%->35% + H1200)", False, "HIVOL_12", "V2"),
    ("M1FortressV3", "M1_FortressV3", "M1-F3", "M1FortressV3 - HiVol Fortress V3 (V1+H1200+A2.4 72/40)", False, "HIVOL_12", "V1+A2.4"),
    ("M3Ref", "M3_Ref", "M3Ref", "M3Ref - Std 12 Ref (2A+2B+OptA+)", True, "STANDARD_12", ""),
    ("M3CycleV1", "M3_CycleV1", "M3-V1", "M3CycleV1 - Std 12 Cycle V1 (15%->35% + H1200)", False, "STANDARD_12", "V1"),
    ("M3CycleV2", "M3_CycleV2", "M3-V2", "M3CycleV2 - Std 12 Cycle V2 (10%->35% + H1200)", False, "STANDARD_12", "V2"),
    ("M4Ref", "M4_Ref", "M4Ref", "M4Ref - 18-Coins Ref (2A+2B+OptA+)", True, "UNIVERSE_18", ""),
    ("M4CycleV1", "M4_CycleV1", "M4-V1", "M4CycleV1 - 18-Coins Cycle V1 (15%->35% + H1200)", False, "UNIVERSE_18", "V1"),
    ("M4CycleV2", "M4_CycleV2", "M4-V2", "M4CycleV2 - 18-Coins Cycle V2 (10%->35% + H1200)", False, "UNIVERSE_18", "V2"),
    ("M4FortressV3", "M4_FortressV3", "M4-F3", "M4FortressV3 - 18-Coins Fortress V3 (V1+H1200+A2.4 72/40)", False, "UNIVERSE_18", "V1+A2.4"),
)
FORTRESS_ARMS: frozenset[str] = frozenset({"M1FortressV3", "M4FortressV3"})
V4_TIERS: tuple[tuple[str, str, int], ...] = (
    ("Tier100", "$100", 100),
    ("Tier200", "$200", 200),
    ("Tier1000", "$1,000", 1000),
    ("Tier2000", "$2,000", 2000),
)
V4_DEFAULT_TIERS: tuple[str, ...] = ("Tier100", "Tier200", "Tier1000", "Tier2000")

_STD12 = ("ADAUSDT", "AVAXUSDT", "DOGEUSDT", "DOTUSDT", "LINKUSDT", "NEARUSDT", "PENDLEUSDT", "SOLUSDT", "SUIUSDT", "UNIUSDT", "XLMUSDT", "XRPUSDT")
_HV12 = ("ZETAUSDT", "IOTXUSDT", "STRKUSDT", "RIVERUSDT", "EDENUSDT", "ALGOUSDT", "NMRUSDT", "ENAUSDT", "1000PEPEUSDT", "FILUSDT", "UNIUSDT", "DOGEUSDT")
_EX6 = ("EDENUSDT", "ENAUSDT", "STRKUSDT", "1000PEPEUSDT", "AAVEUSDT", "ALGOUSDT")
UNIVERSES: dict[str, tuple[str, ...]] = {"STANDARD_12": _STD12, "HIVOL_12": _HV12, "UNIVERSE_18": _STD12 + _EX6}

CAUSAL_DIFF_PAIRS: tuple[tuple[str, str, str], ...] = (
    ("M1V1 - M1Ref", "M1CycleV1", "M1Ref"),
    ("M1V2 - M1Ref", "M1CycleV2", "M1Ref"),
    ("M1FortressV3 - M1Ref", "M1FortressV3", "M1Ref"),
    ("M1FortressV3 - M1CycleV1", "M1FortressV3", "M1CycleV1"),
    ("M3V1 - M3Ref", "M3CycleV1", "M3Ref"),
    ("M3V2 - M3Ref", "M3CycleV2", "M3Ref"),
    ("M4V1 - M4Ref", "M4CycleV1", "M4Ref"),
    ("M4V2 - M4Ref", "M4CycleV2", "M4Ref"),
    ("M4FortressV3 - M4Ref", "M4FortressV3", "M4Ref"),
    ("M4FortressV3 - M4CycleV1", "M4FortressV3", "M4CycleV1"),
    ("M1Ref - M3Ref", "M1Ref", "M3Ref"),
    ("M4Ref - M3Ref", "M4Ref", "M3Ref"),
)
ARM_META: dict[str, tuple[str, str, str, bool, str, str]] = {a: (vd, sh, lb, tr, un, cv) for a, vd, sh, lb, tr, un, cv in V4_ARMS}
_RUST_NAMES = {
    "M1Ref": "M1_REF",
    "M1CycleV1": "M1_CYCLE_V1",
    "M1CycleV2": "M1_CYCLE_V2",
    "M1FortressV3": "M1_FORTRESS_V3",
    "M3Ref": "M3_REF",
    "M3CycleV1": "M3_CYCLE_V1",
    "M3CycleV2": "M3_CYCLE_V2",
    "M4Ref": "M4_REF",
    "M4CycleV1": "M4_CYCLE_V1",
    "M4CycleV2": "M4_CYCLE_V2",
    "M4FortressV3": "M4_FORTRESS_V3",
}
ARM_ALIASES: dict[str, str] = {}
for _a, _vd, _sh, *_ in V4_ARMS:
    for _tok in (_a, _vd, _sh, _RUST_NAMES[_a]):
        ARM_ALIASES[_tok] = _a
        ARM_ALIASES[_tok.upper().replace("_", "").replace("-", "")] = _a
_TIER_ALIASES: dict[str, str] = {
    "tier100": "Tier100", "100": "Tier100",
    "tier200": "Tier200", "200": "Tier200",
    "tier1000": "Tier1000", "1000": "Tier1000",
    "tier2000": "Tier2000", "2000": "Tier2000",
}
_TIER_LABELS = {t: lbl for t, lbl, _ in V4_TIERS}
_TIER_USD = {t: usd for t, _, usd in V4_TIERS}
_FORBIDDEN = frozenset({"", "all", "todos", "todas", "todo", "any", "*", "all_arms", "all_tiers"})


def is_forbidden_all(raw: Any) -> bool:
    """Return True if raw represents an empty, wildcard, or cross-entity aggregate selector."""
    if raw is None:
        return True
    s = str(raw).strip().lower()
    if s in _FORBIDDEN or "*" in s or s.startswith(("todos ", "todas ", "all ")):
        return True
    return any(p.strip() in _FORBIDDEN for p in s.replace(";", ",").split(","))


def compact_arm_key(raw: Any) -> str:
    """Return uppercased arm token stripped of underscores, dashes, and spaces."""
    return str(raw or "").strip().upper().replace("_", "").replace("-", "").replace(" ", "")


def norm_arm_any(raw: Any) -> str:
    """Normalize V4.2 arm names; returns '' if unrecognized."""
    k = compact_arm_key(raw)
    return ARM_ALIASES.get(k) or ARM_ALIASES.get(str(raw or "").strip()) or ""


def resolve_arm_strict(raw: Any) -> str:
    """Strictly resolve a V4.2 arm identifier, rejecting aggregates and unknown names."""
    if is_forbidden_all(raw):
        raise ValueError(f"forbidden aggregate or empty arm: {raw!r}")
    if (key := compact_arm_key(raw)) in ARM_ALIASES:
        return ARM_ALIASES[key]
    raise ValueError(f"unknown V4.2 arm: {raw!r}")


def resolve_tier_strict(raw: Any) -> str:
    """Strictly resolve a V4.2 capital tier, rejecting aggregates and unknown tiers."""
    if is_forbidden_all(raw):
        raise ValueError(f"forbidden aggregate or empty tier: {raw!r}")
    key = str(raw).strip().lower().replace("$", "").replace(",", "").replace("_", "").replace("-", "").replace(" ", "")
    if key in _TIER_ALIASES:
        return _TIER_ALIASES[key]
    raise ValueError(f"unknown V4.2 tier: {raw!r}")


def norm_tier_or_empty(raw: Any) -> str:
    """Normalize a V4.2 tier name or return '' when empty, forbidden, or unknown."""
    try:
        return resolve_tier_strict(raw)
    except ValueError:
        return ""


def tier_w0_e8(tier: str) -> int:
    """Return exact W_0 in E8 units for a valid V4.2 tier."""
    return _TIER_USD[resolve_tier_strict(tier)] * E8


def format_tier_label(tier: str) -> str:
    """Return display label (e.g. '$100', '$1,000') for a V4.2 tier."""
    return _TIER_LABELS.get(norm_tier_or_empty(tier), str(tier))


def vault_dir_for_arm(arm: str) -> str:
    """Return isolated vault subdirectory name for a valid V4.2 arm."""
    return ARM_META[resolve_arm_strict(arm)][0]


def universe_for_arm(arm: str) -> tuple[str, ...]:
    """Return exact immutable operable symbol universe tuple for a valid V4.2 arm."""
    return UNIVERSES[ARM_META[resolve_arm_strict(arm)][4]]


def cycle_variant_for_arm(arm: str) -> str:
    """Return Cycle-Flush variant ('V1', 'V2', 'V1+A2.4', or '') for a valid V4.2 arm."""
    return ARM_META[resolve_arm_strict(arm)][5]


def is_fortress_arm(arm: str) -> bool:
    """Return True if arm is a Fortress V3 variant."""
    return resolve_arm_strict(arm) in FORTRESS_ARMS


def arm_badge_label(arm: str) -> str:
    """Return canonical UI badge label ('Ref', 'V1+', 'V2+', or 'V3 Fortress') for an arm."""
    canon = resolve_arm_strict(arm)
    if canon in FORTRESS_ARMS:
        return "V3 Fortress"
    cv = ARM_META[canon][5]
    if cv == "V1":
        return "V1+"
    if cv == "V2":
        return "V2+"
    return "Ref"
