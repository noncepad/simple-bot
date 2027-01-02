//! Test mode: the strategy's own test of its trades, run when flow deploys
//! the bot with `TEST_MODE=true` (the test-trades feature's test). The
//! test itself - what to trade, in which order, what counts as passing -
//! is the strategy's, in `brain::testscenario`; this module is what every
//! test needs: its clock, sending a swap, reading the vaults, and ending
//! the bot with the test's result.
//!
//! # How a test ends
//! The test must end itself, by calling [`StateHelper::test_pass`] or
//! [`StateHelper::test_fail`], within its own time limit
//! (`testscenario::TEST_DURATION`, 5 minutes unless the strategy needs
//! longer). Past the limit it fails. Either way the bot then stops: the
//! event loop ends and `Component::run` (src/lib.rs) returns `Ok(())` for a
//! pass - the bot server reports a clean exit - or `Err(())` for a fail -
//! "nonzero bot exit".
//!
//! flow fails the test if the bot exits non-zero, if it is still running
//! when flow's own limit (the test's, plus a margin) runs out, or if the
//! bot submitted no trades: no token balance of its trading wallet or
//! delegation moved, and the trading wallet paid no transaction fee.
//!
//! # The log
//! ```text
//! test-mode: start duration_s=300
//! test-mode: sent in=<mint> out=<mint> amount_in=<raw>
//! test-mode: not sent in=<mint> out=<mint> amount_in=<raw>: <why>
//! test-mode: passed: <why>
//! test-mode: failed: <why>
//! ```
//! flow reads `start` for how long to wait, and shows `failed:`'s reason
//! to the next build. Without `TEST_MODE` none of this runs.
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use crate::{
    brain::{state::StateHelper, testscenario::TEST_DURATION},
    graph::{AccountId, SubscriptionQueue},
    log_error, log_info, log_warn, treasury,
    util::pubkey_from_account_id,
};

/// The environment variable that turns test mode on (`true`, `1` or
/// `yes`).
pub(crate) const ENV_TEST_MODE: &str = "TEST_MODE";

/// Whether `value` (the environment variable's) turns test mode on.
pub(crate) fn enabled(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

thread_local! {
    /// The test's result once it has ended: read by `Component::run`
    /// after the event loop stops.
    static VERDICT: Cell<Option<bool>> = const { Cell::new(None) };
}

/// The test's result - `Some(true)` passed, `Some(false)` failed - once it
/// has ended; `None` while it runs, and without test mode.
pub fn verdict() -> Option<bool> {
    VERDICT.with(Cell::get)
}

/// Test mode's clock, a field of the strategy's `State`.
#[derive(Debug)]
pub(crate) struct TestMode {
    enabled: bool,
    duration: Duration,
    start: Option<Instant>,
    ended: bool,
}

impl Default for TestMode {
    fn default() -> Self {
        Self::new(
            enabled(&std::env::var(ENV_TEST_MODE).unwrap_or_default()),
            TEST_DURATION,
        )
    }
}

impl TestMode {
    pub(crate) fn new(enabled: bool, duration: Duration) -> Self {
        Self {
            enabled,
            duration,
            start: None,
            ended: false,
        }
    }

    /// Whether the test is on and hasn't ended.
    pub(crate) fn active(&self) -> bool {
        self.enabled && !self.ended
    }

    /// How long the test has run at `now`; zero before its first tick.
    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        self.start.map_or(Duration::ZERO, |s| now.duration_since(s))
    }

    /// Starts the clock on the first call; whether it started now.
    fn begin(&mut self, now: Instant) -> bool {
        if self.start.is_some() {
            return false;
        }
        self.start = Some(now);
        true
    }

    /// Whether the test's time is up at `now`.
    fn expired(&self, now: Instant) -> bool {
        self.elapsed(now) >= self.duration
    }

    /// Ends the test with `passed`; false if it had already ended.
    fn end(&mut self, passed: bool) -> bool {
        if self.ended {
            return false;
        }
        self.ended = true;
        VERDICT.with(|v| v.set(Some(passed)));
        true
    }
}

/// A mint's pubkey for the log, or its id if it can't be found.
fn key(id: AccountId) -> String {
    pubkey_from_account_id(&id).map_or_else(|| id.to_string(), |p| p.to_string())
}

