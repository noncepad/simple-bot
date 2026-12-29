//! What the bot has seen, against the trades its strategy would make.
//!
//! A strategy's first feature (read-data) reads the market and decides
//! trades without placing any: each decision is a `signal:` line, logged
//! through [`Summary::signal`] so every strategy logs it the same way and
//! it is counted. Once a minute, [`Summary::tick`] logs a `summary:` line:
//! the account updates and transactions the bot has seen, and how many
//! signals of each kind it logged. A run with no signal still shows, from
//! the summary, whether the bot saw the market at all.
//!
//! # The log
//! ```text
//! signal: action=enter token=<mint> price_sol=0.00100001 reason=cross_up
//! summary: accounts=1520 transactions=12 signals=3 hit_enter=2 hit_exit=1
//! ```
//! `action` names the kind of trade (`enter`, `exit`, `stop_loss`, ...),
//! `token` is the mint's base58 text, and the rest are name=value pairs
//! the strategy chooses. flow's read-data test reads both lines.

use std::collections::BTreeMap;

use crate::log_info;

/// How often `tick` logs a `summary:` line, in milliseconds.
pub(crate) const SUMMARY_EVERY_MS: f64 = 60_000.0;

/// Counts of what the bot saw, and of the signals it logged by action.
#[derive(Debug, Default)]
pub(crate) struct Summary {
    pub(crate) accounts: u64,
    pub(crate) transactions: u64,
    pub(crate) hits: BTreeMap<String, u64>,
    /// When the last `summary:` line was logged; `None` before the first
    /// tick.
    pub(crate) last_logged_ms: Option<f64>,
}

impl Summary {
    /// One account update seen (a pool, a vault, any subscribed account).
    pub(crate) fn on_account(&mut self) {
        self.accounts += 1;
    }

    /// One transaction seen in an update.
    pub(crate) fn on_transaction(&mut self) {
        self.transactions += 1;
    }

    /// Logs a trade the strategy would make, and counts it under `action`:
    /// `signal: action=<action> token=<token> <details>`. `details` is
    /// name=value pairs separated by spaces, "" for none.
    // Unused until a strategy's read-data feature calls it.
    #[allow(dead_code)]
    pub(crate) fn signal(&mut self, action: &str, token: &str, details: &str) {
        log_info!("{}", signal_line(action, token, details));
        *self.hits.entry(action.to_string()).or_default() += 1;
    }

    /// Logs a `summary:` line when `SUMMARY_EVERY_MS` has passed since
    /// the last one; the first tick only starts the clock. Call it from
    /// evaluate_inner.
    pub(crate) fn tick(&mut self, now_ms: f64) {
        match self.last_logged_ms {
            None => self.last_logged_ms = Some(now_ms),
            Some(last) if now_ms - last >= SUMMARY_EVERY_MS => {
                log_info!("{}", self.line());
                self.last_logged_ms = Some(now_ms);
            }
            Some(_) => {}
        }
    }

    /// The `summary:` line for the counts so far.
    pub(crate) fn line(&self) -> String {
        let signals: u64 = self.hits.values().sum();
        let mut out = format!(
            "summary: accounts={} transactions={} signals={}",
            self.accounts, self.transactions, signals
        );
        for (action, n) in &self.hits {
            out.push_str(&format!(" hit_{action}={n}"));
        }
        out
    }
}

/// The `signal:` line for one decision.
#[allow(dead_code)]
pub(crate) fn signal_line(action: &str, token: &str, details: &str) -> String {
    let details = details.trim();
    if details.is_empty() {
        format!("signal: action={action} token={token}")
    } else {
        format!("signal: action={action} token={token} {details}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_lines() {
        assert_eq!(
            signal_line("enter", "Y1mv", "price_sol=0.001 reason=cross_up"),
            "signal: action=enter token=Y1mv price_sol=0.001 reason=cross_up"
        );
        assert_eq!(
            signal_line("exit", "Y1mv", " "),
            "signal: action=exit token=Y1mv"
        );
    }

    #[test]
    fn counts_by_action() {
        let mut s = Summary::default();
        s.on_account();
        s.on_account();
        s.on_transaction();
        s.signal("enter", "Y1mv", "");
        s.signal("exit", "Y1mv", "");
        s.signal("enter", "H9uT", "");
        assert_eq!(
            s.line(),
            "summary: accounts=2 transactions=1 signals=3 hit_enter=2 hit_exit=1"
        );
    }

    #[test]
    fn ticks_once_a_minute() {
        let mut s = Summary::default();
        s.tick(1_000.0);
        assert_eq!(s.last_logged_ms, Some(1_000.0));
        s.tick(30_000.0);
        assert_eq!(s.last_logged_ms, Some(1_000.0));
        s.tick(61_000.0);
        assert_eq!(s.last_logged_ms, Some(61_000.0));
    }
}
