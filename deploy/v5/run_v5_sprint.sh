#!/usr/bin/env bash
set -euo pipefail

MAX_SECS="${VORTEX_MAX_SECS:-432000}"
HEALTH_SECS="${VORTEX_HEALTH_SECS:-30}"
PULSE_SECS="${VORTEX_PULSE_SECS:-60}"
RTT_MS="${VORTEX_RTT_MS:-4.0}"
TIERS="${VORTEX_TIERS:-100,200,1000,2000}"
VAULT_DIR="${VORTEX_VAULT_DIR:-data_local/vault_v5_s01_120h}"
SUMMARY_JSON="${VORTEX_SUMMARY_JSON:-data_local/v5_s01_120h_summary.json}"
UNIVERSE="${VORTEX_UNIVERSE:-m4}"
POST_CLOSE_TELEMETRY="${VORTEX_POST_CLOSE_TELEMETRY:-0}"
BIN="${VORTEX_BIN:-./target/release/vortex-alfa}"
FEEDER="${VORTEX_FEEDER:-scripts/live_feeder_bybit.py}"
PY="${VORTEX_PYTHON:-python3}"

if [ ! -x "$BIN" ]; then
    echo "[run_v5_sprint] ERROR: engine binary missing or not executable: $BIN" >&2
    exit 1
fi
if [ ! -f "$FEEDER" ]; then
    echo "[run_v5_sprint] ERROR: feeder script not found: $FEEDER" >&2
    exit 1
fi
if ! command -v "$PY" >/dev/null 2>&1 && [ ! -x "$PY" ]; then
    echo "[run_v5_sprint] ERROR: python executable not found: $PY" >&2
    exit 1
fi

mkdir -p data_local "$VAULT_DIR" \
    "$(dirname "$SUMMARY_JSON")"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/vortex-v5-sprint.XXXXXX")"
FIFO_PATH="${TMP_DIR}/feeder.ndjson.fifo"
mkfifo -m 0600 "$FIFO_PATH"

FEEDER_PID=""
ENGINE_PID=""
STOP_REQUESTED=0
TRAP_FIRED=0

cleanup() {
    if [ -n "${TMP_DIR:-}" ] && [ -d "$TMP_DIR" ]; then
        rm -rf "$TMP_DIR"
    fi
}

on_signal() {
    local sig="$1"
    STOP_REQUESTED=1
    TRAP_FIRED=1
    if [ -n "$FEEDER_PID" ] && kill -0 "$FEEDER_PID" 2>/dev/null; then
        echo "[run_v5_sprint] Caught ${sig}; sending SIGINT ONLY to feeder (pid=${FEEDER_PID}) for clean EOF flush..." >&2
        kill -INT "$FEEDER_PID" 2>/dev/null || true
    fi
}

wait_pid() {
    local pid="$1"
    local rc=0
    while true; do
        TRAP_FIRED=0
        set +e
        wait "$pid"
        rc=$?
        set -e
        if [ "$TRAP_FIRED" -eq 1 ] && kill -0 "$pid" 2>/dev/null; then
            continue
        fi
        return "$rc"
    done
}

trap cleanup EXIT
trap 'on_signal SIGINT' INT
trap 'on_signal SIGTERM' TERM

if [ "$STOP_REQUESTED" -eq 1 ]; then
    echo "[run_v5_sprint] Shutdown requested before launch; exiting cleanly." >&2
    exit 0
fi

ENGINE_ARGS=(
    paper-live-ablation
    --input -
    --rtt-ms "$RTT_MS"
    --pulse-secs "$PULSE_SECS"
    --tiers "$TIERS"
    --vault-dir "$VAULT_DIR"
    --out-jsonl /dev/null
    --summary-json "$SUMMARY_JSON"
)
if [ "$POST_CLOSE_TELEMETRY" = "0" ]; then
    ENGINE_ARGS+=(--no-post-close-telemetry)
fi

"$BIN" "${ENGINE_ARGS[@]}" < "$FIFO_PATH" &
ENGINE_PID=$!

"$PY" -u -B "$FEEDER" \
    --universe "$UNIVERSE" \
    --max-secs "$MAX_SECS" \
    --health-secs "$HEALTH_SECS" \
    > "$FIFO_PATH" &
FEEDER_PID=$!

if [ "$STOP_REQUESTED" -eq 1 ] && kill -0 "$FEEDER_PID" 2>/dev/null; then
    kill -INT "$FEEDER_PID" 2>/dev/null || true
fi

echo "[run_v5_sprint] Started feeder_pid=${FEEDER_PID} engine_pid=${ENGINE_PID} tiers=${TIERS} universe=${UNIVERSE} max_secs=${MAX_SECS} post_close=${POST_CLOSE_TELEMETRY}" >&2

FEEDER_RC=0
ENGINE_RC=0

wait_pid "$FEEDER_PID" || FEEDER_RC=$?
wait_pid "$ENGINE_PID" || ENGINE_RC=$?

if [ "$ENGINE_RC" -ne 0 ]; then
    echo "[run_v5_sprint] ERROR: engine exited with status ${ENGINE_RC} (feeder=${FEEDER_RC})" >&2
    exit "$ENGINE_RC"
fi

if [ "$FEEDER_RC" -ne 0 ]; then
    if [ "$STOP_REQUESTED" -eq 1 ] && { [ "$FEEDER_RC" -eq 130 ] || [ "$FEEDER_RC" -eq 143 ]; }; then
        echo "[run_v5_sprint] Clean signal shutdown completed (feeder=${FEEDER_RC}, engine=0)." >&2
        exit 0
    fi
    echo "[run_v5_sprint] ERROR: feeder exited with status ${FEEDER_RC} (engine=${ENGINE_RC})" >&2
    exit "$FEEDER_RC"
fi

echo "[run_v5_sprint] Completed cleanly (feeder=0, engine=0)." >&2
