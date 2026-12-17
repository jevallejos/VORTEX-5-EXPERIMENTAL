pub const STORM_SHIELD_MAX_SYMBOLS: usize = 24;
pub const STORM_SHIELD_WINDOW_4H_MIN: usize = 240;
pub const STORM_SHIELD_WINDOW_2H_MIN: usize = 120;
pub const STORM_SHIELD_ACTIVATE_MED4H_BPS: f64 = 72.0;
pub const STORM_SHIELD_RELEASE_MED2H_BPS: f64 = 40.0;
pub const STORM_SHIELD_BUCKET_NS: i64 = 60_000_000_000;

/// Zero-alloc causal per-symbol hysteresis shield (A2.4: activate 4h med >= 72, release 2h med <= 40).
#[derive(Clone, Debug)]
pub struct StormShieldTracker {
    rings: [[f32; STORM_SHIELD_WINDOW_4H_MIN]; STORM_SHIELD_MAX_SYMBOLS],
    head: [u16; STORM_SHIELD_MAX_SYMBOLS],
    len: [u16; STORM_SHIELD_MAX_SYMBOLS],
    active: [bool; STORM_SHIELD_MAX_SYMBOLS],
    active_mask: u32,
    last_minute_bucket: [i64; STORM_SHIELD_MAX_SYMBOLS],
    cur_minute_bucket: [i64; STORM_SHIELD_MAX_SYMBOLS],
    cur_sigma_bps: [f32; STORM_SHIELD_MAX_SYMBOLS],
    last_med4h_bps: [f32; STORM_SHIELD_MAX_SYMBOLS],
    last_med2h_bps: [f32; STORM_SHIELD_MAX_SYMBOLS],
}

impl Default for StormShieldTracker {
    fn default() -> Self {
        Self::new()
    }
}

fn window_median_f64(ring: &[f32; STORM_SHIELD_WINDOW_4H_MIN], head: usize, count: usize) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let mut buf = [0.0_f32; STORM_SHIELD_WINDOW_4H_MIN];
    let n = count.min(STORM_SHIELD_WINDOW_4H_MIN);
    for (j, slot) in buf[..n].iter_mut().enumerate() {
        let idx = (head + STORM_SHIELD_WINDOW_4H_MIN - 1 - j) % STORM_SHIELD_WINDOW_4H_MIN;
        *slot = ring[idx];
    }
    let slice = &mut buf[..n];
    slice.sort_unstable_by(f32::total_cmp);
    if n % 2 == 1 {
        f64::from(slice[n / 2])
    } else {
        0.5 * (f64::from(slice[n / 2 - 1]) + f64::from(slice[n / 2]))
    }
}