impl StateHelper<'_> {
    /// Test mode's turn in `evaluate_inner`, before the send-queue drain:
    /// starts the clock, fails the test when its time is up, else runs
    /// the strategy's test (`run_test_scenario`).
    pub(crate) fn tick_test_mode(&mut self) {
        if !self.state.test_mode.active() {
            return;
        }
        let now = Instant::now();
        if self.state.test_mode.begin(now) {
            log_info!(
                "test-mode: start duration_s={}",
                self.state.test_mode.duration.as_secs()
            );
        }
        if self.state.test_mode.expired(now) {
            let secs = self.state.test_mode.duration.as_secs();
            self.test_fail(&format!(
                "the test didn't end within its {secs}s (testscenario::TEST_DURATION)"
            ));
            return;
        }
        self.run_test_scenario(now);
    }

    /// How long the test has run.
    pub(crate) fn test_elapsed(&self) -> Duration {
        self.state.test_mode.elapsed(Instant::now())
    }

    /// Queues a swap of `amount_in` raw `mint_in` for `mint_out` through
    /// the bot's router (`execute_spot_leg`), logging it; whether it was
    /// queued. It goes out with this evaluation's send-queue drain.
    pub(crate) fn test_send(
        &mut self,
        mint_in: AccountId,
        mint_out: AccountId,
        amount_in: u64,
    ) -> bool {
        let leg = format!(
            "in={} out={} amount_in={amount_in}",
            key(mint_in),
            key(mint_out)
        );
        match self.execute_spot_leg(mint_in, mint_out, amount_in) {
            Ok(()) => {
                log_info!("test-mode: sent {leg}");
                true
            }
            Err(e) => {
                log_warn!("test-mode: not sent {leg}: {e}");
                false
            }
        }
    }

    /// The raw balance of `mint` the bot trades with: its delegation's
    /// vault (`treasury::position_owner`), or its wallet without one; 0
    /// before the wallet is known.
    pub(crate) fn test_balance(&mut self, mint: AccountId) -> u64 {
        let Some(wallet) = self.state.wallet() else {
            return 0;
        };
        let owner = treasury::position_owner(wallet);
        self.wallet
            .token_mut()
            .balance(&owner, &mint, false)
            .iter()
            .map(|&(_, amount)| amount)
            .sum()
    }

    /// Subscribes the vaults of `mints` the bot doesn't already watch, so
    /// `test_balance` sees them: SOL's and USDC's are watched from the
    /// start (`set_wallet`). Call it once, before trading into them.
    // For the strategy's test: the example trades only SOL and USDC.
    #[allow(dead_code)]
    pub(crate) fn test_watch(&mut self, mints: &[AccountId]) {
        let Some(wallet) = self.state.wallet() else {
            return;
        };
        let owner = treasury::position_owner(wallet);
        let requests: Vec<_> = mints
            .iter()
            .copied()
            .filter(|&m| m != self.configuration.mint_sol && m != self.configuration.mint_usdc)
            .filter_map(|m| self.wallet.ata_subscribe_request(owner, m))
            .collect();
        if requests.is_empty() {
            return;
        }
        match SubscriptionQueue::subscribe_now(self.graph, requests) {
            Ok(subs) => self.wallet.keep_ata_subscriptions(subs),
            Err(e) => log_warn!("test-mode: vault subscription failed: {e}"),
        }
    }

    /// Ends the test as passed: the bot then stops with a clean exit.
    pub(crate) fn test_pass(&mut self, why: &str) {
        if self.state.test_mode.end(true) {
            log_info!("test-mode: passed: {why}");
        }
    }

    /// Ends the test as failed: the bot then stops with a nonzero exit,
    /// and flow gives `why` to the next build.
    pub(crate) fn test_fail(&mut self, why: &str) {
        if self.state.test_mode.end(false) {
            log_error!("test-mode: failed: {why}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_on_by_true_1_or_yes() {
        for v in ["true", "TRUE", " 1 ", "yes"] {
            assert!(enabled(v), "{v:?}");
        }
        for v in ["", "0", "false", "no"] {
            assert!(!enabled(v), "{v:?}");
        }
    }

    #[test]
    fn the_clock_starts_at_the_first_tick_and_runs_out() {
        let t0 = Instant::now();
        let mut tm = TestMode::new(true, Duration::from_secs(300));
        assert_eq!(tm.elapsed(t0), Duration::ZERO);
        assert!(tm.begin(t0));
        assert!(!tm.begin(t0 + Duration::from_secs(1)));
        assert!(!tm.expired(t0 + Duration::from_secs(299)));
        assert!(tm.expired(t0 + Duration::from_secs(300)));
    }

    #[test]
    fn the_first_result_stands() {
        let mut tm = TestMode::new(true, Duration::from_secs(300));
        assert!(tm.active());
        assert!(tm.end(false));
        assert!(!tm.end(true));
        assert!(!tm.active());
        assert_eq!(verdict(), Some(false));
    }

    #[test]
    fn off_without_test_mode() {
        let tm = TestMode::new(false, Duration::from_secs(300));
        assert!(!tm.active());
    }
}
