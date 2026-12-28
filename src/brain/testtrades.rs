//! Test mode: one round trip through every pool the bot's delegation may
//! trade in, so a deployment shows the bot can enter and exit positions
//! before any strategy's own trades are trusted.
//!
//! Off unless the bot is deployed with `TEST_TRADES=1` in its environment
//! (flow sets it for the test-trades check). The strategy's own code runs
//! as usual alongside it.
//!
//! # What it does
//! The delegation's rules list its markets (`treasury::Treasury::markets`,
//! the pools it may trade in). Pool accounts don't carry their mints in a
//! form the bot can look up, so each market's two mints are found from
//! the price updates the bot already gets (`StateChange::Spot`, which
//! names a pool by its two mints) and the router's live pools for that
//! pair (`TradeRouter::direct_quotes`). From SOL, every pool is then
//! walked depth-first: a leg into the pool's other mint (`enter`), the
//! pools beyond that mint the same way, and a leg back (`exit`). For
//! SOL/DEVA and DEVA/DEVB that is SOL->DEVA, DEVA->DEVB, DEVB->DEVA,
//! DEVA->SOL. The first leg spends a little SOL (`FIRST_AMOUNT`, at most a
//! tenth of the SOL vault) and each later leg spends what the leg before
//! it received, so the bot ends up back in SOL, less the pools' fees.
//!
//! A leg goes out through `StateHelper::execute_spot_leg`, one per
//! evaluation, and is done when its output shows in the delegation's
//! vault (`treasury::position_owner`). `execute_spot_leg` returning Ok
//! only queues the swap: if nothing shows after `SETTLE`, the leg is sent
//! again, every `RETRY_EVERY` at most, until `LEG_TIMEOUT`.
//!
//! # The log
//! Every line starts with `test-trade:` -- flow's check reads them:
//! ```text
//! test-trade: plan pools=2 legs=4
//! test-trade: pool=<pubkey> leg=enter in=<mint> out=<mint> amount_in=<raw> sent
//! test-trade: pool=<pubkey> leg=enter in=<mint> out=<mint> amount_in=<raw> amount_out=<raw> ok
//! test-trade: done pools=2 legs=4
//! ```
//! A pool that can't be tested, or a leg that never lands, is a
//! `log_error!` line naming the pool, and the test stops there: each leg
//! spends what the one before it received.
//!
//! The router picks a leg's route: when two of the delegation's pools
//! trade the same pair, the hop lines `execute_spot_leg` logs show which
//! pool a leg really went through.
use std::{
    collections::{BTreeSet, HashSet},
    time::{Duration, Instant},
};

use crate::{
    brain::state::StateHelper,
    graph::{AccountId, SubscriptionQueue},
    log_error, log_info, log_warn,
    trader::dex::update::StateChange,
    treasury,
    util::{account_id_from_pubkey, pubkey_from_account_id},
};

/// The environment variable that turns test mode on (`1`, `true` or `yes`).
pub(crate) const ENV_TEST_TRADES: &str = "TEST_TRADES";

/// How long after the bot starts before planning: the pools' accounts
/// and the vaults' balances arrive in the first seconds.
const START_AFTER: Duration = Duration::from_secs(30);
/// How long after the bot starts it waits for a price from every market
/// before planning with the ones it has.
const PLAN_BY: Duration = Duration::from_secs(120);
/// How long after the vault subscriptions before the first leg, so a
/// vault's balance has arrived before it is read as the leg's baseline.
const VAULT_WAIT: Duration = Duration::from_secs(10);
/// The least time between two tries of a leg.
const RETRY_EVERY: Duration = Duration::from_secs(5);
/// How long a queued leg has to show its output before it is sent again.
const SETTLE: Duration = Duration::from_secs(20);
/// How long a leg may take, all tries together, before the test stops.
const LEG_TIMEOUT: Duration = Duration::from_secs(120);
/// The first leg's amount in lamports (0.001 SOL), at most a tenth of the
/// SOL vault.
const FIRST_AMOUNT: u64 = 1_000_000;

/// Whether `TEST_TRADES` turns test mode on.
pub(crate) fn enabled_by_env() -> bool {
    std::env::var(ENV_TEST_TRADES).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// One of the delegation's markets with its two mints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pool {
    pub(crate) id: AccountId,
    pub(crate) mint_a: AccountId,
    pub(crate) mint_b: AccountId,
}

