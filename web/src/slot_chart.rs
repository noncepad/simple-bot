//! Turns the history of `SlotTime` reports into a two-panel chart:
//! slot time on top, transaction response time below. Each panel plots
//! mean (blue line), median (orange line) and a mean ± 1 standard
//! deviation band per window, with the latest numbers in the header.
use crate::draw::{Drawing, Shape};
use simple_bot_wire::{LatencyStats, SlotTimeReport};
use std::collections::VecDeque;

/// Windows kept and plotted. 60 x 1000 slots is roughly 6.5 hours.
pub const HISTORY: usize = 60;

const W: f32 = 600.0;
const PANEL_H: f32 = 130.0;
const FOOTER_H: f32 = 18.0;
const PLOT_LEFT: f32 = 46.0;
const PLOT_RIGHT: f32 = W - 10.0;

const BG: u32 = 0xf6f7f9ff;
const AXIS: u32 = 0xc8ccd2ff;
const INK: u32 = 0x2b2f36ff;
const MUTED: u32 = 0x6b7280ff;
const MEAN: u32 = 0x2a7de1ff;
const MEDIAN: u32 = 0xe8833aff;
const BAND: u32 = 0x2a7de12e;

#[derive(Default)]
pub struct SlotChart {
    history: VecDeque<SlotTimeReport>,
}

impl SlotChart {
    pub fn push(&mut self, r: SlotTimeReport) {
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(r);
    }

    pub fn drawing(&self) -> Drawing {
        let mut shapes = Vec::new();
        let Some(last) = self.history.back() else {
            return Drawing {
                width: W,
                height: 2.0 * PANEL_H + FOOTER_H,
                shapes,
            };
        };
        panel(
            &mut shapes,
            0.0,
            "Slot time (ms)",
            &self.series(|r| r.slot_ms),
            None,
        );
        panel(
            &mut shapes,
            PANEL_H,
            "Tx response time (ms)",
            &self.series(|r| r.tx_ms),
            Some(last.tx_unseen),
        );
        let first = self.history.front().unwrap();
        shapes.push(Shape::Text {
            x: PLOT_LEFT,
            y: 2.0 * PANEL_H + 13.0,
            size: 11.0,
            color: MUTED,
            text: format!(
                "slots {}–{} · {} window(s) of 1000",
                first.start_slot,
                last.end_slot,
                self.history.len()
            ),
        });
        Drawing {
            width: W,
            height: 2.0 * PANEL_H + FOOTER_H,
            shapes,
        }
    }

    fn series(&self, f: impl Fn(&SlotTimeReport) -> LatencyStats) -> Vec<LatencyStats> {
        self.history.iter().map(f).collect()
    }
}

fn fmt(x: f64) -> String {
    format!("{x:.1}")
}

