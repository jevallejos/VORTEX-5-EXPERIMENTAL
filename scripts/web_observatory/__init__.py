"""V5 Sprint #01 Web Observatory constants, universes, and strict arm/tier resolution."""
from __future__ import annotations

from typing import Any

E8, E8_F = 100_000_000, 100_000_000.0
CLASSIFICATION, M_CUM_V5, T_CRIT_V5 = "DIAGNOSTIC_ABLATION_ONLY", 6, 3.5
GOAL_START_USD, GOAL_TARGET_USD = 100.0, 150.0
TIER100_W0_E8, TARGET_150_E8 = 100 * E8, 150 * E8

V5_ARMS: tuple[tuple[str, str, str, str, bool, str, str], ...] = (
    ("EXP_00_CTRL", "EXP_00_CTRL", "EXP00", "EXP_00_CTRL - Control (F3 M4 Universe-18)", False, "UNIVERSE_18", "V1+A2.4"),
    ("EXP_01_SLOTS_12", "EXP_01_SLOTS_12", "EXP01", "EXP_01_SLOTS_12 - 12 Slots (6L/6S, |N_L-N_S|<=4)", False, "UNIVERSE_18", "V1+A2.4"),
    ("EXP_02_E6_CAP4", "EXP_02_E6_CAP4", "EXP02", "EXP_02_E6_CAP4 - Max 4 Slots EXTRA_6", False, "UNIVERSE_18", "V1+A2.4"),
    ("EXP_03_FIFOCAP_1K", "EXP_03_FIFOCAP_1K", "EXP03", "EXP_03_FIFOCAP_1K - FifoCap $1,000", False, "UNIVERSE_18", "V1+A2.4"),
    ("EXP_04_CPE_1HZ", "EXP_04_CPE_1HZ", "EXP04", "EXP_04_CPE_1HZ - Intra-trade 1Hz CPE Exit", False, "UNIVERSE_18", "V1+A2.4"),
    ("EXP_05_DIR_DRIFT", "EXP_05_DIR_DRIFT", "EXP05", "EXP_05_DIR_DRIFT - 6h Directional Drift Veto", False, "UNIVERSE_18", "V1+A2.4"),
    ("EXP_06_HEAT_HALFCLIP", "EXP_06_HEAT_HALFCLIP", "EXP06", "EXP_06_HEAT_HALFCLIP - -6%/-3% Side Heat 0.5x Clip", False, "UNIVERSE_18", "V1+A2.4"),
)
FORTRESS_ARMS: frozenset[str] = frozenset(a for a, *_ in V5_ARMS)
V5_TIERS: tuple[tuple[str, str, int], ...] = (
    ("Tier100", "$100", 100),
    ("Tier200", "$200", 200),
    ("Tier1000", "$1,000", 1000),
    ("Tier2000", "$2,000", 2000),
)
V5_DEFAULT_TIERS: tuple[str, ...] = ("Tier100", "Tier200", "Tier1000", "Tier2000")

_STD12 = ("ADAUSDT", "AVAXUSDT", "DOGEUSDT", "DOTUSDT", "LINKUSDT", "NEARUSDT", "PENDLEUSDT", "SOLUSDT", "SUIUSDT", "UNIUSDT", "XLMUSDT", "XRPUSDT")
_EX6 = ("EDENUSDT", "ENAUSDT", "STRKUSDT", "1000PEPEUSDT", "AAVEUSDT", "ALGOUSDT")
UNIVERSES: dict[str, tuple[str, ...]] = {"STANDARD_12": _STD12, "EXTRA_6": _EX6, "UNIVERSE_18": _STD12 + _EX6}