/// One swap of the test: `mint_in` to `mint_out` through `pool`; `exit`
/// is the swap back out of the pool's other mint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Leg {
    pub(crate) pool: AccountId,
    pub(crate) mint_in: AccountId,
    pub(crate) mint_out: AccountId,
    pub(crate) exit: bool,
}

impl Leg {
    fn name(&self) -> &'static str {
        if self.exit { "exit" } else { "enter" }
    }
}

/// The legs that take `root` through every pool reachable from it and
/// back: depth-first, each pool entered from the mint held, the pools
/// beyond its other mint walked, then exited. Each leg spends what the
/// one before it received. Pools not reachable from `root` get no legs.
pub(crate) fn plan_legs(root: AccountId, pools: &[Pool]) -> Vec<Leg> {
    fn visit(
        at: AccountId,
        pools: &[Pool],
        used: &mut [bool],
        seen: &mut HashSet<AccountId>,
        out: &mut Vec<Leg>,
    ) {
        seen.insert(at);
        for i in 0..pools.len() {
            let p = pools[i];
            if used[i] || (p.mint_a != at && p.mint_b != at) {
                continue;
            }
            used[i] = true;
            let other = if p.mint_a == at { p.mint_b } else { p.mint_a };
            out.push(Leg {
                pool: p.id,
                mint_in: at,
                mint_out: other,
                exit: false,
            });
            if !seen.contains(&other) {
                visit(other, pools, used, seen, out);
            }
            out.push(Leg {
                pool: p.id,
                mint_in: other,
                mint_out: at,
                exit: true,
            });
        }
    }
    let mut used = vec![false; pools.len()];
    let mut out = Vec::new();
    visit(root, pools, &mut used, &mut HashSet::new(), &mut out);
    out
}

/// The markets whose mints are known: for each market, the first pair in
/// `pairs` (pairs of mints seen in price updates) that `pools_between`
/// says the market trades. A market with no such pair is left out.
pub(crate) fn find_pools(
    markets: &[AccountId],
    pairs: &BTreeSet<(AccountId, AccountId)>,
    pools_between: impl Fn(AccountId, AccountId) -> Vec<AccountId>,
) -> Vec<Pool> {
    let mut found = Vec::new();
    for &market in markets {
        let pair = pairs.iter().find(|&&(a, b)| {
            pools_between(a, b).contains(&market) || pools_between(b, a).contains(&market)
        });
        if let Some(&(mint_a, mint_b)) = pair {
            found.push(Pool {
                id: market,
                mint_a,
                mint_b,
            });
        }
    }
    found
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Collecting the pools' mints; nothing planned yet.
    Waiting,
    /// The current leg is to be sent (or sent again).
    Send,
    /// The current leg was queued at this time.
    Sent(Instant),
    Done,
}

/// What `TestTrades::advance` asks of the bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Wait,
    /// Queue this leg with this amount, then call `TestTrades::sent` or
    /// `TestTrades::not_sent`.
    Send(Leg, u64),
    /// The leg's output showed in its vault.
    Landed {
        leg: Leg,
        amount_in: u64,
        amount_out: u64,
        done: bool,
    },
    /// The leg was queued `SETTLE` ago and nothing showed: it is sent again.
    Unsettled(Leg),
    /// The leg didn't land within `LEG_TIMEOUT`: the test stops.
    GaveUp(Leg),
}

/// Test mode's state, a field of the strategy's `State`.
#[derive(Debug)]
pub(crate) struct TestTrades {
    enabled: bool,
    start: Instant,
    /// Every pair of mints a price update named, lower id first.
    pairs: BTreeSet<(AccountId, AccountId)>,
    legs: Vec<Leg>,
    next: usize,
    /// What the current leg spends: 0 until the first leg's is set.
    amount: u64,
    /// The current leg's output vault balance before its first send.
    before: Option<u64>,
    phase: Phase,
    leg_start: Instant,
    /// No send before this time.
    not_before: Instant,
}

impl Default for TestTrades {
    fn default() -> Self {
        Self::new(enabled_by_env(), Instant::now())
    }
}

