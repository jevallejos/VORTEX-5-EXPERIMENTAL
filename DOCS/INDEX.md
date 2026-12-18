# VORTEX-5-EXPERIMENTAL — Indice de Documentacion (`DOCS/`)

Indice maestro de los artefactos documentales y registros ex-ante alojados bajo `DOCS/` en `D:\Desarrollo\VORTEX-5-EXPERIMENTAL`.

---

## 1. Documentos en `DOCS/`

| Documento | Descripcion | Generado / Estado | Referencia Directa |
| :--- | :--- | :--- | :--- |
| **`DOCS/PHASE_V5_S01_CERTIFICATION_REPORT.md`** | Reporte forense completo de construccion y certificacion pre-despliegue de Sprint #01 (`120h` / Guillotina `72h`): 4 Leyes D, tamanos exactos `size_of`, mapeo `file:line` de los 7 brazos (`EXP_00..06`), los 5 sensores (`BV-01..06`), Observatorio Web `:8795`, runbook `deploy/v5/` y evidencia verbatim Gates 1..6. | Gates 1..6 **PASS** (pendiente Gate 7) | [PHASE_V5_S01_CERTIFICATION_REPORT.md](file:///D:/Desarrollo/VORTEX-5-EXPERIMENTAL/DOCS/PHASE_V5_S01_CERTIFICATION_REPORT.md) |
| **`DOCS/v13_extra6_universe_ex_ante.json`** | Auditoria ex-ante de seleccion estructural de 5 compuertas (Bybit V5 Linear + Binance USDT-M, ventana `168h`) que congela los 6 pares de `EXTRA_6` (`EDENUSDT`, `ENAUSDT`, `STRKUSDT`, `1000PEPEUSDT`, `AAVEUSDT`, `ALGOUSDT`), concatenados con `STANDARD_12` para formar `UNIVERSE_18`. | Congelado `2026-12-10T00:50:03Z` (`1513` lineas) | [v13_extra6_universe_ex_ante.json](file:///D:/Desarrollo/VORTEX-5-EXPERIMENTAL/DOCS/v13_extra6_universe_ex_ante.json) |
| **`DOCS/v13_hivol_universe_ex_ante.json`** | Auditoria ex-ante de seleccion estructural de 5 compuertas (ordenada por volatilidad realizada `7d 1h`) que congela el universo `HIVOL_12` (`12` pares). Referenciado como constante historica en `src/domain/arms/universes.rs:25-46`. | Congelado `2026-12-09T23:50:25Z` (`1722` lineas) | [v13_hivol_universe_ex_ante.json](file:///D:/Desarrollo/VORTEX-5-EXPERIMENTAL/DOCS/v13_hivol_universe_ex_ante.json) |

---

## 2. Puntos de Entrada Tecnicos Vinculados

| Subsistema | Archivo Principal | Proposito |
| :--- | :--- | :--- |
| Manifiesto Rust | `Cargo.toml` | 3 dependencias (`thiserror`, `serde`, `serde_json`), 0 dev-deps (Ley D1) |
| Registro de Brazos y Universos | `src/domain/arms/mod.rs`, `src/domain/arms/universes.rs`, `src/domain/arms/v5_s01_variants.rs` | `ACTIVE_ARMS` (`EXP_00..06`), `ORACLE_SYMBOL` (`BTCUSDT`), `UNIVERSE_18` (`STANDARD_12 + EXTRA_6`) |
| Guardias y Sensores Sprint #01 | `src/application/v5_s01_guards.rs`, `src/application/v5_s01_sensors.rs` | `DirDrift6hTracker`, `HeatHalfclipState`, `eval_cpe_combo_1hz`, `EntryMicroSnap`, `QueueFillRealism`, `read_engine_rss_kib` |
| Motor y Resumen de Ablacion | `src/application/ablation_runner.rs`, `src/application/ablation_metrics.rs`, `src/application/ablation_ledger.rs` | `AblationRunner`, `M_CUM_V5 = 6`, `AblationSummary`, `PortfolioLedger::drift_e8 == 0` |
| Feeder Live Publico | `scripts/live_feeder_bybit.py` | Streaming Bybit V5 + Binance Futures (`19` simbolos `m4`), L5 (`BV-01`), `feeder_status` (`BV-06`) |
| Observatorio Web `:8795` | `scripts/vortex_paper_ablation_web.py`, `scripts/web_observatory/` | Vistas offline `/`, `/matrix` (`7x4`), `/legacy` y endpoints `/api/*` anti-doble-conteo |
| Suites de Certificacion | `tests/*.rs`, `scripts/tools/certify_v5_e2e.py`, `scripts/tools/test_v5_*.py` | `34` tests Rust, `8` tests Python y certificador E2E + Chaos (`CERT A/B/C`) |
| Despliegue Tokio / Systemd | `deploy/v5/install_v5_tokio.sh`, `deploy/v5/run_v5_sprint.sh`, `deploy/v5/vortex-v5-*.service` | Instalador con bloqueo anti-V4, servicio `Restart=no` (`120h`), cierre limpio EOF |
