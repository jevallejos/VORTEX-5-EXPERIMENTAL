<#
VORTEX-ALFA-4.2 Paper-Live Cycle-Flush & Fortress V3 Ablation 15m Pilot Launcher (PowerShell 5.1)
Arms (11x4 = 44, M1 -> M3 -> M4): M1Ref | M1CycleV1..V2 | M1FortressV3 | M3Ref | M3CycleV1..V2 | M4Ref | M4CycleV1..V2 | M4FortressV3
Outputs:
  - data_local/vault_v4_pilot/ (11 isolated vaults + market_1m.jsonl + latest_state.json + summary_all.json)
  - data_local/v4_pilot_events.jsonl
  - data_local/v4_pilot_summary.json
  - data_local/v4_pilot_trades.jsonl
Live Web UI command:
  python -B scripts/vortex_paper_ablation_web.py --port 8794 --vault-dir data_local/vault_v4_pilot --summary-json data_local/v4_pilot_summary.json --events-jsonl data_local/v4_pilot_events.jsonl --trades-jsonl data_local/v4_pilot_trades.jsonl
#>
param(
    [int]$MaxSecs = 900,
    [double]$RttMs = 4.0,
    [int]$PulseSecs = 30,
    [int]$Port = 8794,
    [string]$Tiers = "100,200,1000,2000",
    [string]$VaultDir = "data_local/vault_v4_pilot"
)

$ErrorActionPreference = "Stop"
$env:CARGO_BUILD_JOBS = "2"

$exePath = "target\release\vortex-alfa.exe"
if (-not (Test-Path $exePath)) {
    Write-Output "[build] Building release binary ($exePath)..."
    cargo build --release --bin vortex-alfa
    if ($LASTEXITCODE -ne 0) {
        Write-Error "cargo build --release failed with exit code $LASTEXITCODE"
        exit $LASTEXITCODE
    }
}

if (-not (Test-Path "data_local")) {
    New-Item -ItemType Directory -Path "data_local" | Out-Null
}
if (-not (Test-Path $VaultDir)) {
    New-Item -ItemType Directory -Path $VaultDir | Out-Null
}

$rttStr = $RttMs.ToString([System.Globalization.CultureInfo]::InvariantCulture)
$feederCmd = "python -B scripts/live_feeder_bybit.py --universe v4 --max-secs $MaxSecs"
$engineCmd = ".\target\release\vortex-alfa.exe paper-live-ablation --input - --rtt-ms $rttStr --pulse-secs $PulseSecs --tiers $Tiers --vault-dir $VaultDir --out-jsonl data_local/v4_pilot_events.jsonl --summary-json data_local/v4_pilot_summary.json --trades-jsonl data_local/v4_pilot_trades.jsonl"

Write-Output "[dashboard] To launch the live web UI in another PowerShell terminal:"
Write-Output "  python -B scripts/vortex_paper_ablation_web.py --port $Port --vault-dir $VaultDir --summary-json data_local/v4_pilot_summary.json --events-jsonl data_local/v4_pilot_events.jsonl --trades-jsonl data_local/v4_pilot_trades.jsonl"
Write-Output "[pilot] Running exact command:"
Write-Output "  $feederCmd | $engineCmd"

$ErrorActionPreference = "Continue"
python -B scripts/live_feeder_bybit.py --universe v4 --max-secs $MaxSecs | .\target\release\vortex-alfa.exe paper-live-ablation --input - --rtt-ms $rttStr --pulse-secs $PulseSecs --tiers $Tiers --vault-dir $VaultDir --out-jsonl data_local/v4_pilot_events.jsonl --summary-json data_local/v4_pilot_summary.json --trades-jsonl data_local/v4_pilot_trades.jsonl
$pipeExit = $LASTEXITCODE
if ($pipeExit -ne 0) {
    Write-Error "paper-live-ablation pipeline exited with code $pipeExit"
    exit $pipeExit
}

Write-Output "[pilot] Completed cleanly. Vaults -> $VaultDir | Events -> data_local/v4_pilot_events.jsonl | Trades -> data_local/v4_pilot_trades.jsonl | Summary -> data_local/v4_pilot_summary.json"