impl TestTrades {
    pub(crate) fn new(enabled: bool, start: Instant) -> Self {
        Self {
            enabled,
            start,
            pairs: BTreeSet::new(),
            legs: Vec::new(),
            next: 0,
            amount: 0,
            before: None,
            phase: Phase::Waiting,
            leg_start: start,
            not_before: start,
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.enabled && self.phase != Phase::Done
    }

    /// Notes the mints of a pool's price update: called from both of the
    /// bot's account paths, before `CustomState::on_state_change`.
    pub(crate) fn on_state_change(&mut self, change: &StateChange) {
        if !self.enabled || self.phase != Phase::Waiting {
            return;
        }
        if let StateChange::Spot {
            token_a, token_b, ..
        } = *change
        {
            self.pairs
                .insert((token_a.min(token_b), token_a.max(token_b)));
        }
    }

    /// Starts the legs, the first one no sooner than `not_before`.
    pub(crate) fn begin(&mut self, legs: Vec<Leg>, now: Instant, not_before: Instant) {
        self.legs = legs;
        self.next = 0;
        self.amount = 0;
        self.before = None;
        self.phase = if self.legs.is_empty() {
            Phase::Done
        } else {
            Phase::Send
        };
        self.leg_start = now;
        self.not_before = not_before;
    }

    pub(crate) fn stop(&mut self) {
        self.phase = Phase::Done;
    }

    /// The leg being worked on, if any.
    pub(crate) fn current(&self) -> Option<Leg> {
        match self.phase {
            Phase::Send | Phase::Sent(_) => self.legs.get(self.next).copied(),
            Phase::Waiting | Phase::Done => None,
        }
    }

    /// The next thing to do for the current leg, given the vault balances
    /// of its input and output mints.
    pub(crate) fn advance(&mut self, now: Instant, in_balance: u64, out_balance: u64) -> Step {
        let Some(leg) = self.current() else {
            return Step::Wait;
        };
        if let Some(before) = self.before
            && out_balance > before
        {
            let (amount_in, amount_out) = (self.amount, out_balance - before);
            self.next += 1;
            self.amount = amount_out;
            self.before = None;
            self.leg_start = now;
            self.not_before = now;
            let done = self.next == self.legs.len();
            self.phase = if done { Phase::Done } else { Phase::Send };
            return Step::Landed {
                leg,
                amount_in,
                amount_out,
                done,
            };
        }
        if now.duration_since(self.leg_start) >= LEG_TIMEOUT {
            self.phase = Phase::Done;
            return Step::GaveUp(leg);
        }
        match self.phase {
            Phase::Sent(at) if now.duration_since(at) >= SETTLE => {
                self.phase = Phase::Send;
                Step::Unsettled(leg)
            }
            Phase::Send if now >= self.not_before => {
                if self.amount == 0 {
                    self.amount = FIRST_AMOUNT.min(in_balance / 10);
                }
                // The first leg's vault may not have arrived yet; a later
                // leg's input is the last one's output, already there.
                if self.amount == 0 || in_balance < self.amount {
                    self.not_before = now + RETRY_EVERY;
                    return Step::Wait;
                }
                if self.before.is_none() {
                    self.before = Some(out_balance);
                }
                Step::Send(leg, self.amount)
            }
            _ => Step::Wait,
        }
    }

    /// The leg `advance` asked for was queued.
    pub(crate) fn sent(&mut self, now: Instant) {
        self.phase = Phase::Sent(now);
        self.not_before = now + RETRY_EVERY;
    }

    /// The leg `advance` asked for couldn't be queued: try again later.
    pub(crate) fn not_sent(&mut self, now: Instant) {
        self.not_before = now + RETRY_EVERY;
    }
}

/// A mint's or pool's pubkey for the log, or its id if it can't be found.
fn key(id: AccountId) -> String {
    pubkey_from_account_id(&id).map_or_else(|| id.to_string(), |p| p.to_string())
}

impl StateHelper<'_> {
    /// Test mode's turn in `evaluate_inner`, before the send queue is
    /// drained: plans the legs, then queues at most one leg per call.
    pub(crate) fn tick_test_trades(&mut self) {
        if !self.state.test_trades.active() {
            return;
        }
        let Some(owner) = self.state.wallet() else {
            return;
        };
        let now = Instant::now();
        let Some(leg) = self.state.test_trades.current() else {
            self.plan_test_trades(owner, now);
            return;
        };
        let vault = treasury::position_owner(owner);
        let in_balance = self.vault_balance(vault, leg.mint_in);
        let out_balance = self.vault_balance(vault, leg.mint_out);
        let line = |leg: Leg| {
            format!(
                "test-trade: pool={} leg={} in={} out={}",
                key(leg.pool),
                leg.name(),
                key(leg.mint_in),
                key(leg.mint_out)
            )
        };
        match self.state.test_trades.advance(now, in_balance, out_balance) {
            Step::Wait => {}
            Step::Send(leg, amount) => {
                match self.execute_spot_leg(leg.mint_in, leg.mint_out, amount) {
                    Ok(()) => {
                        self.state.test_trades.sent(now);
                        log_info!("{} amount_in={amount} sent", line(leg));
                    }
                    Err(e) => {
                        self.state.test_trades.not_sent(now);
                        log_warn!("{} amount_in={amount} not sent: {e}", line(leg));
                    }
                }
            }
            Step::Landed {
                leg,
                amount_in,
                amount_out,
                done,
            } => {
                log_info!(
                    "{} amount_in={amount_in} amount_out={amount_out} ok",
                    line(leg)
                );
                if done {
                    let pools: HashSet<AccountId> =
                        self.state.test_trades.legs.iter().map(|l| l.pool).collect();
                    log_info!(
                        "test-trade: done pools={} legs={}",
                        pools.len(),
                        self.state.test_trades.legs.len()
                    );
                }
            }
            Step::Unsettled(leg) => {
                log_warn!(
                    "{}: no output in the vault {}s after it was queued; sending it again",
                    line(leg),
                    SETTLE.as_secs()
                );
            }
            Step::GaveUp(leg) => {
                log_error!(
                    "{} failed: no output in the vault within {}s; test stopped",
                    line(leg),
                    LEG_TIMEOUT.as_secs()
                );
            }
        }
    }

