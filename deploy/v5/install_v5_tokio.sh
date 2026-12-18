#!/usr/bin/env bash
set -euo pipefail

# MANDATORY ANTI-CROSS-CONTAMINATION LOCK (runs in BOTH live AND --dry-run modes)
V4_REPO_CHK="${VORTEX_V4_REPO_CHECK:-/home/ubuntu/vortex-alfa-4}"
V4_SVC_CHK="${VORTEX_V4_SVC_CHECK:-/etc/systemd/system/vortex-alfa4-168h.service}"
if [ -e "$V4_REPO_CHK" ]; then
    echo "[install_v5_tokio] ERROR: anti-cross-contamination lock triggered — legacy repo exists at $V4_REPO_CHK" >&2
    exit 1
fi
if [ -e "$V4_SVC_CHK" ]; then
    echo "[install_v5_tokio] ERROR: anti-cross-contamination lock triggered — legacy service unit exists at $V4_SVC_CHK" >&2
    exit 1
fi

DEFAULT_REPO_DIR="/home/ubuntu/vortex-5-experimental"
REPO_DIR="$DEFAULT_REPO_DIR"
MIN_FREE_GB="5"
DRY_RUN=0
SKIP_BUILD=0

usage() {
    cat <<'EOF'
Usage: install_v5_tokio.sh [OPTIONS]

Idempotent VORTEX-5-EXPERIMENTAL Sprint #01 (120h / Guillotina 72h) deployment installer (7 Arms, 4 Tiers, 28 Portfolios, 7 Vaults + market_1m.jsonl).

Options:
  --dry-run             Run read-only checks and print commands without mutating or calling sudo
  --repo-dir <DIR>      Repository path (default: /home/ubuntu/vortex-5-experimental)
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
                echo "[install_v5_tokio] ERROR: --repo-dir requires a value" >&2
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
                echo "[install_v5_tokio] ERROR: --min-free-gb requires a value" >&2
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
            echo "[install_v5_tokio] ERROR: unknown option '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$MIN_FREE_GB" in
    ''|*[!0-9]*|0)
        echo "[install_v5_tokio] ERROR: --min-free-gb must be a positive integer, got '${MIN_FREE_GB}'" >&2
        exit 2
        ;;
esac

if [ ! -d "$REPO_DIR" ]; then
    echo "[install_v5_tokio] ERROR: repo directory does not exist: $REPO_DIR" >&2
    exit 1
fi
REPO_DIR="$(cd "$REPO_DIR" && pwd -P)"

if [ ! -f "$REPO_DIR/Cargo.toml" ]; then
    echo "[install_v5_tokio] ERROR: Cargo.toml not found in $REPO_DIR" >&2
    exit 1
fi

DEPLOY_DIR="$REPO_DIR/deploy/v5"
UNITS=(
    "vortex-v5-sprint.service"
    "vortex-v5-web.service"
)
SCRIPTS=(
    "run_v5_sprint.sh"
    "run_v5_web.sh"
    "install_v5_tokio.sh"
)

for f in "${UNITS[@]}" "${SCRIPTS[@]}"; do
    if [ ! -f "$DEPLOY_DIR/$f" ]; then
        echo "[install_v5_tokio] ERROR: missing deployment artifact: $DEPLOY_DIR/$f" >&2
        exit 1
    fi
done

echo "[1/5] Anti-cross-contamination lock & repository verified: $REPO_DIR"
VAULT_DIR="$REPO_DIR/data_local/vault_v5_s01_120h"
if [ "$DRY_RUN" -eq 1 ]; then
    echo "[DRY-RUN] mkdir -p \"$VAULT_DIR\""
else
    mkdir -p "$VAULT_DIR"
    echo "      Ensured directory: $VAULT_DIR"
fi

echo "[2/5] Checking NTP synchronization..."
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
            echo "[install_v5_tokio] ERROR: NTP clock is not synchronized (NTPSynchronized=${NTP_SYNC}). Run: sudo timedatectl set-ntp true" >&2
            exit 1
        fi
    fi
else
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "[DRY-RUN][WARN] timedatectl not found; would verify NTP on target host via: timedatectl show -p NTPSynchronized --value"
    else
        echo "[install_v5_tokio] WARN: timedatectl not found; skipping automated NTP check" >&2
    fi
