"""Pure offline HTML5 <canvas> chart engine for V4.2 OHLC, FIFO capacity, and $100->$150 curves."""

from __future__ import annotations

CHARTS_JS: str = r"""
const ARM_COLORS = {
  M1Ref: "#38bdf8",
  M1CycleV1: "#f59e0b",
  M1CycleV2: "#10b981",
  M1FortressV3: "#eab308",
  M3Ref: "#94a3b8",
  M3CycleV1: "#60a5fa",
  M3CycleV2: "#22d3ee",
  M4Ref: "#a78bfa",
  M4CycleV1: "#f472b6",
  M4CycleV2: "#2dd4bf",
  M4FortressV3: "#fb7185",
};
function prepCanvas(canvas) {
  if (!canvas) return null;
  const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
  const rect = canvas.getBoundingClientRect();
  const w = Math.max(300, Math.floor(rect.width || canvas.clientWidth || 720));
  const h = Math.max(200, Math.floor(rect.height || canvas.clientHeight || 340));
  const tw = Math.round(w * dpr), th = Math.round(h * dpr);
  if (canvas.width !== tw || canvas.height !== th) { canvas.width = tw; canvas.height = th; }
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.fillStyle = "#070b12";
  ctx.fillRect(0, 0, w, h);
  ctx.font = "11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";
  return { ctx, w, h };
}
function fmtChartPx(v) {
  const n = Number(v);
  if (!isFinite(n)) return "-";
  const a = Math.abs(n);
  if (a >= 1000) return n.toFixed(2);
  if (a >= 10) return n.toFixed(3);
  if (a >= 1) return n.toFixed(4);
  if (a >= 0.05) return n.toFixed(5);
  return n.toFixed(6);
}
function fmtChartTs(ms) {
  if (!ms || !isFinite(ms)) return "-";
  try {
    return new Intl.DateTimeFormat("es-CL", {
      timeZone: "America/Santiago", month: "2-digit", day: "2-digit",
      hour: "2-digit", minute: "2-digit", hour12: false,
    }).format(new Date(ms));
  } catch (e) { return new Date(ms).toISOString().slice(5, 16).replace("T", " "); }
}
function drawEmptyMsg(ctx, w, h, msg) {
  ctx.fillStyle = "#94a3b8";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(msg, w / 2, h / 2);
}
function drawTag(ctx, x, y, text, bg, fg) {
  const tw = ctx.measureText(text).width + 10;
  ctx.fillStyle = bg;
  ctx.fillRect(x, y - 9, tw, 18);
  ctx.fillStyle = fg || "#070b12";
  ctx.textAlign = "left";
  ctx.textBaseline = "middle";
  ctx.fillText(text, x + 5, y);
}
function normCandle(c) {
  const rawT = c.ts_ms ?? (c.ts_ns != null ? Number(c.ts_ns) / 1e6 : null) ?? c.t ?? c.time;
  let tsMs = Number(rawT || 0);
  if (tsMs > 0 && tsMs < 1e11) tsMs *= 1000;
  if (!tsMs && c.utc) tsMs = Date.parse(c.utc) || 0;
  const o = Number(c.open ?? c.o ?? 0);
  const h = Number(c.high ?? c.h ?? o);
  const l = Number(c.low ?? c.l ?? o);
  const cl = Number(c.close ?? c.c ?? o);
  const v = Number(c.volume ?? c.v ?? 0);
  return { tsMs, o, h, l, c: cl, v };
}
function bindOhlcHover(canvas) {
  if (canvas._ohlcBound) return;
  canvas._ohlcBound = true;
  canvas.addEventListener("mousemove", (ev) => {
    const r = canvas.getBoundingClientRect();
    canvas._ohlcHover = { x: ev.clientX - r.left, y: ev.clientY - r.top };
    if (canvas._ohlcArgs) drawOhlcChart(canvas, canvas._ohlcArgs.payload, canvas._ohlcArgs.pos);
  });
  canvas.addEventListener("mouseleave", () => {
    canvas._ohlcHover = null;
    if (canvas._ohlcArgs) drawOhlcChart(canvas, canvas._ohlcArgs.payload, canvas._ohlcArgs.pos);
  });
}
function drawOhlcChart(canvas, payload, pos) {
  const prep = prepCanvas(canvas);
  if (!prep) return;
  bindOhlcHover(canvas);
  canvas._ohlcArgs = { payload, pos };
  const { ctx, w, h } = prep;
  const raw = (payload && (payload.candles || payload.bars || payload.klines)) || [];
  let candles = raw.map(normCandle).filter((c) => c.h > 0 && c.l > 0);
  if (!candles.length && payload && Array.isArray(payload.price_points) && payload.price_points.length) {
    const bins = new Map();
    for (const pt of payload.price_points) {
      const ts = Number(pt[0] || 0), px = Number(pt[1] || 0);
      if (!ts || !px) continue;
      const b = Math.floor(ts / 60000) * 60000, cur = bins.get(b);
      if (!cur) bins.set(b, { tsMs: b, o: px, h: px, l: px, c: px, v: 1 });
      else { cur.h = Math.max(cur.h, px); cur.l = Math.min(cur.l, px); cur.c = px; cur.v += 1; }
    }
    candles = [...bins.values()].sort((a, b) => a.tsMs - b.tsMs);
  }
  if (!candles.length) {
    drawEmptyMsg(ctx, w, h, "Sin velas OHLC disponibles para este par.");
    return;
  }
  const pad = { l: 12, r: 82, t: 22, b: 26 };
  const pw = Math.max(80, w - pad.l - pad.r);
  const ph = Math.max(80, h - pad.t - pad.b);
  let pMin = Infinity, pMax = -Infinity, vMax = 0;
  for (const c of candles) {
    if (c.l < pMin) pMin = c.l;
    if (c.h > pMax) pMax = c.h;
    if (c.v > vMax) vMax = c.v;
  }
  const span0 = Math.max(pMax - pMin, pMin * 0.001, 1e-8);
  const mid0 = (pMin + pMax) / 2;
  if (pos) {
    for (const k of ["entry_px", "tp_px", "sl_px"]) {
      const val = Number(pos[k]);
      if (val > 0 && Math.abs(val - mid0) <= span0 * 6) {
        pMin = Math.min(pMin, val); pMax = Math.max(pMax, val);
      }
    }
    const liq = Number(pos.liq_px);
    if (liq > 0 && Math.abs(liq - mid0) <= span0 * 4) {
      pMin = Math.min(pMin, liq); pMax = Math.max(pMax, liq);
    }
  }
  const padY = Math.max((pMax - pMin) * 0.1, pMin * 0.0005);
  pMin -= padY; pMax += padY;
  const yOf = (p) => pad.t + (1 - (p - pMin) / Math.max(pMax - pMin, 1e-12)) * ph;
  const step = pw / candles.length;
  const bw = Math.max(2, Math.min(14, step * 0.68));
  const xOf = (i) => pad.l + (i + 0.5) * step;

  ctx.strokeStyle = "#162032";
  ctx.lineWidth = 1;
  for (let i = 0; i <= 4; i++) {
    const pv = pMin + ((pMax - pMin) * i) / 4;
    const yy = Math.round(yOf(pv)) + 0.5;
    ctx.beginPath(); ctx.moveTo(pad.l, yy); ctx.lineTo(w - pad.r, yy); ctx.stroke();
    ctx.fillStyle = "#94a3b8"; ctx.textAlign = "left"; ctx.textBaseline = "middle";
    ctx.fillText(fmtChartPx(pv), w - pad.r + 6, yy);
  }
  const xTicks = Math.min(6, candles.length);
  for (let k = 0; k < xTicks; k++) {
    const idx = Math.min(candles.length - 1, Math.floor((k * (candles.length - 1)) / Math.max(1, xTicks - 1)));
    const xx = xOf(idx);
    ctx.strokeStyle = "#111927";
    ctx.beginPath(); ctx.moveTo(xx, pad.t); ctx.lineTo(xx, pad.t + ph); ctx.stroke();
    ctx.fillStyle = "#64748b"; ctx.textAlign = "center"; ctx.textBaseline = "top";
    ctx.fillText(fmtChartTs(candles[idx].tsMs), xx, pad.t + ph + 6);
  }
  if (vMax > 0) {
    const vh = ph * 0.16;
    for (let i = 0; i < candles.length; i++) {
      const c = candles[i];
      const bh = (c.v / vMax) * vh;
      ctx.fillStyle = c.c >= c.o ? "rgba(16,185,129,0.16)" : "rgba(239,68,68,0.16)";
      ctx.fillRect(xOf(i) - bw / 2, pad.t + ph - bh, bw, bh);
    }
  }
  for (let i = 0; i < candles.length; i++) {
    const c = candles[i], xx = xOf(i);
    const col = c.c >= c.o ? "#10b981" : "#ef4444";
    ctx.strokeStyle = col; ctx.fillStyle = col; ctx.lineWidth = 1.2;
    ctx.beginPath(); ctx.moveTo(xx, yOf(c.h)); ctx.lineTo(xx, yOf(c.l)); ctx.stroke();
    const yo = yOf(c.o), yc = yOf(c.c);
    const top = Math.min(yo, yc), bh = Math.max(1.5, Math.abs(yc - yo));
    ctx.fillRect(xx - bw / 2, top, bw, bh);
  }
  if (pos) {
    const lines = [
      ["ENTRY", Number(pos.entry_px), "#38bdf8"],
      ["TP", Number(pos.tp_px), "#10b981"],
      ["SL", Number(pos.sl_px), "#f59e0b"],
      ["LIQ 5x", Number(pos.liq_px), "#ef4444"],
    ];
    for (const [lbl, val, col] of lines) {
      if (!val || !isFinite(val)) continue;
      let yy = yOf(val), suffix = "";
      if (yy < pad.t) { yy = pad.t + 9; suffix = " (arriba)"; }
      else if (yy > pad.t + ph) { yy = pad.t + ph - 9; suffix = " (abajo)"; }
      ctx.save();
      ctx.strokeStyle = col; ctx.lineWidth = 1.3; ctx.setLineDash([5, 4]);
      ctx.beginPath(); ctx.moveTo(pad.l, yy); ctx.lineTo(w - pad.r, yy); ctx.stroke();
      ctx.restore();
      drawTag(ctx, pad.l + 4, yy, lbl + " " + fmtChartPx(val) + suffix, col, "#f8fafc");
      drawTag(ctx, w - pad.r + 3, yy, fmtChartPx(val), col, "#f8fafc");
    }
  }
  const rawMarks = (payload && (payload.trade_markers || payload.markers)) || [];
  const markers = [];
  for (const m of rawMarks) {
    if (m.entry_ts_ms || m.exit_ts_ms) {
      if (m.entry_ts_ms) markers.push({ tsMs: Number(m.entry_ts_ms), px: Number(m.entry_px || 0), isBuy: true });
      if (m.exit_ts_ms) markers.push({ tsMs: Number(m.exit_ts_ms), px: Number(m.exit_px || 0), isBuy: false });
    } else {
      const mTs = Number(m.ts_ms ?? (m.ts_ns != null ? Number(m.ts_ns) / 1e6 : 0));
      const kind = String(m.kind || m.type || "").toLowerCase();
      const isExit = kind.includes("exit") || kind.includes("close") || kind.includes("tp") || kind.includes("sl") || kind.includes("liq");
      const isBuy = isExit ? false : (kind.includes("entry") || kind.includes("open") || String(m.side || "").toLowerCase() === "long");
      if (mTs) markers.push({ tsMs: mTs, px: Number(m.price ?? m.px ?? 0), isBuy });
    }
  }
  for (const m of markers) {
    let bestI = 0, bestD = Infinity;
    for (let i = 0; i < candles.length; i++) {
      const d = Math.abs(candles[i].tsMs - m.tsMs);
      if (d < bestD) { bestD = d; bestI = i; }
    }
    const px = m.px > 0 ? m.px : candles[bestI].c;
    const yy = Math.max(pad.t + 10, Math.min(pad.t + ph - 10, yOf(px)));
    ctx.fillStyle = m.isBuy ? "#38bdf8" : "#f59e0b";
    ctx.textAlign = "center"; ctx.textBaseline = "middle";
    ctx.fillText(m.isBuy ? "\u25b2" : "\u25bc", xOf(bestI), yy);
  }
  const hov = canvas._ohlcHover;
  if (hov && hov.x >= pad.l && hov.x <= w - pad.r && hov.y >= pad.t && hov.y <= pad.t + ph) {
    const idx = Math.max(0, Math.min(candles.length - 1, Math.floor((hov.x - pad.l) / step)));
    const c = candles[idx], cx = xOf(idx);
    ctx.save();
    ctx.strokeStyle = "rgba(226,232,240,0.45)"; ctx.setLineDash([3, 3]);
    ctx.beginPath(); ctx.moveTo(cx, pad.t); ctx.lineTo(cx, pad.t + ph); ctx.stroke();
    ctx.beginPath(); ctx.moveTo(pad.l, hov.y); ctx.lineTo(w - pad.r, hov.y); ctx.stroke();
    ctx.restore();
    const hp = pMax - ((hov.y - pad.t) / ph) * (pMax - pMin);
    drawTag(ctx, w - pad.r + 2, hov.y, fmtChartPx(hp), "#334155", "#f8fafc");
    const chg = c.o > 0 ? ((c.c - c.o) / c.o) * 100 : 0;
    const tip = `${fmtChartTs(c.tsMs)} | O:${fmtChartPx(c.o)} H:${fmtChartPx(c.h)} L:${fmtChartPx(c.l)} C:${fmtChartPx(c.c)} (${chg >= 0 ? "+" : ""}${chg.toFixed(2)}%) V:${c.v.toFixed(1)}`;
    drawTag(ctx, pad.l + 4, pad.t + 10, tip, "rgba(15,23,42,0.92)", "#e2e8f0");
  }
}
function drawFifoCapacityChart(canvas, fifoData) {
  const prep = prepCanvas(canvas);
  if (!prep) return;
  const { ctx, w, h } = prep;
  const raw = Array.isArray(fifoData) ? fifoData : (fifoData && (fifoData.tiers || fifoData.tiers_capacity || fifoData.rows || fifoData.items)) || [];
  const order = ["Tier100", "Tier200", "Tier1000", "Tier2000"];
  const rows = [...raw].sort((a, b) => order.indexOf(a.tier) - order.indexOf(b.tier));
  if (!rows.length) {
    drawEmptyMsg(ctx, w, h, "Sin metricas de capacidad FIFO para este brazo.");
    return;
  }
  const pad = { l: 46, r: 54, t: 30, b: 44 };
  const pw = Math.max(100, w - pad.l - pad.r), ph = Math.max(80, h - pad.t - pad.b);
  const bpsVals = rows.map((r) => Number(r.avg_bps_tp ?? r.avg_net_bps ?? 0));
  const bMin = Math.min(0, ...bpsVals), bMax = Math.max(10, ...bpsVals) * 1.15;
  const yPct = (p) => pad.t + (1 - Math.max(0, Math.min(100, p)) / 100) * ph;
  const yBps = (b) => pad.t + (1 - (b - bMin) / Math.max(bMax - bMin, 1)) * ph;

  ctx.strokeStyle = "#162032";
  for (let p = 0; p <= 100; p += 25) {
    const yy = Math.round(yPct(p)) + 0.5;
    ctx.beginPath(); ctx.moveTo(pad.l, yy); ctx.lineTo(w - pad.r, yy); ctx.stroke();
    ctx.fillStyle = "#94a3b8"; ctx.textAlign = "right"; ctx.textBaseline = "middle";
    ctx.fillText(p + "%", pad.l - 6, yy);
  }
  const grpW = pw / rows.length, bw = Math.min(28, grpW * 0.28);
  const pts = [];
  rows.forEach((r, i) => {
    const cx = pad.l + (i + 0.5) * grpW;
    const fillPct = Number(r.mean_fill_pct ?? (r.mean_fill_ratio != null ? r.mean_fill_ratio * 100 : 0));
    const stubPct = Number(r.stub_pct_lt15 ?? r.stub_fills_lt15_pct ?? 0);
    const bps = Number(r.avg_bps_tp ?? r.avg_net_bps ?? 0);
    const yF = yPct(fillPct), yS = yPct(stubPct);
    ctx.fillStyle = "#38bdf8"; ctx.fillRect(cx - bw - 2, yF, bw, pad.t + ph - yF);
    ctx.fillStyle = "#f59e0b"; ctx.fillRect(cx + 2, yS, bw, pad.t + ph - yS);
    ctx.fillStyle = "#bae6fd"; ctx.textAlign = "center"; ctx.textBaseline = "bottom";
    ctx.fillText(fillPct.toFixed(1) + "%", cx - bw / 2 - 2, yF - 2);
    ctx.fillStyle = "#fde68a";
    ctx.fillText(stubPct.toFixed(1) + "%", cx + bw / 2 + 2, yS - 2);
    ctx.fillStyle = "#cbd5e1"; ctx.textBaseline = "top";
    ctx.fillText(String(r.tier_label || r.tier || "-"), cx, pad.t + ph + 6);
    ctx.fillStyle = Number(r.net_usd || 0) >= 0 ? "#10b981" : "#ef4444";
    ctx.fillText((Number(r.net_usd || 0) >= 0 ? "+$" : "-$") + Math.abs(Number(r.net_usd || 0)).toFixed(2) + " (" + (r.trades_closed || 0) + ")", cx, pad.t + ph + 21);
    pts.push({ x: cx, y: yBps(bps), bps });
  });
  ctx.strokeStyle = "#10b981"; ctx.lineWidth = 2;
  ctx.beginPath();
  pts.forEach((p, idx) => (idx === 0 ? ctx.moveTo(p.x, p.y) : ctx.lineTo(p.x, p.y)));
  ctx.stroke();
  for (const p of pts) {
    ctx.fillStyle = "#10b981"; ctx.beginPath(); ctx.arc(p.x, p.y, 4, 0, Math.PI * 2); ctx.fill();
    ctx.fillStyle = "#6ee7b7"; ctx.textAlign = "center"; ctx.textBaseline = "bottom";
    ctx.fillText((p.bps >= 0 ? "+" : "") + p.bps.toFixed(1) + "bp", p.x, p.y - 6);
  }
  ctx.fillStyle = "#6ee7b7"; ctx.textAlign = "left"; ctx.textBaseline = "middle";
  ctx.fillText("bps", w - pad.r + 8, pad.t + 6);
  drawTag(ctx, pad.l, 12, "Fill %", "#0c4a6e", "#7dd3fc");
  drawTag(ctx, pad.l + 68, 12, "Stub <15% %", "#78350f", "#fde68a");
  drawTag(ctx, pad.l + 168, 12, "Avg TP bps", "#064e3b", "#6ee7b7");
}
function drawGoalSeriesChart(canvas, goalData) {
  const prep = prepCanvas(canvas);
  if (!prep) return;
  const { ctx, w, h } = prep;
  const arms = (goalData && goalData.arms) || [];
  if (!arms.length) {
    drawEmptyMsg(ctx, w, h, "Sin serie temporal $100 -> $150 disponible aun.");
    return;
  }
  const startUsd = Number(goalData.start_usd || 100.0), targetUsd = Number(goalData.target_usd || 150.0);
  let yMin = startUsd * 0.96, yMax = targetUsd * 1.04, maxPts = 1;
  const seriesList = arms.map((a) => {
    const pts = (a.mtm_series && a.mtm_series.length)
      ? a.mtm_series.map((p) => ({ ts: Number(p.ts_ns ?? (p.ts_s != null ? p.ts_s * 1e9 : 0)), utc: p.utc || "", v: Number(p.e_mtm_usd ?? a.current_e_mtm_usd ?? startUsd) }))
      : [{ ts: 0, utc: "actual", v: Number(a.current_e_mtm_usd ?? startUsd) }];
    for (const p of pts) { yMin = Math.min(yMin, p.v); yMax = Math.max(yMax, p.v); }
    maxPts = Math.max(maxPts, pts.length);
    return { arm: a.arm, short: a.short || a.arm.slice(0, 2), pts, cur: Number(a.current_e_mtm_usd ?? startUsd) };
  });
  const pad = { l: 58, r: 84, t: seriesList.length > 8 ? 68 : (seriesList.length > 5 ? 50 : 32), b: 26 };
  const pw = Math.max(100, w - pad.l - pad.r), ph = Math.max(80, h - pad.t - pad.b);
  const yOf = (v) => pad.t + (1 - (v - yMin) / Math.max(yMax - yMin, 1)) * ph;

  ctx.strokeStyle = "#162032";
  for (let i = 0; i <= 4; i++) {
    const v = yMin + ((yMax - yMin) * i) / 4, yy = Math.round(yOf(v)) + 0.5;
    ctx.beginPath(); ctx.moveTo(pad.l, yy); ctx.lineTo(w - pad.r, yy); ctx.stroke();
    ctx.fillStyle = "#94a3b8"; ctx.textAlign = "right"; ctx.textBaseline = "middle";
    ctx.fillText("$" + v.toFixed(2), pad.l - 6, yy);
  }
  const drawRef = (val, col, lbl) => {
    const yy = yOf(val);
    ctx.save(); ctx.strokeStyle = col; ctx.lineWidth = 1.4; ctx.setLineDash([6, 4]);
    ctx.beginPath(); ctx.moveTo(pad.l, yy); ctx.lineTo(w - pad.r, yy); ctx.stroke();
    ctx.restore();
    drawTag(ctx, w - pad.r + 4, yy, lbl, col, "#f8fafc");
  };
  drawRef(startUsd, "#475569", "$100.00");
  drawRef(targetUsd, "#10b981", "$150 (+50.0%)");

  let lx = pad.l, ly = 12;
  const colsPerRow = Math.min(5, Math.max(2, Math.ceil(seriesList.length / 2)));
  const tagStep = Math.max(94, Math.min(132, Math.floor((w - pad.l - 12) / colsPerRow)));
  seriesList.forEach((s, si) => {
    const col = ARM_COLORS[s.arm] || "#38bdf8";
    ctx.strokeStyle = col; ctx.lineWidth = 2; ctx.beginPath();
    s.pts.forEach((p, i) => {
      const xx = s.pts.length === 1 ? pad.l + pw * 0.5 : pad.l + (i / (s.pts.length - 1)) * pw;
      const yy = yOf(p.v);
      if (i === 0) ctx.moveTo(xx, yy); else ctx.lineTo(xx, yy);
    });
    ctx.stroke();
    const last = s.pts[s.pts.length - 1];
    const ex = s.pts.length === 1 ? pad.l + pw * 0.5 : w - pad.r;
    const ey = yOf(last.v);
    ctx.fillStyle = col; ctx.beginPath(); ctx.arc(ex, ey, 3.8, 0, Math.PI * 2); ctx.fill();
    if (lx + tagStep > w - 8) { lx = pad.l; ly += 20; }
    drawTag(ctx, lx, ly, `${s.short}: $${s.cur.toFixed(2)}`, col, "#070b12");
    lx += tagStep;
    if (si === 0 && s.pts.length > 1) {
      const stepIdx = [0, Math.floor((s.pts.length - 1) / 2), s.pts.length - 1];
      ctx.fillStyle = "#64748b"; ctx.textAlign = "center"; ctx.textBaseline = "top";
      stepIdx.forEach((k) => {
        const xx = pad.l + (k / (s.pts.length - 1)) * pw;
        ctx.fillText(String(s.pts[k].utc || "").slice(5, 16) || "-", xx, pad.t + ph + 6);
      });
    }
  });
}
"""
