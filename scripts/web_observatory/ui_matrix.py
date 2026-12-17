"""Standalone fullscreen /matrix command matrix HTML/CSS/JS renderer (100vw x 100vh, 0 CDNs)."""
from __future__ import annotations

from .ui_app_js import COMMON_JS

MATRIX_CSS: str = r"""
:root {
  color-scheme: dark;
  --bg: #070c17;
  --surf: #0f172a;
  --surf2: #111c33;
  --bd: rgba(148, 163, 184, 0.2);
  --bd2: rgba(56, 189, 248, 0.35);
  --txt: #f1f5f9;
  --mut: #94a3b8;
  --ok: #34d399;
  --warn: #fbbf24;
  --bad: #f87171;
  --acc: #38bdf8;
  --purp: #c084fc;
  --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace;
}
*, *::before, *::after { box-sizing: border-box; }
html, body {
  margin: 0; padding: 0; width: 100%; min-height: 100vh;
  background: var(--bg); color: var(--txt); font-family: var(--mono); font-size: 12px; line-height: 1.3;
  overflow-x: hidden; font-variant-numeric: tabular-nums;
}
:where(a, button, [tabindex="0"]):focus-visible { outline: 2px solid var(--acc); outline-offset: 2px; }
.mx-shell {
  display: flex; flex-direction: column; width: 100vw; max-width: 100%; min-height: 100vh;
  padding: 8px 12px; gap: 6px;
}
.mx-top {
  display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 8px;
  background: #0b1324; border: 1px solid var(--bd); border-radius: 8px; padding: 6px 10px;
}
.mx-brand { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.mx-brand h1 { margin: 0; font-size: 14px; font-weight: 800; color: var(--acc); letter-spacing: 0.3px; }
.mx-clock {
  display: inline-flex; align-items: center; padding: 2px 9px; border-radius: 6px;
  background: rgba(56, 189, 248, 0.14); border: 1px solid rgba(56, 189, 248, 0.45);
  color: #e0f2fe; font-size: 12px; font-weight: 800; font-variant-numeric: tabular-nums;
}
.mx-meta { font-size: 11px; color: var(--mut); }
.mx-ctrls { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
a.btn, button {
  background: #172338; color: var(--txt); border: 1px solid rgba(148, 163, 184, 0.3); border-radius: 6px;
  padding: 4px 10px; min-block-size: 28px; cursor: pointer; font-family: inherit; font-size: 11px;
  font-weight: 600; text-decoration: none; display: inline-flex; align-items: center; gap: 5px; white-space: nowrap;
}
a.btn:hover, button:hover { background: #243652; }
.btn-ok { background: #065f46; border-color: #10b981; color: #ecfdf5; }
.btn-alt { background: #312e81; border-color: #4f46e5; color: #eef2ff; }
.btn-fs { background: #0369a1; border-color: #38bdf8; color: #f0f9ff; }
.btn-fs[aria-pressed="true"] { background: #0e7490; border-color: #67e8f9; }
.badge { display: inline-flex; align-items: center; padding: 2px 7px; border-radius: 999px; font-size: 10px; font-weight: 700; white-space: nowrap; }
.b-ok { background: #064e3b; color: #6ee7b7; border: 1px solid rgba(52, 211, 153, 0.4); }
.b-warn { background: #78350f; color: #fde68a; border: 1px solid rgba(251, 191, 36, 0.4); }
.b-bad { background: #7f1d1d; color: #fecaca; border: 1px solid rgba(248, 113, 113, 0.45); }
.b-info { background: #0c4a6e; color: #7dd3fc; border: 1px solid rgba(56, 189, 248, 0.4); }
.b-cyc { background: #312e81; color: #c4b5fd; border: 1px solid rgba(167, 139, 250, 0.4); }
.b-ref { background: #0c4a6e; color: #7dd3fc; border: 1px solid rgba(56, 189, 248, 0.45); }
.b-v1 { background: #312e81; color: #c4b5fd; border: 1px solid rgba(167, 139, 250, 0.45); }
.b-v2 { background: #134e4a; color: #5eead4; border: 1px solid rgba(45, 212, 191, 0.45); }
.b-f3 { background: #78350f; color: #fde68a; border: 1px solid rgba(251, 191, 36, 0.55); }
.b-univ { background: #1e293b; color: #cbd5e1; border: 1px solid rgba(148, 163, 184, 0.3); }
.mx-prog {
  background: #0b1324; border: 1px solid var(--bd); border-radius: 8px; padding: 5px 10px 7px;
}
.mx-prog-hd { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; font-size: 11px; }
.mx-prog-title { font-weight: 700; color: #cbd5e1; letter-spacing: 0.4px; }
.mx-prog-txt { color: var(--txt); margin-left: auto; }
.time-track {
  position: relative; height: 8px; background: #111c33; border: 1px solid rgba(148, 163, 184, 0.22);
  border-radius: 999px; margin: 14px 0 2px;
}
.time-fill { height: 100%; border-radius: 999px; background: linear-gradient(90deg, #0284c7, #34d399); transition: width 0.25s ease; }
.time-tick { position: absolute; top: -3px; bottom: -3px; width: 2px; background: rgba(226, 232, 240, 0.65); }
.time-tick-lbl { position: absolute; top: -14px; transform: translateX(-50%); font-size: 9.5px; color: var(--mut); white-space: nowrap; }
.time-tick-end .time-tick-lbl { transform: translateX(-100%); }
.mx-grid-wrap {
  flex: 1; display: flex; flex-direction: column; min-height: 0; overflow: auto;
  border: 1px solid var(--bd); border-radius: 8px; background: var(--surf);
}
table.mx-table {
  width: 100%; height: 100%; border-collapse: separate; border-spacing: 0; table-layout: fixed;
  font-variant-numeric: tabular-nums;
}
.mx-table thead th {
  position: sticky; top: 0; z-index: 4; background: #091120; color: #cbd5e1;
  padding: 6px 8px; text-align: left; border-bottom: 1px solid rgba(148, 163, 184, 0.28);
  font-size: 11.5px; font-weight: 700; white-space: nowrap;
}
.mx-table thead th.mx-th-arm { width: 185px; }
.mx-th-cap { color: var(--acc); }
.mx-table tbody tr.mx-fam-sep > th,
.mx-table tbody tr.mx-fam-sep > td { border-top: 2px solid rgba(56, 189, 248, 0.5); }
.mx-row-hd {
  background: #0a1222; border-right: 1px solid rgba(148, 163, 184, 0.22);
  border-bottom: 1px solid rgba(148, 163, 184, 0.14); padding: 5px 8px; text-align: left; vertical-align: middle;
}
.mx-arm-top { display: flex; align-items: baseline; gap: 5px; margin-bottom: 3px; }
.mx-arm-code { font-size: 12px; font-weight: 800; color: #f8fafc; }
.mx-arm-canon { font-size: 10px; color: var(--mut); }
.mx-arm-tags { display: flex; flex-wrap: wrap; gap: 4px; }
.mx-tag { padding: 1px 5px; font-size: 9.5px; }
.mx-cell {
  padding: 5px 8px; text-align: left; vertical-align: middle; cursor: pointer;
  border-left: 1px solid rgba(148, 163, 184, 0.14); border-bottom: 1px solid rgba(148, 163, 184, 0.14);
  transition: box-shadow 0.15s ease, filter 0.15s ease;
}
.mx-cell:hover { box-shadow: inset 0 0 0 1px rgba(56, 189, 248, 0.75); filter: brightness(1.07); }
.mx-cell.mx-has-liq { border-left: 3px solid var(--bad); }
.mx-cell-hd {
  display: flex; justify-content: space-between; align-items: baseline; gap: 8px;
  margin-bottom: 4px; padding-bottom: 3px; border-bottom: 1px solid rgba(148, 163, 184, 0.14);
}
.mx-hd-l { display: inline-flex; align-items: baseline; gap: 6px; min-width: 0; }
.mx-hd-r { display: inline-flex; align-items: baseline; gap: 4px; margin-left: auto; white-space: nowrap; }
.mx-eq { font-size: 14px; font-weight: 800; color: #f8fafc; }
.mx-wal-top { font-size: 14px; font-weight: 800; color: var(--txt); white-space: nowrap; }
.mx-ret { font-size: 10.5px; font-weight: 700; padding: 1px 6px; border-radius: 999px; white-space: nowrap; }
.mx-ret-pos { background: rgba(16, 185, 129, 0.22); color: var(--ok); border: 1px solid rgba(52, 211, 153, 0.45); }
.mx-ret-neg { background: rgba(248, 113, 113, 0.22); color: var(--bad); border: 1px solid rgba(248, 113, 113, 0.45); }
.mx-ret-flat { background: rgba(148, 163, 184, 0.14); color: #cbd5e1; border: 1px solid rgba(148, 163, 184, 0.25); }
.mx-kv {
  display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 2px 8px;
  margin-bottom: 4px; font-size: 10.5px;
}
.mx-pair { display: inline-flex; align-items: baseline; gap: 5px; min-width: 0; flex-wrap: wrap; }
.mx-k { color: var(--mut); font-size: 9.5px; font-weight: 600; white-space: nowrap; }
.mx-v { color: var(--txt); font-weight: 700; white-space: nowrap; }
.mx-vl {
  font-size: 9.5px; font-weight: 700; color: #7dd3fc;
  background: rgba(56, 189, 248, 0.14); border: 1px solid rgba(56, 189, 248, 0.35);
  border-radius: 4px; padding: 0 4px; white-space: nowrap;
}
.mx-foot {
  display: flex; flex-wrap: wrap; align-items: center; gap: 4px 9px; padding-top: 3px;
  border-top: 1px dashed rgba(148, 163, 184, 0.18); font-size: 10px; color: var(--mut);
}
.mx-liq-bad {
  color: #fecaca; background: rgba(248, 113, 113, 0.25); border: 1px solid rgba(248, 113, 113, 0.55);
  border-radius: 4px; padding: 0 4px; font-weight: 800;
}
.mx-a24 { color: var(--warn); font-weight: 700; }
.pos { color: var(--ok); }
.neg { color: var(--bad); }
.warn { color: var(--warn); }
.info { color: var(--acc); }
.mut { color: var(--mut); }
@media (prefers-reduced-motion: reduce) { .time-fill, .mx-cell { transition: none; } }
"""

