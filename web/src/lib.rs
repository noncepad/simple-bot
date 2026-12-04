//! Browser-side decoder for the bot's custom outbound messages.
//!
//! JS calls `OnUpdate(bytes: Uint8Array)` with one decrypted
//! `CustomMessageOutbound` body (see `simple-bot-wire`'s docs). This module
//! decodes it and calls back into JS:
//!
//! - `Items`    -> `globalThis.Render(items: Uint8Array[])`
//! - `Table`    -> `globalThis.RenderTable(table: MyCustomJSONStruct)`, as a
//!   plain object `{ title, columns, rows }`
//! - `SlotTime` -> `globalThis.RenderDraw(svg: SVGSVGElement)`: a chart of
//!   the last `slot_chart::HISTORY` reports, rebuilt on every report as a
//!   detached `<svg>` for the page to insert wherever it likes
//!
//! Define those callbacks on `globalThis` before calling `OnUpdate`. A
//! decode error is thrown as a JS `Error`.
//!
//! Drawing happens only here, from numbers in the message. The bot never
//! sends markup; see `draw.rs` for why the SVG can't carry script.
mod draw;
mod slot_chart;

use simple_bot_wire::CustomMessageOutbound;
use std::cell::RefCell;
use wasm_bindgen::prelude::*;
use web_sys::Element;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = Render, catch)]
    fn render(items: js_sys::Array) -> Result<(), JsValue>;

    #[wasm_bindgen(js_name = RenderTable, catch)]
    fn render_table(table: JsValue) -> Result<(), JsValue>;

    #[wasm_bindgen(js_name = RenderDraw, catch)]
    fn render_draw(svg: Element) -> Result<(), JsValue>;
}

thread_local! {
    static SLOT_CHART: RefCell<slot_chart::SlotChart> = RefCell::default();
}

#[wasm_bindgen(js_name = OnUpdate)]
pub fn on_update(data: &[u8]) -> Result<(), JsValue> {
    match CustomMessageOutbound::decode(data).map_err(|e| JsError::new(&e.to_string()))? {
        CustomMessageOutbound::Blank => Ok(()),
        CustomMessageOutbound::Items(items) => render(
            items
                .iter()
                .map(|b| js_sys::Uint8Array::from(b.as_slice()))
                .collect(),
        ),
        CustomMessageOutbound::Table(t) => render_table(serde_wasm_bindgen::to_value(&t)?),
        CustomMessageOutbound::SlotTime(r) => {
            let drawing = SLOT_CHART.with_borrow_mut(|c| {
                c.push(r);
                c.drawing()
            });
            render_draw(draw::build_svg(&draw::document()?, &drawing)?)
        }
    }
}
