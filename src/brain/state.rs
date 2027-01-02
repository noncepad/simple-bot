use crate::{
    atl_config,
    brain::{
        Configuration,
        custom::CustomState,
        message::{CustomMessageInbound, CustomMessageOutbound},
        routerprice::RouterPrices,
        slot_time::SlotTimeTracker,
        summary::Summary,
        testmode::TestMode,
        testscenario::TestScenario,
    },
    catscope::witbot::shooter::{Header, Tokenaccountv1},
    drift_config,
    event::SlotStatus,
    graph::{AccountId, CommitHook, Graph, LowLatencyAccountUpdate, SubscriptionQueue},
    jet_config, kamino_config, log_error, log_info, log_warn, marginfi_config,
    message::{InboundMesasgeHandler, MessageAction, MessageSend},
    orca_config, phoenix_config, pumpfun_config, pumpswap_config, raydium_amm_config,
    raydium_clmm_config, raydium_cpmm_config, router_config, router_pools_config, sanctum_config,
    solend_config, symbol_mint_config, top_pools_config, tracked_accounts_config,
    trader::{
        dex::{DexState, update::Updater as _},
        planner,
        pricegraph::TradeRouter,
        router,
    },
    trading_config, treasury,
    txview::TransactionList,
    util::{account_id_from_pubkey, rc_unlock},
    wallet::{PriorityLevel, TxFormat, Wallet},
};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::{clock::Slot, signature::Keypair, signer::Signer};
use std::{cell::UnsafeCell, collections::VecDeque, rc::Rc, sync::OnceLock, time::Instant};

/// Monotonic milliseconds since the first call, for `SlotTimeTracker`.
fn now_ms() -> f64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// Builds the 3-tier build-time liquidity router from `router_pools_config`
/// (the `ROUTER_POOLS` snapshot embedded at compile time) -- copied
/// verbatim from `arbv1::state::build_liquidity_router` rather than
/// shared, matching this codebase's established convention of copying
/// small per-mode boilerplate instead of factoring it out. Only used to
/// seed `State::spot_router`'s node set once, in `StateHelper::on_load`
/// -- see `TradeRouter::from_router`'s doc comment for why that seeding
/// step is required at all.
fn build_liquidity_router() -> router::Router {
    let cfg = &router_config::ROUTER_CONFIG;
    let mut r = router::Router::new(cfg.token_count, cfg.lambda);
    for core_mint in cfg.core_mints {
        r.register_mint(account_id_from_pubkey(&Pubkey::new_from_array(core_mint)));
    }
    let mut pools = Vec::with_capacity(router_pools_config::ROUTER_POOLS.len());
    for p in router_pools_config::ROUTER_POOLS {
        let token_a = r.register_mint(account_id_from_pubkey(&Pubkey::new_from_array(p.mint_a)));
        let token_b = r.register_mint(account_id_from_pubkey(&Pubkey::new_from_array(p.mint_b)));
        pools.push(router::Pool {
            token_a,
            token_b,
            liquidity_usd: p.liquidity_usd,
            price_a_to_b: p.price_a_to_b,
        });
    }
    r.rebuild_partitions(&pools);
    r
}

#[derive(Debug)]
pub(crate) struct KeypairExtra {
    #[allow(dead_code)]
    pub(crate) rc_keypair: Rc<UnsafeCell<Keypair>>,
    pub(crate) account_id: AccountId,
}

