"""Vanilla JS state controllers and DOM renderers for the V4.2 5-tab Cycle-Flush & Fortress V3 and /legacy UIs."""

from __future__ import annotations

COMMON_JS: str = r"""
const ARMS_ORDER = ["M1Ref", "M1CycleV1", "M1CycleV2", "M1FortressV3", "M3Ref", "M3CycleV1", "M3CycleV2", "M4Ref", "M4CycleV1", "M4CycleV2", "M4FortressV3"];
const ARM_META_UI = {
  M1Ref: { code: "M1R", fam: "M1", univ: "HV12", variant: "Ref" },
  M1CycleV1: { code: "M1V1", fam: "M1", univ: "HV12", variant: "V1+" },
  M1CycleV2: { code: "M1V2", fam: "M1", univ: "HV12", variant: "V2+" },
  M1FortressV3: { code: "M1F3", fam: "M1", univ: "HV12", variant: "V3 Fortress" },
  M3Ref: { code: "M3R", fam: "M3", univ: "S12", variant: "Ref" },
  M3CycleV1: { code: "M3V1", fam: "M3", univ: "S12", variant: "V1+" },
  M3CycleV2: { code: "M3V2", fam: "M3", univ: "S12", variant: "V2+" },
  M4Ref: { code: "M4R", fam: "M4", univ: "U18", variant: "Ref" },
  M4CycleV1: { code: "M4V1", fam: "M4", univ: "U18", variant: "V1+" },
  M4CycleV2: { code: "M4V2", fam: "M4", univ: "U18", variant: "V2+" },
  M4FortressV3: { code: "M4F3", fam: "M4", univ: "U18", variant: "V3 Fortress" },
};
const DEFAULT_TIERS = ["Tier100", "Tier200", "Tier1000", "Tier2000"];
const MAX_TOTAL_SLOTS = 10;
const TIER_W0 = { Tier100: 100, Tier200: 200, Tier1000: 1000, Tier2000: 2000 };
const TIER_LBL = { Tier100: "$100", Tier200: "$200", Tier1000: "$1,000", Tier2000: "$2,000" };
const STD_12 = ["ADAUSDT", "AVAXUSDT", "DOGEUSDT", "DOTUSDT", "LINKUSDT", "NEARUSDT", "PENDLEUSDT", "SOLUSDT", "SUIUSDT", "UNIUSDT", "XLMUSDT", "XRPUSDT"];
const HIVOL_12 = ["ZETAUSDT", "IOTXUSDT", "STRKUSDT", "RIVERUSDT", "EDENUSDT", "ALGOUSDT", "NMRUSDT", "ENAUSDT", "1000PEPEUSDT", "FILUSDT", "UNIUSDT", "DOGEUSDT"];
const U18 = STD_12.concat(["EDENUSDT", "ENAUSDT", "STRKUSDT", "1000PEPEUSDT", "AAVEUSDT", "ALGOUSDT"]);
const FALLBACK_UNIV = {
  M1Ref: HIVOL_12, M1CycleV1: HIVOL_12, M1CycleV2: HIVOL_12, M1FortressV3: HIVOL_12,
  M3Ref: STD_12, M3CycleV1: STD_12, M3CycleV2: STD_12,
  M4Ref: U18, M4CycleV1: U18, M4CycleV2: U18, M4FortressV3: U18,
};
const byId = (id) => document.getElementById(id);
const onEvt = (id, ev, fn) => { const el = byId(id); if (el) el.addEventListener(ev, fn); };
const esc = (s) => String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const clsNum = (v) => (Number(v || 0) > 0 ? "pos" : (Number(v || 0) < 0 ? "neg" : ""));
function fmtUsd(v, sign = false, dec = 4) {
  if (v == null || !isFinite(Number(v))) return "-";
  const n = Number(v), pf = sign && n > 0 ? "+" : (n < 0 ? "-" : "");
  return pf + "$" + Math.abs(n).toFixed(dec);
}
function fmtNum(v, d = 2, sign = false) {
  if (v == null || !isFinite(Number(v))) return "-";
  const n = Number(v);
  return ((sign && n > 0) ? "+" : "") + n.toFixed(d);
}
function fmtPx(v) {
  if (v == null || !isFinite(Number(v))) return "-";
  const n = Number(v), a = Math.abs(n);
  return n.toFixed(a >= 1000 ? 2 : a >= 10 ? 3 : a >= 1 ? 4 : a >= 0.05 ? 5 : 6);
}
function fmtHms(secs) {
  if (secs == null || !isFinite(Number(secs))) return "-";
  const t = Math.max(0, Math.floor(Number(secs))), p = (n) => (n < 10 ? "0" : "") + n;
  return `${p(Math.floor(t / 3600))}h ${p(Math.floor((t % 3600) / 60))}m ${p(t % 60)}s`;
}
function fmtDhm(hours) {
  const mins = Math.max(0, Math.round(Number(hours || 0) * 60));
  const d = Math.floor(mins / 1440), h = Math.floor((mins % 1440) / 60), m = mins % 60;
  return `${d}d ${h}h ${m}m`;
}
function upnlVsNetInfo(p) {
  const upnl = Number((p && p.upnl_usd) || 0);
  const net = Number((p && (p.realized_net_usd ?? p.net_usd)) || 0);
  if (upnl >= 0) {
    return {
      txt: "0.0%", cls: "pos", ratio: 0,
      title: "Sin perdida flotante (uPnL >= $0)",
      sub: "Sin drawdown flotante (uPnL >= $0)",
    };
  }
  const absU = Math.abs(upnl);
  if (net <= 0) {
    return {
      txt: "NET<=0", cls: "neg", ratio: Infinity,
      title: `|uPnL| ${fmtUsd(absU, false, 2)} con Neto Realizado <= $0 (${fmtUsd(net, true, 2)})`,
      sub: `|uPnL| ${fmtUsd(absU, false, 2)} / Net ${fmtUsd(net, true, 2)}`,
    };
  }
  const pct = (absU / net) * 100;
  const cls = pct <= 15 ? "pos" : (pct <= 35 ? "warn" : "neg");
  const txt = pct >= 1000 ? ">999%" : `${pct.toFixed(1)}%`;
  return {
    txt, cls, ratio: pct,
    title: `|uPnL| ${fmtUsd(absU, false, 2)} / Neto ${fmtUsd(net, true, 2)} = ${pct.toFixed(1)}%`,
    sub: `|uPnL| ${fmtUsd(absU, false, 2)} / Net ${fmtUsd(net, true, 2)}`,
  };
}
function fmtChile(tsNs) {
  if (!tsNs) return "-";
  try {
    return new Intl.DateTimeFormat("es-CL", { timeZone: "America/Santiago", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }).format(new Date(Number(tsNs) / 1e6));
  } catch (e) { return new Date(Number(tsNs) / 1e6).toISOString().slice(5, 19); }
}
const fmtBytes = (b) => { const n = Number(b || 0); return n >= 1048576 ? (n / 1048576).toFixed(2) + " MiB" : n >= 1024 ? (n / 1024).toFixed(1) + " KiB" : n + " B"; };
const getUniverse = (st, arm) => (st && st.universes && Array.isArray(st.universes[arm]) && st.universes[arm].length) ? st.universes[arm] : (FALLBACK_UNIV[arm] || STD_12);
function getActiveArms(st) {
  if (st && Array.isArray(st.active_arms) && st.active_arms.length) return st.active_arms;
  const meta = st && Array.isArray(st.arms_meta) && st.arms_meta.length ? st.arms_meta.map((a) => a.arm) : null;
  if (meta) return meta;
  if (st && Array.isArray(st.portfolios) && st.portfolios.length) {
    const present = new Set(st.portfolios.map((p) => p.arm));
    const ordered = ARMS_ORDER.filter((a) => present.has(a));
    if (ordered.length) return ordered;
  }
  return ARMS_ORDER;
}
function getActiveTiers(st) {
  const meta = st && Array.isArray(st.tiers_meta) && st.tiers_meta.length ? st.tiers_meta.map((t) => t.tier) : null;
  return meta || (st && Array.isArray(st.active_tiers) && st.active_tiers.length ? st.active_tiers : DEFAULT_TIERS);
}
function syncArmSelect(id, st, cur) {
  const sel = byId(id);
  if (!sel) return cur;
  const arms = getActiveArms(st), metaMap = {};
  ((st && st.arms_meta) || []).forEach((a) => { metaMap[a.arm] = `${a.short || a.arm} - ${a.arm}`; });
  const html = arms.map((a) => `<option value="${esc(a)}">${esc(metaMap[a] || `${(ARM_META_UI[a] && ARM_META_UI[a].code) || a} - ${a}`)}</option>`).join("");
  if (sel.dataset.last !== html) { sel.innerHTML = html; sel.dataset.last = html; }
  const next = arms.includes(cur) ? cur : (arms[0] || "M1CycleV1");
  sel.value = next;
  return next;
}
function openMatrixWindow() {
  const w = (window.screen && screen.availWidth) || 1920;
  const h = (window.screen && screen.availHeight) || 1080;
  let win = null;
  try {
    win = window.open('/matrix', 'vortex_matrix', 'popup=yes,width=' + w + ',height=' + h + ',left=0,top=0');
  } catch (e) {}
  if (!win) {
    try { win = window.open('/matrix', '_blank'); } catch (e) {}
  }
  if (win && win.focus) { try { win.focus(); } catch (e) {} }
}
function syncTierSelect(id, st, cur) {
  const sel = byId(id);
  if (!sel) return cur;
  const tiers = getActiveTiers(st), metaMap = {};
  ((st && st.tiers_meta) || []).forEach((t) => { metaMap[t.tier] = t.label; });
  const html = tiers.map((t) => `<option value="${esc(t)}">${esc(metaMap[t] || TIER_LBL[t] || t)} (${esc(t)})</option>`).join("");
  if (sel.dataset.last !== html) { sel.innerHTML = html; sel.dataset.last = html; }
  const next = tiers.includes(cur) ? cur : (tiers[0] || "Tier100");
  sel.value = next;
  return next;
}
function syncSelectOpts(id, values, emptyLabel, preferred) {
  const sel = byId(id);
  if (!sel) return "";
  const cur = preferred !== undefined ? preferred : sel.value;
  const opts = emptyLabel !== null ? [`<option value="">${esc(emptyLabel)}</option>`] : [];
  values.forEach((v) => opts.push(`<option value="${esc(v)}">${esc(v)}</option>`));
  const html = opts.join("");
  if (sel.dataset.last !== html) { sel.innerHTML = html; sel.dataset.last = html; }
  sel.value = values.includes(cur) ? cur : (emptyLabel !== null ? "" : (values[0] || ""));
  return sel.value;
}
function cycStateBadge(st) {
  const s = String(st || "LOCKED_24H");
  const c = s === "WATCHING" ? "b-info" : (s === "N/A (Ref)" ? "b-cyc" : "b-lock");
  return `<span class="badge ${c}">${esc(s)}</span>`;
}
function normPort(p) {
  const w0 = Number(p.w0_usd || TIER_W0[p.tier] || 100), al = Number(p.active_longs ?? p.active_long ?? 0), as = Number(p.active_shorts ?? p.active_short ?? 0);
  const eMtm = Number(p.e_total_mtm_usd ?? p.equity_mtm_usd ?? w0), opW = Number(p.op_wallet_usd ?? p.wallet_usd ?? w0), wOp = Number(p.w_op_usd ?? opW);
  const cv = String(p.cycle_variant ?? (p.cycle_flush && p.cycle_flush.variant) ?? "");
  const gUsd = Number(p.cycle_op_gain_usd ?? (p.cycle_op_gain_e8 != null ? p.cycle_op_gain_e8 / 1e8 : 0));
  const ldUsd = Number(p.liq_debt_usd ?? (p.liq_debt_e8 != null ? p.liq_debt_e8 / 1e8 : 0));
  const dpUsd = Number(p.debt_paid_usd ?? (p.debt_paid_e8 != null ? p.debt_paid_e8 / 1e8 : 0));
  return {
    ...p, w0_usd: w0, w_op_usd: wOp, op_wallet_usd: opW, e_total_mtm_usd: eMtm,
    e_mtm_pct_w0: Number(p.e_mtm_pct_w0 ?? p.mtm_pct ?? ((eMtm - w0) / Math.max(w0, 1)) * 100),
    realized_net_usd: Number(p.realized_net_usd ?? p.net_usd ?? 0), liquidations: Number(p.liquidations ?? p.liquidations_count ?? 0),
    active_longs: al, active_shorts: as, active_slots: Number(p.active_slots ?? (al + as)),
    upnl_pct_cap: p.upnl_pct_cap != null ? Number(p.upnl_pct_cap) : (wOp > 0 ? (Number(p.upnl_usd || 0) / wOp) * 100 : 0),
    b_mid_usd: Number(p.b_mid_usd ?? (p.b_mid_e8 != null ? p.b_mid_e8 / 1e8 : wOp * 0.0175)),
    b_max_usd: Number(p.b_max_usd ?? (p.b_max_e8 != null ? p.b_max_e8 / 1e8 : wOp * 0.035)),
    min_sweep_lot_usd: Number(p.min_sweep_lot_usd ?? (p.min_sweep_lot_e8 != null ? p.min_sweep_lot_e8 / 1e8 : w0 * 0.01)),
    cycle_variant: cv, cycle_state: String(p.cycle_state || (cv ? "LOCKED_24H" : "N/A (Ref)")),
    cycle_elapsed_h: Number(p.cycle_elapsed_h || 0), cycle_op_gain_usd: gUsd,
    liq_debt_usd: ldUsd, debt_paid_usd: dpUsd, babies_spared: Number(p.babies_spared || 0),
    g_min_usd: Number(p.g_min_usd || 0), red_positions_count: Number(p.red_positions_count || 0),
    red_close_cost_usd: Number(p.red_close_cost_usd || 0), ratio_pct: Number(p.ratio_pct || 0),
    theta_pct: Number(p.theta_pct || 0), cycles_completed: Number(p.cycles_completed || 0),
    limbo_hours: Number(p.limbo_hours || 0), vetoes: p.vetoes || {},
    vol_cap_vetoes: Number(p.vol_cap_vetoes ?? (p.vetoes && p.vetoes.vol_cap) ?? 0),
    storm_shield_vetoes: Number(p.storm_shield_vetoes ?? (p.vetoes && p.vetoes.storm_shield) ?? 0),
    is_fortress: Boolean(p.is_fortress),
    arm_badge: String(p.arm_badge || (ARM_META_UI[p.arm] && ARM_META_UI[p.arm].variant) || (cv ? cv : "Ref")),
  };
}
function normPos(p, wOpUsd) {
  const e = Number(p.entry_px || 0), m = Number(p.mark_px || 0), d = p.side === "Long" ? 1 : -1;
  const pctPx = p.upnl_pct_price != null ? Number(p.upnl_pct_price) : (e > 0 ? ((m - e) / e) * 100 * d : 0);
  const roi5 = p.upnl_roi_5x_pct != null ? Number(p.upnl_roi_5x_pct) : (Number(p.margin_usd || 0) > 0 ? (Number(p.upnl_usd || 0) / Number(p.margin_usd)) * 100 : pctPx * 5);
  const wOp = Number(p.w_op_usd ?? wOpUsd ?? TIER_W0[p.tier] ?? 100);
  const pctCap = p.upnl_pct_cap != null ? Number(p.upnl_pct_cap) : (wOp > 0 ? (Number(p.upnl_usd || 0) / wOp) * 100 : 0);
  return { ...p, w_op_usd: wOp, upnl_pct_cap: pctCap, upnl_pct_price: pctPx, upnl_roi_5x_pct: roi5, age_secs: Number(p.age_secs ?? p.hold_secs ?? 0) };
}
function normTrade(raw) {
  const r = raw.record || raw, f = raw.forensics || raw, mk = raw.markouts || raw, e8 = 1e8;
  const u = (uk, ek) => (r[uk] != null ? Number(r[uk]) : Number(r[ek] || 0) / e8);
  const px = (pk, ek) => (r[pk] != null ? Number(r[pk]) : Number(r[ek] || 0) / e8);
  const fill = Number(raw.fill_ratio ?? f.fill_ratio ?? 1), feeTot = raw.fees_usd != null ? Number(raw.fees_usd) : u("fees_usd", "fees_e8");
  return {
    ts_ns: Number(raw.ts_ns ?? r.ts_ns ?? 0), symbol: r.symbol || raw.symbol || "-", side: r.side || raw.side || "-",
    entry_px: px("entry_px", "entry_px_e8"), exit_px: px("exit_px", "exit_px_e8"),
    hold_secs: Number(raw.hold_secs ?? r.hold_secs ?? (f.hold_ns ? f.hold_ns / 1e9 : 0)),
    fill_ratio: fill, is_stub: Boolean(raw.is_stub ?? f.is_stub_fill ?? (fill < 0.15)),
    gross_usd: raw.gross_usd != null ? Number(raw.gross_usd) : u("gross_usd", "gross_e8"),
    fee_in_usd: raw.fee_in_usd != null ? Number(raw.fee_in_usd) : (f.fee_in_e8 != null ? Number(f.fee_in_e8) / e8 : feeTot * 0.5),
    fee_out_usd: raw.fee_out_usd != null ? Number(raw.fee_out_usd) : (f.fee_out_e8 != null ? Number(f.fee_out_e8) / e8 : feeTot * 0.5),
    funding_usd: raw.funding_usd != null ? Number(raw.funding_usd) : u("funding_usd", "funding_e8"),
    net_usd: raw.net_usd != null ? Number(raw.net_usd) : u("net_usd", "net_e8"),
    net_bps: Number(raw.net_bps ?? r.net_bps ?? 0), mfe_bps: Number(raw.mfe_bps ?? f.mfe_bps ?? 0), mae_bps: Number(raw.mae_bps ?? f.mae_bps ?? 0),
    mo1s: raw.markout_1s_bps ?? mk.markout_1s_bps ?? null, mo5s: raw.markout_5s_bps ?? mk.markout_5s_bps ?? null,
    mo15s: raw.markout_15s_bps ?? mk.markout_15s_bps ?? null, mo60s: raw.markout_60s_bps ?? mk.markout_60s_bps ?? null,
    exit_reason: r.exit_reason || raw.exit_reason || "-", prune_rule: raw.prune_rule || (raw.treasury && raw.treasury.prune_rule) || "None",
    drift_e8: Number(raw.drift_e8 ?? r.drift_e8 ?? 0),
  };
}
function renderOpenRows(open, selSym, clickFn, withMae) {
  const cols = withMae ? 16 : 15;
  if (!open.length) return `<tr><td colspan="${cols}" class="l mut">Sin posiciones abiertas para este filtro.</td></tr>`;
  return open.map((p) => {
    const sel = selSym && p.symbol === selSym ? "row-sel" : "";
    const rc = p.dist_liq_pct != null && p.dist_liq_pct < 5 ? "row-danger" : (p.age_secs > 300 ? "row-zombie" : "");
    const clk = clickFn ? `class="clickable ${sel} ${rc}" onclick="${clickFn}('${esc(p.symbol)}')"` : `class="${rc}"`;
    return `<tr ${clk}><th scope="row">${esc(p.symbol)}</th><td class="l"><span class="${p.side === "Long" ? "b-long" : "b-short"}">${esc(p.side)}</span></td>`
      + `<td>${fmtNum(p.qty, 4)}</td><td>${fmtPx(p.entry_px)}</td><td>${fmtPx(p.mark_px)}</td><td>${fmtPx(p.tp_px)}</td><td>${fmtPx(p.liq_px)}</td>`
      + `<td class="${p.dist_liq_pct != null && p.dist_liq_pct < 5 ? "neg" : "pos"}">${p.dist_liq_pct != null ? fmtNum(p.dist_liq_pct, 2, true) + "%" : "-"}</td>`
      + `<td class="${clsNum(p.upnl_usd)}">${fmtUsd(p.upnl_usd, true)}</td><td class="${clsNum(p.upnl_pct_cap)}">${fmtNum(p.upnl_pct_cap, 2, true)}%</td><td class="${clsNum(p.upnl_pct_price)}">${fmtNum(p.upnl_pct_price, 2, true)}%</td>`
      + `<td class="${clsNum(p.upnl_roi_5x_pct)}">${fmtNum(p.upnl_roi_5x_pct, 2, true)}%</td><td>${fmtNum((p.fill_ratio ?? 1) * 100, 1)}%</td>`
      + `${withMae ? `<td>${fmtNum(p.mae_bps, 1)}</td>` : ""}<td>${fmtHms(p.age_secs)}</td><td class="l">${esc(p.prune_state || "Normal")}</td></tr>`;
  }).join("");
}
async function fetchVaultTrades(arm, tier, limit, offset, sym) {
  let q = `tier=${encodeURIComponent(tier)}&limit=${limit}&offset=${offset}`;
  if (sym) q += `&symbol=${encodeURIComponent(sym)}`;
  const r = await fetch(`/api/vault/${encodeURIComponent(arm)}/trades?${q}`, { cache: "no-store" });
  if (!r.ok) return null;
  const d = await r.json(), items = (d.items || d.trades || []).map(normTrade);
  return { total: Number(d.total ?? d.total_matched ?? items.length), items };
}
function updatePagerUi(rangeId, infoId, prevId, nextId, off, size, total, count) {
  const pg = Math.floor(off / size) + 1, totPg = Math.max(1, Math.ceil(total / size));
  byId(rangeId).textContent = count ? `Mostrando ${off + 1}-${off + count} de ${total}` : `0 de ${total}`;
  byId(infoId).textContent = `Pagina ${pg} / ${totPg}`;
  byId(prevId).disabled = off <= 0;
  byId(nextId).disabled = off + size >= total;
}
function renderTopbarCommon(d) {
  const st = String(d.status || "WAITING").toUpperCase(), sb = byId("stBadge");
  if (sb) { sb.className = "badge " + (st === "RUNNING" || st === "PULSE" ? "b-ok" : (st === "EOF" || st === "FINAL_SUMMARY" ? "b-info" : (st === "WAITING" ? "b-warn" : "b-bad"))); sb.textContent = st; }
  const dr = Number(d.global_max_abs_drift_e8 || 0), db = byId("driftBadge");
  if (db) { db.className = "badge " + (dr === 0 ? "b-ok" : "b-bad"); db.textContent = "DRIFT_E8: " + dr; }
  const vb = byId("verBanner");
  if (vb) vb.textContent = `VORTEX-ALFA-4.2 | M_cum=${d.m_cum ?? d.m_cum_ref ?? 329} | t_crit=${Number(d.t_crit ?? d.t_crit_ref ?? 4.1705).toFixed(4)}`;
  const ml = byId("metaLine");
  if (ml) ml.textContent = `pulse #${d.pulse_seq ?? d.pulses ?? 0} | ${d.utc_now || "-"} | Eventos: ${Number(d.events_processed || 0).toLocaleString("en-US")} | Run: ${d.run_id || "-"} | ${d.classification || "DIAGNOSTIC_ABLATION_ONLY"}`;
  const el = Math.max(0, Number(d.elapsed_h || 0)), tgt = Math.max(1, Number(d.target_h || 168));
  const rem = Math.max(0, tgt - el), pct = Math.max(0, Math.min(100, (el / tgt) * 100));
  const pulses = Number(d.pulses ?? d.pulse_seq ?? 0);
  let msTxt = `LOCKED_24H (faltan ${Math.max(0, 24 - el).toFixed(2)}h para ciclos)`, msCls = "b-warn";
  if (st === "EOF" || st === "FINAL_SUMMARY" || el >= tgt) {
    msTxt = "COMPLETADO (EOF)"; msCls = "b-info";
  } else if (el < 24) {
    msTxt = `LOCKED_24H (faltan ${(24 - el).toFixed(2)}h para ciclos)`; msCls = "b-warn";
  } else if (el < 36) {
    msTxt = "CICLOS ABIERTOS (V1/V3 Fortress 15% | V2 rampa)"; msCls = "b-ok";
  } else if (el < 49) {
    msTxt = "RAMPA ACTIVA V1 / V2 / V3 Fortress"; msCls = "b-ok";
  } else if (el < 56) {
    msTxt = "TECHO 35% V2 (V1/V3 Fortress en rampa)"; msCls = "b-cyc";
  } else {
    msTxt = "TECHO 35% V1 / V2 / V3 Fortress"; msCls = "b-cyc";
  }
  const mb = byId("timeMilestone");
  if (mb) { mb.className = `badge ${msCls}`; mb.textContent = msTxt; }
  const tbTxt = byId("timeBarTxt");
  if (tbTxt) tbTxt.textContent = `${el.toFixed(2)}h / ${tgt.toFixed(1)}h (${pct.toFixed(2)}%) | ${fmtDhm(el)} | Restan ${rem.toFixed(2)}h (${fmtDhm(rem)}) | Pulsos: ${pulses}`;
  const tbFill = byId("timeBarFill");
  if (tbFill) tbFill.style.width = `${pct.toFixed(2)}%`;
  const tbTrack = byId("timeBarTrack");
  if (tbTrack) {
    tbTrack.setAttribute("aria-valuemax", String(tgt));
    tbTrack.setAttribute("aria-valuenow", el.toFixed(2));
    tbTrack.setAttribute("aria-valuetext", `${el.toFixed(2)}h de ${tgt.toFixed(1)}h (${pct.toFixed(2)}%)`);
  }
}
async function copyAuditText() {
  const btn = byId("btnAudit");
  if (btn) btn.textContent = "Generando...";
  try {
    const r = await fetch("/api/audit?format=text", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    const txt = await r.text();
    if (byId("auditPre")) byId("auditPre").textContent = txt;
    let ok = false;
    if (navigator.clipboard && window.isSecureContext) { try { await navigator.clipboard.writeText(txt); ok = true; } catch (e) {} }
    if (!ok) {
      const ta = document.createElement("textarea"); ta.value = txt; ta.style.cssText = "position:fixed;left:-9999px";
      document.body.appendChild(ta); ta.focus(); ta.select();
      try { ok = document.execCommand("copy"); } catch (e) {}
      document.body.removeChild(ta);
    }
    if (btn) {
      btn.className = ok ? "btn-ok" : "btn-primary"; btn.textContent = ok ? "Auditoria Copiada" : "Ver reporte abajo";
      if (!ok && byId("auditBox")) byId("auditBox").hidden = false;
      setTimeout(() => { btn.className = "btn-primary"; btn.textContent = "Copiar Auditoria"; }, 2400);
    }
  } catch (err) { if (btn) { btn.textContent = "Error: " + err.message; setTimeout(() => { btn.textContent = "Copiar Auditoria"; }, 2400); } }
}
async function toggleAuditBox() {
  const box = byId("auditBox");
  if (!box) return;
  box.hidden = !box.hidden;
  if (!box.hidden && byId("auditPre")) {
    byId("auditPre").textContent = "Cargando reporte...";
    try { byId("auditPre").textContent = await (await fetch("/api/audit?format=text", { cache: "no-store" })).text(); }
    catch (e) { byId("auditPre").textContent = "Error: " + e; }
  }
}
function renderServerHealthHtml(sh, fh) {
  if (!sh || !Object.keys(sh).length) return '<div class="mut">Sin telemetria de host disponible.</div>';
  const sv = Object.entries(sh.services || {}).map(([k, v]) => `<span class="badge ${v && v.state === "active" ? "b-ok" : "b-warn"}">${esc(k)}: ${esc((v && v.state) || "?")} (${esc((v && v.mem_mib) || 0)} MiB)</span>`).join("");
  const ram = sh.host_ram_avail_mb != null ? `RAM libre: ${sh.host_ram_avail_mb}/${sh.host_ram_total_mb || 0} MB` : "";
  const dsk = sh.disk_free_gb != null ? `Disco libre: ${sh.disk_free_gb}/${sh.disk_total_gb || 0} GB (${sh.disk_used_pct || 0}%)` : "";
  const fhLine = fh && fh.events_count != null ? `<div class="sub">Feeder: status=${esc(fh.last_status || "-")} | last_ts_ns=${esc(fh.last_ts_ns || 0)} (${esc(fh.last_utc || "-")}) | reconnects=${esc(fh.reconnects_count ?? 0)} | events=${esc(fh.events_count ?? 0)}</div>` : "";
  const wrn = (sh.warnings || []).slice(-3).map((x) => `<div class="warn">${esc(x)}</div>`).join("");
  return `<div style="display:flex;flex-wrap:wrap;gap:6px;margin-bottom:8px">${sv}</div><div class="sub">${esc([ram, dsk].filter(Boolean).join(" | "))}</div>${fhLine}${wrn}`;
}
"""