fi

echo "[3/5] Checking free disk space (>= ${MIN_FREE_GB} GiB)..."
DF_TARGET="$REPO_DIR/data_local"
if [ ! -d "$DF_TARGET" ]; then
    DF_TARGET="$REPO_DIR"
fi
AVAIL_KB="$(df -Pk "$DF_TARGET" | awk 'NR==2 {print $4}')"
if [ -z "$AVAIL_KB" ]; then
    echo "[install_v5_tokio] ERROR: unable to read free disk space via df -Pk $DF_TARGET" >&2
    exit 1
fi
MIN_FREE_KB=$(( MIN_FREE_GB * 1024 * 1024 ))
AVAIL_GIB=$(( AVAIL_KB / 1024 / 1024 ))
if [ "$AVAIL_KB" -lt "$MIN_FREE_KB" ]; then
    echo "[install_v5_tokio] ERROR: insufficient disk space in $DF_TARGET (${AVAIL_GIB} GiB available < ${MIN_FREE_GB} GiB required)" >&2
    exit 1
fi
echo "      Disk check PASS (${AVAIL_GIB} GiB available >= ${MIN_FREE_GB} GiB required)"

echo "[4/5] Release binary build step..."
BIN_PATH="$REPO_DIR/target/release/vortex-alfa"
if [ "$SKIP_BUILD" -eq 1 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "[DRY-RUN] --skip-build specified; skipping cargo build --release -j 1 --bin vortex-alfa"
    elif [ ! -x "$BIN_PATH" ]; then
        echo "[install_v5_tokio] ERROR: --skip-build specified but binary not executable: $BIN_PATH" >&2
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
            echo "[install_v5_tokio] ERROR: release binary missing after build: $BIN_PATH" >&2
            exit 1
        fi
        "$BIN_PATH" chassis-info
    fi
fi

echo "[5/5] Installing wrapper permissions and systemd units..."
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
    chmod +x "$DEPLOY_DIR/run_v5_sprint.sh" \
        "$DEPLOY_DIR/run_v5_web.sh" \
        "$DEPLOY_DIR/install_v5_tokio.sh"
    if [ "$REPO_DIR" = "$DEFAULT_REPO_DIR" ]; then
        for u in "${UNITS[@]}"; do
            sudo install -m 0644 "$DEPLOY_DIR/$u" "/etc/systemd/system/$u"
        done
    else
        TMP_UNIT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/vortex-v5-units.XXXXXX")"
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
VORTEX-5-EXPERIMENTAL Sprint #01 (120h / Guillotina 72h, 28 Portfolios, 7 Vaults + market_1m.jsonl) — Operator Runbook
========================================================================

1. MANUAL LAUNCH (SINGLE-SHOT 120h RULE — DO NOT RUN 'systemctl enable'!):
   Keeping vortex-v5-sprint.service disabled prevents auto-restart
   after the 120h single-shot completes or across host reboots.

   sudo systemctl start vortex-v5-sprint.service
   sudo systemctl start vortex-v5-web.service

2. LIVE MONITORING & HEALTH CHECKS:
   systemctl status vortex-v5-sprint.service vortex-v5-web.service --no-pager
   journalctl -u vortex-v5-sprint.service -f -n 100
   journalctl -u vortex-v5-web.service -f -n 50
   ss -tlnp | grep 8795
   curl -s http://127.0.0.1:8795/health

3. SAFE SSH TUNNEL FOR LOOPBACK WEB OBSERVATORY (127.0.0.1:8795):
   ssh -N -L 8795:127.0.0.1:8795 ubuntu@<TARGET_HOST>
   # Then open http://127.0.0.1:8795/ (/matrix and /legacy) locally

4. CLEAN EARLY STOP (PRESERVES EOF close_all_eof_mtm() & FLUSH):
   KillMode=mixed + KillSignal=SIGINT delivers SIGINT ONLY to the wrapper,
   which forwards SIGINT ONLY to live_feeder_bybit.py so vortex-alfa
   consumes EOF, closes open positions MTM, and flushes all 7 vaults +
   market_1m.jsonl + summary_all.json + v5_s01_120h_summary.json before exiting:

   sudo systemctl stop vortex-v5-web.service vortex-v5-sprint.service
========================================================================
EOF