impl StormShieldTracker {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            rings: [[0.0; STORM_SHIELD_WINDOW_4H_MIN]; STORM_SHIELD_MAX_SYMBOLS],
            head: [0; STORM_SHIELD_MAX_SYMBOLS],
            len: [0; STORM_SHIELD_MAX_SYMBOLS],
            active: [false; STORM_SHIELD_MAX_SYMBOLS],
            active_mask: 0,
            last_minute_bucket: [i64::MIN; STORM_SHIELD_MAX_SYMBOLS],
            cur_minute_bucket: [i64::MIN; STORM_SHIELD_MAX_SYMBOLS],
            cur_sigma_bps: [f32::NAN; STORM_SHIELD_MAX_SYMBOLS],
            last_med4h_bps: [0.0; STORM_SHIELD_MAX_SYMBOLS],
            last_med2h_bps: [0.0; STORM_SHIELD_MAX_SYMBOLS],
        }
    }

    /// Commits one strictly closed 1-minute sample and evaluates A2.4 hysteresis.
    pub fn push_closed_minute(
        &mut self,
        sym_idx: usize,
        minute_bucket: i64,
        sigma_60s_bps: f64,
    ) -> bool {
        if sym_idx >= STORM_SHIELD_MAX_SYMBOLS || minute_bucket <= self.last_minute_bucket[sym_idx]
        {
            return false;
        }
        let val = sigma_60s_bps as f32;
        if !sigma_60s_bps.is_finite() || sigma_60s_bps < 0.0 || !val.is_finite() {
            return false;
        }
        let h = usize::from(self.head[sym_idx]);
        self.rings[sym_idx][h] = val;
        let nh = (h + 1) % STORM_SHIELD_WINDOW_4H_MIN;
        self.head[sym_idx] = nh as u16;
        let n4 = (usize::from(self.len[sym_idx]) + 1).min(STORM_SHIELD_WINDOW_4H_MIN);
        self.len[sym_idx] = n4 as u16;
        self.last_minute_bucket[sym_idx] = minute_bucket;

        let n2 = n4.min(STORM_SHIELD_WINDOW_2H_MIN);
        let med4 = window_median_f64(&self.rings[sym_idx], nh, n4);
        let med2 = window_median_f64(&self.rings[sym_idx], nh, n2);
        self.last_med4h_bps[sym_idx] = med4 as f32;
        self.last_med2h_bps[sym_idx] = med2 as f32;

        if !self.active[sym_idx] {
            if n4 >= STORM_SHIELD_WINDOW_2H_MIN && med4 >= STORM_SHIELD_ACTIVATE_MED4H_BPS {
                self.active[sym_idx] = true;
                self.active_mask |= 1u32 << sym_idx;
            }
        } else if med2 <= STORM_SHIELD_RELEASE_MED2H_BPS {
            self.active[sym_idx] = false;
            self.active_mask &= !(1u32 << sym_idx);
        }
        true
    }

    /// Observes a live tick; commits the prior closed minute on bucket advance (zero lookahead).
    pub fn observe_tick(&mut self, sym_idx: usize, ts_ns: i64, sigma_60s_bps: f64) -> bool {
        if sym_idx >= STORM_SHIELD_MAX_SYMBOLS || ts_ns < 0 {
            return false;
        }
        let bucket = ts_ns / STORM_SHIELD_BUCKET_NS;
        let cur_b = self.cur_minute_bucket[sym_idx];
        if bucket < cur_b {
            return false;
        }
        let mut committed = false;
        if bucket > cur_b {
            if cur_b != i64::MIN {
                let prev = self.cur_sigma_bps[sym_idx];
                if prev.is_finite() && prev >= 0.0 {
                    committed = self.push_closed_minute(sym_idx, cur_b, f64::from(prev));
                }
            }
            self.cur_minute_bucket[sym_idx] = bucket;
            self.cur_sigma_bps[sym_idx] = f32::NAN;
        }
        let v = sigma_60s_bps as f32;
        if sigma_60s_bps.is_finite() && sigma_60s_bps >= 0.0 && v.is_finite() {
            self.cur_sigma_bps[sym_idx] = v;
        }
        committed
    }

    /// Commits pending sample for one symbol whose minute bucket strictly precedes `ts_ns`.
    pub fn flush_symbol_before(&mut self, sym_idx: usize, ts_ns: i64) {
        if sym_idx >= STORM_SHIELD_MAX_SYMBOLS || ts_ns < 0 {
            return;
        }
        let bucket = ts_ns / STORM_SHIELD_BUCKET_NS;
        let cur_b = self.cur_minute_bucket[sym_idx];
        if cur_b != i64::MIN && cur_b < bucket {
            let prev = self.cur_sigma_bps[sym_idx];
            self.cur_sigma_bps[sym_idx] = f32::NAN;
            if prev.is_finite() && prev >= 0.0 {
                let _ = self.push_closed_minute(sym_idx, cur_b, f64::from(prev));
            }
        }
    }

    /// Commits pending samples whose minute bucket strictly precedes `ts_ns`'s bucket.
    pub fn flush_closed_before(&mut self, ts_ns: i64) {
        if ts_ns < 0 {
            return;
        }
        for si in 0..STORM_SHIELD_MAX_SYMBOLS {
            self.flush_symbol_before(si, ts_ns);
        }
    }

    #[must_use]
    pub const fn is_active(&self, sym_idx: usize) -> bool {
        sym_idx < STORM_SHIELD_MAX_SYMBOLS && self.active[sym_idx]
    }

    #[must_use]
    pub const fn active_mask(&self) -> u32 {
        self.active_mask
    }

    #[must_use]
    pub const fn sample_count(&self, sym_idx: usize) -> usize {
        if sym_idx < STORM_SHIELD_MAX_SYMBOLS {
            self.len[sym_idx] as usize
        } else {
            0
        }
    }

    #[must_use]
    pub const fn last_med4h_bps(&self, sym_idx: usize) -> f32 {
        if sym_idx < STORM_SHIELD_MAX_SYMBOLS {
            self.last_med4h_bps[sym_idx]
        } else {
            0.0
        }
    }

    #[must_use]
    pub const fn last_med2h_bps(&self, sym_idx: usize) -> f32 {
        if sym_idx < STORM_SHIELD_MAX_SYMBOLS {
            self.last_med2h_bps[sym_idx]
        } else {
            0.0
        }
    }

    /// Returns the latest `(med4h_bps, med2h_bps)` pair for `sym_idx`, or `(0.0, 0.0)` out of range.
    #[must_use]
    pub const fn current_medians(&self, sym_idx: usize) -> (f32, f32) {
        if sym_idx < STORM_SHIELD_MAX_SYMBOLS {
            (self.last_med4h_bps[sym_idx], self.last_med2h_bps[sym_idx])
        } else {
            (0.0, 0.0)
        }
    }
}
