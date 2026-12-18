#!/usr/bin/env bash
set -euo pipefail
# VORTEX-5-EXPERIMENTAL Sprint #01 Loopback Web Observatory (7 Arms, 4 Tiers = 28 Portfolios, 7 Vaults + market_1m.jsonl, /, /matrix, /legacy)

PY="${VORTEX_PYTHON:-python3}"
SCRIPT="${VORTEX_WEB_SCRIPT:-scripts/vortex_paper_ablation_web.py}"
HOST="${VORTEX_WEB_HOST:-127.0.0.1}"
PORT="${VORTEX_WEB_PORT:-8795}"
VAULT_DIR="${VORTEX_VAULT_DIR:-data_local/vault_v5_s01_120h}"
SUMMARY_JSON="${VORTEX_SUMMARY_JSON:-data_local/v5_s01_120h_summary.json}"
EVENTS_JSONL="${VORTEX_EVENTS_JSONL:-}"
TRADES_JSONL="${VORTEX_TRADES_JSONL:-}"

if [ ! -f "$SCRIPT" ]; then
    echo "[run_v5_web] ERROR: web observatory script not found: $SCRIPT" >&2
    exit 1
fi
if ! command -v "$PY" >/dev/null 2>&1 && [ ! -x "$PY" ]; then
    echo "[run_v5_web] ERROR: python executable not found: $PY" >&2
    exit 1
fi

HELP_OUT="$("$PY" -B "$SCRIPT" --help 2>&1)"

ARGS=(
    --host "$HOST"
    --port "$PORT"
    --summary-json "$SUMMARY_JSON"
)

if [ -n "$EVENTS_JSONL" ]; then
    ARGS+=(--events-jsonl "$EVENTS_JSONL")
fi
if [ -n "$TRADES_JSONL" ]; then
    ARGS+=(--trades-jsonl "$TRADES_JSONL")
fi

case "$HELP_OUT" in
    *--vault-dir*)
        if [ -n "$VAULT_DIR" ]; then
            ARGS+=(--vault-dir "$VAULT_DIR")
        fi
        ;;
esac

exec "$PY" -u -B "$SCRIPT" "${ARGS[@]}"
