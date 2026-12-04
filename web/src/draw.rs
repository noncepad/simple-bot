//! A small, fixed set of shapes, built into an SVG element by element.
//!
//! Safety: every attribute is a number formatted here, a `#rrggbbaa`
//! color or a fixed string, and text goes in through `textContent`, so
//! it's never parsed as markup. Nothing drawn here can add a script, an
//! event handler, a link or an external resource. Non-finite numbers are
//! drawn as 0 and negative sizes are clamped to 0.
use wasm_bindgen::{JsCast, prelude::*};
use web_sys::{Document, Element};

/// One drawing, rendered as one `<svg>` with `viewBox="0 0 width height"`.
/// Coordinates are in that box, with y pointing down.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Drawing {
    pub width: f32,
    pub height: f32,
    pub shapes: Vec<Shape>,
}

/// Colors are `0xRRGGBBAA`, e.g. `0x4c9be8ff` is opaque blue.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
    },
    /// An open polyline through `points`.
    Line {
        points: Vec<(f32, f32)>,
        color: u32,
        width: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        color: u32,
    },
    /// `text` is shown as text, never parsed as markup.
    Text {
        x: f32,
        y: f32,
        size: f32,
        color: u32,
        text: String,
    },
}

const SVG_NS: Option<&str> = Some("http://www.w3.org/2000/svg");

pub fn document() -> Result<Document, JsValue> {
    let doc = js_sys::Reflect::get(&js_sys::global(), &"document".into())?;
    if doc.is_undefined() {
        return Err(JsError::new("drawing needs a DOM document").into());
    }
    Ok(doc.unchecked_into())
}

fn num(x: f32) -> String {
    if x.is_finite() {
        x.to_string()
    } else {
        "0".into()
    }
}

fn size(x: f32) -> String {
    num(x.max(0.0))
}

fn color(c: u32) -> String {
    format!("#{c:08x}")
}

fn el(doc: &Document, tag: &str, attrs: &[(&str, String)]) -> Result<Element, JsValue> {
    let e = doc.create_element_ns(SVG_NS, tag)?;
    for (k, v) in attrs {
        e.set_attribute(k, v)?;
    }
    Ok(e)
}

pub fn build_svg(doc: &Document, d: &Drawing) -> Result<Element, JsValue> {
    let svg = el(
        doc,
        "svg",
        &[
            (
                "viewBox",
                format!("0 0 {} {}", size(d.width), size(d.height)),
            ),
            ("role", "img".into()),
        ],
    )?;
    for s in &d.shapes {
        let child = match s {
            Shape::Rect {
                x,
                y,
                w,
                h,
                color: c,
            } => el(
                doc,
                "rect",
                &[
                    ("x", num(*x)),
                    ("y", num(*y)),
                    ("width", size(*w)),
                    ("height", size(*h)),
                    ("fill", color(*c)),
                ],
            )?,
            Shape::Line {
                points,
                color: c,
                width,
            } => {
                let pts: Vec<String> = points
                    .iter()
                    .map(|(x, y)| format!("{},{}", num(*x), num(*y)))
                    .collect();
                el(
                    doc,
                    "polyline",
                    &[
                        ("points", pts.join(" ")),
                        ("fill", "none".into()),
                        ("stroke", color(*c)),
                        ("stroke-width", size(*width)),
                        ("stroke-linejoin", "round".into()),
                        ("stroke-linecap", "round".into()),
                    ],
                )?
            }
            Shape::Circle {
                cx,
                cy,
                r,
                color: c,
            } => el(
                doc,
                "circle",
                &[
                    ("cx", num(*cx)),
                    ("cy", num(*cy)),
                    ("r", size(*r)),
                    ("fill", color(*c)),
                ],
            )?,
            Shape::Text {
                x,
                y,
                size: sz,
                color: c,
                text,
            } => {
                let t = el(
                    doc,
                    "text",
                    &[
                        ("x", num(*x)),
                        ("y", num(*y)),
                        ("font-size", size(*sz)),
                        ("fill", color(*c)),
                    ],
                )?;
                t.set_text_content(Some(text));
                t
            }
        };
        svg.append_child(&child)?;
    }
    Ok(svg)
}