// Every field is pub(crate): the bot is one crate, and a strategy's code
// in another module of brain (strategy.rs, say) reads them.
#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) last_slot: Slot,
    /// Paces every large startup subscription burst across many slots
    /// instead of firing them all in one blocking `bulk_subscribe` call
    /// -- see [`SubscriptionQueue`]'s own doc comment. Drained by
    /// [`MAX_SUBSCRIBES_PER_SLOT`] requests per slot from
    /// `CommitHook::finish`.
    pub(crate) subscription_queue: SubscriptionQueue,
    pub(crate) o_rc_keypair: Option<KeypairExtra>,
    /// Spot-market execution hook -- see this module's doc comment and
    /// `StateHelper::execute_spot_leg`. `None` until `on_load`.
    pub(crate) o_dex: Option<DexState>,
    /// Bellman-Ford spot price graph, fed incrementally by `low_latency`/
    /// `CommitHook::on_account`.
    pub(crate) spot_router: TradeRouter,
    /// Slot time and tx response time, reported every 1000 slots as
    /// `SlotTime` messages -- see `brain::slot_time`.
    pub(crate) slot_time: SlotTimeTracker,
    /// Test mode (`TEST_MODE=true`): the clock of the strategy's test of
    /// its trades -- see `brain::testmode`.
    pub(crate) test_mode: TestMode,
    /// The strategy's test's own progress -- see `brain::testscenario`.
    pub(crate) test_scenario: TestScenario,
    /// Account updates and transactions seen, against the signals the
    /// strategy logged -- see `brain::summary`.
    pub(crate) summary: Summary,
    /// The bot's own price of each token `PRICE_TOKENS` names, logged as
    /// `router-price:` lines for flow's read-data test -- see
    /// `brain::routerprice`.
    pub(crate) router_prices: RouterPrices,
}

impl State {
    pub(crate) fn wallet(&self) -> Option<AccountId> {
        let ke = self.o_rc_keypair.as_ref()?;
        Some(ke.account_id)
    }
}

pub(crate) struct StateHelper<'a> {
    pub(crate) graph: &'a mut Graph,
    pub(crate) nonce: &'a mut u32,
    pub(crate) o_commit_slot: Option<Slot>,
    pub(crate) state: &'a mut State,
    pub(crate) wallet: &'a mut Wallet,
    pub(crate) configuration: &'a mut Configuration,
    pub(crate) q_msg: &'a mut VecDeque<MessageSend<CustomMessageOutbound>>,
}

