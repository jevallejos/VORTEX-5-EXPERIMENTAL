"""CSS design tokens and layout styles for the V4.2 5-tab Cycle-Flush & Fortress V3 and legacy UIs."""

from __future__ import annotations

COMMON_CSS: str = r"""
:root {
  color-scheme: dark;
  --bg: #060b16; --bg2: #0a1120; --card: #0c1425; --card2: #080f1e;
  --bd: rgba(148, 163, 184, 0.16); --bd2: rgba(148, 163, 184, 0.28);
  --shadow: 0 6px 20px rgba(2, 6, 23, 0.45);
  --txt: #e8eef8; --mut: #94a3b8;
  --acc: #38bdf8; --ok: #34d399; --warn: #fbbf24; --bad: #f87171; --purp: #c084fc;
  --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace;
  scrollbar-color: #475569 #080f1e;
}
*, *::before, *::after { box-sizing: inherit; }
html { box-sizing: border-box; font-size: 13px; }
body { margin: 0; padding: 12px 16px 26px; background: var(--bg); color: var(--txt); font-family: var(--mono); line-height: 1.45; }
:where(a, button, select, input, [tabindex="0"]):focus-visible { outline: 2px solid var(--acc); outline-offset: 2px; }
.skip-link { position: absolute; left: -9999px; top: 6px; background: #0284c7; color: #f8fafc; padding: 6px 10px; border-radius: 6px; z-index: 50; text-decoration: none; }
.skip-link:focus { left: 10px; }
.topbar {
  display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 10px;
  background: linear-gradient(180deg, rgba(15, 25, 45, 0.96), rgba(12, 20, 37, 0.96));
  border: 1px solid var(--bd); border-radius: 10px; box-shadow: var(--shadow); padding: 11px 14px; margin-bottom: 10px;
}
.brand h1 { margin: 0; font-size: 15px; color: var(--acc); letter-spacing: 0.3px; }
.meta-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-top: 4px; font-size: 11px; color: var(--mut); }
.controls { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.ctrl-lbl { display: inline-flex; align-items: center; gap: 5px; font-size: 11.5px; color: var(--mut); }
select, input[type="text"] {
  background: #070d1a; color: var(--txt); border: 1px solid var(--bd2); border-radius: 6px;
  padding: 5px 8px; min-block-size: 30px; font-family: inherit; font-size: 12px;
}
a.btn, button {
  background: #172338; color: var(--txt); border: 1px solid var(--bd2); border-radius: 6px;
  padding: 5px 11px; min-block-size: 30px; cursor: pointer; font-family: inherit; font-size: 11.5px;
  text-decoration: none; display: inline-flex; align-items: center; gap: 5px; white-space: nowrap;
}
a.btn:hover, button:hover:not(:disabled) { background: #263652; }
button:disabled { opacity: 0.45; cursor: not-allowed; }
.btn-primary { background: #0369a1; border-color: #0284c7; color: #f0f9ff; font-weight: 700; }
.btn-primary:hover:not(:disabled) { background: #0284c7; }
.btn-ok { background: #065f46; border-color: #10b981; color: #ecfdf5; font-weight: 700; }
.btn-alt { background: #312e81; border-color: #4f46e5; color: #eef2ff; font-weight: 700; }
.btn-alt:hover:not(:disabled) { background: #3730a3; }
.btn-matrix { background: linear-gradient(90deg, #0369a1, #0f766e); border-color: #38bdf8; color: #f0f9ff; font-weight: 800; }
.btn-matrix:hover:not(:disabled) { filter: brightness(1.12); }
.matrix-cta { border-color: rgba(56, 189, 248, 0.35); background: linear-gradient(90deg, rgba(14, 165, 233, 0.08), rgba(16, 185, 129, 0.06)); }
.tf-group { display: inline-flex; gap: 4px; }
.tf-btn[aria-pressed="true"] { background: #0369a1; border-color: var(--acc); color: #f8fafc; font-weight: 700; }
.badge { display: inline-flex; align-items: center; padding: 2px 8px; border-radius: 999px; font-size: 10.5px; font-weight: 700; white-space: nowrap; }
.b-ok { background: #064e3b; color: #6ee7b7; border: 1px solid rgba(52, 211, 153, 0.35); }
.b-warn { background: #78350f; color: #fde68a; border: 1px solid rgba(251, 191, 36, 0.35); }
.b-bad { background: #7f1d1d; color: #fecaca; border: 1px solid rgba(248, 113, 113, 0.4); }
.b-info { background: #0c4a6e; color: #7dd3fc; border: 1px solid rgba(56, 189, 248, 0.35); }
.b-cyc { background: #312e81; color: #c4b5fd; border: 1px solid rgba(167, 139, 250, 0.4); }
.b-v1 { background: #312e81; color: #c4b5fd; border: 1px solid rgba(167, 139, 250, 0.45); }
.b-v2 { background: #134e4a; color: #5eead4; border: 1px solid rgba(45, 212, 191, 0.4); }
.b-f3 { background: #78350f; color: #fde68a; border: 1px solid rgba(251, 191, 36, 0.55); }
.b-univ { background: #111c33; color: #cbd5e1; border: 1px solid rgba(148, 163, 184, 0.26); }
.b-lock { background: #1e293b; color: #cbd5e1; border: 1px solid rgba(148, 163, 184, 0.35); }
.hm-tag { padding: 1px 6px; font-size: 9.5px; }
.b-long { background: #064e3b; color: #6ee7b7; padding: 1px 6px; border-radius: 4px; font-size: 10.5px; font-weight: 700; }
.b-short { background: #7f1d1d; color: #fecaca; padding: 1px 6px; border-radius: 4px; font-size: 10.5px; font-weight: 700; }
.b-stub { background: #78350f; color: #fde68a; padding: 1px 5px; border-radius: 4px; font-size: 10px; font-weight: 700; margin-left: 4px; }
.time-panel {
  background: var(--card); border: 1px solid var(--bd); border-radius: 10px; box-shadow: var(--shadow);
  padding: 10px 14px 12px; margin-bottom: 12px;
}
.time-head { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 8px; }
.time-title-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.time-title { font-size: 11.5px; font-weight: 700; color: #cbd5e1; letter-spacing: 0.6px; text-transform: uppercase; }
.time-txt { font-size: 11.5px; color: var(--txt); font-variant-numeric: tabular-nums; }
.time-track {
  position: relative; height: 12px; background: #0f1b30; border: 1px solid rgba(148, 163, 184, 0.22);
  border-radius: 999px; margin: 22px 0 4px;
}
.time-fill {
  height: 100%; border-radius: 999px; background: linear-gradient(90deg, #0284c7, #10b981);
  box-shadow: 0 0 10px rgba(16, 185, 129, 0.35); transition: width 0.3s ease;
}
.time-tick { position: absolute; top: -4px; bottom: -4px; width: 2px; background: rgba(226, 232, 240, 0.68); z-index: 3; cursor: help; }
.time-tick-lbl {
  position: absolute; top: -18px; transform: translateX(-50%); font-size: 10px; font-weight: 600;
  color: var(--mut); white-space: nowrap; font-variant-numeric: tabular-nums;
}
.time-tick-end .time-tick-lbl { transform: translateX(-100%); }
@media (max-width: 720px) {
  .time-tick-49 .time-tick-lbl { transform: translateX(-75%); }
  .time-tick-56 .time-tick-lbl { transform: translateX(-25%); }
}
.tablist {
  display: flex; flex-wrap: nowrap; overflow-x: auto; gap: 4px; border-bottom: 1px solid var(--bd2);
  margin-bottom: 12px; scrollbar-width: thin; scroll-snap-type: inline proximity;
}
[role="tab"] {
  position: relative; flex: none; scroll-snap-align: start; background: transparent; border: 0;
  border-radius: 6px 6px 0 0; padding: 9px 14px; min-block-size: 36px; color: var(--mut); font-weight: 600; font-size: 12px;
}
[role="tab"]:hover:not([aria-selected="true"]) { color: var(--txt); background: rgba(148, 163, 184, 0.08); }
[role="tab"][aria-selected="true"] { color: var(--acc); background: rgba(56, 189, 248, 0.09); }
[role="tab"][aria-selected="true"]::after { content: ""; position: absolute; inset: auto 0 0; border-block-end: 3px solid var(--acc); }
[role="tabpanel"][hidden], [hidden] { display: none !important; }
.card-sec { background: var(--card); border: 1px solid var(--bd); border-radius: 10px; box-shadow: var(--shadow); padding: 12px 14px; margin-bottom: 12px; }
.sec-head { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 8px; margin-bottom: 10px; }
.sec-head h2 { margin: 0; font-size: 13.5px; color: var(--acc); border-left: 3px solid var(--acc); padding-left: 9px; letter-spacing: 0.25px; }
.sub { color: var(--mut); font-size: 11px; }
.hm-legend { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; font-size: 10.5px; color: var(--mut); margin-top: 2px; }
.lg-item { display: inline-flex; align-items: center; gap: 4px; }
.lg-dot { display: inline-block; width: 9px; height: 9px; border-radius: 2px; }
.grid-kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(175px, 1fr)); gap: 10px; margin-bottom: 12px; }
.grid-2 { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; margin-bottom: 12px; }
.grid-3 { display: grid; grid-template-columns: repeat(auto-fit, minmax(250px, 1fr)); gap: 10px; margin-bottom: 12px; }
.grid-4 { display: grid; grid-template-columns: repeat(auto-fit, minmax(215px, 1fr)); gap: 10px; margin-bottom: 12px; }
.grid-5 { display: grid; grid-template-columns: repeat(auto-fit, minmax(195px, 1fr)); gap: 10px; margin-bottom: 12px; }
@media (max-width: 980px) { .grid-2 { grid-template-columns: 1fr; } }
.card { background: var(--card2); border: 1px solid var(--bd); border-radius: 8px; padding: 10px 12px; }
.lbl { color: var(--mut); font-size: 10.5px; text-transform: uppercase; letter-spacing: 0.4px; margin-bottom: 4px; }
.val { font-size: 17px; font-weight: 700; font-variant-numeric: tabular-nums; }
.table-wrap {
  overflow: auto; max-inline-size: 100%; max-block-size: 470px; border: 1px solid var(--bd);
  border-radius: 8px; background: var(--card2); scrollbar-width: thin;
}
.table-wrap.short { max-block-size: 320px; }
.hm-wrap { max-block-size: none; }
table, td, th { font-variant-numeric: tabular-nums; }
table { width: 100%; border-collapse: separate; border-spacing: 0; font-size: 11.5px; }
thead th {
  position: sticky; inset-block-start: 0; z-index: 3; background: #0b1426; color: var(--mut);
  font-weight: 600; padding: 7px 8px; border-bottom: 1px solid var(--bd2); text-align: right; white-space: nowrap;
}
thead th.l { z-index: 4; inset-inline-start: 0; }
th.l, td.l { text-align: left; }
tbody td, tbody th[scope="row"] { padding: 6px 8px; border-bottom: 1px solid rgba(30, 41, 59, 0.72); text-align: right; white-space: nowrap; }
tbody th[scope="row"] {
  position: sticky; inset-inline-start: 0; z-index: 1; background: var(--card2);
  text-align: left; font-weight: 700; color: var(--txt);
}
table:not(.hm-table) tbody tr:nth-child(even) { background: rgba(148, 163, 184, 0.03); }
table:not(.hm-table) tbody tr:nth-child(even) th[scope="row"] { background: #0a1324; }
tbody tr.clickable { cursor: pointer; }
tbody tr.clickable:hover { background: rgba(56, 189, 248, 0.08); }
tbody tr.clickable:hover th[scope="row"] { background: #102033; }
tbody tr.row-sel { background: rgba(56, 189, 248, 0.14); }
tbody tr.row-sel th[scope="row"] { background: #12283f; }
tbody tr.row-danger { background: rgba(239, 68, 68, 0.14); }
tbody tr.row-zombie { background: rgba(245, 158, 11, 0.08); }
.hm-table th.hm-th { text-align: left; padding: 8px 10px; }
.hm-th-cap { color: var(--acc); font-weight: 700; }
.hm-table tbody th.hm-row-hd {
  min-width: 158px; vertical-align: middle; background: #0a1222;
  border-right: 1px solid rgba(148, 163, 184, 0.22); padding: 8px 10px; white-space: nowrap;
}
.hm-arm-top { display: flex; align-items: baseline; gap: 4px; margin-bottom: 4px; }
.hm-arm-code { font-size: 12.5px; font-weight: 700; color: #f8fafc; }
.hm-arm-canon { font-size: 10.5px; font-weight: 500; color: var(--mut); }
.hm-arm-tags { display: flex; flex-wrap: wrap; gap: 4px; }
.hm-table tbody tr.hm-fam-sep > th,
.hm-table tbody tr.hm-fam-sep > td { border-top: 2px solid rgba(56, 189, 248, 0.42); }
.hm-table tbody td.hm-cell {
  min-width: 195px; padding: 7px 9px; text-align: left; vertical-align: top; white-space: normal;
  cursor: pointer; border-left: 1px solid rgba(148, 163, 184, 0.14); border-bottom: 1px solid rgba(148, 163, 184, 0.12);
  transition: box-shadow 0.15s ease, filter 0.15s ease;
}
.hm-table tbody td.hm-cell:hover { box-shadow: inset 0 0 0 1px rgba(56, 189, 248, 0.65); filter: brightness(1.08); }
.hm-table tbody td.hm-cell.hm-active { box-shadow: inset 0 0 0 2px #38bdf8, 0 0 12px rgba(56, 189, 248, 0.22); position: relative; z-index: 2; }
.hm-table tbody td.hm-cell.hm-has-liq { border-left: 3px solid rgba(248, 113, 113, 0.85); }
.hm-top { display: flex; justify-content: space-between; align-items: baseline; gap: 6px; margin-bottom: 5px; padding-bottom: 4px; border-bottom: 1px solid rgba(148, 163, 184, 0.12); }
.hm-eq { font-size: 13.5px; font-weight: 700; color: #f8fafc; font-variant-numeric: tabular-nums; }
.hm-ret { font-size: 10.5px; font-weight: 700; padding: 1px 6px; border-radius: 999px; font-variant-numeric: tabular-nums; white-space: nowrap; }
.hm-ret-pos { background: rgba(16, 185, 129, 0.2); color: #6ee7b7; border: 1px solid rgba(52, 211, 153, 0.35); }
.hm-ret-neg { background: rgba(239, 68, 68, 0.22); color: #fca5a5; border: 1px solid rgba(248, 113, 113, 0.4); }
.hm-ret-flat { background: rgba(148, 163, 184, 0.14); color: #cbd5e1; border: 1px solid rgba(148, 163, 184, 0.25); }
.hm-kv { display: grid; grid-template-columns: 1fr 1fr; gap: 3px 6px; margin-bottom: 5px; font-size: 10.5px; font-variant-numeric: tabular-nums; }
.hm-item { display: flex; justify-content: space-between; align-items: baseline; gap: 3px; min-width: 0; }
.hm-k { color: var(--mut); font-size: 9.5px; white-space: nowrap; }
.hm-v { font-weight: 600; color: var(--txt); text-align: right; white-space: nowrap; }
.hm-v-stack { display: inline-flex; flex-direction: column; align-items: flex-end; gap: 1px; }
.hm-vl { font-size: 9px; font-weight: 600; color: #7dd3fc; background: rgba(14, 165, 233, 0.14); border: 1px solid rgba(56, 189, 248, 0.3); border-radius: 4px; padding: 0 4px; white-space: nowrap; }
.hm-foot { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 3px 6px; padding-top: 4px; border-top: 1px dashed rgba(148, 163, 184, 0.14); font-size: 10px; color: var(--mut); font-variant-numeric: tabular-nums; }
.hm-liq-bad { color: #fecaca; background: rgba(239, 68, 68, 0.25); border: 1px solid rgba(248, 113, 113, 0.5); border-radius: 4px; padding: 0 4px; font-weight: 700; }
.hm-debt { color: #fca5a5; font-weight: 700; }
.hm-cyc-st { font-weight: 600; }
.chart-box { background: #060b16; border: 1px solid var(--bd); border-radius: 8px; padding: 6px; margin-bottom: 10px; }
canvas.chart { display: block; width: 100%; height: 340px; touch-action: pan-y; }
canvas.chart.sm { height: 260px; }
.bar-track { position: relative; height: 14px; background: #1e293b; border-radius: 7px; margin: 22px 0 6px; }
.bar-fill { height: 100%; border-radius: 7px; background: linear-gradient(90deg, #0284c7, #10b981); transition: width 0.25s ease; }
.bar-tick { position: absolute; top: -4px; bottom: -4px; width: 2px; background: #f8fafc; z-index: 3; }
.bar-tick-lbl { position: absolute; top: -18px; transform: translateX(-50%); font-size: 10px; color: var(--mut); white-space: nowrap; }
.info-banner {
  background: rgba(56, 189, 248, 0.09); border: 1px solid rgba(56, 189, 248, 0.35);
  color: #bae6fd; border-radius: 6px; padding: 10px 12px; margin-bottom: 12px; font-size: 12px;
}
.filters, .pager { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; margin-bottom: 10px; }
.pager { margin-top: 10px; margin-bottom: 0; }
.pos { color: var(--ok); font-weight: 600; }
.neg { color: var(--bad); font-weight: 600; }
.warn { color: var(--warn); font-weight: 600; }
.mut { color: var(--mut); }
.info { color: var(--acc); font-weight: 600; }
pre {
  margin: 0; padding: 10px; background: #050912; border: 1px solid var(--bd); border-radius: 6px;
  overflow: auto; max-height: 360px; font-size: 11px; line-height: 1.4; color: #cbd5e1;
}
@media (prefers-reduced-motion: reduce) { .bar-fill, .time-fill, .hm-cell { transition: none; } }
"""