APP_JS: str = r"""
const ST = { tier: "Tier100", arm: "M1CycleV1", tab: "tab1", kSym: "", kIv: "5m", evType: "", trSym: "", trSize: 50, trOff: 0, trTotal: 0, auto: true, status: null, audit: null, klines: null, fifo: null };
const DIFF_SPECS = [
  ["M1V1 - M1Ref", "M1CycleV1", "M1Ref"],
  ["M1V2 - M1Ref", "M1CycleV2", "M1Ref"],
  ["M1FortressV3 - M1Ref", "M1FortressV3", "M1Ref"],
  ["M1FortressV3 - M1CycleV1", "M1FortressV3", "M1CycleV1"],
  ["M3V1 - M3Ref", "M3CycleV1", "M3Ref"],
  ["M3V2 - M3Ref", "M3CycleV2", "M3Ref"],
  ["M4V1 - M4Ref", "M4CycleV1", "M4Ref"],
  ["M4V2 - M4Ref", "M4CycleV2", "M4Ref"],
  ["M4FortressV3 - M4Ref", "M4FortressV3", "M4Ref"],
  ["M4FortressV3 - M4CycleV1", "M4FortressV3", "M4CycleV1"],
  ["M1Ref - M3Ref", "M1Ref", "M3Ref"],
  ["M4Ref - M3Ref", "M4Ref", "M3Ref"],
];
function computeDifferentials(d, tier) {
  const activeSet = new Set(getActiveArms(d));
  const raw = (d.differentials || []).filter((x) => x.tier === tier), byArm = {};
  (d.portfolios || []).filter((p) => p.tier === tier).forEach((p) => { byArm[p.arm] = normPort(p); });
  return DIFF_SPECS.filter(([, ak, bk]) => activeSet.has(ak) && activeSet.has(bk)).map(([lbl, ak, bk]) => {
    const a = byArm[ak], b = byArm[bk], f = raw.find((x) => String(x.pair || "").replace(/\s+/g, "") === lbl.replace(/\s+/g, ""));
    const wrD = (a && b) ? Number(a.win_rate_pct || 0) - Number(b.win_rate_pct || 0) : 0;
    if (f) return { ...f, pair: lbl, d_e_mtm_usd: Number(f.d_e_mtm_usd ?? f.d_mtm_usd ?? 0), d_wr_pct: f.d_wr_pct ?? wrD };
    if (!a || !b) return { pair: lbl, d_e_mtm_usd: 0, d_net_usd: 0, d_fees_usd: 0, d_liq: 0, d_wr_pct: 0 };
    return { pair: lbl, d_e_mtm_usd: a.e_total_mtm_usd - b.e_total_mtm_usd, d_net_usd: a.realized_net_usd - b.realized_net_usd, d_fees_usd: Number(a.fees_usd || 0) - Number(b.fees_usd || 0), d_liq: a.liquidations - b.liquidations, d_wr_pct: wrD };
  });
}
function renderTab1(d) {
  const activeArms = getActiveArms(d), activeTiers = getActiveTiers(d);
  const capTxt = `${ST.tier} (${TIER_LBL[ST.tier] || "$" + (TIER_W0[ST.tier] || 100)})`;
  const ports = (d.portfolios || []).filter((p) => p.tier === ST.tier).map(normPort).sort((a, b) => ARMS_ORDER.indexOf(a.arm) - ARMS_ORDER.indexOf(b.arm));
  if (byId("tab1ArmCnt")) byId("tab1ArmCnt").textContent = String(activeArms.length);
  if (byId("t1ArmCnt")) byId("t1ArmCnt").textContent = String(activeArms.length);
  if (byId("t1GoalCnt")) byId("t1GoalCnt").textContent = String(activeArms.length);
  if (byId("t1MatrixDim")) byId("t1MatrixDim").textContent = `${activeArms.length}\u00d7${activeTiers.length}`;
  byId("t1CapLbl").textContent = capTxt; byId("t1CycLbl").textContent = capTxt;
  byId("armsBody").innerHTML = ports.length ? ports.map((p) => {
    const bCls = p.arm_badge === "V3 Fortress" ? "b-f3" : (p.arm_badge === "V2+" ? "b-v2" : (p.arm_badge === "V1+" ? "b-v1" : "b-info"));
    const vb = `<span class="badge ${bCls}">${esc(p.arm_badge || (p.cycle_variant || "Ref"))}</span>`;
    const vc = Number(p.vol_cap_vetoes ?? (p.vetoes && p.vetoes.vol_cap) ?? 0);
    const ss = Number(p.storm_shield_vetoes ?? (p.vetoes && p.vetoes.storm_shield) ?? 0);
    const uvn = upnlVsNetInfo(p);
    return `<tr class="clickable ${p.arm === ST.arm ? "row-sel" : ""}" onclick="pickArm('${esc(p.arm)}')"><th scope="row">${esc(p.short || p.arm)} <span class="mut">${esc(p.arm)}</span></th><td class="l">${vb}</td><td>${fmtUsd(p.op_wallet_usd)}</td><td>${fmtUsd(p.vault_locked_usd)}</td><td class="${clsNum(p.upnl_usd)}">${fmtUsd(p.upnl_usd, true)} <span class="sub">(${fmtNum(p.upnl_pct_cap, 2, true)}% Cap)</span></td><td class="${clsNum(p.e_mtm_pct_w0)}">${fmtUsd(p.e_total_mtm_usd)} <span class="sub">(${fmtNum(p.e_mtm_pct_w0, 2, true)}%)</span></td><td class="${clsNum(p.realized_net_usd)}">${fmtUsd(p.realized_net_usd, true)}</td><td class="${uvn.cls}" title="${esc(uvn.title)}">${esc(uvn.txt)}</td><td>${p.trades_closed ?? 0}</td><td>${fmtNum(p.win_rate_pct, 1)}%</td><td class="${p.liquidations > 0 ? "neg" : "pos"}">${p.liquidations}</td><td>${p.active_slots} (${p.active_longs}L/${p.active_shorts}S)</td><td class="${vc > 0 ? "warn" : "mut"}">${vc}</td><td class="${ss > 0 ? "warn" : "mut"}">${ss}</td><td class="${(p.max_abs_drift_e8 || 0) === 0 ? "pos" : "neg"}">${p.max_abs_drift_e8 ?? 0}</td></tr>`;
  }).join("") : '<tr><td colspan="15" class="l mut">Sin datos de portafolios aun.</td></tr>';
  byId("cycleBody").innerHTML = ports.length ? ports.map((p) => {
    const c = Boolean(p.cycle_variant);
    const gs = c ? `<span class="${clsNum(p.cycle_op_gain_usd)}">${fmtUsd(p.cycle_op_gain_usd, true, 2)}</span> <span class="sub">/ ${fmtUsd(p.g_min_usd, false, 2)}</span>` : "-";
    const ds = c ? `<span class="${p.liq_debt_usd > 0 ? "neg" : ""}">${fmtUsd(p.liq_debt_usd, false, 2)}</span> <span class="sub">/ ${fmtUsd(p.debt_paid_usd, false, 2)}</span>` : "-";
    const rs = c ? `${p.red_positions_count} (${fmtUsd(p.red_close_cost_usd, false, 2)}) / ${p.babies_spared}` : "-";
    const rt = c ? `${fmtNum(p.ratio_pct, 2)}% vs ${fmtNum(p.theta_pct, 2)}%` : "-";
    return `<tr class="clickable ${p.arm === ST.arm ? "row-sel" : ""}" onclick="pickArm('${esc(p.arm)}')"><th scope="row">${esc(p.short || p.arm)} <span class="mut">${esc(p.arm)}</span></th><td class="l">${cycStateBadge(p.cycle_state)}</td><td>${c ? fmtNum(p.cycle_elapsed_h, 2) + "h" : "-"}</td><td>${gs}</td><td>${ds}</td><td>${rs}</td><td>${rt}</td><td>${p.cycles_completed}</td><td>${c ? fmtNum(p.limbo_hours, 2) + "h" : "-"}</td><td>${fmtUsd(p.vault_locked_usd)}</td><td class="${(p.max_abs_drift_e8 || 0) === 0 ? "pos" : "neg"}">${p.max_abs_drift_e8 ?? 0}</td></tr>`;
  }).join("") : '<tr><td colspan="11" class="l mut">Sin telemetria de ciclos aun.</td></tr>';
  const diffs = computeDifferentials(d, ST.tier);
  if (byId("t1DiffCnt")) byId("t1DiffCnt").textContent = String(diffs.length);
  byId("diffCards").innerHTML = diffs.map((x) => `<div class="card"><div class="lbl">${esc(x.pair)} (${esc(ST.tier)})</div><div class="val ${clsNum(x.d_e_mtm_usd)}">${fmtUsd(x.d_e_mtm_usd, true)}</div><div class="sub">dNet: <span class="${clsNum(x.d_net_usd)}">${fmtUsd(x.d_net_usd, true)}</span> | dFees: ${fmtUsd(x.d_fees_usd, true)}</div><div class="sub">dWR: <span class="${clsNum(x.d_wr_pct)}">${fmtNum(x.d_wr_pct, 1, true)}%</span> | dLiq: ${x.d_liq > 0 ? "+" : ""}${x.d_liq}</div></div>`).join("");
  byId("goalStrip").innerHTML = ((d.goal_100_to_150 && d.goal_100_to_150.arms) || []).map((a) => `<div class="card" style="cursor:pointer" onclick="activateTab('tab5',true)"><div class="lbl">${esc(a.short || a.arm)} &bull; Meta $100 &rarr; $150</div><div class="val ${a.hit_150 ? "pos" : "info"}">${fmtUsd(a.current_e_mtm_usd, false, 2)} <span class="sub">(${fmtNum(a.progress_pct, 1)}%)</span></div><div class="sub">${a.hit_150 ? "META ALCANZADA" : "Falta " + fmtUsd(a.remaining_usd, false, 2)}</div></div>`).join("");
}
function renderTab2(d) {
  const rawP = (d.portfolios || []).find((x) => x.arm === ST.arm && x.tier === ST.tier);
  const wOpUsd = rawP ? Number(rawP.w_op_usd ?? rawP.op_wallet_usd ?? TIER_W0[ST.tier] ?? 100) : (TIER_W0[ST.tier] || 100);
  const open = (d.open_positions || []).filter((p) => p.arm === ST.arm && p.tier === ST.tier).map((p) => normPos(p, wOpUsd));
  const univ = getUniverse(d, ST.arm), defSym = open.length && univ.includes(open[0].symbol) ? open[0].symbol : (univ[0] || "");
  ST.kSym = syncSelectOpts("kSym", univ, null, univ.includes(ST.kSym) ? ST.kSym : defSym);
  const pos = open.find((p) => p.symbol === ST.kSym) || null;
  drawOhlcChart(byId("ohlcCanvas"), ST.klines, pos);
  const rawSrc = String((ST.klines && ST.klines.source) || ""), isByb = rawSrc.toLowerCase().includes("bybit"), sb = byId("kSrcBadge");
  sb.className = "badge " + (isByb ? "b-ok" : "b-warn");
  sb.textContent = isByb ? "Bybit V5" : (rawSrc && !rawSrc.toLowerCase().includes("offline") ? rawSrc : "Offline Fallback");
  byId("ohlcReadout").textContent = pos
    ? `${pos.symbol} ${pos.side} | Entry ${fmtPx(pos.entry_px)} | TP ${fmtPx(pos.tp_px)} | Liq5x ${fmtPx(pos.liq_px)} | uPnL ${fmtUsd(pos.upnl_usd, true)} (${fmtNum(pos.upnl_pct_cap, 2, true)}% Cap / ${fmtNum(pos.upnl_pct_price, 2, true)}% Precio / ${fmtNum(pos.upnl_roi_5x_pct, 2, true)}% ROI 5x)`
    : `${ST.kSym || "-"} (${ST.kIv}) | Sin posicion abierta en ${ST.arm} (${ST.tier})`;
  byId("openCnt").textContent = `${open.length}/${MAX_TOTAL_SLOTS}`;
  byId("openBody").innerHTML = renderOpenRows(open, ST.kSym, "pickSymbol", true);
}
function renderTab3(d) {
  const rawP = (d.portfolios || []).find((x) => x.arm === ST.arm && x.tier === ST.tier), box = byId("treasuryBox");
  if (!rawP) { box.innerHTML = '<div class="mut">Sin datos de ciclo o tesoreria.</div>'; return; }
  const p = normPort(rawP), vc = Number(p.vol_cap_vetoes ?? (p.vetoes && p.vetoes.vol_cap) ?? 0);
  const ss = Number(p.storm_shield_vetoes ?? (p.vetoes && p.vetoes.storm_shield) ?? 0);
  if (p.cycle_variant) {
    const theta = Math.max(p.theta_pct, 0.01), rPct = Math.min(100, (p.ratio_pct / 35.0) * 100), thTick = Math.min(100, (p.theta_pct / 35.0) * 100);
    const gPct = p.g_min_usd > 0 ? Math.max(0, Math.min(100, (p.cycle_op_gain_usd / p.g_min_usd) * 100)) : 0;
    box.innerHTML = `<div class="grid-3">
      <div class="card"><div class="lbl">Cycle-Flush ${esc(p.cycle_variant)} (${esc(p.arm)} &bull; ${esc(p.tier)})</div><div class="val info">${cycStateBadge(p.cycle_state)}</div><div class="sub" style="margin-top:6px">Ciclo transcurrido: <b>${fmtNum(p.cycle_elapsed_h, 2)}h</b> | Ciclos completados: <b>${p.cycles_completed}</b></div><div class="sub">Limbo (post-cap): <b>${fmtNum(p.limbo_hours, 3)}h</b> | VolCap (&sigma;&gt;120): <b class="${vc > 0 ? "warn" : ""}">${vc}</b> | StormShield A2.4: <b class="${ss > 0 ? "warn" : ""}">${ss}</b></div></div>
      <div class="card"><div class="lbl">Ratio Rojas / G_c vs Theta</div><div class="val ${p.ratio_pct <= theta && p.theta_pct > 0 ? "pos" : "warn"}">${fmtNum(p.ratio_pct, 2)}% <span class="sub">/ theta ${fmtNum(p.theta_pct, 2)}%</span></div><div class="bar-track"><div class="bar-fill" style="width:${rPct.toFixed(1)}%;background:${p.ratio_pct <= theta && p.theta_pct > 0 ? "#10b981" : "#f59e0b"}"></div><span class="bar-tick" style="left:${thTick.toFixed(1)}%"><span class="bar-tick-lbl">&theta; ${fmtNum(p.theta_pct, 1)}%</span></span></div><div class="sub">Rojas maduras: ${p.red_positions_count} (Costo: ${fmtUsd(p.red_close_cost_usd, false, 4)}) | Bebes spared: <b>${p.babies_spared}</b></div></div>
      <div class="card"><div class="lbl">G_c, LiqDebt, VaultLocked &amp; Podas</div><div class="val ${clsNum(p.cycle_op_gain_usd)}">${fmtUsd(p.cycle_op_gain_usd, true)} <span class="sub">/ G_min ${fmtUsd(p.g_min_usd, false, 2)} (${fmtNum(gPct, 0)}%)</span></div><div class="sub">LiqDebt: <b class="${p.liq_debt_usd > 0 ? "neg" : "pos"}">${fmtUsd(p.liq_debt_usd)}</b> | DebtPaid: <b class="pos">${fmtUsd(p.debt_paid_usd)}</b></div><div class="sub">VaultLocked: <b class="pos">${fmtUsd(p.vault_locked_usd)}</b> | W_op: ${fmtUsd(p.w_op_usd)} | Drift E8: <span class="${(p.max_abs_drift_e8 || 0) === 0 ? "pos" : "neg"}">${p.max_abs_drift_e8 ?? 0}</span></div><div class="sub">Podas: AntiStub=${p.prunes_anti_stub ?? 0} | BE Decay=${p.prunes_breakeven_decay ?? 0} | Clip: ${fmtUsd(p.effective_clip_usd)}</div></div></div>`;
    return;
  }
  const sf = Number(p.sinking_fund_usd || 0), vp = Number(p.vault_pending_usd || 0);
  const sfPct = Math.min(100, (sf / Math.max(p.b_max_usd, 1e-6)) * 100), midTick = Math.min(100, (p.b_mid_usd / Math.max(p.b_max_usd, 1e-6)) * 100), vpPct = Math.min(100, (vp / Math.max(p.min_sweep_lot_usd, 1e-6)) * 100);
  box.innerHTML = `<div class="grid-3">
    <div class="card"><div class="lbl">Sinking Fund (Colchon Poda 0.0175 / 0.035)</div><div class="val info">${fmtUsd(sf)} <span class="sub">/ B_max ${fmtUsd(p.b_max_usd, false, 2)}</span></div><div class="bar-track"><div class="bar-fill" style="width:${sfPct.toFixed(1)}%"></div><span class="bar-tick" style="left:${midTick.toFixed(1)}%"><span class="bar-tick-lbl">B_mid (1.75%)</span></span><span class="bar-tick" style="left:100%"><span class="bar-tick-lbl" style="transform:translateX(-90%)">B_max (3.50%)</span></span></div><div class="sub">B_mid=${fmtUsd(p.b_mid_usd)} | Nivel 0/1/2A/2B activos (Ref) | Veto VolCap: <b>${vc}</b></div></div>
    <div class="card"><div class="lbl">Vault Pending (Lote Barrido)</div><div class="val warn">${fmtUsd(vp)} <span class="sub">/ Lote ${fmtUsd(p.min_sweep_lot_usd, false, 2)}</span></div><div class="bar-track"><div class="bar-fill" style="width:${vpPct.toFixed(1)}%;background:#f59e0b"></div><span class="bar-tick" style="left:100%"><span class="bar-tick-lbl" style="transform:translateX(-90%)">Lote 1.0% W_0</span></span></div><div class="sub">Sweeps ejecutados: ${p.sweeps_count ?? 0}</div></div>
    <div class="card"><div class="lbl">Vault Locked + Compound &amp; Poda</div><div class="val pos">${fmtUsd(p.vault_locked_usd)} <span class="badge b-info">${esc(p.treasury_phase || "Payback")}</span></div><div class="sub">Compound: ${fmtUsd(p.compound_usd)} | HWM Deficit: <span class="${Number(p.deficit_usd || 0) > 0 ? "neg" : "pos"}">${fmtUsd(p.deficit_usd)}</span></div><div class="sub">W_op: ${fmtUsd(p.w_op_usd)} | Effective Clip (21/64*W_op): ${fmtUsd(p.effective_clip_usd)}</div><div class="sub">Podas: AntiStub=${p.prunes_anti_stub ?? 0} | BE Decay=${p.prunes_breakeven_decay ?? 0} | Emergency=${p.prunes_emergency ?? 0}</div></div></div>`;
}
function renderEventsTable(rows) {
  const e8 = 1e8, usd = (u, k) => (u != null ? u : Number(k || 0) / e8);
  byId("eventsBody").innerHTML = rows.length ? rows.map((ev) => {
    const t = String(ev.event_type || ev.type || "-");
    let det = String(ev.reason || ev.status || ev.detail || "-"), dlt = "-", post = ev.cancelled_orders != null ? `Cancel:${ev.cancelled_orders}` : (ev.completed != null ? "Markout" : "-");
    if (t === "cycle_flush") {
      const gCyc = usd(ev.cycle_op_gain_usd, ev.cycle_op_gain_e8 ?? ev.g_cycle_e8);
      const dPaid = usd(ev.debt_paid_usd, ev.debt_paid_e8);
      det = `${ev.variant || "-"} Ciclo #${ev.cycle_num ?? "-"} (Rojas:${ev.reds_closed ?? 0} Spared:${ev.babies_spared ?? 0} | ${fmtNum(ev.ratio_pct, 2)}% <= ${fmtNum(ev.theta_pct, 2)}%)`;
      dlt = fmtUsd(usd(ev.vault_transfer_usd, ev.vault_transfer_e8), true);
      post = `G_c:${fmtUsd(gCyc, true, 2)} Paid:${fmtUsd(dPaid, false, 2)} Net:${fmtUsd(usd(ev.net_post_usd, ev.net_post_e8), true, 2)} VL:${fmtUsd(usd(ev.vault_locked_after_usd, ev.vault_locked_after_e8), false, 2)} Op:${fmtUsd(usd(ev.op_wallet_after_usd, ev.op_wallet_after_e8), false, 2)}`;
    } else if (t === "vault_sweep") {
      det = `Fase: ${ev.phase_after || "-"}`; dlt = fmtUsd(usd(ev.amount_usd, ev.amount_e8), true);
      post = `VL:${fmtUsd(usd(ev.vault_locked_after_usd, ev.vault_locked_after_e8), false, 2)} Op:${fmtUsd(usd(ev.op_wallet_after_usd, ev.op_wallet_after_e8), false, 2)}`;
    } else if (t === "prune_action") {
      det = `${ev.rule || "-"} (${ev.action || "-"})`; dlt = fmtUsd(-usd(ev.cost_usd, ev.cost_e8), true);
      post = `SF:${fmtUsd(usd(ev.sinking_fund_usd, ev.sinking_fund_e8), false, 2)} MAE:${fmtNum(ev.mae_bps, 1)}bp`;
    } else if (t === "liquidation") {
      det = `${ev.side || "-"} #${ev.trade_id ?? "-"}`; dlt = fmtUsd(usd(ev.net_usd, ev.net_e8), true);
      post = `Margen:${fmtUsd(usd(ev.margin_lost_usd, ev.margin_lost_e8), false, 2)}`;
    } else if (t === "feeder_status") {
      det = `${ev.status || "-"}: ${ev.detail || "-"}`; dlt = "-"; post = "-";
    } else if (ev.funding_cost_usd != null || ev.funding_cost_e8 != null) {
      dlt = fmtUsd(usd(ev.funding_cost_usd, ev.funding_cost_e8), true);
    }
    return `<tr><td class="l">${esc(fmtChile(ev.ts_ns))}</td><td class="l"><b>${esc(t)}</b></td><td class="l">${esc(ev.symbol || "-")}</td><td class="l">${esc(det)}</td><td>${dlt}</td><td class="l">${esc(post)}</td></tr>`;
  }).join("") : '<tr><td colspan="6" class="l mut">Sin eventos en el baul para este filtro.</td></tr>';
}
function renderTab5(d) {
  const g = d.goal_100_to_150 || { start_usd: 100, target_usd: 150, target_pct: 50.0, arms: [] };
  byId("goalCards").innerHTML = (g.arms || []).map((a) => {
    const pct = Math.max(0, Math.min(100, Number(a.progress_pct || 0)));
    return `<div class="card"><div class="lbl">${esc(a.short || a.arm)} (${esc(a.arm)})</div><div class="val ${a.hit_150 ? "pos" : "info"}">${fmtUsd(a.current_e_mtm_usd)} <span class="badge ${a.hit_150 ? "b-ok" : "b-info"}">${a.hit_150 ? "HIT $150" : fmtNum(pct, 1) + "%"}</span></div><div class="bar-track" style="margin:10px 0 6px"><div class="bar-fill" style="width:${pct.toFixed(1)}%"></div></div><div class="sub">Peak: ${fmtUsd(a.peak_e_mtm_usd)} | Falta: ${fmtUsd(a.remaining_usd)} | ETA: ${a.eta_hours != null ? fmtNum(a.eta_hours, 1) + "h" : "-"}</div><div class="sub">1er Hit $150: ${esc(a.first_hit_150_utc || "-")}</div></div>`;
  }).join("");
  drawGoalSeriesChart(byId("goalCanvas"), g);
  const au = ST.audit || {}, cls = au.classification || d.classification || "DIAGNOSTIC_ABLATION_ONLY";
  byId("auditMeta").innerHTML = `<span class="badge b-info">${esc(cls)}</span> <span class="badge b-warn">M_cum = ${esc(au.m_cum ?? au.m_cum_ref ?? d.m_cum ?? d.m_cum_ref ?? 329)}</span> <span class="badge b-warn">t_crit = ${esc(au.t_crit ?? au.t_crit_ref ?? d.t_crit ?? d.t_crit_ref ?? 4.1705)}</span>`;
  const fh = au.feeder_health || d.feeder_health || {};
  const pc = au.post_close_summary || d.post_close_summary || {};
  const mc = au.mid_e8_coverage || d.mid_e8_coverage || {};
  if (byId("epistemicSummary")) {
    byId("epistemicSummary").innerHTML = `<div class="card"><div class="lbl">Feeder Health (WS Bybit + Binance)</div><div class="val ${Number(fh.reconnects_count || 0) > 0 ? "warn" : "pos"}">${esc(fh.last_status || "OK")} <span class="sub">(${esc(fh.events_count ?? 0)} ev)</span></div><div class="sub">last_ts_ns: ${esc(fh.last_ts_ns || 0)} (${esc(fh.last_utc || "-")})</div><div class="sub">reconnects_count: ${esc(fh.reconnects_count ?? 0)} | ${esc(fh.last_detail || "-")}</div></div>`
      + `<div class="card"><div class="lbl">Post-Close 300s Excursion</div><div class="val info">${esc(pc.completed ?? 0)} / ${esc(pc.total ?? 0)}</div><div class="sub">Hit p8 Up/Dn: ${esc(pc.hit_p8_up ?? 0)} / ${esc(pc.hit_p8_down ?? 0)} (${fmtNum(pc.hit_p8_up_pct ?? 0, 1)}%)</div><div class="sub">Avg MFE/MAE: ${fmtNum(pc.avg_post_mfe_bps ?? 0, 2, true)} / ${fmtNum(pc.avg_post_mae_bps ?? 0, 2, true)} bps</div></div>`
      + `<div class="card"><div class="lbl">Cobertura mid_e8 (${esc(mc.source || "market_1m.jsonl")})</div><div class="val ${Number(mc.coverage_pct || 0) >= 95 ? "pos" : "warn"}">${fmtNum(mc.coverage_pct ?? 0, 2)}%</div><div class="sub">Slots con mid_e8: ${esc(mc.present ?? 0)} / ${esc(mc.total ?? 0)} | Pulsos: ${esc(mc.market_1m_pulses ?? 0)} (${esc(mc.market_1m_mb ?? 0)} MB)</div><div class="sub">Simbolos con historial RAM: ${esc(mc.symbols_with_history ?? 0)}</div></div>`;
  }
  byId("vaultsGrid").innerHTML = (au.vaults_health || d.vaults_health || []).map((v) => {
    const pres = v.present ?? v.dir_exists, fm = v.files_mb || {}, hasSum = v.has_summary ?? (Number(fm.summary_json || 0) > 0);
    const trS = v.trades_bytes != null ? fmtBytes(v.trades_bytes) : `${fm.trades_jsonl ?? 0}MB (${v.trades_count ?? 0})`;
    const evS = v.events_bytes != null ? fmtBytes(v.events_bytes) : `${fm.events_jsonl ?? 0}MB (${v.events_count ?? 0})`;
    const rgS = v.regime_bytes != null ? fmtBytes(v.regime_bytes) : `${fm.regime_1m_jsonl ?? 0}MB (${v.regime_pulses ?? 0})`;
    return `<div class="card"><div class="lbl">${esc(v.short || v.arm)} &bull; ${esc(v.vault_dir || "-")}</div><div style="margin-bottom:4px"><span class="badge ${pres ? "b-ok" : "b-bad"}">${pres ? "PRESENT" : "MISSING"}</span> <span class="badge ${hasSum ? "b-ok" : "b-warn"}">${hasSum ? "SUMMARY OK" : "LIVE"}</span> <span class="badge ${(v.max_abs_drift_e8 || 0) === 0 ? "b-ok" : "b-bad"}">Drift:${v.max_abs_drift_e8 ?? 0}</span></div><div class="sub">trades:${trS} | events:${evS} | regime:${rgS}</div><div class="sub">pc:${v.post_close_count ?? 0} | qa:${v.queue_abort_count ?? 0} | sv:${v.slot_veto_count ?? 0} | ss:${v.storm_shield_vetoes ?? 0}</div></div>`;
  }).join("");
  byId("srvHealthBox").innerHTML = renderServerHealthHtml(au.server_health || d.server_health || d.health || au.health, fh);
}
async function loadKlines() {
  if (!ST.kSym) return;
  try {
    const r = await fetch(`/api/klines?symbol=${encodeURIComponent(ST.kSym)}&interval=${encodeURIComponent(ST.kIv)}&arm=${encodeURIComponent(ST.arm)}&tier=${encodeURIComponent(ST.tier)}&limit=120`, { cache: "no-store" });
    if (r.ok) { ST.klines = await r.json(); if (ST.status) renderTab2(ST.status); }
  } catch (e) {}
}
async function loadEvents() {
  try {
    let q = `tier=${encodeURIComponent(ST.tier)}&limit=100` + (ST.evType ? `&event_type=${encodeURIComponent(ST.evType)}` : "");
    const r = await fetch(`/api/vault/${encodeURIComponent(ST.arm)}/events?${q}`, { cache: "no-store" });
    if (r.ok) { const d = await r.json(); renderEventsTable(d.items || d.events || []); }
  } catch (e) {}
}
async function loadTrades() {
  try {
    if (ST.status) ST.trSym = syncSelectOpts("trSym", getUniverse(ST.status, ST.arm), "(Cualquier par)", ST.trSym);
    const res = await fetchVaultTrades(ST.arm, ST.tier, ST.trSize, ST.trOff, ST.trSym);
    if (!res) return;
    ST.trTotal = res.total;
    updatePagerUi("trRange", "trPageInfo", "btnTrPrev", "btnTrNext", ST.trOff, ST.trSize, ST.trTotal, res.items.length);
    byId("tradesBody").innerHTML = res.items.length ? res.items.map((t) => `<tr><td class="l">${esc(fmtChile(t.ts_ns))}</td><th scope="row">${esc(t.symbol)}</th><td class="l"><span class="${t.side === "Long" ? "b-long" : "b-short"}">${esc(t.side)}</span></td><td class="l">${fmtPx(t.entry_px)} &rarr; ${fmtPx(t.exit_px)}</td><td>${fmtHms(t.hold_secs)}</td><td>${fmtNum(t.fill_ratio * 100, 1)}%${t.is_stub ? '<span class="b-stub">STUB &lt;15%</span>' : ""}</td><td class="${clsNum(t.gross_usd)}">${fmtUsd(t.gross_usd, true)}</td><td>${fmtUsd(t.fee_in_usd)} / ${fmtUsd(t.fee_out_usd)}</td><td class="${clsNum(t.funding_usd)}">${fmtUsd(t.funding_usd, true)}</td><td class="${clsNum(t.net_usd)}">${fmtUsd(t.net_usd, true)} (${fmtNum(t.net_bps, 1, true)}bp)</td><td>${fmtNum(t.mfe_bps, 1)} / ${fmtNum(t.mae_bps, 1)}</td><td>${[t.mo1s, t.mo5s, t.mo15s, t.mo60s].map((x) => (x != null ? fmtNum(x, 1, true) : "-")).join(" / ")}</td><td class="l">${esc(t.exit_reason)}</td><td class="l">${esc(t.prune_rule)}</td><td class="${t.drift_e8 === 0 ? "pos" : "neg"}">${t.drift_e8}</td></tr>`).join("") : '<tr><td colspan="15" class="l mut">Sin trades cerrados para este filtro.</td></tr>';
  } catch (e) {}
}
async function loadFifo() {
  try {
    const r = await fetch(`/api/vault/${encodeURIComponent(ST.arm)}/fifo`, { cache: "no-store" });
    if (!r.ok) return;
    ST.fifo = await r.json();
    drawFifoCapacityChart(byId("fifoCanvas"), ST.fifo);
    const rows = Array.isArray(ST.fifo) ? ST.fifo : (ST.fifo.tiers || ST.fifo.tiers_capacity || ST.fifo.rows || []);
    byId("fifoBody").innerHTML = rows.length ? rows.map((x) => `<tr><th scope="row">${esc(x.tier_label || x.tier)}</th><td>${fmtUsd(x.w0_usd ?? TIER_W0[x.tier], false, 0)}</td><td>${x.trades_closed ?? 0}</td><td>${fmtNum(x.mean_fill_pct ?? (x.mean_fill_ratio != null ? x.mean_fill_ratio * 100 : 0), 1)}%</td><td>${fmtNum(x.stub_pct_lt15 ?? x.stub_fills_lt15_pct ?? 0, 1)}%</td><td class="${clsNum(x.avg_bps_tp ?? x.avg_net_bps)}">${fmtNum(x.avg_bps_tp ?? x.avg_net_bps, 2, true)}</td><td class="${clsNum(x.net_usd)}">${fmtUsd(x.net_usd, true)}</td></tr>`).join("") : '<tr><td colspan="7" class="l mut">Sin datos FIFO aun.</td></tr>';
  } catch (e) {}
}
async function loadAuditJson() {
  try { const r = await fetch("/api/audit", { cache: "no-store" }); if (r.ok) { ST.audit = await r.json(); if (ST.status) renderTab5(ST.status); } } catch (e) {}
}
function refreshTabData() {
  if (ST.status) { ({ tab1: renderTab1, tab2: renderTab2, tab3: renderTab3, tab5: renderTab5 })[ST.tab]?.(ST.status); }
  if (ST.tab === "tab2") loadKlines(); else if (ST.tab === "tab3") loadEvents();
  else if (ST.tab === "tab4") { loadTrades(); loadFifo(); } else if (ST.tab === "tab5") loadAuditJson();
}
async function refreshStatus() {
  try {
    const r = await fetch("/api/status", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    ST.status = await r.json(); ST.tier = syncTierSelect("gTier", ST.status, ST.tier); ST.arm = syncArmSelect("gArm", ST.status, ST.arm); renderTopbarCommon(ST.status); refreshTabData();
  } catch (e) { if (byId("stBadge")) { byId("stBadge").className = "badge b-bad"; byId("stBadge").textContent = "OFFLINE"; } }
}
function activateTab(tabId, focusBtn) {
  ST.tab = tabId;
  document.querySelectorAll('[role="tab"]').forEach((btn) => {
    const on = btn.dataset.tab === tabId; btn.setAttribute("aria-selected", on ? "true" : "false"); btn.tabIndex = on ? 0 : -1;
    if (on) { btn.scrollIntoView({ block: "nearest", inline: "nearest" }); if (focusBtn) btn.focus(); }
  });
  document.querySelectorAll('[role="tabpanel"]').forEach((p) => { p.hidden = p.id !== "p-" + tabId; });
  refreshTabData();
}
function pickArm(arm) { ST.arm = arm; byId("gArm").value = arm; ST.trOff = 0; ST.trSym = ""; ST.klines = null; refreshTabData(); }
function jumpCell(arm, tier) { ST.arm = arm; ST.tier = tier; byId("gArm").value = arm; byId("gTier").value = tier; ST.trOff = 0; ST.trSym = ""; ST.klines = null; refreshTabData(); }
function pickSymbol(sym) { ST.kSym = sym; byId("kSym").value = sym; ST.klines = null; loadKlines(); }
function initApp() {
  const qp = new URLSearchParams(window.location.search || "");
  const qArm = qp.get("arm"), qTier = qp.get("tier");
  if (qArm && ARMS_ORDER.includes(qArm)) { ST.arm = qArm; if (byId("gArm")) byId("gArm").value = qArm; }
  if (qTier && TIER_W0[qTier]) { ST.tier = qTier; if (byId("gTier")) byId("gTier").value = qTier; }
  onEvt("gTier", "change", (e) => { ST.tier = e.target.value; ST.trOff = 0; refreshTabData(); });
  onEvt("gArm", "change", (e) => { ST.arm = e.target.value; ST.trOff = 0; ST.trSym = ""; ST.klines = null; refreshTabData(); });
  onEvt("btnRefresh", "click", refreshStatus);
  onEvt("btnAuto", "click", (e) => { ST.auto = !ST.auto; e.currentTarget.setAttribute("aria-pressed", ST.auto ? "true" : "false"); e.currentTarget.className = ST.auto ? "btn-ok" : ""; e.currentTarget.textContent = ST.auto ? "Auto 5s: ON" : "Auto 5s: OFF"; });
  onEvt("btnAudit", "click", copyAuditText); onEvt("btnToggleAudit", "click", toggleAuditBox);
  onEvt("kSym", "change", (e) => { ST.kSym = e.target.value; ST.klines = null; loadKlines(); });
  document.querySelectorAll(".tf-btn").forEach((b) => b.addEventListener("click", () => {
    ST.kIv = b.dataset.iv; ST.klines = null;
    document.querySelectorAll(".tf-btn").forEach((x) => x.setAttribute("aria-pressed", x === b ? "true" : "false")); loadKlines();
  }));
  onEvt("evType", "change", (e) => { ST.evType = e.target.value; loadEvents(); });
  onEvt("trSym", "change", (e) => { ST.trSym = e.target.value; ST.trOff = 0; loadTrades(); });
  onEvt("trSize", "change", (e) => { ST.trSize = Number(e.target.value || 50); ST.trOff = 0; loadTrades(); });
  onEvt("btnTrPrev", "click", () => { ST.trOff = Math.max(0, ST.trOff - ST.trSize); loadTrades(); });
  onEvt("btnTrNext", "click", () => { if (ST.trOff + ST.trSize < ST.trTotal) { ST.trOff += ST.trSize; loadTrades(); } });
  const tabs = [...document.querySelectorAll('[role="tab"]')];
  tabs.forEach((btn, i) => {
    btn.addEventListener("click", () => activateTab(btn.dataset.tab, false));
    btn.addEventListener("keydown", (e) => {
      const k = e.key, ni = k === "ArrowRight" ? (i + 1) % tabs.length : k === "ArrowLeft" ? (i - 1 + tabs.length) % tabs.length : k === "Home" ? 0 : k === "End" ? tabs.length - 1 : -1;
      if (ni >= 0) { e.preventDefault(); activateTab(tabs[ni].dataset.tab, true); }
    });
  });
  window.addEventListener("resize", () => {
    if (ST.tab === "tab2" && ST.status) renderTab2(ST.status);
    else if (ST.tab === "tab4" && ST.fifo) drawFifoCapacityChart(byId("fifoCanvas"), ST.fifo);
    else if (ST.tab === "tab5" && ST.status) drawGoalSeriesChart(byId("goalCanvas"), ST.status.goal_100_to_150);
  });
  refreshStatus(); setInterval(() => { if (ST.auto) refreshStatus(); }, 5000);
}
initApp();
"""