impl<'a> StateHelper<'a> {
    /// Every pubkey baked in by build.rs's generated tables, across every
    /// `[u8; 32]` field of every generated struct -- not just each
    /// table's own "root" pool/reserve/market pubkey, but secondary
    /// references too (vaults, oracle keys, lending markets, etc.).
    /// Gathered once at boot and batch-resolved to `AccountId`s via
    /// `PubkeyAccountIdCache::account_ids` (called from `on_load`,
    /// before `DexState::new()`/`PhoenixState::new_and_subscribe` run),
    /// so every one of those constructors' own individual
    /// `account_id_from_pubkey` calls become cache hits instead of a
    /// fresh host round-trip each -- see `account_ids`'s own doc comment
    /// for why this is still "one host call per miss" rather than a
    /// single round-trip (`pubkey-map-by-pubkey` never gained a batched
    /// parameter, unlike the accountid-to-pubkey direction).
    fn build_time_pubkeys() -> Vec<Pubkey> {
        let mut out = Vec::new();
        macro_rules! push {
            ($bytes:expr) => {
                out.push(Pubkey::new_from_array($bytes));
            };
        }

        for p in raydium_amm_config::RAYDIUM_AMM_POOLS {
            push!(p.pubkey);
            push!(p.market_bids);
            push!(p.market_asks);
            push!(p.market_event_queue);
            push!(p.market_coin_vault);
            push!(p.market_pc_vault);
            push!(p.market_vault_signer);
        }
        for p in raydium_clmm_config::RAYDIUM_CLMM_POOLS {
            push!(p.pubkey);
            push!(p.mint_0);
            push!(p.mint_1);
        }
        for p in raydium_cpmm_config::RAYDIUM_CPMM_POOLS {
            push!(p.pubkey);
            push!(p.mint_0);
            push!(p.mint_1);
        }
        for p in orca_config::ORCA_WHIRLPOOL_POOLS {
            push!(p.pubkey);
            push!(p.mint_a);
            push!(p.mint_b);
        }
        for p in kamino_config::KAMINO_RESERVES {
            push!(p.pubkey);
            push!(p.lending_market);
            push!(p.supply_vault);
            push!(p.fee_vault);
        }
        for p in sanctum_config::SANCTUM_LSTS {
            push!(p.mint);
            push!(p.sol_value_calculator);
            push!(p.pool_state);
        }
        for p in phoenix_config::PHOENIX_MARKETS {
            push!(p.market_account);
        }
        for p in drift_config::DRIFT_SPOT_MARKETS {
            push!(p.pubkey);
            push!(p.mint);
            push!(p.vault);
        }
        for p in marginfi_config::MARGINFI_BANKS {
            push!(p.pubkey);
            push!(p.group);
            push!(p.mint);
            push!(p.oracle_key);
        }
        for p in solend_config::SOLEND_RESERVES {
            push!(p.pubkey);
            push!(p.lending_market);
            push!(p.mint);
            push!(p.supply_vault);
        }
        for p in pumpfun_config::PUMPFUN_BONDING_CURVES {
            push!(p.mint);
        }
        for p in pumpswap_config::PUMPSWAP_POOLS {
            push!(p.pool);
            push!(p.base_mint);
            push!(p.quote_mint);
            push!(p.base_vault);
            push!(p.quote_vault);
        }
        for p in jet_config::JET_RESERVES {
            push!(p.pubkey);
            push!(p.market);
            push!(p.mint);
            push!(p.vault);
        }
        for p in top_pools_config::TOP_POOLS {
            push!(p.pubkey);
            push!(p.mint_a);
            push!(p.mint_b);
        }
        for p in symbol_mint_config::SYMBOL_MINT_MAP {
            push!(p.mint);
        }
        for p in router_pools_config::ROUTER_POOLS {
            push!(p.mint_a);
            push!(p.mint_b);
        }
        for m in router_config::ROUTER_CONFIG.core_mints {
            push!(m);
        }
        for bytes in tracked_accounts_config::TRACKED_TOKEN_ACCOUNTS {
            push!(*bytes);
        }
        for entry in atl_config::ADDRESS_LOOKUP_TABLES {
            let (table, addrs) = *entry;
            push!(table);
            for a in addrs {
                push!(*a);
            }
        }
        for (a, b) in trading_config::TRADING_PAIRS {
            push!(*a);
            push!(*b);
        }

        out
    }

    pub(crate) fn on_load(&mut self) {
        self.configuration.count += 1;
        assert_eq!(self.configuration.count, 1);
        // Batch-resolve every build-time-baked pubkey to an AccountId
        // before any of the constructors below run their own individual
        // lookups -- see `build_time_pubkeys`'s doc comment.
        let l_pk = Self::build_time_pubkeys();
        let n_pk = l_pk.len();
        let n_ids = crate::util::pubkey_account_id_cache()
            .account_ids(&l_pk)
            .len();
        log_warn!("batch-resolved {n_ids}/{n_pk} build-time pubkeys to account ids at startup");
        assert!(
            self.state
                .o_dex
                .replace(DexState::new().expect("dex state"))
                .is_none()
        );
        // Seed spot_router's node set from the build-time liquidity
        // router's classified mint universe -- see
        // TradeRouter::from_router's doc comment: live pool registration
        // (refresh_account_router/refresh_token_router) only *looks up*
        // nodes, it never creates them, so route_slippage_aware would
        // silently return None for every mint forever without this.
        // Mirrors arbv1::state::on_load exactly (same
        // build_liquidity_router helper below).
        self.state.spot_router = TradeRouter::from_router(&build_liquidity_router());
        if let Some(treasury) = treasury::config() {
            treasury::limit_router(&treasury, &mut self.state.spot_router);
        }
        if let Some(keypair) = treasury::trading_keypair() {
            self.set_wallet(Rc::new(UnsafeCell::new(keypair)));
        }
        log_info!(": bot has been successfully uploaded to validator");
    }

