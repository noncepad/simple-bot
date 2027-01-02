//! The bot's own price for each token flow names, for flow's read-data
//! test to check the strategy's `data:` lines against.
//!
//! flow deploys a read-data test with `PRICE_TOKENS` set to the tokens
//! the feature reads, each with its decimals: `<mint>:<decimals>,...`.
//! Every [`ROUTER_PRICE_EVERY_MS`], [`StateHelper::tick_router_prices`]
//! logs what one whole token of each is worth in SOL by the bot's own
//! price graph, `TradeRouter::liquidity_weighted_median_price`: the
//! liquidity-weighted median over every live pool of the pair, through
//! SOL's pools only when there is no direct one. A thin pool's stale price
//! can't stand for a token unless it holds most of the liquidity, and the
//! price is the live one the strategy sees, from the pools the bot trades.
//!
//! # The log
//! ```text
//! router-price: token=<mint> price_sol=0.0012345
//! router-price: token=<mint> price_sol=none
//! ```
//! `none` while the graph has no live pool for it. flow compares each
//! token's last `data:` price_sol with its last `router-price:` line.
//! Without `PRICE_TOKENS` nothing is logged.
use std::str::FromStr as _;

use solana_sdk::pubkey::Pubkey;

use crate::{brain::state::StateHelper, graph::AccountId, log_info, util::account_id_from_pubkey};

/// The environment variable naming the tokens to price.
pub(crate) const ENV_PRICE_TOKENS: &str = "PRICE_TOKENS";

/// How often the prices are logged, in milliseconds.
pub(crate) const ROUTER_PRICE_EVERY_MS: f64 = 30_000.0;

/// SOL's decimals: a raw SOL amount is lamports.
const SOL_DECIMALS: i32 = 9;

/// One token to price.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PriceToken {
    pub(crate) mint: Pubkey,
    pub(crate) decimals: u8,
}

/// The tokens `PRICE_TOKENS` names and when their prices were last
/// logged.
#[derive(Debug)]
pub(crate) struct RouterPrices {
    pub(crate) tokens: Vec<PriceToken>,
    /// Each token's AccountId, resolved on the first tick:
    /// `account_id_from_pubkey` is a host import, only there once the bot
    /// runs.
    ids: Option<Vec<AccountId>>,
    last_logged_ms: Option<f64>,
}

impl Default for RouterPrices {
    fn default() -> Self {
        Self::new(parse_tokens(
            &std::env::var(ENV_PRICE_TOKENS).unwrap_or_default(),
        ))
    }
}

impl RouterPrices {
    pub(crate) fn new(tokens: Vec<PriceToken>) -> Self {
        Self {
            tokens,
            ids: None,
            last_logged_ms: None,
        }
    }

    /// Whether the prices are due at `now_ms`: every
    /// `ROUTER_PRICE_EVERY_MS`, the first tick only starting the clock
    /// (the pools' accounts arrive in the bot's first seconds). Never
    /// without tokens.
    pub(crate) fn due(&mut self, now_ms: f64) -> bool {
        if self.tokens.is_empty() {
            return false;
        }
        match self.last_logged_ms {
            None => {
                self.last_logged_ms = Some(now_ms);
                false
            }
            Some(last) if now_ms - last >= ROUTER_PRICE_EVERY_MS => {
                self.last_logged_ms = Some(now_ms);
                true
            }
            Some(_) => false,
        }
    }
}

/// The tokens of a `PRICE_TOKENS` value, `<mint>:<decimals>` separated by
/// commas; an entry that isn't one is skipped.
pub(crate) fn parse_tokens(value: &str) -> Vec<PriceToken> {
    value
        .split(',')
        .filter_map(|entry| {
            let (mint, decimals) = entry.trim().split_once(':')?;
            Some(PriceToken {
                mint: Pubkey::from_str(mint.trim()).ok()?,
                decimals: decimals.trim().parse().ok()?,
            })
        })
        .collect()
}

/// Whole SOL per whole token, from a raw price (lamports per raw unit of
/// a token with `decimals`).
pub(crate) fn whole_price(raw: f64, decimals: u8) -> f64 {
    raw * 10f64.powi(i32::from(decimals) - SOL_DECIMALS)
}

/// The `router-price:` line for `mint` at `price_sol`, `none` without one.
pub(crate) fn line(mint: &Pubkey, price_sol: Option<f64>) -> String {
    match price_sol {
        Some(p) => format!("router-price: token={mint} price_sol={p:.10}"),
        None => format!("router-price: token={mint} price_sol=none"),
    }
}

impl StateHelper<'_> {
    /// Logs the `router-price:` lines when they're due. Called from
    /// `evaluate_inner`.
    pub(crate) fn tick_router_prices(&mut self, now_ms: f64) {
        if !self.state.router_prices.due(now_ms) {
            return;
        }
        let sol = self.configuration.mint_sol;
        if sol == AccountId::default() {
            // Not resolved yet (Configuration::set).
            return;
        }
        let prices = &mut self.state.router_prices;
        let ids = prices.ids.get_or_insert_with(|| {
            prices
                .tokens
                .iter()
                .map(|t| account_id_from_pubkey(&t.mint))
                .collect()
        });
        for (token, &id) in prices.tokens.iter().zip(ids.iter()) {
            let price = self
                .state
                .spot_router
                .liquidity_weighted_median_price(id, sol, sol)
                .filter(|p| p.is_finite() && *p > 0.0)
                .map(|raw| whole_price(raw, token.decimals));
            log_info!("{}", line(&token.mint, price));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JUP: &str = "JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN";

    #[test]
    fn parses_the_tokens_flow_names() {
        let got = parse_tokens(&format!(" {JUP}:6 , not-a-mint:6, {JUP}:x,,{JUP}:9"));
        let jup = Pubkey::from_str(JUP).unwrap();
        assert_eq!(
            got,
            vec![
                PriceToken {
                    mint: jup,
                    decimals: 6
                },
                PriceToken {
                    mint: jup,
                    decimals: 9
                },
            ]
        );
        assert!(parse_tokens("").is_empty());
    }

    #[test]
    fn whole_price_uses_both_decimals() {
        // 250 JUP per SOL: 1e9 lamports buy 250e6 raw JUP, so a raw JUP
        // costs 4 lamports, and a whole JUP 1/250 SOL.
        assert!((whole_price(4.0, 6) - 1.0 / 250.0).abs() < 1e-15);
        // A 9-decimal token: raw and whole prices are the same.
        assert!((whole_price(0.5, 9) - 0.5).abs() < 1e-15);
    }

    #[test]
    fn due_every_interval_after_the_first_tick() {
        let mut p = RouterPrices::new(parse_tokens(&format!("{JUP}:6")));
        assert!(!p.due(0.0), "the first tick only starts the clock");
        assert!(!p.due(ROUTER_PRICE_EVERY_MS - 1.0));
        assert!(p.due(ROUTER_PRICE_EVERY_MS));
        assert!(!p.due(ROUTER_PRICE_EVERY_MS + 1.0));
        assert!(p.due(2.0 * ROUTER_PRICE_EVERY_MS + 5.0));
        let mut none = RouterPrices::new(Vec::new());
        assert!(!none.due(0.0) && !none.due(1e9), "nothing to price");
    }

    #[test]
    fn lines_name_the_token_and_price() {
        let jup = Pubkey::from_str(JUP).unwrap();
        assert_eq!(
            line(&jup, Some(0.004)),
            format!("router-price: token={JUP} price_sol=0.0040000000")
        );
        assert_eq!(
            line(&jup, None),
            format!("router-price: token={JUP} price_sol=none")
        );
    }
}
