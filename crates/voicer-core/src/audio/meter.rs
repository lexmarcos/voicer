//! Level metering: block peak/RMS, dBFS conversion and peak-hold ballistics.

/// Floor of every meter, in dBFS.
pub const FLOOR_DB: f32 = -60.0;
/// Peak hold time before the hold marker starts falling.
pub const HOLD_SECONDS: f32 = 1.5;
/// Fall rate of the hold marker after the hold time.
pub const FALL_DB_PER_SECOND: f32 = 20.0;
/// |x| at or above this counts as clipping.
pub const CLIP_LEVEL: f32 = 0.999;

pub fn to_dbfs(linear: f32) -> f32 {
    if linear <= 0.0 { FLOOR_DB } else { (20.0 * linear.log10()).max(FLOOR_DB) }
}

/// Map dBFS to 0..1 for drawing a meter bar (linear in dB above the floor).
pub fn db_to_unit(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockStats {
    pub peak: f32,
    pub rms: f32,
    pub clipped: bool,
}

pub fn block_stats(x: &[f32]) -> BlockStats {
    if x.is_empty() {
        return BlockStats::default();
    }
    let (mut peak, mut sq) = (0.0f32, 0.0f64);
    for &v in x {
        peak = peak.max(v.abs());
        sq += (v as f64) * (v as f64);
    }
    BlockStats { peak, rms: (sq / x.len() as f64).sqrt() as f32, clipped: peak >= CLIP_LEVEL }
}

/// Peak-hold marker: jumps up instantly, holds, then falls at a constant dB rate.
#[derive(Clone, Copy, Debug)]
pub struct PeakHold {
    pub db: f32,
    held_for: f32,
}

impl Default for PeakHold {
    fn default() -> Self {
        PeakHold { db: FLOOR_DB, held_for: 0.0 }
    }
}

impl PeakHold {
    pub fn update(&mut self, peak_db: f32, dt: f32) -> f32 {
        if peak_db >= self.db {
            self.db = peak_db;
            self.held_for = 0.0;
        } else {
            self.held_for += dt;
            if self.held_for > HOLD_SECONDS {
                self.db = (self.db - FALL_DB_PER_SECOND * dt).max(peak_db).max(FLOOR_DB);
            }
        }
        self.db
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_at_minus_6_reads_minus_9_rms() {
        let amp = 10f32.powf(-6.0 / 20.0);
        let x: Vec<f32> = (0..48_000).map(|i| amp * (i as f32 * 0.1).sin()).collect();
        let s = block_stats(&x);
        assert!((to_dbfs(s.peak) + 6.0).abs() < 0.01);
        assert!((to_dbfs(s.rms) + 9.03).abs() < 0.02, "rms {}", to_dbfs(s.rms));
        assert!(!s.clipped);
    }

    #[test]
    fn clip_detected() {
        assert!(block_stats(&[0.0, -1.0, 0.2]).clipped);
    }

    #[test]
    fn hold_then_fall() {
        let mut h = PeakHold::default();
        h.update(-3.0, 0.01);
        // still held after 1.4 s of silence
        for _ in 0..140 {
            h.update(FLOOR_DB, 0.01);
        }
        assert_eq!(h.db, -3.0);
        // after the hold, falls at 20 dB/s: 1 more second → about -23 dB
        for _ in 0..110 {
            h.update(FLOOR_DB, 0.01);
        }
        assert!((h.db + 21.0).abs() < 2.5, "{}", h.db);
    }

    #[test]
    fn unit_mapping() {
        assert_eq!(db_to_unit(0.0), 1.0);
        assert_eq!(db_to_unit(-60.0), 0.0);
        assert_eq!(db_to_unit(-90.0), 0.0);
        assert!((db_to_unit(-30.0) - 0.5).abs() < 1e-6);
    }
}