    pub(crate) fn on_slot_status(&mut self, slot: Slot, status: SlotStatus) {
        if status == SlotStatus::Dead {
            log_info!(": slot {slot}; status dead");
            return;
        }
        if let Some(report) = self.state.slot_time.on_slot(slot, now_ms()) {
            match CustomMessageOutbound::try_from(simple_bot_wire::CustomMessageOutbound::SlotTime(
                report,
            )) {
                Ok(msg) => self.q_msg.push_back(MessageSend::Custom(msg)),
                Err(e) => log_error!("slot time report not sent: {e}"),
            }
        }
    }

    pub(crate) fn low_latency(&mut self, mut llap: LowLatencyAccountUpdate) {
        while let Some(ta) = llap.token() {
            self.wallet.token_mut().on_token(ta, false);
            if let Some(dex) = self.state.o_dex.as_mut() {
                _ = dex.on_token(ta);
                dex.refresh_token_router(ta.id, &mut self.state.spot_router);
            }
        }
        let zero = [];
        while let Some(account) = llap.account() {
            self.state.summary.on_account();
            let d = account.body.unwrap_or(&zero);
            self.wallet.on_account(account.header, d);
            if let Some(dex) = self.state.o_dex.as_mut() {
                // A pool's new price (or a lending/perp market's state):
                // CustomState (custom.rs) is where a strategy sees them.
                if let Some(change) = dex.on_account(account.header, d) {
                    CustomState::on_state_change(change);
                }
                dex.refresh_account_router(account.header.accountid, &mut self.state.spot_router);
            }
        }
    }

    pub(crate) fn mid_on_tx(&mut self, mut transaction_list: TransactionList) {
        // Matches signatures this bot sent (see evaluate_inner) to time
        // how long each takes to show up in an update.
        let now = now_ms();
        while let Some((tx, _)) = transaction_list.transaction() {
            self.state.summary.on_transaction();
            self.state.slot_time.on_tx_seen(tx.signature, now);
        }
    }

    pub(crate) fn evaluate(&mut self) {
        self.evaluate_inner();
    }

    /// The strategy's own decision point -- runs after every event (see
    /// this module's "Event flow" doc comment). Add your entry/exit
    /// logic here; the nonce bootstrap and send-queue drain below are
    /// generic plumbing every strategy needs regardless of what it
    /// decides.
    fn evaluate_inner(&mut self) {
        self.wallet.set_priority_fee(PriorityLevel::Medium);
        // Idempotent/self-latching (2026-08-28): only actually queues the
        // real create-nonce transaction once (Wallet::ensure_bundler_nonce_created
        // no-ops on every call after the first, whether still unconfirmed
        // or already Ready) -- safe to call unconditionally every tick so
        // the durable-nonce account this wallet's Astralane landing path
        // (Wallet::send_bundler_pair, driven by set_priority_fee(High) --
        // see its own doc comment) needs is bootstrapped automatically at
        // wallet load time instead of requiring a manual trigger.
        if let Some(owner) = self.state.wallet() {
            self.wallet.ensure_bundler_nonce_created(owner);
        }
        if self.state.o_dex.is_none() {
            return;
        }
        // A summary: line once a minute -- see brain::summary.
        self.state.summary.tick(now_ms());
        // router-price: lines, only with PRICE_TOKENS -- see
        // brain::routerprice.
        self.tick_router_prices(now_ms());
        // Test mode, off unless TEST_MODE=true -- see brain::testmode
        // and the strategy's test, brain::testscenario. Before the drain
        // below, so a swap it queues goes out now.
        self.tick_test_mode();

        // Drains whatever this evaluate() call (or `on_message`'s Wallet
        // arm) built onto self.wallet and actually sends it -- same tail
        // arbv1::state::evaluate/::evaluate both use.
        // Without this, queued instructions would sit on the wallet
        // forever and never reach the chain.
        for (sig, result) in self.wallet.drain_and_send() {
            match result {
                Ok(_) => {
                    log_warn!("sent transaction {sig}");
                    self.state.slot_time.on_tx_sent(sig.into(), now_ms());
                }
                Err(e) => log_error!("failed to send transaction {sig}: {e}"),
            }
        }
    }