LEGACY_JS: str = r"""
const LEG = { arm: "M1CycleV1", tier: "Tier100", sym: "", reason: "", size: 100, off: 0, total: 0, status: null };
function renderLegacyStatus(d) {
  LEG.status = d; LEG.tier = syncTierSelect("fTier", d, LEG.tier); LEG.arm = syncArmSelect("fArm", d, LEG.arm); renderTopbarCommon(d);
  const rawP = (d.portfolios || []).find((x) => x.arm === LEG.arm && x.tier === LEG.tier), p = rawP ? normPort(rawP) : null;
  const wOpUsd = p ? p.w_op_usd : (TIER_W0[LEG.tier] || 100);
  const open = (d.open_positions || []).filter((x) => x.arm === LEG.arm && x.tier === LEG.tier && (!LEG.sym || x.symbol === LEG.sym)).map((x) => normPos(x, wOpUsd));
  if (p) {
    const vlSub = p.cycle_variant ? `Ciclo ${esc(p.cycle_variant)}: ${esc(p.cycle_state)} (${p.cycles_completed} flushes)` : `Fase: ${esc(p.treasury_phase || "Payback")}`;
    const uvn = upnlVsNetInfo(p);
    const cards = [
      ["OpWallet", fmtUsd(p.op_wallet_usd), "", `W_op: ${fmtUsd(p.w_op_usd)}`],
      ["VaultLocked", fmtUsd(p.vault_locked_usd), "info", vlSub],
      ["E_total_MTM", fmtUsd(p.e_total_mtm_usd), clsNum(p.e_mtm_pct_w0), `${fmtNum(p.e_mtm_pct_w0, 2, true)}% vs W_0`],
      ["uPnL ($ / % Cap)", fmtUsd(p.upnl_usd, true), clsNum(p.upnl_usd), `${fmtNum(p.upnl_pct_cap, 2, true)}% Cap | Slots: ${p.active_slots || open.length}/${MAX_TOTAL_SLOTS}`],
      ["Neto Realizado", fmtUsd(p.realized_net_usd, true), clsNum(p.realized_net_usd), `Fees: ${fmtUsd(p.fees_usd)} | Fund: ${fmtUsd(p.funding_usd, true)}`],
      ["uPnL / Neto", esc(uvn.txt), uvn.cls, esc(uvn.sub)],
      ["Trades / WR / Liq", `${p.trades_closed ?? 0} (${fmtNum(p.win_rate_pct, 1)}%)`, p.liquidations > 0 ? "neg" : "pos", `Liq: ${p.liquidations} | Drift: ${p.max_abs_drift_e8 ?? 0}`],
    ];
    byId("legKpis").innerHTML = cards.map(([l, v, c, s]) => `<div class="card"><div class="lbl">${l}</div><div class="val ${c}">${v}</div><div class="sub">${s}</div></div>`).join("");
  } else byId("legKpis").innerHTML = '<div class="card"><div class="lbl">Estado</div><div class="val mut">Esperando datos</div></div>';
  byId("openCnt").textContent = `${open.length}/${MAX_TOTAL_SLOTS}`;
  byId("openBody").innerHTML = renderOpenRows(open, "", "", false);
}
async function refreshLegacyStatus() {
  try { const r = await fetch("/api/status", { cache: "no-store" }); if (r.ok) renderLegacyStatus(await r.json()); } catch (e) {}
}
async function refreshLegacyTrades() {
  try {
    if (LEG.status) LEG.sym = syncSelectOpts("fSym", getUniverse(LEG.status, LEG.arm), "(Cualquier par)", LEG.sym);
    const res = await fetchVaultTrades(LEG.arm, LEG.tier, LEG.size, LEG.off, LEG.sym);
    if (!res) return;
    LEG.reason = syncSelectOpts("fReason", [...new Set(res.items.map((t) => t.exit_reason).filter(Boolean))].sort(), "(Cualquier razon)", LEG.reason);
    const items = LEG.reason ? res.items.filter((t) => t.exit_reason === LEG.reason) : res.items;
    LEG.total = res.total;
    updatePagerUi("trRange", "pgInfo", "btnPrev", "btnNext", LEG.off, LEG.size, LEG.total, items.length);
    byId("trBody").innerHTML = items.length ? items.map((t) => `<tr><td class="l">${esc(fmtChile(t.ts_ns))}</td><th scope="row">${esc(t.symbol)}</th><td class="l"><span class="${t.side === "Long" ? "b-long" : "b-short"}">${esc(t.side)}</span></td><td class="l">${fmtPx(t.entry_px)} &rarr; ${fmtPx(t.exit_px)}</td><td>${fmtNum(t.fill_ratio * 100, 1)}%${t.is_stub ? '<span class="b-stub">STUB &lt;15%</span>' : ""}</td><td class="${clsNum(t.gross_usd)}">${fmtUsd(t.gross_usd, true)}</td><td>${fmtUsd(t.fee_in_usd + t.fee_out_usd)}</td><td class="${clsNum(t.net_bps)}">${fmtNum(t.net_bps, 2, true)}</td><td class="${clsNum(t.net_usd)}">${fmtUsd(t.net_usd, true)}</td><td>${fmtHms(t.hold_secs)}</td><td class="l">${esc(t.exit_reason)}</td><td class="l">${esc(t.prune_rule)}</td></tr>`).join("") : '<tr><td colspan="12" class="l mut">Sin trades cerrados para este filtro.</td></tr>';
  } catch (e) {}
}
function initLegacy() {
  const onChg = () => { LEG.off = 0; if (LEG.status) renderLegacyStatus(LEG.status); refreshLegacyTrades(); };
  onEvt("fArm", "change", (e) => { LEG.arm = e.target.value; LEG.sym = ""; LEG.reason = ""; onChg(); });
  onEvt("fTier", "change", (e) => { LEG.tier = e.target.value; LEG.reason = ""; onChg(); });
  onEvt("fSym", "change", (e) => { LEG.sym = e.target.value; onChg(); });
  onEvt("fReason", "change", (e) => { LEG.reason = e.target.value; onChg(); });
  onEvt("fSize", "change", (e) => { LEG.size = Number(e.target.value || 100); onChg(); });
  onEvt("btnRefresh", "click", () => { refreshLegacyStatus(); refreshLegacyTrades(); });
  onEvt("btnAudit", "click", copyAuditText); onEvt("btnToggleAudit", "click", toggleAuditBox);
  onEvt("btnPrev", "click", () => { LEG.off = Math.max(0, LEG.off - LEG.size); refreshLegacyTrades(); });
  onEvt("btnNext", "click", () => { if (LEG.off + LEG.size < LEG.total) { LEG.off += LEG.size; refreshLegacyTrades(); } });
  refreshLegacyStatus(); refreshLegacyTrades();
  setInterval(refreshLegacyStatus, 5000); setInterval(refreshLegacyTrades, 10000);
}
initLegacy();
"""
