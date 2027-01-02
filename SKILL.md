# Implementing a trading strategy in simple-bot

Instructions for an agent (human or AI) asked to add or modify a trading
strategy in this repo. Read this whole file before touching code — the
short version is "edit the StrategyV1 example in `src/brain/` in place,
rewriting `evaluate_inner`," but the details below matter for getting a
strategy that actually compiles and runs inside the real WASM bot runtime.

This file covers the trading code. The custom messages the bot sends to
the page (`wire/`) and how the page draws them (`web/`) have their own
guide, WEB_SKILL.md: read it only when your task is to change those.

## Where code goes

The repo is a Cargo workspace with three parts:

| What | Where | Builds to |
|---|---|---|
| **Trading logic**: decisions, positions, timers, what to report | `src/brain/` (and the one line in `src/lib.rs`) | the bot, `wasm32-wasip2` |
| Custom messages the bot sends up | `wire/` (crate `simple-bot-wire`) | see WEB_SKILL.md |
| How the page draws them | `web/` (crate `simple-bot-web`) | see WEB_SKILL.md |

A trading strategy is written entirely in `src/`. Don't change `wire/`
or `web/` for it: the bot reports what it's doing with log lines (step 6
below), and messages and rendering are added separately, following
WEB_SKILL.md, once the strategy works.

## What this repo is