    /// How often (in slots) to report this wallet's most-referenced
    /// accounts back to the optimizer via `MessageSend::
    /// CommonAddressUpdate`, so `optimizer alt` can rank real Address
    /// Lookup Table candidates without an RPC history scan.
    const ACCOUNT_USAGE_REPORT_INTERVAL_SLOTS: Slot = 500;
    /// Caps each report comfortably under `MESSAGE_MAX_SIZE` (4096
    /// bytes): `28 + 100*36 = 3628`.
    const ACCOUNT_USAGE_REPORT_MAX_ENTRIES: usize = 100;

    /// Makes `rc_keypair` the key this bot signs and pays with: the trading
    /// wallet flow deployed it with (`TRADING_WALLET_KEY`, from `on_load`), or
    /// the one the Go brain sends (`CustomMessageInbound::Wallet`).
    fn set_wallet(&mut self, rc_keypair: Rc<UnsafeCell<Keypair>>) {
        let pubkey = rc_unlock(&rc_keypair).pubkey();
        let account_id = account_id_from_pubkey(&pubkey);
        log_warn!("got wallet keypair {} {}", pubkey, account_id);
        self.wallet
            .append_key(rc_keypair.clone(), self.graph)
            .unwrap();
        self.wallet.set_payer(account_id);
        self.configuration.set(&rc_keypair);
        self.state.o_rc_keypair.replace(KeypairExtra {
            rc_keypair,
            account_id,
        });

        // This wallet's own durable-nonce account (see
        // `Wallet::send_bundler_pair`'s doc comment) --
        // batched into the same subscribe_now call as
        // everything else, not a separate round-trip.
        let nonce_reqs: Vec<_> = self
            .wallet
            .nonce_subscribe_request(account_id)
            .into_iter()
            .collect();
        let nonce_len = nonce_reqs.len();
        let mut all_requests = nonce_reqs;

        if let Some(t) = treasury::config() {
            // Trading through a delegation (see `crate::treasury`): its
            // spends need v1's 4 KB, and its vaults are where the bot's
            // balances are (`treasury::position_owner`).
            self.wallet.set_tx_format(TxFormat::V1);
            if !authorizes(&t.rules, &pubkey) {
                log_error!(
                    "{pubkey} is not the authorizer of delegation {}: its spends will fail",
                    t.delegation
                );
            }
            let delegation = account_id_from_pubkey(&t.delegation);
            let (sol, usdc) = (self.configuration.mint_sol, self.configuration.mint_usdc);
            all_requests.extend(
                [sol, usdc]
                    .into_iter()
                    .filter_map(|mint| self.wallet.ata_subscribe_request(delegation, mint)),
            );
        }

        match SubscriptionQueue::subscribe_now(self.graph, all_requests) {
            Ok(subs) => {
                let mut it = subs.into_iter();
                if let Some(sub) = (&mut it).take(nonce_len).next() {
                    self.wallet.keep_nonce_subscription(sub);
                }
                self.wallet.keep_ata_subscriptions(it.collect());
            }
            Err(e) => {
                log_error!("failed to batch-subscribe wallet authority accounts: {e}");
            }
        }
    }

