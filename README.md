# Simple Bot

This code pulls in [catscope-rust-bot](https://github.com/noncepad/catscope-rust-bot) as a dependency to be compiled into a web assembly trading bot that runs in the [Catscope Bot runtime](https://catscope.io).

Business logic goes into `./src/brain`, which holds StrategyV1 (`StrategyV1Hook`) as the example strategy.

To implement a new trading strategy, change the files in `./src/brain` in place; `./src/lib.rs` constructs the strategy's hook as the `sampler` object.

See [SKILL.md](./SKILL.md) for the full step-by-step (what each of the four files in a brain module does, the runtime event flow, the build-time data dependency, and the build/test loop).

## Builds

- **Bot** (`wasm32-wasip2`): `cargo build --release` → `target/wasm32-wasip2/release/simple_bot.wasm`
- **Browser** (`wasm32-unknown-unknown`): `wasm-pack build web --target web` → `web/pkg/`. It exports `OnUpdate(Uint8Array)`, which decodes one decrypted `CustomMessageOutbound` body and calls `globalThis.Render(Uint8Array[])`, `globalThis.RenderTable({title, columns, rows})`, or, for `SlotTime` reports, `globalThis.RenderDraw(svg)` with a chart of the last 60 windows. The chart is drawn in the browser module from the report's numbers (see `web/src/draw.rs`), so the bot never sends markup. Demo page: `cd web && python3 -m http.server`, then open `/www/`.

`wire/` (`simple-bot-wire`) holds the outbound message format both builds share. The bot sends a `SlotTime` report every 1000 slots with mean, median and standard deviation of slot time and transaction response time (see `src/brain/slot_time.rs`). The browser crate must not depend on `catscope-rust-bot`, because its WIT imports can't be satisfied in a browser.
