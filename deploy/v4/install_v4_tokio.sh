#!/usr/bin/env bash
set -euo pipefail

DEFAULT_REPO_DIR="/home/ubuntu/vortex-alfa-4"
REPO_DIR="$DEFAULT_REPO_DIR"
MIN_FREE_GB="5"
DRY_RUN=0
SKIP_BUILD=0

usage() {
    cat <<'EOF'
Usage: install_v4_tokio.sh [OPTIONS]

Idempotent VORTEX-ALFA-4.2 168h Cycle-Flush & Fortress V3 deployment installer for sniper-tokio-4 (11 Arms, 4 Tiers, 44 Portfolios, 11 Vaults + market_1m.jsonl).

Options:
  --dry-run             Run read-only checks and print commands without mutating or calling sudo
  --repo-dir <DIR>      Repository path (default: /home/ubuntu/vortex-alfa-4)
  --min-free-gb <N>     Minimum free disk space in GiB required (default: 5)
  --skip-build          Skip `cargo build --release -j 1 --bin vortex-alfa`
  -h, --help            Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        --repo-dir)
            if [ "$#" -lt 2 ]; then
                echo "[install_v4_tokio] ERROR: --repo-dir requires a value" >&2
                exit 2
            fi
            REPO_DIR="$2"
            shift 2
            ;;
        --repo-dir=*)
            REPO_DIR="${1#*=}"
            shift
            ;;
        --min-free-gb)
            if [ "$#" -lt 2 ]; then
                echo "[install_v4_tokio] ERROR: --min-free-gb requires a value" >&2
                exit 2
            fi
            MIN_FREE_GB="$2"
            shift 2
            ;;
        --min-free-gb=*)
            MIN_FREE_GB="${1#*=}"
            shift
            ;;
        --skip-build)
            SKIP_BUILD=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "[install_v4_tokio] ERROR: unknown option '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$MIN_FREE_GB" in
    ''|*[!0-9]*|0)
        echo "[install_v4_tokio] ERROR: --min-free-gb must be a positive integer, got '${MIN_FREE_GB}'" >&2
        exit 2
        ;;
esac

if [ ! -d "$REPO_DIR" ]; then
    echo "[install_v4_tokio] ERROR: repo directory does not exist: $REPO_DIR" >&2
    exit 1
fi
REPO_DIR="$(cd "$REPO_DIR" && pwd -P)"

if [ ! -f "$REPO_DIR/Cargo.toml" ]; then
    echo "[install_v4_tokio] ERROR: Cargo.toml not found in $REPO_DIR" >&2
    exit 1
fi

DEPLOY_DIR="$REPO_DIR/deploy/v4"
UNITS=(
    "vortex-alfa4-168h.service"
    "vortex-alfa4-web.service"
    "vortex-alfa4-tg.service"
)
SCRIPTS=(
    "run_v4_168h.sh"
    "run_v4_web.sh"
    "install_v4_tokio.sh"
)

for f in "${UNITS[@]}" "${SCRIPTS[@]}"; do
    if [ ! -f "$DEPLOY_DIR/$f" ]; then
        echo "[install_v4_tokio] ERROR: missing deployment artifact: $DEPLOY_DIR/$f" >&2
        exit 1
    fi
done
if [ ! -f "$REPO_DIR/scripts/vortex_alfa4_telegram.py" ]; then
    echo "[install_v4_tokio] ERROR: missing notifier script: $REPO_DIR/scripts/vortex_alfa4_telegram.py" >&2
    exit 1
fi

echo "[1/6] Repository verified: $REPO_DIR"
VAULT_DIR="$REPO_DIR/data_local/vault_v4_168h"
if [ "$DRY_RUN" -eq 1 ]; then
    echo "[DRY-RUN] mkdir -p \"$VAULT_DIR\""
else
    mkdir -p "$VAULT_DIR"
    echo "      Ensured directory: $VAULT_DIR"
fi

echo "[2/6] Checking NTP synchronization..."
if command -v timedatectl >/dev/null 2>&1; then
    NTP_SYNC="$(timedatectl show -p NTPSynchronized --value 2>/dev/null || true)"
    if [ -z "$NTP_SYNC" ]; then
        TIMEDATE_STATUS="$(timedatectl status 2>/dev/null || true)"
        case "$TIMEDATE_STATUS" in
            *"System clock synchronized: yes"*|*"NTP synchronized: yes"*)
                NTP_SYNC="yes"
                ;;
            *"System clock synchronized: no"*|*"NTP synchronized: no"*)
                NTP_SYNC="no"
                ;;
            *)
                NTP_SYNC="unknown"
                ;;
        esac
    fi
    if [ "$NTP_SYNC" = "yes" ]; then
        echo "      NTP check PASS (NTPSynchronized=yes)"
    else
        if [ "$DRY_RUN" -eq 1 ]; then
            echo "[DRY-RUN][WARN] timedatectl NTPSynchronized=${NTP_SYNC} (live install requires NTPSynchronized=yes)"
        else
            echo "[install_v4_tokio] ERROR: NTP clock is not synchronized (NTPSynchronized=${NTP_SYNC}). Run: sudo timedatectl set-ntp true" >&2
            exit 1
        fi
    fi