`simple-bot` compiles to a WASM component that runs inside the Catscope
Bot runtime (catscope.io). It depends on
[`catscope-rust-bot`](https://github.com/noncepad/catscope-rust-bot) —
either a local path dependency (`../catscope-rust-bot`, for iterating on
both repos together) or a `git`+`tag` dependency (for a self-contained
build) — see `Cargo.toml`'s `[dependencies]` block for which is currently
active and why.

`catscope-rust-bot` provides everything reusable: the event loop, wallet/
transaction batching, the account-subscription graph, per-DEX state
(`trader::dex::*` — Orca, Raydium, Solend, Kamino, Phoenix, etc.), the
router/pricing graph, and message (de)serialization to/from the Go-side
brain. `simple-bot` supplies what catscope-rust-bot's own build
deliberately omits when used this way: the WIT component entry point
(`Component`/`export!` in `src/lib.rs`) and the actual strategy logic
under `src/brain/`. It also has the `wire/` and `web/` crates (see "Where code goes").

Everything from catscope-rust-bot is reachable at this crate's own root
via a glob re-export in `src/lib.rs` (`pub use catscope_rust_bot::*;`).
This means code copied verbatim from catscope-rust-bot — including its
own internal `crate::event::...`, `crate::graph::...`,
`log_info!`/`log_warn!`/`log_error!` macro calls, etc. — keeps compiling
unmodified once it's physically inside `src/brain/` here. **Do not
rewrite `crate::` paths in copied files.** If something doesn't resolve,
the fix is almost always relaxing a visibility modifier in
catscope-rust-bot (`pub(crate)` → `pub`) or adding a dependency to
`Cargo.toml`, not editing the copied file's import paths.


## The brain module pattern

The strategy lives directly in `src/brain/` as four core files plus any
helper modules you add (the example adds `slot_time.rs`) — StrategyV1
(`StrategyV1Hook`), the example the bot runs today. There is one strategy
per bot: you change these four files in place, rather than adding a new
directory beside them (nothing compiles a directory under `src/brain/`
unless `src/brain/mod.rs` declares it).

- **`mod.rs`** — the `Hook` struct (holds `Rc<UnsafeCell<...>>` handles to
  parser, wallet, configuration, state, graph, poller) and the
  `EventHandler` trait impl that dispatches runtime events into it. This
  file is mostly boilerplate — see "Wiring" below for the one line that
  usually needs a rename.
- **`configuration.rs`** — static/slow-changing config: which mints,
  which wallet, anything resolved once at startup or on the `Wallet`
  message arriving. Kept free of any WIT host-import calls in `Default`
  (those calls abort outside the real WASM guest runtime — see the
  `set()`/`Default` split in `src/brain/configuration.rs`'s
  `Configuration`).
- **`message.rs`** — `CustomMessageInbound` (messages the Go-side brain
  sends down, e.g. wallet key, target allocation, a live APY update), and
  the bot-side `CustomMessageOutbound` wrapper. Inbound variants are
  defined here, and each has a corresponding Go-side encoder in
  `optimizer/brain/<strategy>/message.go`; the wire format (key byte +
  value) must match on both sides, see the doc comments on
  `CustomMessageInbound`'s variants. **Outbound variants are not defined
  here**: they live in `wire/` (see WEB_SKILL.md). The wrapper
  only exists because the orphan rule forbids implementing
  catscope-rust-bot's `MessageSerializer` on `wire`'s type directly; don't
  add variants to it.
- **`slot_time.rs`** (example helper) — measures slot time and
  transaction response time and produces a `SlotTimeReport` every 1000
  slots. Called from `state.rs`. Keep helpers like this free of host
  calls (pass time in as a number) so they unit-test natively.
- **`state.rs`** — the actual strategy. A `State` struct (persistent
  data: open positions, cooldown timers, epoch tracking) and a
  `StateHelper<'a>` (borrows everything `State` needs access to for one
  event — graph, wallet, configuration, message queue — bundled fresh on
  every dispatch by `Hook::helper()` in `mod.rs`). This is almost always
  the only file with real trading-strategy content; the other three are
  wiring.

### Event flow (how `StateHelper` gets invoked)

`mod.rs`'s `on_event` dispatches every host-delivered event to a
`StateHelper` method, then always calls `helper.evaluate()` afterward:

```text
validator → Event::LowLatency  → helper.low_latency(llap)      (processed accounts, ~400ms)
validator → Event::Commit      → commit.process(&mut helper)   (rooted accounts, ~12s; via CommitHook)
validator → Event::Transaction → helper.mid_on_tx(list)         (drained tx notifications)
validator → Event::SlotStatus  → helper.on_slot_status(slot, status)
Go brain  → stdin               → helper.on_message(action)     (inbound wire messages)
                                 → helper.evaluate()             (ALWAYS runs last, every event)
```

`evaluate()` (and whatever private `evaluate_inner()` it delegates to) is
the reactive decision loop — it runs after *every* event, so it must be
cheap when there's nothing to do and must itself gate any real
time-based logic (e.g. "only check every N seconds/hours") using
wall-clock time (`SystemTime::now()` / `Instant`), not event cadence.
This is where you decide whether to open, hold, or close a position.

The `EventHandler` trait itself (implemented once per `Hook` in
`mod.rs`, do not change its shape) is:

```rust
pub trait EventHandler {
    fn on_load(&mut self, poller: EventPoller, args: &[String]) -> Result<(), CatscopeGuestError>;
    fn on_unload(&mut self) -> Result<(), CatscopeGuestError>;
    fn on_event(&mut self, event: Event) -> Result<(), CatscopeGuestError>;
    fn flush(&mut self) -> Result<(), CatscopeGuestError>;
}
```


## Step-by-step: writing your strategy

1. **Start from the example.** `src/brain/` holds StrategyV1, the one
   strategy the bot runs: `mod.rs`, `configuration.rs`, `message.rs` and
   `state.rs`. Change these files in place. Don't copy them into a new
   directory — `src/brain/mod.rs` *is* the strategy module, and a new
   directory under it isn't compiled at all.
2. **Optionally rename the public type** in `src/brain/mod.rs`: rename
   `StrategyV1Hook` (struct, `impl` blocks, `new()`) to something
   strategy-specific, e.g. `YourStrategyHook`. Everything else in that
   file (the `EventHandler` impl, `helper()`, field shapes) stays as-is
   unless your strategy needs extra fields on `Hook` itself (rare -
   almost everything belongs on `State`/`StateHelper` instead).
3. **Keep `src/lib.rs` in step** — this is the one line that selects
   which strategy runs. If you renamed the type, rename it here too:
   ```rust
   let b = brain::StrategyV1Hook::new(Rc::new(UnsafeCell::new(Parser::default())));
   ```
4. **Write the actual strategy** in `src/brain/state.rs`:
   - The example `State`/`StateHelper` is already a minimal skeleton
     (wallet/account tracking, `DexState`/`TradeRouter` wiring, an
     empty `evaluate_inner` stub) — add your own fields/logic to it
     rather than starting from scratch.
   - `State` derives `Default` (`#[derive(Debug, Default)]`); there is
     no `impl Default for State` to edit. A field you add to `State`
     needs a type that implements `Default` too: put
     `#[derive(Debug, Default)]` on your own structs, or write
     `impl Default` for the struct whose fields don't all have a natural
     default.
   - Put your entry/exit decision logic in `evaluate_inner()` (or
     whatever you rename it to) — this runs after every event, see
     "Event flow" above.
   - Reuse `trader::dex::*` (Orca/Raydium/Solend/Kamino/Phoenix/etc.),
     `trader::router`/`trader::pricegraph::TradeRouter`, and `Wallet` for
     actually reading prices/positions and sending transactions — these
     are catscope-rust-bot's reusable primitives, don't reimplement them.
   - If your strategy needs config data baked in at compile time (pool
     lists, mint decimals, curated symbols, etc.), it's already available
     via the `*_config` modules (`kamino_config`, `router_pools_config`,
     `top_pools_config`, etc.) — see catscope-rust-bot's `src/lib.rs` for
     the full list, all reachable here via the glob re-export.
5. **Inbound messages** (Go brain → bot): add a `CustomMessageInbound`
   variant in `src/brain/message.rs` only if the Go-side brain needs to
   push new config/data down, with the matching encoder in
   `optimizer/brain/<your_strategy>/message.go` — the two must agree
   byte-for-byte.
6. **Report what the strategy does with log lines**: `log_info!` for
   decisions and their inputs (a signal seen, a position opened or closed,
   with prices and sizes), `log_warn!` for something unexpected that the
   bot recovers from, `log_error!` only for a real failure. The bot is
   tested by running it and reading its log, so make each line say what
   happened and with which values, and log a decision once rather than on
   every event. Never log `TRADING_WALLET_KEY`.
7. **Adjust `src/brain/configuration.rs`** only if your strategy needs
   different static config (different mints, different slippage default,
   etc.).

## Accounts: `AccountId`, not `Pubkey`

The bot names every account by an `AccountId` (`catscope_rust_bot::graph::AccountId`,
a `u64` the host hands out), not by its `Pubkey`: the mints in
`StateChange::Spot { token_a, token_b, price }`, the mints `TradeRouter::register_mint`
takes, an account update's `accountid`, the wallet. A `Pubkey` never equals one, so
compare `AccountId`s with `AccountId`s.

- Turn a pubkey into its `AccountId` with `util::account_id_from_pubkey(&pubkey)`
  (and back with `util::pubkey_from_account_id`). Write the pubkey as its base58
  text: `Pubkey::from_str_const("So111...")`, never a byte array made from that
  text (its bytes aren't the key's).
- Both are host calls that only work in the running bot. Resolve the ids your
  strategy needs at runtime and keep them in your state, as
  `Configuration::set` does for SOL and USDC; not in `Default`, and not in a unit
  test, where they abort.
- In unit tests, use made-up `AccountId`s (`1`, `2`, ...) for the mints and pass
  them in, e.g. build the `StateChange::Spot` with `token_a: 1, token_b: 2`.

## Prices: which way `StateChange::Spot` reads

`StateChange::Spot { token_a, token_b, price }` gives `price` as **token_b per
token_a, in raw units**: how many base units of `token_b` one base unit of
`token_a` is worth. An Orca Whirlpool or Raydium CLMM gives `sqrt_price²`, a
pump.fun curve its SOL reserves over its token reserves; every pool reads the
same way.

- **The order is the pool's, not your strategy's.** A pool's `token_a` and
  `token_b` are its own two mints in the order the pool stores them, so SOL can
  be either one. Check which mint is `token_a`: if your pair comes reversed,
  the price you want is `1.0 / price`. Code that only handles one order is
  wrong on half the pools.
- **Raw units, not whole tokens.** For a price in whole tokens, multiply by
  `10^(decimals of token_a - decimals of token_b)`. A SOL (9 decimals) / USDC
  (6 decimals) pool at 150 USDC per SOL gives `price` 0.15 (150e6 / 1e9), and
  0.15 × 10^3 = 150. Percent changes, moving averages and crossovers need no
  adjustment, since the decimals cancel. Neither do prices multiplied along a
  path (SOL→DEVA times DEVA→DEVB), as long as you adjust once at the end.
- **The other way round is `1.0 / price`, between your own tokens too.** For
  a pool whose token_a is X and token_b is Y, `price` is Y per X; X per Y is
  `1.0 / price`. In a chain, multiply values whose units cancel: SOL per Y =
  SOL per X × X per Y. A pool with token_a X at `price` 2.0 means one X is 2.0
  Y, so one Y is 0.5 X - SOL per Y is SOL per X × 0.5, not × 2.0. Write every
  price with its direction ("SOL per X"), and check examples against the
  pool's real price.
- **Not USD.** A USD price needs an anchor; see `pricegraph::TradeRouter`.
- **In unit tests**, write examples the same way:
  `Spot { token_a: 1, token_b: 2, price: 4.0 }` means one unit of mint 1 is
  4.0 units of mint 2, and the same update with the mints swapped carries
  `price` 0.25.

## Trading wallet and delegation

flow deploys the bot with two environment variables, both optional:

- `TRADING_WALLET_KEY` — the key to sign and pay with. The example loads it in
  `on_load` (`set_wallet`); without it the bot waits for the Go brain's `Wallet`
  message. Never log it or send it anywhere.
- `TREASURY_JSON` — the on-chain delegation to trade through
  (`crate::treasury`). **The tokens are then in the delegation's vaults, not in
  the wallet's accounts**; the wallet only holds SOL for fees.

Keep a strategy working both ways:

- Swap with `execute_spot_leg`, which builds a treasury spend when there is a
  delegation. Calling `DexState::execute_hop` directly spends the wallet's own
  tokens.
- Read balances of `treasury::position_owner(wallet)`, not of the wallet, e.g.
  `self.wallet.token_mut().balance(&treasury::position_owner(owner), &mint, false)`.
  `set_wallet` subscribes to the delegation's SOL and USDC vaults; subscribe to
  any other mint the strategy trades there (`Wallet::ata_subscribe_request`).
- The delegation only accepts swaps in the pools it was created with
  (`Treasury::markets`); `on_load` keeps `spot_router` to them
  (`treasury::limit_router`), so a pair without a route through them can't be
  traded.
- Only swaps on a dex with a treasury adapter (`treasury::has_adapter`) go
  through a delegation, so nothing else does: no lending, perps or transfers.

## Test mode (`TEST_MODE=true`)

flow's test-trades test deploys the bot with `TEST_MODE=true`. The bot then
runs the strategy's own test of its trades, in `src/brain/testscenario.rs` -
**that file is the strategy's to write**: enter a small position in the
pools and tokens the strategy trades, exit it, and end the test with
`self.test_pass(why)` or `self.test_fail(why)`. It runs once per evaluation
(`run_test_scenario`), one step per call, its state in `TestScenario`. Send
swaps with `self.test_send(mint_in, mint_out, amount)`, read what the bot
holds with `self.test_balance(mint)` (and `self.test_watch(&[mint])` before
trading into a token other than SOL or USDC). The shipped example trades SOL
into USDC and back.

The test must end itself within `TEST_DURATION` (5 minutes; set it longer
only if the test needs it, at most 20). When it ends, the bot stops: a clean
exit for a pass, a nonzero exit for a fail. flow fails the test if the bot
exits nonzero, if it is still running when flow's limit runs out, or if it
submitted no trade. The plumbing is `src/brain/testmode.rs`, called from
`evaluate_inner` as `self.tick_test_mode()` before the send-queue drain; keep
that call. Without `TEST_MODE` it does nothing. Its log lines start with
`test-mode:`.

## Router prices (`PRICE_TOKENS`)

flow's read-data test deploys the bot with `PRICE_TOKENS` naming the tokens
the feature reads (`<mint>:<decimals>,...`). Every 30 seconds the template
logs what one whole token of each is worth in SOL by the bot's own price
graph, as `router-price: token=<mint> price_sol=0.0012345`: the
liquidity-weighted median over the live pools of the pair
(`TradeRouter::liquidity_weighted_median_price`). The test checks the
`price_sol` of the strategy's `data:` lines against it. It is
`brain::routerprice`, called from `evaluate_inner` as
`self.tick_router_prices(now_ms())`: keep that call. Without `PRICE_TOKENS` it
does nothing.

## Signals and the summary (`brain::summary`)

A strategy is built in two steps: first it reads the market and decides its
trades without placing any, then it places them. In the first step, log each
trade it would make with `self.state.summary.signal(action, token, details)`:
`action` is the kind of trade (`enter`, `exit`, `stop_loss`, ...), `token` the
mint's base58 text, and `details` name=value pairs such as
`"price_sol=0.00100001 reason=cross_up"`. It logs
`signal: action=enter token=<mint> price_sol=0.00100001 reason=cross_up` and
counts it. Once a minute the template logs a `summary:` line on its own: the
account updates and transactions the bot has seen, and the signals of each
kind, as `summary: accounts=1520 transactions=12 signals=3 hit_enter=2
hit_exit=1`. A run with no signal still shows the bot saw the market. When the
strategy trades for real, keep logging the signal where it decides, then make
the swap.

## Data build-time dependency (why `cargo build` might fail with "file not found")

`catscope-rust-bot`'s `build.rs` bakes several tables (pool lists, mint
decimals, lending reserves, etc.) into the binary at compile time, read
from `target/*.json` files (or, as a fallback, the same filenames at its
own repo root). Whether that data is present depends on which dependency
mode is active in this crate's `Cargo.toml`:

