//! `SlotTime` payload: timing statistics for one window of slots.
//!
//! The bot sends one report per `SLOT_WINDOW` slots, covering
//! `[start_slot, end_slot)`:
//!
//! - `slot_ms`: how many milliseconds each slot took, measured as the gap
//!   between first seeing slot N and first seeing slot N+1 in the
//!   validator's slot-status stream.
//! - `tx_ms`: transaction response time, in milliseconds from the bot
//!   sending a transaction to that signature showing up in a transaction
//!   update. Recorded in the window where it was *seen*.
//! - `tx_unseen`: transactions sent but never seen before they expired.
//!
//! Value layout (all little-endian, 76 bytes):
//!
//! ```text
//! [start_slot u64][end_slot u64]
//! [slot: count u32][mean f64][median f64][stddev f64]
//! [tx:   count u32][mean f64][median f64][stddev f64]
//! [tx_unseen u32]
//! ```
//!
//! Every f64 must be finite; `encode` and `decode` both reject NaN and
//! infinity. A stats block with `count == 0` has all three values at 0.
use crate::{WireError, take};

/// Slots per report.
pub const SLOT_WINDOW: u64 = 1000;

const VALUE_SIZE: usize = 8 + 8 + 2 * (4 + 3 * 8) + 4;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LatencyStats {
    pub count: u32,
    pub mean_ms: f64,
    pub median_ms: f64,
    /// Population standard deviation.
    pub stddev_ms: f64,
}

impl LatencyStats {
    /// Computes stats over `samples`, which it sorts in place. Non-finite
    /// samples are dropped.
    pub fn from_samples(samples: &mut Vec<f64>) -> Self {
        samples.retain(|x| x.is_finite());
        let n = samples.len();
        if n == 0 {
            return Self::default();
        }
        samples.sort_by(f64::total_cmp);
        let mean = samples.iter().sum::<f64>() / n as f64;
        let median = if n % 2 == 1 {
            samples[n / 2]
        } else {
            (samples[n / 2 - 1] + samples[n / 2]) / 2.0
        };
        let var = samples.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / n as f64;
        Self {
            count: u32::try_from(n).unwrap_or(u32::MAX),
            mean_ms: mean,
            median_ms: median,
            stddev_ms: var.sqrt(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SlotTimeReport {
    /// First slot of the window (inclusive).
    pub start_slot: u64,
    /// End of the window (exclusive).
    pub end_slot: u64,
    pub slot_ms: LatencyStats,
    pub tx_ms: LatencyStats,
    pub tx_unseen: u32,
}

fn put_f64(v: &mut Vec<u8>, x: f64) -> Result<(), WireError> {
    if !x.is_finite() {
        return Err(WireError::NotFinite);
    }
    v.extend_from_slice(&x.to_le_bytes());
    Ok(())
}

fn take_u32(b: &mut &[u8]) -> Result<u32, WireError> {
    Ok(u32::from_le_bytes(take(b, 4)?.try_into().unwrap()))
}

fn take_u64(b: &mut &[u8]) -> Result<u64, WireError> {
    Ok(u64::from_le_bytes(take(b, 8)?.try_into().unwrap()))
}

fn take_f64(b: &mut &[u8]) -> Result<f64, WireError> {
    let x = f64::from_le_bytes(take(b, 8)?.try_into().unwrap());
    if !x.is_finite() {
        return Err(WireError::NotFinite);
    }
    Ok(x)
}

impl LatencyStats {
    fn encode(&self, v: &mut Vec<u8>) -> Result<(), WireError> {
        v.extend_from_slice(&self.count.to_le_bytes());
        put_f64(v, self.mean_ms)?;
        put_f64(v, self.median_ms)?;
        put_f64(v, self.stddev_ms)
    }

    fn decode(b: &mut &[u8]) -> Result<Self, WireError> {
        Ok(Self {
            count: take_u32(b)?,
            mean_ms: take_f64(b)?,
            median_ms: take_f64(b)?,
            stddev_ms: take_f64(b)?,
        })
    }
}

impl SlotTimeReport {
    pub(crate) fn encode(&self) -> Result<Vec<u8>, WireError> {
        let mut v = Vec::with_capacity(VALUE_SIZE);
        v.extend_from_slice(&self.start_slot.to_le_bytes());
        v.extend_from_slice(&self.end_slot.to_le_bytes());
        self.slot_ms.encode(&mut v)?;
        self.tx_ms.encode(&mut v)?;
        v.extend_from_slice(&self.tx_unseen.to_le_bytes());
        debug_assert_eq!(v.len(), VALUE_SIZE);
        Ok(v)
    }

    pub(crate) fn decode(mut value: &[u8]) -> Result<Self, WireError> {
        let b = &mut value;
        Ok(Self {
            start_slot: take_u64(b)?,
            end_slot: take_u64(b)?,
            slot_ms: LatencyStats::decode(b)?,
            tx_ms: LatencyStats::decode(b)?,
            tx_unseen: take_u32(b)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_odd() {
        let s = LatencyStats::from_samples(&mut vec![400.0, 380.0, 420.0]);
        assert_eq!(s.count, 3);
        assert_eq!(s.mean_ms, 400.0);
        assert_eq!(s.median_ms, 400.0);
        assert!((s.stddev_ms - (800.0f64 / 3.0).sqrt()).abs() < 1e-9);
    }

    #[test]
    fn stats_even_median_averages_middle_pair() {
        let s = LatencyStats::from_samples(&mut vec![4.0, 1.0, 3.0, 2.0]);
        assert_eq!(s.median_ms, 2.5);
        assert_eq!(s.mean_ms, 2.5);
    }

    #[test]
    fn stats_empty_and_non_finite() {
        assert_eq!(
            LatencyStats::from_samples(&mut vec![]),
            LatencyStats::default()
        );
        let s = LatencyStats::from_samples(&mut vec![f64::NAN, 5.0, f64::INFINITY]);
        assert_eq!((s.count, s.mean_ms, s.stddev_ms), (1, 5.0, 0.0));
    }

    #[test]
    fn value_size() {
        let v = SlotTimeReport::default().encode().unwrap();
        assert_eq!(v.len(), VALUE_SIZE);
        assert_eq!(VALUE_SIZE, 76);
    }
}