    /// Finds the delegation's pools and starts the legs, once the pools'
    /// prices are in (all of them, or what there is by `PLAN_BY`).
    fn plan_test_trades(&mut self, owner: AccountId, now: Instant) {
        let state = &mut *self.state;
        let since_start = now.duration_since(state.test_trades.start);
        if since_start < START_AFTER {
            return;
        }
        let Some(t) = treasury::config() else {
            log_error!(
                "test-trade: no delegation to trade through ({}): nothing to test",
                treasury::ENV_TREASURY_JSON
            );
            state.test_trades.stop();
            return;
        };
        let markets: Vec<AccountId> = t.markets().iter().map(account_id_from_pubkey).collect();
        if markets.is_empty() {
            log_error!(
                "test-trade: delegation {} lists no markets: nothing to test",
                t.delegation
            );
            state.test_trades.stop();
            return;
        }
        let router = &state.spot_router;
        let pools = find_pools(&markets, &state.test_trades.pairs, |a, b| {
            router
                .direct_quotes(a, b)
                .into_iter()
                .map(|q| q.pool_id)
                .collect()
        });
        if pools.len() < markets.len() && since_start < PLAN_BY {
            return;
        }
        for &m in &markets {
            if !pools.iter().any(|p| p.id == m) {
                log_error!(
                    "test-trade: pool={} has had no price since the bot started: not tested",
                    key(m)
                );
            }
        }
        let root = self.configuration.mint_sol;
        let legs = plan_legs(root, &pools);
        for p in &pools {
            if !legs.iter().any(|l| l.pool == p.id) {
                log_error!(
                    "test-trade: pool={} ({}/{}) can't be reached from SOL through the delegation's pools: not tested",
                    key(p.id),
                    key(p.mint_a),
                    key(p.mint_b)
                );
            }
        }
        if legs.is_empty() {
            log_error!("test-trade: no pool of the delegation trades SOL: nothing to test");
            state.test_trades.stop();
            return;
        }
        // The SOL and USDC vaults were subscribed with the wallet
        // (`set_wallet`); the other mints' vaults are subscribed here.
        let mut mints: Vec<AccountId> = legs.iter().map(|l| l.mint_out).collect();
        mints.sort_unstable();
        mints.dedup();
        let vault = treasury::position_owner(owner);
        let requests: Vec<_> = mints
            .into_iter()
            .filter(|&m| m != self.configuration.mint_sol && m != self.configuration.mint_usdc)
            .filter_map(|m| self.wallet.ata_subscribe_request(vault, m))
            .collect();
        if !requests.is_empty() {
            match SubscriptionQueue::subscribe_now(self.graph, requests) {
                Ok(subs) => self.wallet.keep_ata_subscriptions(subs),
                Err(e) => log_warn!("test-trade: vault subscription failed: {e}"),
            }
        }
        let pools_tested = legs.iter().map(|l| l.pool).collect::<HashSet<_>>().len();
        log_info!("test-trade: plan pools={pools_tested} legs={}", legs.len());
        self.state.test_trades.begin(legs, now, now + VAULT_WAIT);
    }

