//! The strategy's test of its trades, run in test mode (`TEST_MODE=true`,
//! see `brain::testmode`). **This file is the strategy's to write**: the
//! test-trades feature replaces the example below with a test of the
//! trades the strategy itself makes - its own pools and tokens, entering a
//! small position and exiting it - and ends it with `test_pass` or
//! `test_fail`.
//!
//! The example: SOL into USDC and back, a little SOL (`FIRST_AMOUNT`, at
//! most a tenth of what the bot holds), each leg done when its output
//! shows in the bot's vault, sent again if nothing shows after `SETTLE`.
//!
//! Rules for a test:
//! - `run_test_scenario` is called once per evaluation while the test
//!   runs: keep its state in `TestScenario` and do one step per call.
//! - Send swaps with `test_send`, read balances with `test_balance` (and
//!   `test_watch` a token's vault before trading into it, unless it is SOL
//!   or USDC).
//! - End with `test_pass` once the trades it needs have landed, or
//!   `test_fail` with the reason. A test that doesn't end within
//!   `TEST_DURATION` fails. Set `TEST_DURATION` longer only if the test
//!   needs it (flow waits at most 20 minutes).
use std::time::{Duration, Instant};

use crate::brain::state::StateHelper;

/// How long the test may run before it fails. 5 minutes; longer only if
/// the strategy's test needs it, at most 20 minutes.
pub(crate) const TEST_DURATION: Duration = Duration::from_secs(300);

/// Time for the bot's pools and vaults to arrive before the first trade.
const START_AFTER: Duration = Duration::from_secs(30);

/// How much SOL the first leg spends, in lamports.
const FIRST_AMOUNT: u64 = 1_000_000;

/// How long a leg's output may take to show before it is sent again.
const SETTLE: Duration = Duration::from_secs(20);

/// The test's progress, a field of the strategy's `State`.
#[derive(Debug, Default)]
pub(crate) struct TestScenario {
    /// 0: not started, 1: SOL -> USDC sent, 2: USDC -> SOL sent.
    step: u8,
    /// The output vault's balance before the current leg.
    before: u64,
    /// What the current leg spends.
    amount: u64,
    /// When the current leg was last sent.
    sent_at: Option<Instant>,
}

impl StateHelper<'_> {
    /// One step of the test - see this module's doc comment.
    pub(crate) fn run_test_scenario(&mut self, now: Instant) {
        if self.test_elapsed() < START_AFTER {
            return;
        }
        let (sol, usdc) = (self.configuration.mint_sol, self.configuration.mint_usdc);
        match self.state.test_scenario.step {
            0 => {
                let held = self.test_balance(sol);
                let amount = FIRST_AMOUNT.min(held / 10);
                if amount == 0 {
                    self.test_fail("the bot holds no SOL to trade");
                    return;
                }
                let before = self.test_balance(usdc);
                let s = &mut self.state.test_scenario;
                (s.step, s.before, s.amount) = (1, before, amount);
                self.send_leg(sol, usdc, now);
            }
            1 => {
                let got = self
                    .test_balance(usdc)
                    .saturating_sub(self.state.test_scenario.before);
                if got > 0 {
                    let before = self.test_balance(sol);
                    let s = &mut self.state.test_scenario;
                    (s.step, s.before, s.amount) = (2, before, got);
                    self.send_leg(usdc, sol, now);
                } else {
                    self.resend_if_unsettled(sol, usdc, now);
                }
            }
            _ => {
                let got = self
                    .test_balance(sol)
                    .saturating_sub(self.state.test_scenario.before);
                if got > 0 {
                    self.test_pass(&format!("SOL -> USDC -> SOL landed, {got} lamports back"));
                } else {
                    self.resend_if_unsettled(usdc, sol, now);
                }
            }
        }
    }

    fn send_leg(
        &mut self,
        mint_in: crate::graph::AccountId,
        mint_out: crate::graph::AccountId,
        now: Instant,
    ) {
        let amount = self.state.test_scenario.amount;
        self.test_send(mint_in, mint_out, amount);
        self.state.test_scenario.sent_at = Some(now);
    }

    fn resend_if_unsettled(
        &mut self,
        mint_in: crate::graph::AccountId,
        mint_out: crate::graph::AccountId,
        now: Instant,
    ) {
        if self
            .state
            .test_scenario
            .sent_at
            .is_none_or(|t| now.duration_since(t) >= SETTLE)
        {
            self.send_leg(mint_in, mint_out, now);
        }
    }
}