    /// Build and send a single spot swap leg (`mint_in` -> `mint_out`,
    /// `amount_in` raw units) through `TradeRouter`/`DexState`, onto the
    /// real `self.wallet` (not a scratch dry-run, unlike
    /// `arbv1::build_execution_plan`) -- built instructions are picked
    /// up by `evaluate()`'s `assemble()`/send loop above.
    ///
    /// This is a general-purpose hook, not a strategy of its own --
    /// call it from `evaluate_inner` (or wherever your own entry/exit
    /// logic lives) whenever you decide to buy or sell. Same
    /// untestable-outside-the-WASM-guest-runtime boundary
    /// as `build_execution_plan` (see that method's doc comment): every
    /// `Wallet`/`account_id_from_pubkey`-touching call here transitively
    /// hits a WIT host import, so this has no native `cargo test`
    /// coverage by design, matching the rest of this codebase's
    /// `Wallet`-touching code.
    pub(crate) fn execute_spot_leg(
        &mut self,
        mint_in: AccountId,
        mint_out: AccountId,
        amount_in: u64,
    ) -> Result<(), String> {
        let Some(owner) = self.state.wallet() else {
            return Err("no wallet keypair yet".to_string());
        };
        let Some(dex) = self.state.o_dex.as_ref() else {
            return Err("dex state not ready".to_string());
        };
        const MAX_HOPS: usize = 4;
        self.state
            .spot_router
            .set_current_slot(self.state.last_slot);
        let Some(route) = self
            .state
            .spot_router
            .route_slippage_aware(mint_in, mint_out, amount_in, MAX_HOPS)
        else {
            // A warning, not an error: until the pools' accounts have
            // arrived (the bot's first seconds) there is no route, and
            // that's expected. The caller decides when a missing route has
            // become a real failure -- the bot is tested by its log, and an
            // error line fails it.
            log_warn!(
                "route diagnostics for {mint_in} -> {mint_out}:\n{}",
                self.state
                    .spot_router
                    .route_diagnostics(mint_in, mint_out, amount_in, MAX_HOPS)
            );
            return Err(format!(
                "no route found for {mint_in} -> {mint_out} amount_in={amount_in}"
            ));
        };
        let route = match planner::reverify_route_with_exact_quotes(
            &route,
            amount_in,
            &self.state.spot_router,
            dex,
        ) {
            Ok(route) => route,
            Err(failure) => {
                if failure.coolable {
                    self.state
                        .spot_router
                        .mark_pool_cooldown(failure.pool_id, planner::POOL_COOLDOWN_SLOTS);
                    return Err(format!(
                        "exact quote invalidated pool {} (cooling down {} slots)",
                        failure.pool_id,
                        planner::POOL_COOLDOWN_SLOTS,
                    ));
                }
                return Err(format!(
                    "pool {} isn't ready to quote yet (tick-array data still syncing) -- try again shortly",
                    failure.pool_id,
                ));
            }
        };

        log_warn!(
            ": spot leg @ slot {}: {} hop{} {} -> {} amount_in={}",
            self.state.last_slot,
            route.hops.len(),
            if route.hops.len() == 1 { "" } else { "s" },
            mint_in,
            mint_out,
            amount_in,
        );
        if let Some(treasury) = treasury::config() {
            // Trading through a delegation (see `crate::treasury`): each hop
            // is a protocol spend from the delegation's vaults, spending
            // what the previous hop is sure to have left there, so the whole
            // route is one atomic group, and rolled back if any hop can't be
            // built.
            let checkpoint = self.wallet.queue_checkpoint();
            self.wallet.begin_atomic_group();
            let mut hop_amount = amount_in;
            let mut result = Ok(());
            for (i, hop) in route.hops.iter().enumerate() {
                match dex.execute_treasury_hop(
                    hop,
                    hop_amount,
                    &treasury,
                    owner,
                    self.state.last_slot,
                    self.wallet,
                ) {
                    Ok(min_output) => {
                        log_warn!(
                            "  hop {i}: OK (treasury) dex={:?} pool={} {} -> {} amount_in={} min_out={}",
                            hop.dex,
                            hop.pool_id,
                            hop.input_mint,
                            hop.output_mint,
                            hop_amount,
                            min_output,
                        );
                        hop_amount = min_output;
                    }
                    Err(e) => {
                        result = Err(format!(
                            "hop {i}: FAILED (treasury) dex={:?} pool={} {} -> {}: {}",
                            hop.dex, hop.pool_id, hop.input_mint, hop.output_mint, e,
                        ));
                        break;
                    }
                }
            }
            self.wallet.end_atomic_group();
            if result.is_err() {
                self.wallet.rollback_to(checkpoint);
            }
            return result;
        }
        for (i, hop) in route.hops.iter().enumerate() {
            // `append_create_ata` (not `derive_ata`) -- a hop's
            // intermediate mint (unlike the route's overall input/output,
            // which are almost always mints the wallet already holds) may
            // never have been touched by this wallet before, so its ATA
            // may not exist yet. `CreateIdempotent` is a safe no-op when
            // it already does. Live-confirmed this session: a
            // marginfi borrow-hedge sell routed through an unfamiliar
            // intermediate mint and reverted on-chain with
            // `AccountNotInitialized` because only the address was
            // derived, never actually created.
            // Glue this hop's ATA-creation + swap instructions together --
            // see `Wallet::begin_atomic_group`'s doc comment for the real,
            // live-confirmed `AccountNotInitialized` bug this prevents
            // (assemble()'s size-based splitter previously could, and
            // did, send a hop's swap in a different, unordered
            // transaction than its own destination-ATA-creation
            // instruction).
            self.wallet.begin_atomic_group();
            let (Some(source_ata), Some(dest_ata)) = (
                self.wallet.append_create_ata(owner, hop.input_mint),
                self.wallet.append_create_ata(owner, hop.output_mint),
            ) else {
                self.wallet.end_atomic_group();
                return Err(format!(
                    "hop {i}: FAILED to derive token account(s) for owner={owner}"
                ));
            };
            let hop_result = dex.execute_hop(hop, owner, source_ata, dest_ata, self.wallet);
            self.wallet.end_atomic_group();
            match hop_result {
                Ok(()) => {
                    log_warn!(
                        "  hop {i}: OK dex={:?} pool={} {} -> {} amount_in={} amount_out={}",
                        hop.dex,
                        hop.pool_id,
                        hop.input_mint,
                        hop.output_mint,
                        hop.amount_in,
                        hop.amount_out,
                    );
                }
                Err(e) => {
                    return Err(format!(
                        "hop {i}: FAILED dex={:?} pool={} {} -> {}: {}",
                        hop.dex, hop.pool_id, hop.input_mint, hop.output_mint, e,
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Whether `pubkey`'s signature is one `rules` asks for.
fn authorizes(rules: &[treasury::Rule], pubkey: &Pubkey) -> bool {
    rules.iter().any(|rule| {
        matches!(rule, treasury::Rule::Authorization { authorizer } if *authorizer == pubkey.to_bytes())
    })
}

impl<'a> InboundMesasgeHandler<Configuration, CustomMessageInbound, CustomMessageOutbound>
    for StateHelper<'a>
{
    fn on_message(&mut self, action: MessageAction<Configuration, CustomMessageInbound>) {
        match action {
            MessageAction::Ping(_) => {
                self.q_msg
                    .push_back(MessageSend::Pong(std::time::SystemTime::now()));
            }
            MessageAction::AdjustConfiguration(new_configuration) => {
                unsafe { std::ptr::copy_nonoverlapping(&new_configuration, self.configuration, 1) };
            }
            MessageAction::Shutdown => panic!("shutting down"),
            MessageAction::Custom(x) => match x {
                CustomMessageInbound::Blank => {}
                CustomMessageInbound::Wallet(rc_keypair) => {
                    // flow's trading wallet, if there is one, is the only
                    // key its delegation accepts.
                    if treasury::trading_keypair().is_some() {
                        log_warn!("ignoring wallet message: deployed with a trading wallet");
                    } else {
                        self.set_wallet(rc_keypair);
                    }
                }
                CustomMessageInbound::CommonBundlerTipUpdate(update) => {
                    self.wallet.apply_bundler_tip_update(self.graph, update);
                }
            },
        }
    }

    fn message_send(&mut self, message: MessageSend<CustomMessageOutbound>) {
        self.q_msg.push_back(message);
    }
}

/// Cap on how many queued subscription requests `subscription_queue`
/// sends per slot (one bounded `bulk_subscribe` call in `finish()`) --
/// keeps each slot's own blocking subscribe cost small and predictable
/// instead of one giant call for the whole startup burst. Real,
/// live-observed motivation: `subscribe`/`bulk_subscribe` are blocking
/// calls on the validator side.
const MAX_SUBSCRIBES_PER_SLOT: usize = 128;

impl<'a> CommitHook for StateHelper<'a> {
    fn start(&mut self, slot: Slot) {
        assert!(self.o_commit_slot.replace(slot).is_none());
        self.state.last_slot = slot;
    }

    fn on_account(&mut self, header: &Header, body: &[u8]) {
        self.state.summary.on_account();
        self.wallet.on_account(header, body);
        if let Some(dex) = self.state.o_dex.as_mut() {
            if let Some(change) = dex.on_account(header, body) {
                CustomState::on_state_change(change);
            }
            dex.refresh_account_router(header.accountid, &mut self.state.spot_router);
        }
    }

    fn on_token(&mut self, token_account: &Tokenaccountv1) {
        self.wallet.token_mut().on_token(token_account, true);
    }

    fn finish(&mut self) {
        self.o_commit_slot = None;
        if let Some(mut dex) = self.state.o_dex.take() {
            if let Err(e) = dex.flush_pool(self.graph, MAX_SUBSCRIBES_PER_SLOT) {
                log_error!(": failed to flush dex subscriptions: {e}");
            }
            // Drains a bounded slice of DexState's own queued startup
            // subscription burst -- same per-slot pacing as
            // `subscription_queue` below, just a separate queue instance
            // owned by `DexState` itself.
            if let Err(e) = dex.flush_subscriptions(self.graph, MAX_SUBSCRIBES_PER_SLOT) {
                log_error!("failed to flush dex subscription queue: {e}");
            }
            self.state.o_dex.replace(dex);
        }
        // Drain a bounded slice of the queued startup subscription burst
        // per slot, instead of one giant blocking bulk_subscribe call --
        // see SubscriptionQueue's own doc comment for the real,
        // live-observed motivation.
        if let Err(e) = self
            .state
            .subscription_queue
            .flush(self.graph, MAX_SUBSCRIBES_PER_SLOT)
        {
            log_error!("subscription_queue flush failed: {e}");
        }
        // Periodically report this wallet's most-referenced accounts back
        // to the optimizer -- see Self::ACCOUNT_USAGE_REPORT_INTERVAL_SLOTS.
        if self.state.last_slot % Self::ACCOUNT_USAGE_REPORT_INTERVAL_SLOTS == 0 {
            let top = self
                .wallet
                .top_account_usage(Self::ACCOUNT_USAGE_REPORT_MAX_ENTRIES);
            if !top.is_empty() {
                self.q_msg.push_back(MessageSend::CommonAddressUpdate(top));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_authorizer_authorizes() {
        let (a, b) = (
            Pubkey::new_from_array([1; 32]),
            Pubkey::new_from_array([2; 32]),
        );
        let rules = [
            treasury::Rule::BalanceConstraint { max_balance: 1 },
            treasury::Rule::Authorization {
                authorizer: a.to_bytes(),
            },
        ];
        assert!(authorizes(&rules, &a));
        assert!(!authorizes(&rules, &b));
        assert!(!authorizes(&[], &a));
    }
}