CAUSAL_DIFF_PAIRS: tuple[tuple[str, str, str], ...] = (
    ("EXP_01_SLOTS_12 - EXP_00_CTRL", "EXP_01_SLOTS_12", "EXP_00_CTRL"),
    ("EXP_02_E6_CAP4 - EXP_00_CTRL", "EXP_02_E6_CAP4", "EXP_00_CTRL"),
    ("EXP_03_FIFOCAP_1K - EXP_00_CTRL", "EXP_03_FIFOCAP_1K", "EXP_00_CTRL"),
    ("EXP_04_CPE_1HZ - EXP_00_CTRL", "EXP_04_CPE_1HZ", "EXP_00_CTRL"),
    ("EXP_05_DIR_DRIFT - EXP_00_CTRL", "EXP_05_DIR_DRIFT", "EXP_00_CTRL"),
    ("EXP_06_HEAT_HALFCLIP - EXP_00_CTRL", "EXP_06_HEAT_HALFCLIP", "EXP_00_CTRL"),
)
ARM_META: dict[str, tuple[str, str, str, bool, str, str]] = {a: (vd, sh, lb, tr, un, cv) for a, vd, sh, lb, tr, un, cv in V5_ARMS}
_RUST_NAMES = {
    "EXP_00_CTRL": "Exp00Ctrl",
    "EXP_01_SLOTS_12": "Exp01Slots12",
    "EXP_02_E6_CAP4": "Exp02E6Cap4",
    "EXP_03_FIFOCAP_1K": "Exp03Fifocap1k",
    "EXP_04_CPE_1HZ": "Exp04Cpe1hz",
    "EXP_05_DIR_DRIFT": "Exp05DirDrift",
    "EXP_06_HEAT_HALFCLIP": "Exp06HeatHalfclip",
}
_ARM_BADGES = {
    "EXP_00_CTRL": "Control F3",
    "EXP_01_SLOTS_12": "12 Slots",
    "EXP_02_E6_CAP4": "E6 Cap4",
    "EXP_03_FIFOCAP_1K": "FifoCap 1K",
    "EXP_04_CPE_1HZ": "CPE 1Hz",
    "EXP_05_DIR_DRIFT": "DirDrift 6h",
    "EXP_06_HEAT_HALFCLIP": "Heat 0.5x",
}
ARM_ALIASES: dict[str, str] = {}
for _a, _vd, _sh, *_ in V5_ARMS:
    for _tok in (_a, _vd, _sh, _RUST_NAMES[_a]):
        ARM_ALIASES[_tok] = _a
        ARM_ALIASES[_tok.upper().replace("_", "").replace("-", "")] = _a
_TIER_ALIASES: dict[str, str] = {
    "tier100": "Tier100", "100": "Tier100",
    "tier200": "Tier200", "200": "Tier200",
    "tier1000": "Tier1000", "1000": "Tier1000",
    "tier2000": "Tier2000", "2000": "Tier2000",
}
_TIER_LABELS = {t: lbl for t, lbl, _ in V5_TIERS}
_TIER_USD = {t: usd for t, _, usd in V5_TIERS}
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
    """Normalize V5 Sprint #01 arm names; returns '' if unrecognized."""
    k = compact_arm_key(raw)
    return ARM_ALIASES.get(k) or ARM_ALIASES.get(str(raw or "").strip()) or ""


def resolve_arm_strict(raw: Any) -> str:
    """Strictly resolve a V5 arm identifier, rejecting aggregates and unknown names."""
    if is_forbidden_all(raw):
        raise ValueError(f"forbidden aggregate or empty arm: {raw!r}")
    if (key := compact_arm_key(raw)) in ARM_ALIASES:
        return ARM_ALIASES[key]
    raise ValueError(f"unknown V5 arm: {raw!r}")


def resolve_tier_strict(raw: Any) -> str:
    """Strictly resolve a V5 capital tier, rejecting aggregates and unknown tiers."""
    if is_forbidden_all(raw):
        raise ValueError(f"forbidden aggregate or empty tier: {raw!r}")
    key = str(raw).strip().lower().replace("$", "").replace(",", "").replace("_", "").replace("-", "").replace(" ", "")
    if key in _TIER_ALIASES:
        return _TIER_ALIASES[key]
    raise ValueError(f"unknown V5 tier: {raw!r}")


def norm_tier_or_empty(raw: Any) -> str:
    """Normalize a V5 tier name or return '' when empty, forbidden, or unknown."""
    try:
        return resolve_tier_strict(raw)
    except ValueError:
        return ""


def tier_w0_e8(tier: str) -> int:
    """Return exact W_0 in E8 units for a valid V5 tier."""
    return _TIER_USD[resolve_tier_strict(tier)] * E8


def format_tier_label(tier: str) -> str:
    """Return display label (e.g. '$100', '$1,000') for a V5 tier."""
    return _TIER_LABELS.get(norm_tier_or_empty(tier), str(tier))


def vault_dir_for_arm(arm: str) -> str:
    """Return isolated vault subdirectory name for a valid V5 arm."""
    return ARM_META[resolve_arm_strict(arm)][0]


def universe_for_arm(arm: str) -> tuple[str, ...]:
    """Return exact immutable operable symbol universe tuple for a valid V5 arm."""
    return UNIVERSES[ARM_META[resolve_arm_strict(arm)][4]]


def cycle_variant_for_arm(arm: str) -> str:
    """Return Cycle-Flush variant ('V1+A2.4' or '') for a valid V5 arm."""
    return ARM_META[resolve_arm_strict(arm)][5]


def is_fortress_arm(arm: str) -> bool:
    """Return True if arm enables Fortress A2.4 StormShield."""
    return resolve_arm_strict(arm) in FORTRESS_ARMS


def arm_badge_label(arm: str) -> str:
    """Return canonical UI badge label for a V5 Sprint #01 arm."""
    canon = resolve_arm_strict(arm)
    return _ARM_BADGES.get(canon, "V5 F3")