else
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "[DRY-RUN][WARN] timedatectl not found; would verify NTP on target host via: timedatectl show -p NTPSynchronized --value"
    else
        echo "[install_v4_tokio] WARN: timedatectl not found; skipping automated NTP check" >&2
    fi
fi

echo "[3/6] Checking free disk space (>= ${MIN_FREE_GB} GiB)..."
DF_TARGET="$REPO_DIR/data_local"
if [ ! -d "$DF_TARGET" ]; then
    DF_TARGET="$REPO_DIR"
fi
AVAIL_KB="$(df -Pk "$DF_TARGET" | awk 'NR==2 {print $4}')"
if [ -z "$AVAIL_KB" ]; then
    echo "[install_v4_tokio] ERROR: unable to read free disk space via df -Pk $DF_TARGET" >&2
    exit 1
fi
MIN_FREE_KB=$(( MIN_FREE_GB * 1024 * 1024 ))
AVAIL_GIB=$(( AVAIL_KB / 1024 / 1024 ))
if [ "$AVAIL_KB" -lt "$MIN_FREE_KB" ]; then
    echo "[install_v4_tokio] ERROR: insufficient disk space in $DF_TARGET (${AVAIL_GIB} GiB available < ${MIN_FREE_GB} GiB required)" >&2
    exit 1
fi
echo "      Disk check PASS (${AVAIL_GIB} GiB available >= ${MIN_FREE_GB} GiB required)"