- **Path dependency** (`catscope-rust-bot = { path = "../catscope-rust-bot", ... }`):
  needs `../catscope-rust-bot/target/*.json` populated — either by a real
  `optimizer` `Prefetcher.Build` run (real market data) or by copying
  `../catscope-rust-bot/contrib/test-json/*.json` into
  `../catscope-rust-bot/target/` (sample data, fine for local iteration).
- **Git+tag dependency** (`catscope-rust-bot = { git = "...", tag = "...", ... }`):
  the tagged commit must already carry root-level `*.json` fixtures
  (`contrib/` is stripped before every publish — see catscope-rust-bot's
  `contrib/remote-git.sh`). If you bump to a newer tag and the build
  fails with a `build.rs` panic like `failed to open <table>.json
  (required)`, that tag doesn't have the fixtures; either add them (see
  catscope-rust-bot's commit that introduced the current minimal set) or
  pin back to a tag that has them.

Either way, most tables degrade gracefully to empty with just a
`cargo:warning=...` if missing — only a handful are hard-required
(currently: `router.json`, the four core pool tables, `kamino_reserve.json`/
`solend_reserve.json` with at least one real row each, and `mint_info.json`
for the curated symbol set). A missing *optional* table just means your
strategy sees empty data for that table, not a build failure.