MATRIX_JS: str = r"""
const MX = { auto: true, status: null };
function mxBg(pct) {
  const n = Number(pct || 0);
  const a = Math.min(0.24, Math.abs(n) / 55 + 0.06);
  if (n > 0.001) return `linear-gradient(180deg, rgba(16, 185, 129, ${a.toFixed(2)}), rgba(15, 23, 42, 0.94))`;
  if (n < -0.001) return `linear-gradient(180deg, rgba(248, 113, 113, ${a.toFixed(2)}), rgba(15, 23, 42, 0.94))`;
  return "#0f172a";
}
function openDetail(arm, tier) {
  const target = `/?arm=${encodeURIComponent(arm)}&tier=${encodeURIComponent(tier)}`;
  try {
    if (window.opener && !window.opener.closed) {
      window.opener.location.href = target;
      window.opener.focus();
      return;
    }
  } catch (e) {}
  window.location.href = target;
}
function renderMatrixCell(arm, tier, c, isCycle) {
  const pct = Number(c.e_mtm_pct_w0 ?? c.mtm_pct ?? 0);
  const retCls = pct > 0.001 ? "mx-ret-pos" : (pct < -0.001 ? "mx-ret-neg" : "mx-ret-flat");
  const uvn = upnlVsNetInfo(c);
  const ss = Number(c.storm_shield_vetoes ?? (c.vetoes && c.vetoes.storm_shield) ?? 0);
  const isFort = Boolean(c.is_fortress || (ARM_META_UI[arm] && ARM_META_UI[arm].variant === "V3 Fortress"));
  const vlHtml = c.vault_locked_usd > 0.0001
    ? `<span class="mx-vl" title="VaultLocked">&#128274; ${fmtUsd(c.vault_locked_usd, false, 2)}</span>`
    : "";
  let cycTxt = "Ref";
  let cycCls = "mut";
  if (isCycle) {
    if (c.liq_debt_usd > 0.0001) { cycTxt = `Debt:${fmtUsd(c.liq_debt_usd, false, 2)}`; cycCls = "neg"; }
    else if (c.cycle_state === "WATCHING") { cycTxt = `${fmtNum(c.ratio_pct, 1)}%/${fmtNum(c.theta_pct, 0)}%`; cycCls = "info"; }
    else if (c.cycle_state === "LOCKED_24H") { cycTxt = "LOCK"; cycCls = "mut"; }
    else { cycTxt = c.cycle_state || "CYCLE"; cycCls = "info"; }
  }
  const a24Html = (isFort || ss > 0)
    ? `<span class="mx-pair mx-a24" title="A2.4 StormShield Vetoes"><span class="mx-k">A2.4</span><span class="mx-v ${ss > 0 ? "warn" : "mut"}">${ss}</span></span>`
    : "";
  const upnlCap = `${fmtUsd(c.upnl_usd, true, 2)} (${fmtNum(c.upnl_pct_cap, 2, true)}%)`;
  return `<td class="mx-cell${c.liquidations > 0 ? " mx-has-liq" : ""}" style="background:${mxBg(pct)}" tabindex="0" role="button" onclick="openDetail('${esc(arm)}','${esc(tier)}')" onkeydown="if(event.key==='Enter'||event.key===' '){event.preventDefault();openDetail('${esc(arm)}','${esc(tier)}');}">`
    + `<div class="mx-cell-hd"><span class="mx-hd-l"><span class="mx-eq">${fmtUsd(c.e_total_mtm_usd, false, 2)}</span><span class="mx-ret ${retCls}">${fmtNum(pct, 2, true)}%</span></span><span class="mx-hd-r" title="Operating Wallet (OpW)"><span class="mx-k">OpW</span><span class="mx-wal-top">${fmtUsd(c.op_wallet_usd, false, 2)}</span></span></div>`
    + `<div class="mx-kv">`
    + `<div class="mx-pair"><span class="mx-k">Vault</span>${vlHtml || '<span class="mx-v mut">$0.00</span>'}</div>`
    + `<div class="mx-pair"><span class="mx-k">Neto</span><span class="mx-v ${clsNum(c.realized_net_usd)}">${fmtUsd(c.realized_net_usd, true, 2)}</span></div>`
    + `<div class="mx-pair"><span class="mx-k">uPnL</span><span class="mx-v ${clsNum(c.upnl_usd)}">${esc(upnlCap)}</span></div>`
    + `<div class="mx-pair" title="${esc(uvn.title)}"><span class="mx-k">uPnL/Net</span><span class="mx-v ${uvn.cls}">${esc(uvn.txt)}</span></div>`
    + `</div>`
    + `<div class="mx-foot">`
    + `<span class="mx-pair"><span class="mx-k">T</span><span class="mx-v">${c.trades_closed ?? 0} (${fmtNum(c.win_rate_pct ?? 0, 0)}%)</span></span>`
    + `<span class="mx-pair"><span class="mx-k">Slots</span><span class="mx-v">${c.active_slots} (${c.active_longs}/${c.active_shorts})</span></span>`
    + `<span class="mx-pair"><span class="mx-k">Liq</span><span class="mx-v ${c.liquidations > 0 ? "mx-liq-bad" : ""}">${c.liquidations}</span></span>`
    + `<span class="mx-pair"><span class="mx-k">Est</span><span class="mx-v ${cycCls}">${esc(cycTxt)}</span></span>`
    + `${a24Html}</div></td>`;
}
function renderMatrix(d) {
  renderTopbarCommon(d);
  const arms = getActiveArms(d);
  const tiers = getActiveTiers(d);
  const dimTxt = `${arms.length}\u00d7${tiers.length}`;
  if (byId("mxDim")) byId("mxDim").textContent = dimTxt;
  document.title = `Matriz de Mando ${arms.length}x${tiers.length} // VORTEX-ALFA-4.2`;
  const el = Math.max(0, Number(d.elapsed_h || 0));
  const tgt = Math.max(1, Number(d.target_h || 168));
  if (byId("mxClock")) byId("mxClock").textContent = `${el.toFixed(2)}h / ${tgt.toFixed(0)}h`;
  if (byId("mxHead")) {
    byId("mxHead").innerHTML = `<th scope="col" class="mx-th-arm">Brazo / Familia (${arms.length}x${tiers.length})</th>`
      + tiers.map((t) => `<th scope="col">${esc(t)} <span class="mx-th-cap">(${esc(TIER_LBL[t] || t)})</span></th>`).join("");
  }
  const portByKey = {}, hmCellByKey = {};
  (d.portfolios || []).forEach((p) => { portByKey[`${p.arm}|${p.tier}`] = p; });
  (d.heatmap || []).forEach((row) => {
    (row.cells || []).forEach((cell) => { hmCellByKey[`${row.arm}|${cell.tier}`] = { ...cell, arm: row.arm, short: row.short }; });
  });
  let prevFam = "";
  byId("mxBody").innerHTML = arms.map((arm, idx) => {
    const m = ARM_META_UI[arm] || { code: arm, fam: arm.slice(0, 2), univ: "-", variant: "Ref" };
    const sepCls = idx > 0 && m.fam !== prevFam ? ' class="mx-fam-sep"' : "";
    prevFam = m.fam;
    const vCls = m.variant === "V3 Fortress" ? "b-f3" : (m.variant === "V2+" ? "b-v2" : (m.variant === "V1+" ? "b-v1" : "b-ref"));
    const isCyc = m.variant !== "Ref";
    const rowHd = `<th scope="row" class="mx-row-hd"><div class="mx-arm-top"><span class="mx-arm-code">${esc(m.code)}</span><span class="mx-arm-canon">/ ${esc(arm)}</span></div><div class="mx-arm-tags"><span class="badge mx-tag ${vCls}">${esc(m.variant)}</span><span class="badge mx-tag b-univ">${esc(m.fam)} &bull; ${esc(m.univ)}</span></div></th>`;
    const cellsHtml = tiers.map((t) => {
      const raw = portByKey[`${arm}|${t}`] || hmCellByKey[`${arm}|${t}`] || { arm, tier: t, w0_usd: TIER_W0[t] || 100 };
      const c = normPort(raw);
      return renderMatrixCell(arm, t, c, isCyc || Boolean(c.cycle_variant));
    }).join("");
    return `<tr${sepCls}>${rowHd}${cellsHtml}</tr>`;
  }).join("");
}
async function refreshMatrix() {
  try {
    const r = await fetch("/api/status", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    MX.status = await r.json();
    renderMatrix(MX.status);
  } catch (e) {
    if (byId("stBadge")) { byId("stBadge").className = "badge b-bad"; byId("stBadge").textContent = "OFFLINE"; }
  }
}
function updateFsButton() {
  const btn = byId("btnFullscreen");
  if (!btn) return;
  const on = Boolean(document.fullscreenElement);
  btn.setAttribute("aria-pressed", on ? "true" : "false");
  btn.textContent = on ? "Salir Pantalla Completa (F11)" : "Pantalla Completa (F11)";
}
async function toggleFullscreen() {
  try {
    if (!document.fullscreenElement) await document.documentElement.requestFullscreen();
    else await document.exitFullscreen();
  } catch (e) {}
  updateFsButton();
}
function initMatrix() {
  onEvt("btnFullscreen", "click", toggleFullscreen);
  document.addEventListener("fullscreenchange", updateFsButton);
  onEvt("btnRefresh", "click", refreshMatrix);
  onEvt("btnAuto", "click", (e) => {
    MX.auto = !MX.auto;
    e.currentTarget.setAttribute("aria-pressed", MX.auto ? "true" : "false");
    e.currentTarget.className = MX.auto ? "btn-ok" : "";
    e.currentTarget.textContent = MX.auto ? "Auto 5s: ON" : "Auto 5s: PAUSA";
  });
  refreshMatrix();
  setInterval(() => { if (MX.auto) refreshMatrix(); }, 5000);
}
initMatrix();
"""