echo "[4/6] Checking .env presence, mode 600, and Telegram keys (values never printed)..."
ENV_FILE="$REPO_DIR/.env"
if [ ! -f "$ENV_FILE" ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "[DRY-RUN][WARN] Missing $ENV_FILE (live install requires .env mode 600 with TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID)"
    else
        echo "[install_v4_tokio] ERROR: missing $ENV_FILE. Create it manually with chmod 600 and TELEGRAM_BOT_TOKEN / TELEGRAM_CHAT_ID (installer never writes .env)." >&2
        exit 1
    fi
else
    ENV_PERMS=""
    if stat -c '%a' "$ENV_FILE" >/dev/null 2>&1; then
        ENV_PERMS="$(stat -c '%a' "$ENV_FILE")"
    elif stat -f '%Lp' "$ENV_FILE" >/dev/null 2>&1; then
        ENV_PERMS="$(stat -f '%Lp' "$ENV_FILE")"
    fi
    if [ -n "$ENV_PERMS" ] && [ "$ENV_PERMS" != "600" ]; then
        if [ "$DRY_RUN" -eq 1 ]; then
            echo "[DRY-RUN][WARN] $ENV_FILE permissions are $ENV_PERMS (expected 600; run: chmod 600 \"$ENV_FILE\")"
        else
            echo "[install_v4_tokio] ERROR: $ENV_FILE permissions must be 600 (currently ${ENV_PERMS}). Fix with: chmod 600 \"$ENV_FILE\"" >&2
            exit 1
        fi
    fi
    if ! grep -Eq '^(export[[:space:]]+)?TELEGRAM_BOT_TOKEN=("[^"[:space:]]+"|'\''[^'\''[:space:]]+'\''|[^[:space:]#"'\'']+)' "$ENV_FILE"; then
        if [ "$DRY_RUN" -eq 1 ]; then
            echo "[DRY-RUN][WARN] TELEGRAM_BOT_TOKEN missing or empty in $ENV_FILE"
        else
            echo "[install_v4_tokio] ERROR: TELEGRAM_BOT_TOKEN missing or empty in $ENV_FILE" >&2
            exit 1
        fi
    fi
    if ! grep -Eq '^(export[[:space:]]+)?TELEGRAM_CHAT_ID=("[^"[:space:]]+"|'\''[^'\''[:space:]]+'\''|[^[:space:]#"'\'']+)' "$ENV_FILE"; then
        if [ "$DRY_RUN" -eq 1 ]; then
            echo "[DRY-RUN][WARN] TELEGRAM_CHAT_ID missing or empty in $ENV_FILE"
        else
            echo "[install_v4_tokio] ERROR: TELEGRAM_CHAT_ID missing or empty in $ENV_FILE" >&2
            exit 1
        fi
    fi
    echo "      .env check PASS (present, mode=${ENV_PERMS:-unknown}, required keys set)"
fi

echo "[5/6] Release binary build step..."
BIN_PATH="$REPO_DIR/target/release/vortex-alfa"
if [ "$SKIP_BUILD" -eq 1 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "[DRY-RUN] --skip-build specified; skipping cargo build --release -j 1 --bin vortex-alfa"
    elif [ ! -x "$BIN_PATH" ]; then
        echo "[install_v4_tokio] ERROR: --skip-build specified but binary not executable: $BIN_PATH" >&2
        exit 1
    else
        echo "      --skip-build specified; using existing $BIN_PATH"
    fi
else
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "[DRY-RUN] (cd \"$REPO_DIR\" && cargo build --release -j 1 --bin vortex-alfa)"
    else
        (cd "$REPO_DIR" && cargo build --release -j 1 --bin vortex-alfa)
        if [ ! -x "$BIN_PATH" ]; then
            echo "[install_v4_tokio] ERROR: release binary missing after build: $BIN_PATH" >&2
            exit 1
        fi
        "$BIN_PATH" chassis-info
    fi
fi

echo "[6/6] Installing wrapper permissions and systemd units..."
if [ "$DRY_RUN" -eq 1 ]; then
    echo "[DRY-RUN] chmod +x \"$DEPLOY_DIR\"/*.sh"
    for u in "${UNITS[@]}"; do
        if [ "$REPO_DIR" = "$DEFAULT_REPO_DIR" ]; then
            echo "[DRY-RUN] sudo install -m 0644 \"$DEPLOY_DIR/$u\" \"/etc/systemd/system/$u\""
        else
            echo "[DRY-RUN] render $DEFAULT_REPO_DIR -> $REPO_DIR and sudo install -m 0644 <tmp>/$u \"/etc/systemd/system/$u\""
        fi
    done
    echo "[DRY-RUN] sudo systemctl daemon-reload"
else
    chmod +x "$DEPLOY_DIR/run_v4_168h.sh" \
        "$DEPLOY_DIR/run_v4_web.sh" \
        "$DEPLOY_DIR/install_v4_tokio.sh"
    if [ "$REPO_DIR" = "$DEFAULT_REPO_DIR" ]; then
        for u in "${UNITS[@]}"; do
            sudo install -m 0644 "$DEPLOY_DIR/$u" "/etc/systemd/system/$u"
        done
    else
        TMP_UNIT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/vortex-alfa4-units.XXXXXX")"
        trap 'rm -rf "$TMP_UNIT_DIR"' EXIT
        for u in "${UNITS[@]}"; do
            awk -v src="$DEFAULT_REPO_DIR" -v dst="$REPO_DIR" '{
                out = ""
                s = $0
                while ((idx = index(s, src)) > 0) {
                    out = out substr(s, 1, idx - 1) dst
                    s = substr(s, idx + length(src))
                }
                print out s
            }' "$DEPLOY_DIR/$u" > "$TMP_UNIT_DIR/$u"
            sudo install -m 0644 "$TMP_UNIT_DIR/$u" "/etc/systemd/system/$u"
        done
    fi
    sudo systemctl daemon-reload
    echo "      Installed ${#UNITS[@]} systemd units and reloaded daemon."
fi

cat <<EOF

========================================================================
VORTEX-ALFA-4.2 (168h Cycle-Flush & Fortress V3, 44 Portfolios, 11 Vaults + market_1m.jsonl) — Operator Runbook
========================================================================

1. MANUAL LAUNCH (SINGLE-SHOT 168h RULE — DO NOT RUN 'systemctl enable'!):
   Keeping vortex-alfa4-168h.service disabled prevents auto-restart
   after the 168h single-shot completes or across host reboots.
   vortex-alfa4-tg.service runs Tier100 Telegram sin resumen (--tiers Tier100 --heartbeat-secs 0).

   sudo systemctl start vortex-alfa4-168h.service
   sudo systemctl start vortex-alfa4-web.service vortex-alfa4-tg.service

2. LIVE MONITORING & HEALTH CHECKS:
   systemctl status vortex-alfa4-168h.service vortex-alfa4-web.service vortex-alfa4-tg.service --no-pager
   journalctl -u vortex-alfa4-168h.service -f -n 100
   journalctl -u vortex-alfa4-web.service -f -n 50
   journalctl -u vortex-alfa4-tg.service -f -n 50
   ss -tlnp | grep 8794
   curl -s http://127.0.0.1:8794/health

3. SAFE SSH TUNNEL FOR LOOPBACK WEB OBSERVATORY (127.0.0.1:8794):
   ssh -N -L 8794:127.0.0.1:8794 ubuntu@sniper-tokio-4
   # Then open http://127.0.0.1:8794/ (/matrix and /legacy) locally

4. CLEAN EARLY STOP (PRESERVES EOF close_all_eof_mtm() & FLUSH):
   KillMode=mixed + KillSignal=SIGINT delivers SIGINT ONLY to the wrapper,
   which forwards SIGINT ONLY to live_feeder_bybit.py so vortex-alfa
   consumes EOF, closes open positions MTM, and flushes all 11 vaults +
   market_1m.jsonl + summary_all.json + v4_168h_summary.json before exiting:

   sudo systemctl stop vortex-alfa4-tg.service vortex-alfa4-web.service vortex-alfa4-168h.service
========================================================================
EOF
