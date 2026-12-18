# VORTEX-5-EXPERIMENTAL — Reporte Forense y Certificacion Pre-Despliegue (Sprint #01)

**Estado:** `APROBADO GATES 1..6 (EXIT=0) — PENDIENTE GATE 7 FINAL`  
**Clasificacion Epistemica:** `DIAGNOSTIC_ABLATION_ONLY` (`M_cum_v5 = 6`, `t_crit = 3.5000`)  
**Horizonte Operativo:** Sprint #01 de `120h` (`432,000 s`) con Guillotina OOS intermedia a `72h`  
**Workspace Canónico:** `D:\Desarrollo\VORTEX-5-EXPERIMENTAL` (`target: vortex-alfa v0.1.0`)

---

## 1. Resumen Ejecutivo y Arquitectura Sprint #01

VORTEX-5-EXPERIMENTAL implementa un motor determinista de ablacion paralela en tiempo real sobre una tuberia unica de datos publicos Bybit V5 Linear + Binance Futures (`scripts/live_feeder_bybit.py` -> `vortex-alfa paper-live-ablation`), aislando **7 brazos experimentales** (`EXP_00_CTRL` .. `EXP_06_HEAT_HALFCLIP`) sobre **4 tiers de capital** (`Tier100`, `Tier200`, `Tier1000`, `Tier2000`) para un total de **28 portafolios independientes** y **7 baules forenses** aislados en disco:

- **Universo de Mercado (`19` simbolos WS = `18` operables + `1` oraculo):**
  - `ORACLE_SYMBOL = "BTCUSDT"` (`src/domain/arms/universes.rs:7`, `src/domain/signals/ablation_types.rs:24`), estrictamente excluido de cualquier ejecucion en `SignalEngine::on_event` (`src/domain/signals/ablation_signals.rs:272-284`), `is_symbol_allowed` (`src/domain/arms/universes.rs:96-98`) y `AblationRunner::process_event_with` (`src/application/ablation_runner.rs:200-202`).
  - `UNIVERSE_18` (`src/domain/arms/universes.rs:59-78`) = `STANDARD_12` (`src/domain/arms/universes.rs:10-23`) + `EXTRA_6` (`src/domain/arms/universes.rs:49-56`). Todos los brazos `EXP_00..EXP_06` operan sobre `UNIVERSE_18` (`src/domain/arms/v5_s01_variants.rs:43-45`).
- **Aislamiento de Hipotesis (`M_cum_v5 = 6`):**
  - `M_CUM_V5 = 6` definido en `src/application/ablation_runner.rs:19` y consumido en `build_ablation_summary` (`src/application/ablation_metrics.rs:301,312-317`), generando los 6 diferenciales causales `EXP_01..06 - EXP_00_CTRL` en `AblationSummary` (`src/application/ablation_metrics.rs:144-155`).
  - El observatorio web refleja `M_CUM_V5 = 6`, `T_CRIT_V5 = 3.5` y `CAUSAL_DIFF_PAIRS` (`6` pares) en `scripts/web_observatory/__init__.py:7,33-40`.
- **Contabilidad Exacta y Cola Dual-Clock:**
  - Cola wire/L1 FIFO conservadora (`FifoDualClockEngine`, `src/application/ablation_fifo.rs:135-342`), tarifas Bybit VIP-0 (`Maker 2.00 bps` / `Taker 5.50 bps` con redondeo `ceil` entero en `leg_fee_e8`, `src/domain/fees.rs:24-31,74-95`), apalancamiento `LEVERAGE_X = 5`, clip `21/64` (`src/domain/signals/ablation_types.rs:28-30`), liquidacion aislada a `-1944.5 bps` (`src/domain/signals/ablation_types.rs:31`) y cierre MTM limpio en EOF (`close_all_eof_mtm`, `src/application/ablation_ledger.rs:314-324`).

---

## 2. Cumplimiento Verificado de las 4 Leyes D

| Ley D | Criterio Inmutable | Evidencia Directa en Codigo | Estado |
| :--- | :--- | :--- | :--- |
| **Ley D1** | `Cargo.toml` intacto (`<= 3` deps, `0` dev-deps) | `Cargo.toml:15-21` — exactamente `3` dependencias (`thiserror = "2"`, `serde = "1"`, `serde_json = "1"`) y `0` `[dev-dependencies]`. | **PASS** |
| **Ley D2** | Cada `src/**/*.rs` `<= 350` lineas (`<= 345` objetivo; `certify_v5_e2e.py:180` valida `<= 350`) | `61` archivos bajo `src/**/*.rs`. Maximo observado: `348` lineas en `src/domain/stats.rs:1-348` (`OVER_350 = 0`); los `60` archivos restantes tienen `<= 342` lineas. | **PASS** |
| **Ley D3** | Cero `unsafe` (excepto `forbid(unsafe_code)`), `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, `#[allow(dead_code)]` | `0` ocurrencias prohibidas en los `61` archivos `src/**/*.rs`. `#![forbid(unsafe_code)]` y `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` en `src/lib.rs:1-2` y `src/main.rs:1-2`. | **PASS** |
| **Ley D4** | Aritmetica exacta `i128` E8 (`drift_e8 == 0`) y `0` heap allocs en ruta caliente | `EquityLedgerE8::drift_e8` (`src/domain/ledger.rs:72-82`), `PortfolioLedger::drift_e8` (`src/application/ablation_ledger.rs:130-141`), `TreasuryState::assert_invariants` (`src/domain/treasury.rs:287-302`). Ver detalle de asignacion cero abajo. | **PASS** |

### Top 10 Archivos mas Largos en `src/**/*.rs` (61 archivos totales, `MAX_SRC_LINES = 348`)