/// One panel at vertical offset `y0`. Points are right-aligned: the
/// newest window is always at the right edge.
fn panel(shapes: &mut Vec<Shape>, y0: f32, title: &str, s: &[LatencyStats], unseen: Option<u32>) {
    let top = y0 + 30.0;
    let bottom = y0 + PANEL_H - 12.0;
    shapes.push(Shape::Rect {
        x: 0.0,
        y: y0 + 2.0,
        w: W,
        h: PANEL_H - 4.0,
        color: BG,
    });
    shapes.push(Shape::Text {
        x: 10.0,
        y: y0 + 18.0,
        size: 13.0,
        color: INK,
        text: title.into(),
    });

    let last = s.last().copied().unwrap_or_default();
    let mut summary = if last.count == 0 {
        "no samples".to_string()
    } else {
        format!(
            "mean {} · median {} · σ {} · n {}",
            fmt(last.mean_ms),
            fmt(last.median_ms),
            fmt(last.stddev_ms),
            last.count
        )
    };
    if let Some(u) = unseen {
        summary.push_str(&format!(" · unseen {u}"));
    }
    shapes.push(Shape::Text {
        x: 200.0,
        y: y0 + 18.0,
        size: 11.0,
        color: MUTED,
        text: summary,
    });

    // Y scale from 0 to the highest mean+σ or median among windows with samples.
    let ymax = s
        .iter()
        .filter(|x| x.count > 0)
        .map(|x| (x.mean_ms + x.stddev_ms).max(x.median_ms))
        .fold(0.0f64, f64::max);
    let ymax = if ymax > 0.0 { ymax * 1.1 } else { 1.0 };
    let y = |v: f64| bottom - ((v / ymax) as f32) * (bottom - top);
    let step = (PLOT_RIGHT - PLOT_LEFT) / (HISTORY as f32 - 1.0);
    let x = |i: usize| PLOT_RIGHT - (s.len() - 1 - i) as f32 * step;

    // Axes and labels.
    shapes.push(Shape::Line {
        points: vec![(PLOT_LEFT, top), (PLOT_LEFT, bottom), (PLOT_RIGHT, bottom)],
        color: AXIS,
        width: 1.0,
    });
    shapes.push(Shape::Text {
        x: 6.0,
        y: top + 4.0,
        size: 10.0,
        color: MUTED,
        text: fmt(ymax),
    });
    shapes.push(Shape::Text {
        x: 30.0,
        y: bottom,
        size: 10.0,
        color: MUTED,
        text: "0".into(),
    });

    // ±σ band, then mean and median lines over windows with samples.
    let mut mean = Vec::new();
    let mut median = Vec::new();
    for (i, st) in s.iter().enumerate().filter(|(_, st)| st.count > 0) {
        let hi = y(st.mean_ms + st.stddev_ms);
        let lo = y((st.mean_ms - st.stddev_ms).max(0.0));
        shapes.push(Shape::Rect {
            x: x(i) - step * 0.3,
            y: hi,
            w: step * 0.6,
            h: lo - hi,
            color: BAND,
        });
        mean.push((x(i), y(st.mean_ms)));
        median.push((x(i), y(st.median_ms)));
    }
    if let (Some(&m), Some(&d)) = (mean.last(), median.last()) {
        shapes.push(Shape::Line {
            points: median,
            color: MEDIAN,
            width: 1.5,
        });
        shapes.push(Shape::Line {
            points: mean,
            color: MEAN,
            width: 2.0,
        });
        shapes.push(Shape::Circle {
            cx: d.0,
            cy: d.1,
            r: 3.0,
            color: MEDIAN,
        });
        shapes.push(Shape::Circle {
            cx: m.0,
            cy: m.1,
            r: 3.0,
            color: MEAN,
        });
    }

    // Legend.
    let ly = y0 + 18.0;
    shapes.push(Shape::Line {
        points: vec![(W - 120.0, ly - 4.0), (W - 106.0, ly - 4.0)],
        color: MEAN,
        width: 2.0,
    });
    shapes.push(Shape::Text {
        x: W - 102.0,
        y: ly,
        size: 10.0,
        color: MUTED,
        text: "mean".into(),
    });
    shapes.push(Shape::Line {
        points: vec![(W - 66.0, ly - 4.0), (W - 52.0, ly - 4.0)],
        color: MEDIAN,
        width: 1.5,
    });
    shapes.push(Shape::Text {
        x: W - 48.0,
        y: ly,
        size: 10.0,
        color: MUTED,
        text: "median".into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(i: u64, mean: f64) -> SlotTimeReport {
        SlotTimeReport {
            start_slot: i * 1000,
            end_slot: (i + 1) * 1000,
            slot_ms: LatencyStats {
                count: 1000,
                mean_ms: mean,
                median_ms: mean - 5.0,
                stddev_ms: 20.0,
            },
            tx_ms: LatencyStats::default(),
            tx_unseen: 0,
        }
    }

    #[test]
    fn history_is_capped() {
        let mut c = SlotChart::default();
        for i in 0..(HISTORY as u64 + 10) {
            c.push(report(i, 400.0));
        }
        assert_eq!(c.history.len(), HISTORY);
        assert_eq!(c.history.front().unwrap().start_slot, 10_000);
    }

    #[test]
    fn all_coordinates_inside_the_box() {
        let mut c = SlotChart::default();
        for i in 0..5 {
            c.push(report(i, 380.0 + i as f64 * 10.0));
        }
        let d = c.drawing();
        let inside = |x: f32, y: f32| (0.0..=d.width).contains(&x) && (0.0..=d.height).contains(&y);
        for s in &d.shapes {
            match s {
                Shape::Rect { x, y, w, h, .. } => {
                    assert!(inside(*x, *y) && inside(x + w, y + h), "{s:?}")
                }
                Shape::Line { points, .. } => {
                    assert!(points.iter().all(|p| inside(p.0, p.1)), "{s:?}")
                }
                Shape::Circle { cx, cy, .. } => assert!(inside(*cx, *cy), "{s:?}"),
                Shape::Text { x, y, .. } => assert!(inside(*x, *y), "{s:?}"),
            }
        }
    }

    #[test]
    fn empty_tx_panel_says_no_samples() {
        let mut c = SlotChart::default();
        c.push(report(0, 400.0));
        let texts: Vec<_> = c
            .drawing()
            .shapes
            .into_iter()
            .filter_map(|s| {
                if let Shape::Text { text, .. } = s {
                    Some(text)
                } else {
                    None
                }
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.starts_with("no samples")),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.starts_with("mean 400.0")),
            "{texts:?}"
        );
    }
}
