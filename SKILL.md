# Implementing a trading strategy in simple-bot

Instructions for an agent (human or AI) asked to add or modify a trading
strategy in this repo. Read this whole file before touching code — the
short version is "edit the StrategyV1 example in `src/brain/` in place,
rewriting `evaluate_inner`," but the details below matter for getting a
strategy that actually compiles and runs inside the real WASM bot runtime.

## Where code goes

The repo is a Cargo workspace with three parts. Put each kind of change in
its own place:

| What you're changing | Where | Builds to |
|---|---|---|
| **Trading logic**: decisions, positions, timers, what to send | `src/brain/` | the bot, `wasm32-wasip2` |
| **Custom messages** the bot sends up: variants, byte layout, stats math | `wire/` (crate `simple-bot-wire`) | shared by the bot and `web/` |
| **Custom rendering**: how those messages look in the browser | `web/` (crate `simple-bot-web`) | browser module, `wasm32-unknown-unknown` |

- `src/brain/` decides *what* to report and when, and pushes it onto the
  outbound queue. It doesn't define message layouts or draw anything.
- `wire/` defines *what a message is*: the variant, its encode/decode
  and any pure helpers both sides need. It holds no trading logic and no
  drawing code, and it depends only on `serde`/`serde_json`.
- `web/` decides *how a message looks*. It decodes with `wire` and builds
  the page's output. It holds no message layouts and no trading logic.

The existing `SlotTime` report shows all three working together:
`src/brain/slot_time.rs` measures it, `wire/src/slot_time.rs` defines it,
and `web/src/slot_chart.rs` draws it.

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
under `src/brain/`. It also has the `wire/` and `web/` crates described
above.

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
  here**: they live in `wire/` (see "Custom messages" below). The wrapper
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
6. **Outbound messages** (bot → browser): define the message in `wire/`
   (see "Custom messages"), then send it from `src/brain/`:
   ```rust
   let msg = CustomMessageOutbound::try_from(simple_bot_wire::CustomMessageOutbound::YourVariant(v))?;
   self.q_msg.push_back(MessageSend::Custom(msg));
   ```
   `try_from` fails if the message is too large or holds NaN; log the
   error rather than panicking.
7. **Render it** in `web/` (see "Custom rendering"): handle the new
   variant in `web/src/lib.rs`'s `OnUpdate`.
8. **Adjust `src/brain/configuration.rs`** only if your strategy needs
   different static config (different mints, different slippage default,
   etc.).

## Custom messages (`wire/`)

`wire/src/lib.rs` holds `CustomMessageOutbound`, the messages the bot
sends up. Each is one key/value body,
`[key_len u8 = 1][key u8][value_len u16 LE][value]`, which the bot
encrypts on stdout. The browser receives the decrypted body.

To add a message:

1. Pick an unused key flag and add a `KEY_FLAG_*` constant. Taken: `3`
   (inbound wallet), `10` Items, `11` Table, `12` SlotTime, `200`/`201`
   (common account-usage/bundler-tip). `Items` and `Table` are
   placeholders you may replace.
2. Add the variant, and its encode/decode arms in
   `CustomMessageOutbound::encode`/`decode`. For anything bigger than a
   few fields, give it its own module the way `slot_time.rs` does.
3. Document the byte layout in the module's doc comment. Prefer fixed-size
   little-endian binary fields; use JSON only for loosely-shaped data.
4. Add a round-trip test and a golden-bytes test (a hard-coded hex
   string), so a layout change can't happen by accident.

Rules:

- Values must fit `MAX_VALUE_SIZE` (3904 bytes, the receiving side's
  limit). `encode` enforces it; send several messages or summarise
  instead of raising it.
- Reject NaN and infinity in both `encode` and `decode`.
- Pure helpers both sides need (e.g. `LatencyStats::from_samples`) belong
  here. Anything about *when* to send belongs in `src/brain/`; anything
  about *how it looks* belongs in `web/`.
- `wire` must never depend on `catscope-rust-bot`, `solana-sdk` or anything
  that needs WIT/WASI imports: the browser can't provide them, and the
  module would fail to load.

## Custom rendering (`web/`)

`web/` compiles to a browser module exporting `OnUpdate(Uint8Array)`. It
decodes one message with `wire` and calls a JS callback that the page
defines on `globalThis`:

| Message | Callback |
|---|---|
| `Items` | `Render(Uint8Array[])` |
| `Table` | `RenderTable({title, columns, rows})` |
| `SlotTime` | `RenderDraw(svg)`: chart of the last 60 windows (`slot_chart.rs`) |

To render a new message, add an `OnUpdate` arm. For graphics, build a
`draw::Drawing` from the message's numbers in a module of its own (copy
`slot_chart.rs`'s shape) and pass `draw::build_svg(...)` to a callback.
State that must survive between messages (like chart history) goes in a
`thread_local!`, as `SLOT_CHART` does.

Security rules — the dashboard must stay safe even if the bot or anything
between it and the browser sends hostile bytes:

- **Never turn message content into markup.** No `innerHTML`, no SVG or
  HTML strings from the bot, no `javascript:` or other URLs from the
  message.
- Draw only through `draw.rs`: it creates elements one at a time, sets
  only numeric, colour and fixed-string attributes, and puts text in via
  `textContent`. Extend `Shape` there if you need a new primitive, keeping
  the same rules.
- Treat every number as untrusted: clamp sizes, and check counts and
  indexes before using them.
- Callbacks receive data or a detached element; the page decides where it
  goes.

`web/www/index.html` is a demo page with buttons that send sample
messages. Add one for each new message so it can be checked without a
running bot.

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

cargo test -p simple-bot-wire --target x86_64-unknown-linux-gnu   # message format tests
cargo test -p simple-bot-web  --target x86_64-unknown-linux-gnu   # rendering logic tests
wasm-pack build web --target web                                   # browser module -> web/pkg/
cd web && python3 -m http.server                                   # demo page at /www/
```

A plain `cargo build` only builds the bot (`default-members = ["."]`).
`web/` must be built with `wasm-pack`, which targets
`wasm32-unknown-unknown`. `web/Cargo.toml` pins `wasm-bindgen = "=0.2.100"`
because the shared `Cargo.lock` already locks that version through
`solana-zk-sdk`; keep them in step.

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
- Don't put trading logic in `wire/` or `web/`, message layouts in
  `src/brain/` or `web/`, or drawing code in `wire/` or `src/brain/` —
  see "Where code goes".
- Don't add a `catscope-rust-bot`/`solana-*` dependency to `wire/` or
  `web/`, and don't make `web/` depend on the `simple-bot` crate.
- Don't send markup (SVG/HTML strings) from the bot or insert message
  content as markup in the browser — see "Custom rendering".
- Don't remove the `component-entrypoint` feature gate's
  `default-features = false` on the `catscope-rust-bot` dependency in
  `Cargo.toml` — without it, catscope-rust-bot's own WIT component entry
  point collides with this crate's.