    /// The raw balance of `mint` held by `owner`'s token accounts.
    fn vault_balance(&mut self, owner: AccountId, mint: AccountId) -> u64 {
        self.wallet
            .token_mut()
            .balance(&owner, &mint, false)
            .iter()
            .map(|&(_, amount)| amount)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOL: AccountId = 1;
    const DEVA: AccountId = 2;
    const DEVB: AccountId = 3;
    const OTHER: AccountId = 4;

    fn pool(id: AccountId, a: AccountId, b: AccountId) -> Pool {
        Pool {
            id,
            mint_a: a,
            mint_b: b,
        }
    }

    fn legs(l: &[Leg]) -> Vec<(AccountId, AccountId, AccountId, bool)> {
        l.iter()
            .map(|l| (l.pool, l.mint_in, l.mint_out, l.exit))
            .collect()
    }

    #[test]
    fn every_pool_is_entered_and_exited_from_sol() {
        // DEVA/DEVB listed first: it is still walked from DEVA.
        let pools = [pool(20, DEVB, DEVA), pool(10, DEVA, SOL)];
        assert_eq!(
            legs(&plan_legs(SOL, &pools)),
            vec![
                (10, SOL, DEVA, false),
                (20, DEVA, DEVB, false),
                (20, DEVB, DEVA, true),
                (10, DEVA, SOL, true)
            ]
        );
    }

    #[test]
    fn a_second_pool_for_a_pair_gets_its_own_round_trip() {
        let pools = [pool(10, SOL, DEVA), pool(11, SOL, DEVA)];
        assert_eq!(
            legs(&plan_legs(SOL, &pools)),
            vec![
                (10, SOL, DEVA, false),
                (11, DEVA, SOL, false),
                (11, SOL, DEVA, true),
                (10, DEVA, SOL, true)
            ]
        );
    }

    #[test]
    fn a_pool_sol_doesnt_reach_gets_no_legs() {
        let pools = [pool(10, SOL, DEVA), pool(30, DEVB, OTHER)];
        assert_eq!(
            legs(&plan_legs(SOL, &pools)),
            vec![(10, SOL, DEVA, false), (10, DEVA, SOL, true)]
        );
        assert!(plan_legs(SOL, &[pool(30, DEVB, OTHER)]).is_empty());
    }

    #[test]
    fn markets_get_their_mints_from_the_pairs_seen() {
        let pairs: BTreeSet<_> = [(SOL, DEVA), (DEVA, DEVB), (SOL, OTHER)]
            .into_iter()
            .collect();
        // Pool 10 quotes SOL->DEVA, pool 20 only DEVB->DEVA; 99 nothing.
        let between = |a, b| match (a, b) {
            (SOL, DEVA) => vec![10],
            (DEVB, DEVA) => vec![20],
            _ => vec![],
        };
        assert_eq!(
            find_pools(&[20, 10, 99], &pairs, between),
            vec![pool(20, DEVA, DEVB), pool(10, SOL, DEVA)]
        );
    }

    #[test]
    fn only_spot_updates_add_pairs_and_only_while_waiting() {
        let start = Instant::now();
        let mut tt = TestTrades::new(true, start);
        tt.on_state_change(&StateChange::Spot {
            token_a: DEVA,
            token_b: SOL,
            price: 1.0,
        });
        tt.on_state_change(&StateChange::Blank);
        assert_eq!(
            tt.pairs.iter().copied().collect::<Vec<_>>(),
            vec![(SOL, DEVA)]
        );
        tt.begin(
            vec![Leg {
                pool: 10,
                mint_in: SOL,
                mint_out: DEVA,
                exit: false,
            }],
            start,
            start,
        );
        tt.on_state_change(&StateChange::Spot {
            token_a: DEVA,
            token_b: DEVB,
            price: 1.0,
        });
        assert_eq!(tt.pairs.len(), 1);
        let mut off = TestTrades::new(false, start);
        off.on_state_change(&StateChange::Spot {
            token_a: DEVA,
            token_b: SOL,
            price: 1.0,
        });
        assert!(off.pairs.is_empty() && !off.active());
    }

    #[test]
    fn each_leg_spends_what_the_last_one_received() {
        let t0 = Instant::now();
        let s = |secs| t0 + Duration::from_secs(secs);
        let mut tt = TestTrades::new(true, t0);
        let plan = plan_legs(SOL, &[pool(10, SOL, DEVA)]);
        tt.begin(plan.clone(), t0, s(10));
        // Not before the vault wait.
        assert_eq!(tt.advance(s(5), 50_000_000, 0), Step::Wait);
        // A tenth of the SOL vault when that is under FIRST_AMOUNT.
        assert_eq!(
            tt.advance(s(10), 5_000_000, 7),
            Step::Send(plan[0], 500_000)
        );
        tt.sent(s(10));
        assert_eq!(tt.advance(s(12), 4_500_000, 7), Step::Wait);
        let landed = Step::Landed {
            leg: plan[0],
            amount_in: 500_000,
            amount_out: 493,
            done: false,
        };
        assert_eq!(tt.advance(s(14), 4_500_000, 500), landed);
        // The exit spends the 493 DEVA the entry brought in.
        assert_eq!(tt.advance(s(14), 500, 4_500_000), Step::Send(plan[1], 493));
        tt.sent(s(14));
        let landed = Step::Landed {
            leg: plan[1],
            amount_in: 493,
            amount_out: 490_000,
            done: true,
        };
        assert_eq!(tt.advance(s(16), 7, 4_990_000), landed);
        assert!(!tt.active());
    }

    #[test]
    fn a_leg_with_no_output_is_sent_again_then_given_up() {
        let t0 = Instant::now();
        let s = |secs| t0 + Duration::from_secs(secs);
        let mut tt = TestTrades::new(true, t0);
        let plan = plan_legs(SOL, &[pool(10, SOL, DEVA)]);
        tt.begin(plan.clone(), t0, t0);
        // No SOL in the vault yet: wait, and look again RETRY_EVERY later.
        assert_eq!(tt.advance(s(0), 0, 0), Step::Wait);
        assert_eq!(tt.advance(s(1), 50_000_000, 0), Step::Wait);
        assert_eq!(
            tt.advance(s(5), 50_000_000, 0),
            Step::Send(plan[0], FIRST_AMOUNT)
        );
        tt.not_sent(s(5));
        assert_eq!(tt.advance(s(7), 50_000_000, 0), Step::Wait);
        assert_eq!(
            tt.advance(s(10), 50_000_000, 0),
            Step::Send(plan[0], FIRST_AMOUNT)
        );
        tt.sent(s(10));
        assert_eq!(tt.advance(s(29), 50_000_000, 0), Step::Wait);
        assert_eq!(tt.advance(s(30), 50_000_000, 0), Step::Unsettled(plan[0]));
        assert_eq!(
            tt.advance(s(30), 50_000_000, 0),
            Step::Send(plan[0], FIRST_AMOUNT)
        );
        tt.sent(s(30));
        assert_eq!(tt.advance(s(120), 49_000_000, 0), Step::GaveUp(plan[0]));
        assert!(!tt.active());
    }

    #[test]
    fn a_late_landing_counts_against_the_first_baseline() {
        let t0 = Instant::now();
        let s = |secs| t0 + Duration::from_secs(secs);
        let mut tt = TestTrades::new(true, t0);
        let plan = plan_legs(SOL, &[pool(10, SOL, DEVA)]);
        tt.begin(plan.clone(), t0, t0);
        assert_eq!(
            tt.advance(s(0), 50_000_000, 100),
            Step::Send(plan[0], FIRST_AMOUNT)
        );
        tt.sent(s(0));
        assert_eq!(tt.advance(s(20), 50_000_000, 100), Step::Unsettled(plan[0]));
        // It landed before the resend: 1000 in, against the 100 before.
        let landed = Step::Landed {
            leg: plan[0],
            amount_in: FIRST_AMOUNT,
            amount_out: 900,
            done: false,
        };
        assert_eq!(tt.advance(s(21), 49_000_000, 1000), landed);
    }
}