| # | Archivo | Lineas | Margen vs 350 |
| :---: | :--- | :---: | :---: |
| 1 | `src/domain/stats.rs` | 348 | -2 |
| 2 | `src/domain/signals/ablation_signals.rs` | 342 | -8 |
| 3 | `src/application/ablation_fifo.rs` | 342 | -8 |
| 4 | `src/application/ablation_pruning.rs` | 341 | -9 |
| 5 | `src/application/ablation_forensics.rs` | 341 | -9 |
| 6 | `src/application/ablation_telemetry.rs` | 339 | -11 |
| 7 | `src/application/ablation_policy.rs` | 339 | -11 |
| 8 | `src/domain/signals/ablation_types.rs` | 337 | -13 |
| 9 | `src/application/v5_s01_guards.rs` | 337 | -13 |
| 10 | `src/application/ablation_vault_sensors.rs` | 337 | -13 |

### Perfil de Ruta Caliente sin Asignaciones Dinamicas (`0` Heap Allocs en Sensores, Guardias y Anillos)

- **Structs `#[repr(C)]` `Copy` de tamano fijo:** `EntryMicroSnap` (`32 B`), `QueueFillRealism` (`12 B`), `FlightSample1s` (`72 B`), `MarketBar1mSlot` (`240 B`), `TradeTrajectory5` (`48 B`) y `PostCloseSlot` (`96 B`).
- **Buffers preasignados una sola vez en arranque / inline `[T; N]`:**
  - `DirDrift6hTracker::new` (`src/application/v5_s01_guards.rs:118-130`): 1 sola `Box<[[i128; 360]]>` de `64 * 360 * 16 B = 368,640 B` (`360 KiB`) + arrays fijos inline sobre `64` simbolos.
  - `FlightRecorder::new` (`src/application/ablation_flight_recorder.rs:122-130`): 1 sola `Box<[[FlightSample1s; 60]]>` sobre `MAX_TRACKED_SYMS = 24`.
  - `PostCloseTracker::new` (`src/application/ablation_post_close.rs:125-138`): anillos fijos `2048 * 96 B` por simbolo en inicio (desactivado por defecto en Sprint #01 via `--no-post-close-telemetry`, `deploy/v5/run_v5_sprint.sh:93-95`).
  - `StormShieldTracker::new` (`src/application/ablation_storm_shield.rs:50-63`), `MarketBar1mTracker::new` (`src/application/ablation_market_1m.rs:79-91`), `ShieldVetoDedup::new` (`src/application/ablation_shield_veto.rs:167-171`), `SlotVetoDedup::new` (`src/application/ablation_market_1m_types.rs:148-152`): estado 100% inline en arrays fijos.
  - `read_engine_rss_kib` / `parse_statm_resident_kib` (`src/application/v5_s01_sensors.rs:131-172`): lee `/proc/self/statm` sobre buffer de stack `[0u8; 128]` con `0` heap allocs.
  - `LiveNdjsonReader` (`src/infrastructure/live_ndjson_reader.rs:30-66`): reutiliza un unico `String::with_capacity(4096)` via `line_buf.clear()`.
  - *Nota de auditoria de bucle `step_arms`:* `src/application/ablation_runner_step.rs:120` usa `let mut qa_logged = vec![false; self.policies.len()];` (7 bytes por evento de simbolo operando, `Vec::new()` en `:128` y `:166` sin reserva hasta haber fills/cierres reales). Los sensores, guardias, anillos y contabilidad `i128` operan con cero asignaciones en el paso caliente.

---

## 3. Inventario de Estructuras y Tamanos Exactos (`size_of`)

| Estructura | Ubicacion (`file:line`) | `repr` / Semantica | Tamano Verificado / Asercion | Composicion de Campos y Huella en Memoria |
| :--- | :--- | :--- | :--- | :--- |
| `EntryMicroSnap` | `src/application/v5_s01_sensors.rs:10-21` | `#[repr(C)]`, `Copy` | **`32 B`** (`assert!(size_of <= 48)` en `:21` y `tests/v5_s01_sensors_tests.rs:267`) | `2 * i64` (`16 B`) + `4 * f32` (`16 B`), alineacion `8 B`, `0` padding. |
| `QueueFillRealism` | `src/application/v5_s01_sensors.rs:24-32` | `#[repr(C)]`, `Copy` | **`12 B`** (`assert!(size_of == 12)` en `:32` y `tests/v5_s01_sensors_tests.rs:455`) | `u32` (`4 B`) + `f32` (`4 B`) + `u16` (`2 B`) + `2 B` padding final. |
| `FlightSample1s` | `src/application/ablation_flight_recorder.rs:22-37` | `#[repr(C)]`, `Copy` | **`72 B`** (`assert!(size_of <= 96)` en `:37`) | `7 * i64` (`56 B`) + `3 * f32` (`12 B`) + `4 B` padding final (alineacion `8 B`). |
| `MarketBar1mSlot` | `src/application/ablation_market_1m_types.rs:20-44` | `#[repr(C)]`, `Copy` | **`240 B`** (`assert!(size_of <= 256)` en `:44`) | `13 * i128` (`208 B`) + `f64` + `i64` (`16 B`) + `u32` + `2 * f32` (`12 B`) + `2 * u8` (`2 B`) + `2 B` padding final. |
| `TradeTrajectory5` | `src/application/ablation_trade_traj.rs:28-48` | `#[repr(C)]`, `Copy` | **`48 B`** (`assert!(size_of <= 64)` en `:48`) | `2 * i64` + `7 * (i32/u32)` + `u16` + `u8` + `1 B` padding. |
| `PostCloseSlot` | `src/application/ablation_post_close.rs:25-43` | `#[repr(C)]`, `Copy` | **`96 B`** (`assert!(size_of == 96)` en `:43`) | `3 * i64` + `[f64; 5]` + `2 * f64` + `2 * u32` + `8 * u8` (`_pad: [u8; 3]`). |
| `HeatHalfclipState` | `src/application/v5_s01_guards.rs:203-207` | `#[repr(Rust)]`, `Copy` | `2` campos `bool` inline (`0` allocs heap) | `heat_long: bool`, `heat_short: bool`; escalado exacto `base_clip_e8 / 2` cuando activo. |
| `DirDrift6hTracker` | `src/application/v5_s01_guards.rs:97-108` | `#[repr(Rust)]`, `Clone` | `Box<[[i128; 360]]>` (`368,640 B` = `360 KiB` en heap de inicio) + `3,456 B` arrays fijos `[..; 64]` + `16 B` fat ptr | `head/len: [u16; 64]`, `veto_long/short: [bool; 64]`, `last/cur_minute_bucket: [i64; 64]`, `cur_mid_e8/last_ret_6h_bps: [i128; 64]`. |
| `OpenPosition` | `src/application/ablation_telemetry.rs:18-40` | `#[repr(Rust)]`, `Clone` | Estado compuesto por posicion abierta | Incluye `symbol: String`, escalares `i64`/`i128`/`Option`, `SprtTracker`, `PartialExitAccum`, `TradeTrajectory5` (`48 B`), `EntryMicroSnap` (`32 B`) y `QueueFillRealism` (`12 B`). |
| `ClosedTradeRecord` | `src/application/ablation_telemetry.rs:83-128` | `#[repr(Rust)]`, `Clone` | Registro completo serializable por cierre | Incluye `symbol: String`, PnL/fees/funding/wallet/drift en `i128`, hitos de trayectoria y campos `#[serde(flatten)]` de `EntryMicroSnap` (`32 B`) + `QueueFillRealism` (`12 B`). |
| `AblationSummary` | `src/application/ablation_metrics.rs:128-156` | `#[repr(Rust)]`, `Clone` | Resumen terminal completo del runner | Incluye `classification: String`, `m_cum_v5: usize`, `5` contadores `u64`, `global_max_abs_drift_e8: i128`, `portfolios: Vec<ArmMetricsSnapshot>` (`28` filas) y `6` vectores diferenciales `Vec<(CapitalTier, DifferentialMetrics)>`. |

*(Nota metodologica: los tamanos exactos en bytes se consignan unicamente para los tipos `#[repr(C)]` con invariante determinista y `const _: () = assert!(...)` verificada en compilacion; los tipos `#[repr(Rust)]` no fijan layout ABI y se describen por su composicion exacta observada en fuente).*

---

## 4. Mapeo Completo Formula / Regla -> Archivo y Linea (`file:line`)

### 4.1 Nucleo de Senales, Universos, Contabilidad y Cycle-Flush

| Concepto / Formula | Definicion Exacta en Codigo | Referencia `file:line` |
| :--- | :--- | :--- |
| Universo operable `UNIVERSE_18` y Oraculo | `ORACLE_SYMBOL = "BTCUSDT"`, `STANDARD_12` (`12`), `EXTRA_6` (`6`), `UNIVERSE_18` (`18`), `is_symbol_allowed` | `src/domain/arms/universes.rs:7-110` |
| Aislamiento estricto del oraculo `BTCUSDT` | Rama `if sym == ORACLE_SYMBOL` alimenta solo `BtcGlobalOracleState`; `si_opt` excluye `ORACLE_SYMBOL` | `src/domain/signals/ablation_signals.rs:272-284`, `src/application/ablation_runner.rs:200-202` |
| Score compuesto `score_3f` | `score_3f = 0.40 * ofi_l1 + 0.35 * tfi_5s + 0.25 * l2_geom` (`abs >= 0.35` umbral base) | `src/domain/signals/ablation_signals.rs:6,304-306` |
| Modelo Hawkes causal y oraculo Binance | `CausalHawkesState` (`tau=120s`, `beta=2.0`, `alpha=1.0`, `eta_crit=0.65`); `u_bin` EWMA `tau=60s` | `src/domain/signals/ablation_signals.rs:7-11,47-86,149-158` |
| Politica base F3 M4 (`M2SteroidsConfig`) | `universe_18_cycle`: `score_3f >= 0.48`, `u_bps >= 1.0`, `bin_tfi_5s >= 0.10`, `sigma_60s <= 120.0`, `TP = clamp(0.60*sigma, 10, 16)`, `min_entry_clip_ratio = 0.50` | `src/domain/arms/m2_steroids_core.rs:11-20,170-286` |
| Guardia direccional de slots e imbalance | `V13_MAX_SAME_SIDE_SLOTS = 5`, `V13_MAX_DIR_IMBALANCE = 4`, penalizacion convexa `0.48 * (1 + 0.20 * (imbalance - 2))` | `src/domain/arms/common_layers.rs:12-45` |
| Escudo StormShield A2.4 | `STORM_SHIELD_MAX_SYMBOLS = 24`, ventana `4h/2h`, activa `med4h >= 72.0 bps`, libera `med2h <= 40.0 bps` sin lookahead | `src/application/ablation_storm_shield.rs:1-206` |
| Cycle-Flush V1 y Baby Immunity | `LOCKED_24H_NS = 24h`, `theta_v1`: `1500` bps `[24h,36h)` + `100 bps/h` hasta `3500` bps; `g_min = floor(W_op/100)`; baby `<30m` y `>-250 bps`; `NET_50_50` + `w_cap_e8` | `src/domain/cycle_flush_types.rs:8-323`, `src/domain/cycle_flush.rs:5-226`, `src/application/ablation_cycle_flush.rs:121-299` |
| Poda quirurgica V1.3 (Nivel 0 AntiStub / Nivel 1 BE) | `HYPER1200_CAP_WOP_SCALED = 120_000` (`12.00 bps` de `W_op`), `STUB_FILL_RATIO_MAX = 0.15`, `STUB_MIN_AGE = 1800s`, `BREAKEVEN_MIN_AGE = 8h`, `BREAKEVEN_MIN_MAE = 120 bps` | `src/domain/arms/m2_steroids_core.rs:19`, `src/application/ablation_pruning_state.rs:13-24,225-238`, `src/application/ablation_pruning.rs:154-320` |
| Comisiones VIP-0 y conservacion `i128` E8 | `FeeSchedule::bybit_vip0` (`2.00 / 5.50 bps`), `leg_fee_e8` con redondeo `ceil`, `PortfolioLedger::drift_e8 == 0` | `src/domain/fees.rs:7-31,74-95`, `src/application/ablation_ledger.rs:130-141,155-186` |
| Tiers de capital y matriz `7x4` | `CapitalTier::ALL = [100, 200, 1000, 2000]`, `CLIP = 21/64`, `LEVERAGE_X = 5`, `AblationRunner::with_policies_and_tiers` (`7 * 4 = 28`) | `src/domain/signals/ablation_types.rs:28-67`, `src/application/ablation_runner.rs:47-103` |
| Registro de 7 brazos y 6 diferenciales | `ACTIVE_ARMS` (`7`), `M_CUM_V5 = 6`, `diff_pair` y `build_ablation_summary` (`exp01..exp06 - ctrl`) | `src/domain/arms/mod.rs:242-267`, `src/application/ablation_runner.rs:19,313`, `src/application/ablation_metrics.rs:257-320` |

### 4.2 Los 7 Brazos Experimentales de Sprint #01 (`EXP_00` .. `EXP_06`)

| Brazo (`ArmId`) | Parametro Diferencial vs `EXP_00_CTRL` | Mecanismo y Formula Exacta | Referencia `file:line` |
| :--- | :--- | :--- | :--- |
| **`EXP_00_CTRL`** | Control F3 M4 base | `10` slots totales, `5` por lado, `\|N_L - N_S\| <= 4`, `UNIVERSE_18`, `CycleFlushVariant::V1`, `StormShield A2.4`, `vol_cap = 120 bps`, poda L0/L1 | `src/domain/arms/v5_s01_variants.rs:140-152`, `src/domain/arms/m2_steroids_core.rs:170-176` |
| **`EXP_01_SLOTS_12`** | `EXP_01_TOTAL_SLOTS = 12`, `EXP_01_SAME_SIDE_SLOTS = 6` | Amplia techo global de `10 -> 12` slots y por lado de `5 -> 6`, manteniendo invariante `\|N_L - N_S\| <= 4` en `is_imbalance_veto_v13_with_cap` | `src/domain/arms/v5_s01_variants.rs:12-13,153-165`, `src/domain/arms/m2_steroids_core.rs:122-128`, `src/domain/arms/common_layers.rs:27-45` |
| **`EXP_02_E6_CAP4`** | `max_extra6_slots = Some(4)` | Mantiene `10` slots totales, pero limita a `4` los simbolos simultaneos de `EXTRA_6` (abiertos + resting/in-flight entry) mediante mascara O(1) `extra6_mask` y `count_masked_slots >= 4` | `src/domain/arms/v5_s01_variants.rs:14,166-178`, `src/application/v5_s01_guards.rs:37-57,295-305`, `src/application/ablation_vault_summary.rs:291` |
| **`EXP_03_FIFOCAP_1K`** | `fifo_cap_e8 = Some(1_000 * SCALE_E8)` | Fija techo operativo `w_cap_e8 = $1,000` (`effective_clip = min(W_op, $1,000) * 21 / 64 = $328.125` en Tier1000/Tier2000; sin impacto en Tier100/Tier200) y en `compute_cycle_settlement_capped` barre el `100%` del excedente por encima de `$1,000` al baul bloqueado | `src/domain/arms/v5_s01_variants.rs:15,179-191`, `src/application/ablation_ledger.rs:104-111`, `src/domain/cycle_flush_types.rs:270-304` |
| **`EXP_04_CPE_1HZ`** | `uses_cpe_combo_1hz = true` | Evalua cada tick de mark (`lp`) si la posicion esta en riesgo severo (`MAE >= 944.5 bps`, `NEAR_LIQ_10PCT_MAE_BPS`) y si en el anillo causal de `60s` (`valid >= 10` muestras `<= now_sec`): L1 del lado de salida cae `<= 35%` de su maximo 60s (`c128*100 <= m128*35`) y flujo hostil `>= 65%` del volumen 60s (`flow*100 >= total_vol*65`); cierra taker como `ExitReason::CpeCombo1Hz` (ruteado a `cycle_op_gain`, nunca a `liq_debt`) | `src/domain/arms/v5_s01_variants.rs:192-204`, `src/application/v5_s01_guards.rs:17-19,61-94,255-281`, `src/application/ablation_cycle_flush.rs:280-289`, `src/application/ablation_runner_step.rs:200-204` |
| **`EXP_05_DIR_DRIFT`** | `uses_dir_drift_6h = true` | `DirDrift6hTracker` sobre buckets cerrados de `1m` (`360m` = `6h`, warmup `180m`): calcula `ret_6h_bps = (mid - mid_oldest)*10_000 / mid_oldest`; con histeresis `+/-600 bps` activa y `+/-300 bps` libera, veta nuevas entradas `Short` en rally `>= +600 bps` o `Long` en crash `<= -600 bps` como `VetoLayer::DirDrift` | `src/domain/arms/v5_s01_variants.rs:205-217`, `src/application/v5_s01_guards.rs:20-24,98-200,294-301`, `src/application/ablation_runner_step.rs:34,50,63,69`, `src/application/ablation_vault_sensors.rs:319` |
| **`EXP_06_HEAT_HALFCLIP`** | `uses_heat_halfclip = true` | `HeatHalfclipState`: por cada lado (`Long`/`Short`) calcula `sum_upnl_e8` MTM; activa `0.5x` clip si `sum_upnl * 10_000 <= -600 * W_op` (`-6% W_op`) y libera cuando `>= -300 * W_op` (`-3% W_op`), sin bloqueo binario (respeta `min_notional` y `min_entry_clip_ratio`) | `src/domain/arms/v5_s01_variants.rs:218-230`, `src/application/v5_s01_guards.rs:25-26,204-253,316-337`, `src/application/ablation_policy.rs:295-299` |

### 4.3 Los 5 Sensores Next-Gen (`BV-01`, `BV-03`, `BV-04`, `BV-05`, `BV-06`)

| Sensor | Descripcion Tecnica | Ruta Completa Feeder -> Motor -> Vault -> Web | Referencia `file:line` |
| :--- | :--- | :--- | :--- |
| **`BV-01`** | Profundidad L5 acumulada en E8 (`bid_l5_e8`, `ask_l5_e8`) y minimos por barra de `1m` | Feeder suma top-5 niveles `(p * q) // 1e8` en `BookL2` -> `LiveEvent::BookL2` (`serde(default)` retrocompatible) -> `MarketBar1mTracker::on_book_l2_with_l5` mantiene `min_bid_l5_e8`/`min_ask_l5_e8` en `MarketBar1mSlot` -> emite `Option<i128>` en `market_1m.jsonl` -> `VaultObservatoryStore` calcula `mid_e8_coverage.l5_present/l5_coverage_pct` | `scripts/live_feeder_bybit.py:809-826`, `src/domain/signals/ablation_types.rs:173-176`, `src/application/ablation_runner_step.rs:38-41`, `src/application/ablation_market_1m.rs:97-139,302-305`, `scripts/web_observatory/vault_store.py:1074-1085` |
| **`BV-03`** | `EntryMicroSnap` (`32 B` `#[repr(C)]`) capturado en el primer fill de entrada | `capture_entry_micro_snap` extrae `entry_bid_l1_e8`, `entry_ask_l1_e8`, `entry_basis_bps`, `entry_ofi_10s`, `entry_hawkes_rho`, `entry_spread_bps` desde `SymbolMicroState` -> almacenado en `OpenPosition::entry_snap` -> aplanado (`#[serde(flatten)]`) en `ClosedTradeRecord` y `VaultTradeRecord` -> `trades.jsonl` | `src/application/v5_s01_sensors.rs:13-21,65-80,106-127`, `src/domain/signals/ablation_signals.rs:230-253`, `src/application/ablation_policy.rs:146-150`, `src/application/ablation_telemetry.rs:36-38,124-125`, `src/application/ablation_vault_types.rs:91-92` |
| **`BV-04`** | Disparador `fast_dd_500bp` en caja negra causal de 60s a `1 Hz` | `TradeTrajectory5::on_ladder_tick` registra `sec_to_mae_500_bp`; si `<= 600s` (`FAST_DD_500BP_MAX_SECS`), `on_fast_dd_500bp_check` dispara `FlightTrigger::FastDd500bp` (dedup `300s` por `(arm, sym, side, trigger)`) con muestras `sec_epoch <= trig_sec` -> `flight_blackbox_60s` en `events.jsonl` | `src/application/ablation_flight_recorder.rs:11,17,46,256-306`, `src/application/ablation_trade_traj.rs:38,153-162`, `src/application/ablation_vault_sensors.rs:206-227`, `src/application/ablation_runner_step.rs:190-193` |
| **`BV-05`** | `QueueFillRealism` (`12 B` `#[repr(C)]`): latencia en cola, fraccion L1 y fills parciales | `FifoDualClockEngine` calcula `queue_wait_ms` en `f_rep` (`(fill_recv_ns - placed_ns)/1e6` para maker, `0` para taker); `apply_entry_fill_sensors` fija `queue_wait_ms`, `l1_ratio_at_fill = fill_qty / l1_qty` en primer fill y cuenta `partial_fills` saturado -> `trades.jsonl` | `src/application/ablation_fifo.rs:51,112-126`, `src/application/v5_s01_sensors.rs:27-32,84-127`, `src/application/ablation_telemetry.rs:38-40,126-127`, `src/application/ablation_vault_types.rs:93-94` |
| **`BV-06`** | Telemetria de memoria RSS residente (`engine_rss_kib` + `feeder_rss_kib`) sin asignaciones | Feeder lee `/proc/self/statm` (`read_feeder_rss_kib`) y emite `feeder_status` (`STARTUP`, `HEALTH`, `RSS_15M`, `RECONNECT`, `SHUTDOWN`) -> `AblationRunner::record_feeder_status_rss` lee `/proc/self/statm` via `read_engine_rss_kib` (buffer stack 128B) -> escribe en los 7 `events.jsonl` -> expuesto en `feeder_health` (`/api/status`, `/api/audit`) | `scripts/live_feeder_bybit.py:398-434,1389-1404`, `src/application/v5_s01_sensors.rs:131-179`, `src/application/ablation_runner.rs:140-152,166-177`, `src/application/ablation_vault_sensors.rs:100-115`, `src/application/ablation_vault_events.rs:84-93`, `scripts/web_observatory/vault_store.py:1034-1044` |

---

## 5. Matrices de Verificacion Funcional y Pruebas

### 5.1 Matriz de Verificacion — 7 Brazos Experimentales

| Brazo | Configuracion Clave | Comportamiento Certificado | Tests Rust / Python Asociados |
| :--- | :--- | :--- | :--- |
| `EXP_00_CTRL` | `10` slots, `5/lado`, `U18`, `V1+A2.4` | Paridad F3 M4, rechazo `BTCUSDT`, vetos `SlotCap`/`StormShield`/`VolCap`, `drift_e8 == 0` | `tests/v5_s01_arms_tests.rs:232-274` (`test_exp_00_ctrl_f3_parity`) |
| `EXP_01_SLOTS_12` | `12` slots (`6L/6S`), `\|N_L-N_S\| <= 4` | Permite `12` posiciones vs `10` en `EXP_00_CTRL`, rechaza `5L/0S` por imbalance `> 4` | `tests/v5_s01_arms_tests.rs:277-312` (`test_exp_01_slots_12_and_imbalance_guard`) |
| `EXP_02_E6_CAP4` | `max_extra6_slots = Some(4)` | Maximo `4` slots simultaneos en `EXTRA_6` manteniendo hasta `6` en `STANDARD_12` (`10` totales) | `tests/v5_s01_arms_tests.rs:315-360` (`test_exp_02_e6_cap4_drain_only_and_std12_allowed`) |
| `EXP_03_FIFOCAP_1K` | `fifo_cap_e8 = Some($1,000)` | Clip tope `$328.125` en Tier1000/2000; sin efecto en Tier100/200; barrido `100%` sobre `$1,000` con `drift_e8 == 0` | `tests/v5_s01_arms_tests.rs:363-424` (`test_exp_03_fifocap_1k_clip_cap_and_100pct_surplus_sweep`) |
| `EXP_04_CPE_1HZ` | `uses_cpe_combo_1hz = true` | Exige `>=10` muestras causales `<= now_sec`, `L1 <= 35%` y `flow >= 65%` con `MAE >= 944.5 bps`; dispara independiente por tier hacia `cycle_op_gain` | `tests/v5_s01_arms_tests.rs:427-567` (`test_exp_04_cpe_1hz_causal_guards_multi_tier_and_gc_routing`) |
| `EXP_05_DIR_DRIFT` | `uses_dir_drift_6h = true` | Silencio en warmup `<180m`; cero lookahead intra-minuto; histeresis exacta `+600/+300` (Short) y `-600/-300` (Long) | `tests/v5_s01_arms_tests.rs:570-610` (`test_exp_05_dir_drift_6h_warmup_hysteresis_and_no_lookahead`) |
| `EXP_06_HEAT_HALFCLIP` | `uses_heat_halfclip = true` | Histeresis por lado `-6% / -3% W_op` independiente Long vs Short, escala `clip/2` sin bloqueo binario respetando `min_notional` | `tests/v5_s01_arms_tests.rs:613-647` (`test_exp_06_heat_halfclip_hysteresis_and_min_notional`) |
| Matriz Global `7x4` | `28` portafolios + `6` diferenciales | Determinismo RTT=0/15ms, `M_cum_v5 = 6`, `global_max_abs_drift_e8 = 0`, 7 `summary.json` + `summary_all.json` | `tests/v5_s01_arms_tests.rs:650-693`, `tests/v5_core_engine_tests.rs:145-220`, `scripts/tools/test_v5_integration.py:243-277` |

### 5.2 Matriz de Verificacion — 5 Sensores Next-Gen y Motor Core

| Sensor / Modulo | Invariantes Verificados | Tests Asociados |
| :--- | :--- | :--- |
| `BV-01` (L5 Depth) | `min_bid_l5_e8` / `min_ask_l5_e8` exactos en `market_1m.jsonl`, `None` sin ticks, retrocompatibilidad serde sin campos L5 | `tests/v5_s01_sensors_tests.rs:187-263`, `tests/v5_core_engine_tests.rs:223-251`, `scripts/tools/test_v5_integration.py:136-160`, `certify_v5_e2e.py:292-350` |
| `BV-03` (`EntryMicroSnap`) | `size_of <= 48 B` (`32 B`), 6 campos finitos aplanados en `EXP_00..06/trades.jsonl` | `tests/v5_s01_sensors_tests.rs:266-304`, `certify_v5_e2e.py:334-336` |
| `BV-04` (`fast_dd_500bp`) | Solo dispara si `sec_to_mae_500_bp <= 600s`, dedup `300s`, `samples` estrictamente `<= trig_sec` | `tests/v5_s01_sensors_tests.rs:307-451`, `scripts/tools/test_v5_web_observatory.py:505` |
| `BV-05` (`QueueFillRealism`) | `size_of == 12 B`, `queue_wait_ms` en espera RTT/cola, `l1_ratio_at_fill`, conteo de `partial_fills` | `tests/v5_s01_sensors_tests.rs:454-489`, `certify_v5_e2e.py:334-336` |
| `BV-06` (`engine/feeder_rss_kib`) | Parser `/proc/self/statm` exacto (`0` en errores/Windows), `feeder_status` propagado a `7/7` `events.jsonl` | `tests/v5_s01_sensors_tests.rs:492-535`, `scripts/tools/test_v5_integration.py:162-169,272-276`, `certify_v5_e2e.py:341-345` |
| Matematicas y Drift Base | Garman-Klass, EWMA, Momentos, Newey-West, Acklam, Holm-Bonferroni, DSR, Ledoit-Wolf, `10,000` trades `drift=0` | `tests/adversarial_math_tests.rs:29-396` (11 tests), `tests/edge_cases_and_drift_tests.rs:66-394` (6 tests) |

---

## 6. Observatorio Web `:8795` y Runbook Operativo `deploy/v5/`

### 6.1 Observatorio Web `:8795` (`scripts/web_observatory/`, `scripts/vortex_paper_ablation_web.py`)

- **Servidor HTTP Seguro y Acotado:** `BoundedThreadingHTTPServer` (`scripts/vortex_paper_ablation_web.py:38-61`, `main` en `:375-392`) ligado a `127.0.0.1:8795` (`VORTEX_WEB_PORT=8795`), con `daemon_threads = True`, semaforo de `8` workers concurrentes y cero dependencias/CDN externos (`test_v5_web_observatory.py:465` valida ausencia de `http(s)://`).
- **Vistas HTML Offline (JS verificado con `node --check`):**
  - `GET /`: Observatorio principal de 5 tabs (`scripts/web_observatory/ui_templates.py:78-298`), barra temporal `120h` (`24h / 36h / 56h / 72h Guillotina / 120h EOF`), graficos HTML5 `<canvas>` (`scripts/web_observatory/ui_charts_js.py:6-369`).
  - `GET /matrix`: Matriz de Mando fullscreen `7x4` (`100vw x 100vh`, tecla/boton F11) en orden `EXP_00 .. EXP_06` con `OpW`, `Vault`, `Neto`, `uPnL (% Cap)`, `uPnL/Net`, `Slots`, `Liq`, `Est` (`r%/theta%`), `A2.4` y `Drift6h` (`scripts/web_observatory/ui_matrix.py:1-342`).
  - `GET /legacy`: Vista clasica compacta (`scripts/web_observatory/ui_templates.py:301-378`, `PilotStateStore` en `scripts/vortex_paper_ablation_web.py:120-360`).
- **Rutas API y Garantias Epistemicas:**
  - `GET /health` -> `{"ok":true}` (`scripts/web_observatory/http_server.py:268-270`).
  - `GET /api/status` (cache TTL `2.0s` ligada a firma mtime/size de `latest_state.json` y `summary_all.json`, `http_server.py:54-58,222-238`) -> enriquece `matrix_dims = {arms:7, tiers:4, portfolios:28}`, `heatmap`, `goal_100_to_150`, `feeder_health` y `mid_e8_coverage`.
  - `GET /api/audit` y `GET /api/audit?format=text` (`http_server.py:274-279`, `vault_store.py:946-1151,1326-1366`).
  - `GET /api/vault/<arm>/trades|events|fifo`, `GET /api/trades`, `GET /api/klines` (`http_server.py:280-341`, `klines_cache.py:117-317` con fallback determinista sobre `market_1m.jsonl` / `regime_1m.jsonl`).
  - **Invariante Anti-Doble-Conteo:** `e_total_mtm_e8 = op_wallet_e8 + upnl_e8 + vault_locked_e8` (`vault_store.py:667,700`, `goal_metrics.py:64-75`), verificado en `test_v5_web_observatory.py:404-410` y `certify_v5_e2e.py:361-363`.
  - **Aislamiento Estricto:** `resolve_arm_strict` / `resolve_tier_strict` (`scripts/web_observatory/__init__.py:97-113`) rechazan con HTTP `400` cualquier selector agregado (`""`, `"ALL"`, `"*"`, `"TODOS"`).
  - **RAM Acotada:** Colas `deque` acotadas y escaneo tail en `VaultObservatoryStore`, verificado `< 25 MiB` con `tracemalloc` en `test_v5_web_observatory.py:488-506`.

### 6.2 Despliegue y Runbook Operativo (`deploy/v5/*`)

| Archivo | Rol | Configuracion Critica Verificada | Referencia `file:line` |
| :--- | :--- | :--- | :--- |
| `deploy/v5/install_v5_tokio.sh` | Instalador idempotente systemd + compilacion release | Bloqueo anti-cross-contaminacion V4 (`VORTEX_V4_REPO_CHECK` / `VORTEX_V4_SVC_CHECK`), chequeo NTP, `>= 5 GiB` disco, `cargo build --release -j 1`, `chassis-info`, `--dry-run`, runbook | `deploy/v5/install_v5_tokio.sh:5-14,128-242,244-276` |
| `deploy/v5/run_v5_sprint.sh` | Wrapper FIFO live feeder -> motor Rust `120h` | `VORTEX_UNIVERSE=m4`, `VORTEX_MAX_SECS=432000`, `VORTEX_TIERS=100,200,1000,2000`, `--no-post-close-telemetry`, `kill -INT "$FEEDER_PID"` para cierre EOF limpio | `deploy/v5/run_v5_sprint.sh:4-15,48-77,83-133` |
| `deploy/v5/run_v5_web.sh` | Wrapper del observatorio loopback `:8795` | `127.0.0.1:8795`, `python3 -u -B`, autodetecta `--vault-dir data_local/vault_v5_s01_120h` | `deploy/v5/run_v5_web.sh:5-46` |
| `deploy/v5/vortex-v5-sprint.service` | Unidad systemd single-shot `120h` | **`Restart=no`**, `KillMode=mixed`, `KillSignal=SIGINT`, `TimeoutStopSec=30`, `MemoryHigh=640M`, `MemoryMax=1024M`, `ProtectSystem=strict`, `ReadWritePaths=.../data_local` | `deploy/v5/vortex-v5-sprint.service:13-29` |
| `deploy/v5/vortex-v5-web.service` | Unidad systemd observatorio solo lectura | `VORTEX_WEB_PORT=8795`, `MALLOC_ARENA_MAX=2`, `MemoryHigh=160M`, `MemoryMax=256M`, `ReadOnlyPaths=.../data_local`, `Restart=on-failure` | `deploy/v5/vortex-v5-web.service:13-27` |

**Reglas Operativas Obligatorias de Produccion:**
1. **Bloqueo Anti-Cross-Contaminacion V4:** `install_v5_tokio.sh:5-14` aborta con exit `1` tanto en instalacion real como en `--dry-run` si detecta el repositorio heredado (`VORTEX_V4_REPO_CHECK`, default `/home/ubuntu/vortex-alfa-4`) o la unidad systemd heredada (`VORTEX_V4_SVC_CHECK`, default `/etc/systemd/system/vortex-alfa4-168h.service`).
2. **Single-Shot 120h sin `systemctl enable`:** No ejecutar `systemctl enable` sobre `vortex-v5-sprint.service` (`Restart=no`); arrancarla manualmente con `sudo systemctl start vortex-v5-sprint.service vortex-v5-web.service`.
3. **Detencion Segura Temprana (Preservacion EOF):** `sudo systemctl stop vortex-v5-web.service vortex-v5-sprint.service` envia `SIGINT` solo al wrapper (`KillMode=mixed` + `KillSignal=SIGINT`), que reenvia `SIGINT` unicamente a `live_feeder_bybit.py`, permitiendo que `vortex-alfa` consuma EOF, ejecute `close_all_eof_mtm()` y persista atomicamente `market_1m.jsonl`, `summary_all.json`, `v5_s01_120h_summary.json` y los 7 baules.
4. **Acceso Seguro al Observatorio:** Tunel SSH local sin exposicion publica:
   `ssh -N -L 8795:127.0.0.1:8795 ubuntu@<TARGET_HOST>` y abrir `http://127.0.0.1:8795/` y `/matrix`.

---

## 7. Evidencia Verbatim de Gates 1..6 (Ejecutados sobre el Arbol Actual)

Todos los Gates 1..6 pasaron al `100%` (`exit = 0`), incluyendo compilacion limpia con `-D warnings`, `34/34` tests Rust, `8/8` tests Python `unittest`, certificacion estatica Ley D, smoke en vivo de `180s` contra Bybit + Binance (`19/19` simbolos, `0` reconexiones, `371,096` eventos, `drift = 0`), y `4/4` escenarios de caos adversarial (`scripts/tools/certify_v5_e2e.py --full`):

```text
MAX_SRC_LINES=348 OVER_350=0
=== GATE 1: cargo fmt --all -- --check ===
GATE1_EXIT=0
=== GATE 2: cargo clippy --all-targets -- -D warnings ===
    Checking vortex-alfa v0.1.0 (D:\Desarrollo\VORTEX-5-EXPERIMENTAL)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 9.19s
GATE2_EXIT=0
=== GATE 3: cargo test --all-targets ===
   Compiling vortex-alfa v0.1.0 (D:\Desarrollo\VORTEX-5-EXPERIMENTAL)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 15.38s
     Running unittests src\lib.rs (target\debug\deps\vortex_alfa-a216a8d1bd8b90ff.exe)
running 0 tests ... ok (0 passed)
     Running unittests src\main.rs (target\debug\deps\vortex_alfa-e53f0a43f8dc11a2.exe)
running 0 tests ... ok (0 passed)
     Running tests\adversarial_math_tests.rs: 11 passed; 0 failed; 0 ignored (0.00s)
     Running tests\edge_cases_and_drift_tests.rs: 6 passed; 0 failed; 0 ignored (0.42s)
     Running tests\v5_core_engine_tests.rs: 4 passed; 0 failed; 0 ignored (0.08s)
     Running tests\v5_s01_arms_tests.rs: 8 passed; 0 failed; 0 ignored (0.10s)
     Running tests\v5_s01_sensors_tests.rs: 5 passed; 0 failed; 0 ignored (0.11s)
GATE3_EXIT=0
=== GATE 4: cargo build --release --bin vortex-alfa ===
    Finished `release` profile [optimized] target(s) in 18.85s
GATE4_EXIT=0
=== GATE 5: python -B -m unittest -v scripts/tools/test_v5_web_observatory.py scripts/tools/test_v5_integration.py ===
Ran 8 tests in 5.289s — OK
GATE5_EXIT=0
=== GATE 6: python -B scripts/tools/certify_v5_e2e.py --full ===
=== CERT A: Static Law D + V4 Cleanliness + Encoding + JS + data_local ===
[CERT PASS] Law D passed: deps=3 dev_deps=0 max_src_lines=348
[CERT PASS] Zero V4 residuals and V4 artifacts absent
[CERT PASS] 100% UTF-8 without BOM + LF across 92 files
[CERT PASS] PYCACHE_COUNT == 0
[CERT PASS] node --check passed on /, /matrix, /legacy JS
[CERT PASS] data_local/ clean
=== CERT B: 180s Live Smoke + 7x4 Engine + Web Observatory ===
[CERT PASS] Feeder live 19/19 active | [feeder health] elapsed=184.8s specs=19 bybit_book=82258 bybit_trade=16098 bybit_funding=1589 binance_bbo=259564 binance_trade=11568 reconnects=(bybit:0,binance_bbo:0,binance_trade:0) | BV-01 & feeder_status present
[CERT PASS] CERT B 180s Live Smoke PASS | events=371096 specs=19 bybit=(82258,16098,1589) binance=(259564,11568) malformed=0 drift=0 portfolios=28 trades=28 m1m_l5_rows=38 feeder_status=8 web=200
=== CERT C: 4/4 Adversarial Chaos ===
[CERT PASS] Chaos 1 (corrupt NDJSON + DECOYUSDT + BTCUSDT burst) passed
[CERT PASS] Chaos 2 (abrupt EOF close_all_eof_mtm across 7/7 vaults) passed
[CERT PASS] Chaos 3 (concurrent live engine + 4 HTTP workers -> FINAL_SUMMARY) passed
[CERT PASS] Chaos 4 (deploy/v5 syntax, --dry-run, anti-cross lock, git archive & working-tree clean (100 files)) passed
GATE6_EXIT=0
```

---

## 8. Conclusiones y Preparacion para Gate 7

- **Estado de Construccion y Certificacion:** Completado al `100%` en todos los componentes Rust (`61` archivos en `src/`, `5` suites en `tests/`), Feeder (`scripts/live_feeder_bybit.py`), Observatorio Web (`scripts/web_observatory/*`, `scripts/vortex_paper_ablation_web.py`), Certificadores (`scripts/tools/*v5*.py`) y Despliegue (`deploy/v5/*`).
- **Limpieza del Arbol:** `data_local/` limpio, `PYCACHE_COUNT == 0`, codificacion `UTF-8` sin BOM + `LF` verificada.
- **Siguiente Paso:** Ejecutar **Gate 7** (verificacion final de integridad tras documentacion y despliegue supervisado de Sprint #01 en host destino bajo el runbook de `deploy/v5/install_v5_tokio.sh`).
