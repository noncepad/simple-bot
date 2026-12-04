//! Measures slot time and transaction response time, and batches them
//! into one `SlotTimeReport` per `SLOT_WINDOW` (1000) slots. See
//! `simple_bot_wire::SlotTimeReport` for what each field means.
//!
//! - **Slot time:** the gap between the first status event for slot N and
//!   the first for slot N+1. Gaps over skipped slots (N to N+k, k > 1) and
//!   stale or out-of-order slots aren't recorded, so the numbers are the
//!   duration of one slot.
//! - **Transaction response time:** from `on_tx_sent` (called right after
//!   `Wallet::drain_and_send` succeeds) to the same signature arriving in
//!   an `Event::Transaction` update (`on_tx_seen`). A transaction not seen
//!   within `TX_EXPIRY_SLOTS` counts as unseen, which is about how long a
//!   blockhash stays valid.
//!
//! Windows are aligned to slot numbers: `[k*1000, (k+1)*1000)`. A report
//! for a window goes out when the first slot of the next window appears.
//! The first window after startup is partial.
//!
//! Time is passed in as milliseconds from any fixed origin, so this module
//! has no host or clock dependency and can be unit-tested natively.
use simple_bot_wire::{LatencyStats, SLOT_WINDOW, SlotTimeReport};
use solana_sdk::clock::Slot;
use std::collections::HashMap;

pub(crate) const TX_EXPIRY_SLOTS: Slot = 150;

type Sig = [u8; 64];

#[derive(Debug, Default)]
pub(crate) struct SlotTimeTracker {
    /// Start of the current window, a multiple of `SLOT_WINDOW`.
    o_window_start: Option<Slot>,
    /// Highest slot seen so far, and when it was first seen.
    o_last: Option<(Slot, f64)>,
    slot_samples: Vec<f64>,
    tx_samples: Vec<f64>,
    /// Sent but not yet seen: signature -> (sent at ms, sent at slot).
    pending: HashMap<Sig, (f64, Slot)>,
    tx_unseen: u32,
}

impl SlotTimeTracker {
    /// Records a slot status event. Returns a report when `slot` starts a
    /// new window.
    pub(crate) fn on_slot(&mut self, slot: Slot, now_ms: f64) -> Option<SlotTimeReport> {
        match self.o_last {
            Some((last, _)) if slot <= last => return None,
            Some((last, t)) if slot == last + 1 => self.slot_samples.push(now_ms - t),
            _ => {}
        }
        self.o_last = Some((slot, now_ms));
        self.expire(slot);

        let window = slot - slot % SLOT_WINDOW;
        match self.o_window_start {
            None => {
                self.o_window_start = Some(window);
                None
            }
            Some(start) if window > start => {
                self.o_window_start = Some(window);
                Some(self.take_report(start, start + SLOT_WINDOW))
            }
            Some(_) => None,
        }
    }

    pub(crate) fn on_tx_sent(&mut self, sig: Sig, now_ms: f64) {
        let slot = self.o_last.map_or(0, |(s, _)| s);
        self.pending.insert(sig, (now_ms, slot));
    }

    pub(crate) fn on_tx_seen(&mut self, sig: &Sig, now_ms: f64) {
        if let Some((sent, _)) = self.pending.remove(sig) {
            self.tx_samples.push(now_ms - sent);
        }
    }

    fn expire(&mut self, slot: Slot) {
        let before = self.pending.len();
        self.pending
            .retain(|_, (_, sent_slot)| slot.saturating_sub(*sent_slot) <= TX_EXPIRY_SLOTS);
        self.tx_unseen += (before - self.pending.len()) as u32;
    }

    fn take_report(&mut self, start_slot: Slot, end_slot: Slot) -> SlotTimeReport {
        let r = SlotTimeReport {
            start_slot,
            end_slot,
            slot_ms: LatencyStats::from_samples(&mut self.slot_samples),
            tx_ms: LatencyStats::from_samples(&mut self.tx_samples),
            tx_unseen: self.tx_unseen,
        };
        self.slot_samples.clear();
        self.tx_samples.clear();
        self.tx_unseen = 0;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_once_per_window_with_slot_stats() {
        let mut t = SlotTimeTracker::default();
        let mut now = 0.0;
        // Start mid-window: slots 1500..2000, 400 ms apart.
        for slot in 1500..2000 {
            assert!(t.on_slot(slot, now).is_none());
            now += 400.0;
        }
        let r = t.on_slot(2000, now).expect("report at window boundary");
        assert_eq!((r.start_slot, r.end_slot), (1000, 2000));
        // 499 gaps inside 1500..1999 plus the 1999 -> 2000 gap.
        assert_eq!(r.slot_ms.count, 500);
        assert_eq!(r.slot_ms.mean_ms, 400.0);
        assert_eq!(r.slot_ms.median_ms, 400.0);
        assert_eq!(r.slot_ms.stddev_ms, 0.0);
        // Next window starts empty.
        let r = (2001..3001).fold(None, |_, s| t.on_slot(s, now + (s - 2000) as f64 * 500.0));
        let r = r.expect("second report");
        assert_eq!((r.start_slot, r.end_slot), (2000, 3000));
        assert_eq!(r.slot_ms.count, 1000);
        assert_eq!(r.slot_ms.mean_ms, 500.0);
    }

    #[test]
    fn skipped_and_stale_slots_are_not_samples() {
        let mut t = SlotTimeTracker::default();
        t.on_slot(10, 0.0);
        t.on_slot(13, 1200.0); // skip of 3: not a sample
        t.on_slot(12, 1300.0); // stale: ignored
        t.on_slot(14, 1600.0); // one sample of 400
        let r = t.on_slot(1000, 2000.0).unwrap();
        assert_eq!(r.slot_ms.count, 1);
        assert_eq!(r.slot_ms.mean_ms, 400.0);
    }

    #[test]
    fn tx_response_and_unseen() {
        let mut t = SlotTimeTracker::default();
        t.on_slot(100, 0.0);
        t.on_tx_sent([1; 64], 10.0);
        t.on_tx_sent([2; 64], 20.0);
        t.on_tx_sent([3; 64], 30.0);
        t.on_tx_seen(&[1; 64], 810.0);
        t.on_tx_seen(&[2; 64], 1020.0);
        t.on_tx_seen(&[9; 64], 1030.0); // not ours: ignored
        t.on_tx_seen(&[1; 64], 2000.0); // already counted: ignored
        // [3] expires once 150+ slots pass.
        t.on_slot(100 + TX_EXPIRY_SLOTS + 1, 60_000.0);
        let r = t.on_slot(1000, 61_000.0).unwrap();
        assert_eq!(r.tx_ms.count, 2);
        assert_eq!(r.tx_ms.mean_ms, 900.0);
        assert_eq!(r.tx_ms.median_ms, 900.0);
        assert_eq!(r.tx_ms.stddev_ms, 100.0);
        assert_eq!(r.tx_unseen, 1);
    }
}