## Build / test loop

```
cargo build --release          # builds for wasm32-wasip2 (see .cargo/config.toml)
cargo test --target x86_64-unknown-linux-gnu --lib   # unit tests, native target
                                # NOTE: always pass --lib here -- without it, cargo
                                # also tries to link a native cdylib for doctests,
                                # which fails on Linux (empty-exports version-script
                                # bug) since this crate exports no native symbols.
wasm-tools component wit target/wasm32-wasip2/release/simple_bot.wasm
                                # sanity-check the compiled output is a genuine,
                                # correctly-shaped wasi:cli/run component
```

A plain `cargo build` only builds the bot (`default-members = ["."]`).

Dead-code warnings on state/methods you haven't wired up yet are
expected and harmless until `evaluate_inner()` actually calls them.

## What NOT to do

- Don't edit `catscope-rust-bot` to add strategy-specific logic — it's a
  shared dependency; strategy code belongs entirely under `src/brain/`
  here. Only touch catscope-rust-bot for genuinely reusable primitives
  (a new DEX integration, a new router capability), and treat that as a
  separate, deliberate change.
- Don't rewrite `crate::`-prefixed import paths in files copied from
  catscope-rust-bot — see "The brain module pattern" above for why they
  already resolve correctly.
- Don't change `wire/` or `web/` while writing trading logic — report
  with log lines instead (step 6). They follow WEB_SKILL.md.
- Don't remove the `component-entrypoint` feature gate's
  `default-features = false` on the `catscope-rust-bot` dependency in
  `Cargo.toml` — without it, catscope-rust-bot's own WIT component entry
  point collides with this crate's.