def render_matrix_html() -> str:
    """Return standalone fullscreen 100vw x 100vh command matrix HTML for GET /matrix."""
    ticks = (
        ("14.29%", "", "24h", "24h: Desbloqueo ciclos V1 / V3 Fortress (15%) y V2 (10%)"),
        ("21.43%", "", "36h", "36h: Inicio rampa +1%/h en V1 / V3 Fortress"),
        ("29.17%", "", "49h", "49h: Techo 35% alcanzado en V2"),
        ("33.33%", "", "56h", "56h: Techo 35% alcanzado en V1 / V3 Fortress"),
        ("42.86%", "", "72h", "72h: Corte OOS intermedio 72 h"),
        ("100%", " time-tick-end", "168h", "168h: Cierre automatico EOF"),
    )
    tick_html = "".join(
        f'<span class="time-tick{cls}" style="left:{left}" title="{tip}"><span class="time-tick-lbl">{lbl}</span></span>'
        for left, cls, lbl, tip in ticks
    )
    return (
        '<!doctype html>\n<html lang="es">\n<head>\n'
        '<meta charset="utf-8">\n'
        '<meta name="viewport" content="width=device-width,initial-scale=1">\n'
        '<meta name="color-scheme" content="dark">\n'
        '<title>Matriz de Mando 11x4 // VORTEX-ALFA-4.2</title>\n'
        f'<style>{MATRIX_CSS}</style>\n</head>\n<body>\n'
        '<div class="mx-shell">\n'
        '  <header class="mx-top">\n'
        '    <div class="mx-brand">\n'
        '      <h1>Matriz de Mando <span id="mxDim">11&times;4</span></h1>\n'
        '      <span id="mxClock" class="mx-clock">0.00h / 168h</span>\n'
        '      <span id="stBadge" class="badge b-warn">WAITING</span>\n'
        '      <span id="driftBadge" class="badge b-ok">DRIFT_E8: 0</span>\n'
        '      <span id="verBanner" class="badge b-info">VORTEX-ALFA-4.2 | M_cum=329 | t_crit=4.1705</span>\n'
        '      <span id="metaLine" class="mx-meta">Conectando a /api/status...</span>\n'
        '    </div>\n'
        '    <div class="mx-ctrls">\n'
        '      <button type="button" id="btnFullscreen" class="btn-fs" aria-pressed="false">Pantalla Completa (F11)</button>\n'
        '      <button type="button" id="btnRefresh">Actualizar</button>\n'
        '      <button type="button" id="btnAuto" class="btn-ok" aria-pressed="true">Auto 5s: ON</button>\n'
        '      <a class="btn" href="/">Observatorio /</a>\n'
        '      <a class="btn btn-alt" href="/legacy">/legacy</a>\n'
        '    </div>\n'
        '  </header>\n'
        '  <section class="mx-prog" aria-label="Avance piloto 168h">\n'
        '    <div class="mx-prog-hd">\n'
        '      <span class="mx-prog-title">AVANCE PILOTO 168H &bull; VORTEX-ALFA-4.2 &bull; M1 &rarr; M3 &rarr; M4</span>\n'
        '      <span id="timeMilestone" class="badge b-warn">LOCKED_24H</span>\n'
        '      <span id="timeBarTxt" class="mx-prog-txt">0.00h / 168.0h (0.00%) | Pulsos: 0</span>\n'
        '    </div>\n'
        '    <div id="timeBarTrack" class="time-track" role="progressbar" aria-valuemin="0" aria-valuemax="168" aria-valuenow="0">\n'
        '      <div id="timeBarFill" class="time-fill" style="width:0%"></div>\n'
        f'      {tick_html}\n'
        '    </div>\n'
        '  </section>\n'
        '  <main class="mx-grid-wrap" aria-label="Matriz de mando fullscreen">\n'
        '    <table class="mx-table">\n'
        '      <thead><tr id="mxHead"><th scope="col" class="mx-th-arm">Brazo / Familia</th></tr></thead>\n'
        '      <tbody id="mxBody"><tr><td class="mut" style="padding:12px">Cargando Matriz de Mando...</td></tr></tbody>\n'
        '    </table>\n'
        '  </main>\n'
        '</div>\n'
        f'<script>{COMMON_JS}\n{MATRIX_JS}\n</script>\n'
        '</body>\n</html>\n'
    )
