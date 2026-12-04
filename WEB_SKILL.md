# Custom messages and rendering in simple-bot

Instructions for an agent (human or AI) asked to show a strategy on the
page: the custom messages the bot sends up (`wire/`), how the page draws
them (`web/`), and the `src/brain/` code that sends them. Read SKILL.md
first for how the bot and its strategy work; this file adds what it
leaves out. Don't change the trading logic here: the strategy already
works, and logs what it does. Add the reporting beside it.

## Where code goes

| What you're changing | Where | Builds to |
|---|---|---|
| **Custom messages** the bot sends up: variants, byte layout, stats math | `wire/` (crate `simple-bot-wire`) | shared by the bot and `web/` |
| **Custom rendering**: how those messages look in the browser | `web/` (crate `simple-bot-web`) | browser module, `wasm32-unknown-unknown` |
| **When to send them**: pushing messages onto the outbound queue | `src/brain/` | the bot, `wasm32-wasip2` |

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

## Steps

1. **Define the message** in `wire/` (see "Custom messages").
2. **Send it** from `src/brain/`, where the bot already knows the values:
   ```rust
   let msg = CustomMessageOutbound::try_from(simple_bot_wire::CustomMessageOutbound::YourVariant(v))?;
   self.q_msg.push_back(MessageSend::Custom(msg));
   ```
   `try_from` fails if the message is too large or holds NaN; log the
   error rather than panicking. Keep the existing log lines.
3. **Render it** in `web/` (see "Custom rendering"): handle the new
   variant in `web/src/lib.rs`'s `OnUpdate`.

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

## Build / test loop

```
cargo build --release                                              # the bot still builds
cargo test -p simple-bot-wire --target x86_64-unknown-linux-gnu   # message format tests
cargo test -p simple-bot-web  --target x86_64-unknown-linux-gnu   # rendering logic tests
cargo check -p simple-bot-web                                      # web/ compiles
wasm-pack build web --target web                                   # browser module -> web/pkg/
cd web && python3 -m http.server                                   # demo page at /www/
```

`web/` must be built with `wasm-pack`, which targets
`wasm32-unknown-unknown`. `web/Cargo.toml` pins `wasm-bindgen = "=0.2.100"`
because the shared `Cargo.lock` already locks that version through
`solana-zk-sdk`; keep them in step.

## What NOT to do

- Don't change the strategy's trading decisions — only add reporting.
- Don't put trading logic in `wire/` or `web/`, message layouts in
  `src/brain/` or `web/`, or drawing code in `wire/` or `src/brain/` —
  see "Where code goes".
- Don't add a `catscope-rust-bot`/`solana-*` dependency to `wire/` or
  `web/`, and don't make `web/` depend on the `simple-bot` crate.
- Don't send markup (SVG/HTML strings) from the bot or insert message
  content as markup in the browser — see "Custom rendering".
