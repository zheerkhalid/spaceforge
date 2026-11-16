//! Small charts: donut, histogram, stacked bar.
//!
//! Each chart allocates its own space, paints itself with the painter and
//! shows a hover card for the part under the pointer. Slice colours come from
//! the caller; everything neutral comes from the palette.

use super::theme::{pal, regular, semibold};
use super::widgets;
use crate::util::fmt_percent;
use eframe::egui::{
    self, epaint::PathShape, pos2, text::LayoutJob, text::TextWrapping, vec2, Align, Color32,
    CornerRadius, Id, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2,
};
use std::f32::consts::{FRAC_PI_2, TAU};

/// One value of a chart.
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    pub label: String,
    pub value: f64,
    pub color: Color32,
    /// Shown in the hover card, e.g. "12.4 GB · 3,210 files".
    pub detail: String,
}

fn usable(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

fn total_of(slices: &[Slice]) -> f64 {
    slices.iter().map(|s| usable(s.value)).sum()
}

/// The share of slice `i` as text, e.g. `12.3 %`.
fn share_text(slices: &[Slice], i: usize) -> String {
    let total = total_of(slices);
    if total <= 0.0 {
        return String::new();
    }
    fmt_percent((usable(slices[i].value) * 100.0 / total) as f32)
}

/// Emphasis for the hovered part: a step towards the text colour's opposite
/// (lighter on dark, a little deeper on light).
fn emphasised(color: Color32, dark: bool) -> Color32 {
    let target = if dark { Color32::WHITE } else { Color32::BLACK };
    let t = if dark { 0.20 } else { 0.14 };
    let f = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color32::from_rgb(
        f(color.r(), target.r()),
        f(color.g(), target.g()),
        f(color.b(), target.b()),
    )
}

/// The hover card of a chart part: colour dot, label, detail, share.
fn hover_card(ui: &Ui, id: Id, slice: &Slice, share: &str) {
    let p = pal(ui);
    egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), id, |ui| {
        ui.set_max_width(320.0);
        ui.spacing_mut().item_spacing = vec2(8.0, 3.0);
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
            ui.painter().rect_filled(
                Rect::from_center_size(dot.center(), vec2(10.0, 10.0)),
                CornerRadius::same(3),
                slice.color,
            );
            ui.label(RichText::new(&slice.label).font(semibold(13.5)));
        });
        if !slice.detail.is_empty() {
            ui.label(
                RichText::new(&slice.detail)
                    .font(regular(12.5))
                    .color(p.muted),
            );
        }
        if !share.is_empty() {
            ui.label(
                RichText::new(format!("{share} of the total"))
                    .font(regular(12.0))
                    .color(p.faint),
            );
        }
    });
}

// ---------------------------------------------------------------------- donut

/// Start and end angle (radians, clockwise from 12 o'clock, 0..TAU) of each
/// slice; `None` for slices without a positive value.
fn slice_angles(slices: &[Slice]) -> Vec<Option<(f32, f32)>> {
    let total = total_of(slices);
    let mut acc = 0.0f64;
    slices
        .iter()
        .map(|s| {
            let v = usable(s.value);
            if total <= 0.0 || v <= 0.0 {
                return None;
            }
            let a0 = (acc / total) as f32 * TAU;
            acc += v;
            let a1 = ((acc / total).min(1.0)) as f32 * TAU;
            Some((a0, a1))
        })
        .collect()
}

/// Which slice covers `angle` (clockwise from 12 o'clock)?
fn slice_at(angles: &[Option<(f32, f32)>], angle: f32) -> Option<usize> {
    let a = angle.rem_euclid(TAU);
    let hit = angles
        .iter()
        .position(|r| matches!(r, Some((a0, a1)) if a >= *a0 && a < *a1));
    // The very end of the circle belongs to the last slice.
    hit.or_else(|| angles.iter().rposition(|r| r.is_some()))
}

/// Points of an arc around `center`; angles clockwise from 12 o'clock.
fn arc_points(center: Pos2, radius: f32, a0: f32, a1: f32) -> Vec<Pos2> {
    let steps = (((a1 - a0).abs() / (TAU / 180.0)).ceil() as usize).max(1);
    (0..=steps)
        .map(|k| {
            let a = a0 + (a1 - a0) * k as f32 / steps as f32 - FRAC_PI_2;
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect()
}

/// A donut chart of `diameter` pixels with two lines of text in the hole.
/// Returns the index of the slice under the pointer (it shows a hover card itself).
pub fn donut(
    ui: &mut Ui,
    diameter: f32,
    slices: &[Slice],
    title: &str,
    subtitle: &str,
) -> Option<usize> {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let p = pal(ui);
    let painter = ui.painter();
    let center = rect.center();
    // The hovered slice grows by `grow`, so the ring leaves that much room.
    let grow = 3.0;
    let outer = (diameter / 2.0 - grow - 1.0).max(4.0);
    let inner = outer * 0.62;
    let mid = (outer + inner) / 2.0;
    let thickness = outer - inner;

    let angles = slice_angles(slices);
    let visible = angles.iter().filter(|a| a.is_some()).count();

    // Which slice is under the pointer?
    let mut hovered = None;
    if visible > 0 {
        if let Some(pos) = response.hover_pos() {
            let d = pos - center;
            let dist = d.length();
            if dist >= inner - 1.0 && dist <= outer + grow {
                // atan2 measured clockwise from 12 o'clock.
                let angle = d.x.atan2(-d.y);
                hovered = slice_at(&angles, angle);
            }
        }
    }

    if visible == 0 {
        painter.add(PathShape::closed_line(
            arc_points(center, mid, 0.0, TAU * 359.0 / 360.0),
            Stroke::new(thickness, p.border),
        ));
    } else {
        // 1.6 px between neighbouring slices, measured on the middle radius.
        let gap = if visible > 1 { 1.6 / mid } else { 0.0 };
        for (i, a) in angles.iter().enumerate() {
            let Some((a0, a1)) = *a else { continue };
            let sweep = a1 - a0;
            let is_hot = hovered == Some(i);
            let color = if is_hot {
                emphasised(slices[i].color, p.dark)
            } else {
                slices[i].color
            };
            let (r, t) = if is_hot {
                (mid + grow / 2.0, thickness + grow)
            } else {
                (mid, thickness)
            };
            if visible == 1 {
                painter.add(PathShape::closed_line(
                    arc_points(center, r, 0.0, TAU * 359.0 / 360.0),
                    Stroke::new(t, color),
                ));
                continue;
            }
            // Very thin slices keep a sliver instead of vanishing in the gap.
            let trim = if sweep > gap * 1.6 {
                gap / 2.0
            } else {
                sweep * 0.2
            };
            if sweep * mid < 0.25 {
                continue;
            }
            painter.add(PathShape::line(
                arc_points(center, r, a0 + trim, a1 - trim),
                Stroke::new(t, color),
            ));
        }
    }

    // Two lines of text in the hole.
    let hole = inner * 2.0 - 16.0;
    // 20 px at the usual size; smaller rings get smaller text.
    let title_size = (inner * 0.4).clamp(11.0, 20.0).round();
    let sub_size = (inner * 0.24).clamp(9.5, 12.0);
    let title_g = widgets::elided(ui, title, semibold(title_size), p.text, hole);
    let sub_g = widgets::elided(ui, subtitle, regular(sub_size), p.muted, hole);
    let has_sub = !subtitle.is_empty();
    let block = title_g.size().y + if has_sub { sub_g.size().y } else { 0.0 };
    let top = center.y - block / 2.0;
    let title_h = title_g.size().y;
    painter.galley(
        pos2(center.x - title_g.size().x / 2.0, top),
        title_g,
        p.text,
    );
    if has_sub {
        painter.galley(
            pos2(center.x - sub_g.size().x / 2.0, top + title_h),
            sub_g,
            p.muted,
        );
    }

    if let Some(i) = hovered {
        hover_card(
            ui,
            response.id.with("donut-card"),
            &slices[i],
            &share_text(slices, i),
        );
    }
    hovered
}

// ------------------------------------------------------------------ histogram

/// Bar heights in pixels for the given drawing height: proportional to the
/// largest value, and never under 2 px for a value above zero.
fn bar_heights(bars: &[Slice], max_height: f32) -> Vec<f32> {
    let largest = bars.iter().map(|b| usable(b.value)).fold(0.0f64, f64::max);
    bars.iter()
        .map(|b| {
            let v = usable(b.value);
            if v <= 0.0 || largest <= 0.0 || max_height <= 0.0 {
                0.0
            } else {
                ((v / largest) as f32 * max_height).max(2.0f32.min(max_height))
            }
        })
        .collect()
}

/// A label wrapped to at most two centred lines of `width` (one cut-off
/// line when the column is too narrow to wrap words sensibly).
fn two_line_label(ui: &Ui, text: &str, width: f32, color: Color32) -> std::sync::Arc<egui::Galley> {
    let narrow = width < 40.0;
    let mut job = LayoutJob::simple(text.to_string(), regular(11.0), color, width.max(8.0));
    job.wrap = TextWrapping {
        max_width: width.max(8.0),
        max_rows: if narrow { 1 } else { 2 },
        break_anywhere: narrow,
        overflow_character: Some('…'),
    };
    job.halign = Align::Center;
    ui.fonts(|f| f.layout_job(job))
}

/// A vertical bar chart filling `size`: one bar per slice, its label below
/// and `value_text(i)` above. Returns the index of the clicked bar.
pub fn histogram(
    ui: &mut Ui,
    size: Vec2,
    bars: &[Slice],
    value_text: &dyn Fn(usize) -> String,
) -> Option<usize> {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if bars.is_empty() || !ui.is_rect_visible(rect) || rect.width() < 8.0 {
        return None;
    }
    let p = pal(ui);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let n = bars.len();
    let column = rect.width() / n as f32;
    let label_h = 36.0; // two lines of small text
    let value_h = 17.0;
    let base_y = (rect.bottom() - label_h).round();
    let top_y = rect.top() + value_h;
    let max_bar = (base_y - top_y).max(0.0);
    let heights = bar_heights(bars, max_bar);
    let bar_w = (column * 0.62).clamp(4.0, 64.0).min(column - 2.0).round();

    let hovered = response
        .hover_pos()
        .filter(|pos| rect.contains(*pos))
        .map(|pos| (((pos.x - rect.left()) / column) as usize).min(n - 1));

    // Base line.
    painter.line_segment(
        [
            pos2(rect.left(), base_y + 0.5),
            pos2(rect.right(), base_y + 0.5),
        ],
        Stroke::new(1.0_f32, p.border),
    );

    for (i, bar) in bars.iter().enumerate() {
        let cx = rect.left() + column * (i as f32 + 0.5);
        let is_hot = hovered == Some(i);
        if is_hot {
            // A soft column behind the hovered bar.
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(cx - column / 2.0 + 1.0, rect.top()),
                    pos2(cx + column / 2.0 - 1.0, base_y),
                ),
                CornerRadius::same(6),
                p.hover,
            );
        }
        let h = heights[i];
        let left = (cx - bar_w / 2.0).round();
        if h > 0.0 {
            let r =
                Rect::from_min_max(pos2(left, (base_y - h).round()), pos2(left + bar_w, base_y));
            let radius = (bar_w / 2.0).min(r.height()).min(5.0).floor() as u8;
            let color = if is_hot {
                emphasised(bar.color, p.dark)
            } else {
                bar.color
            };
            painter.rect_filled(
                r,
                CornerRadius {
                    nw: radius,
                    ne: radius,
                    sw: 0,
                    se: 0,
                },
                color,
            );
        }
        // Value above the bar.
        let text = value_text(i);
        if !text.is_empty() {
            let color = if is_hot { p.text } else { p.muted };
            let g = widgets::elided(ui, &text, regular(11.0), color, column - 2.0);
            if !g.elided || column >= 34.0 {
                painter.galley(
                    pos2(
                        cx - g.size().x / 2.0,
                        (base_y - h).round() - g.size().y - 2.0,
                    ),
                    g,
                    color,
                );
            }
        }
        // Label below, at most two lines.
        let color = if is_hot { p.text } else { p.muted };
        let g = two_line_label(ui, &bar.label, column - 4.0, color);
        // With `halign: Center` the galley is positioned by its centre line.
        painter.galley(pos2(cx, base_y + 4.0), g, color);
    }

    if let Some(i) = hovered {
        if response.hovered() {
            hover_card(
                ui,
                response.id.with("histogram-card"),
                &bars[i],
                &share_text(bars, i),
            );
        }
    }
    if response.clicked() {
        return hovered;
    }
    None
}

// ---------------------------------------------------------------- stacked bar

/// Left and right edge (0..width) of every segment; `None` for segments
/// without a positive value. Each visible segment is at least 2 px wide when
/// the width allows it.
fn segment_edges(slices: &[Slice], width: f32) -> Vec<Option<(f32, f32)>> {
    let total = total_of(slices);
    if total <= 0.0 || width <= 0.0 {
        return vec![None; slices.len()];
    }
    let visible = slices.iter().filter(|s| usable(s.value) > 0.0).count() as f32;
    let floor = if visible * 2.0 <= width { 2.0 } else { 0.0 };
    // Give every segment its floor, share the rest proportionally.
    let spare = width - visible * floor;
    let mut x = 0.0f32;
    slices
        .iter()
        .map(|s| {
            let v = usable(s.value);
            if v <= 0.0 {
                return None;
            }
            let w = floor + (v / total) as f32 * spare;
            let edges = (x, (x + w).min(width));
            x += w;
            Some(edges)
        })
        .collect()
}

/// One horizontal bar split into coloured segments (rounded ends), `size`
/// pixels. Returns the index of the hovered segment (it shows a hover card itself).
#[allow(dead_code)] // part of the chart set; not every page uses it yet
pub fn stacked_bar(ui: &mut Ui, size: Vec2, slices: &[Slice]) -> Option<usize> {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    if !ui.is_rect_visible(rect) || rect.width() < 2.0 {
        return None;
    }
    let p = pal(ui);
    let painter = ui.painter();
    let radius = (rect.height() / 2.0).min(6.0).floor();
    let edges = segment_edges(slices, rect.width());
    let first = edges.iter().position(|e| e.is_some());
    let last = edges.iter().rposition(|e| e.is_some());
    let (Some(first), Some(last)) = (first, last) else {
        painter.rect_filled(rect, CornerRadius::same(radius as u8), p.border);
        return None;
    };
    let hovered = response
        .hover_pos()
        .filter(|pos| rect.contains(*pos))
        .and_then(|pos| {
            let x = pos.x - rect.left();
            edges
                .iter()
                .position(|e| matches!(e, Some((a, b)) if x >= *a && x < *b))
                .or(Some(last))
        });
    for (i, e) in edges.iter().enumerate() {
        let Some((a, b)) = *e else { continue };
        // One pixel of background between neighbours.
        let right = if i == last { b } else { (b - 1.0).max(a + 1.0) };
        let r = Rect::from_min_max(
            pos2((rect.left() + a).round(), rect.top()),
            pos2((rect.left() + right).round(), rect.bottom()),
        );
        if r.width() <= 0.0 {
            continue;
        }
        let round = radius.min(r.width() / 2.0).floor() as u8;
        let corners = CornerRadius {
            nw: if i == first { round } else { 0 },
            sw: if i == first { round } else { 0 },
            ne: if i == last { round } else { 0 },
            se: if i == last { round } else { 0 },
        };
        let color = if hovered == Some(i) {
            emphasised(slices[i].color, p.dark)
        } else {
            slices[i].color
        };
        painter.rect_filled(r, corners, color);
    }
    if let Some(i) = hovered {
        hover_card(
            ui,
            response.id.with("stacked-card"),
            &slices[i],
            &share_text(slices, i),
        );
    }
    hovered
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slices(values: &[f64]) -> Vec<Slice> {
        values
            .iter()
            .enumerate()
            .map(|(i, &v)| Slice {
                label: format!("part {i}"),
                value: v,
                color: Color32::from_rgb(10 * i as u8, 20, 30),
                detail: String::new(),
            })
            .collect()
    }

    #[test]
    fn donut_angles_start_at_the_top_and_cover_the_circle() {
        let s = slices(&[50.0, 25.0, 0.0, 25.0]);
        let a = slice_angles(&s);
        assert_eq!(a[2], None);
        let (a0, a1) = a[0].unwrap();
        assert!(a0.abs() < 1e-6 && (a1 - TAU / 2.0).abs() < 1e-4);
        let (b0, b1) = a[1].unwrap();
        assert!((b0 - a1).abs() < 1e-6 && (b1 - TAU * 0.75).abs() < 1e-4);
        assert!((a[3].unwrap().1 - TAU).abs() < 1e-4);
        // Clockwise from 12 o'clock: 3 o'clock is a quarter turn.
        assert_eq!(slice_at(&a, TAU * 0.25), Some(0));
        assert_eq!(slice_at(&a, TAU * 0.6), Some(1));
        assert_eq!(slice_at(&a, TAU * 0.9), Some(3));
        assert_eq!(slice_at(&a, -0.01), Some(3));
        assert_eq!(slice_at(&a, TAU), Some(0));
    }

    #[test]
    fn donut_handles_empty_and_bad_values() {
        assert!(slice_angles(&[]).is_empty());
        let zero = slice_angles(&slices(&[0.0, 0.0]));
        assert!(zero.iter().all(|a| a.is_none()));
        assert_eq!(slice_at(&zero, 1.0), None);
        let odd = slice_angles(&slices(&[f64::NAN, -4.0, 2.0, f64::INFINITY]));
        assert_eq!(odd.iter().filter(|a| a.is_some()).count(), 1);
        assert_eq!(slice_at(&odd, 3.0), Some(2));
        assert_eq!(share_text(&slices(&[1.0, 3.0]), 1), "75.0 %");
        assert_eq!(share_text(&slices(&[0.0]), 0), "");
    }

    #[test]
    fn arcs_are_smooth_and_on_the_circle() {
        let c = pos2(100.0, 100.0);
        let pts = arc_points(c, 80.0, 0.0, TAU / 4.0);
        assert!(pts.len() >= 45);
        for q in &pts {
            assert!(((*q - c).length() - 80.0).abs() < 1e-3);
        }
        // Starts at 12 o'clock and runs clockwise to 3 o'clock.
        assert!((pts[0].x - 100.0).abs() < 1e-3 && (pts[0].y - 20.0).abs() < 1e-3);
        let end = pts.last().unwrap();
        assert!((end.x - 180.0).abs() < 1e-3 && (end.y - 100.0).abs() < 1e-3);
        assert_eq!(arc_points(c, 10.0, 1.0, 1.0).len(), 2);
    }

    #[test]
    fn bars_scale_to_the_largest_and_stay_visible() {
        let h = bar_heights(&slices(&[100.0, 50.0, 0.0, 0.001, f64::NAN]), 120.0);
        assert_eq!(h[0], 120.0);
        assert_eq!(h[1], 60.0);
        assert_eq!(h[2], 0.0);
        assert_eq!(h[3], 2.0);
        assert_eq!(h[4], 0.0);
        assert!(bar_heights(&slices(&[0.0, 0.0]), 120.0)
            .iter()
            .all(|&v| v == 0.0));
        assert!(bar_heights(&slices(&[5.0]), 0.0).iter().all(|&v| v == 0.0));
        assert!(bar_heights(&[], 100.0).is_empty());
    }

    #[test]
    fn stacked_segments_tile_the_bar() {
        let e = segment_edges(&slices(&[3.0, 0.0, 1.0, 0.0001]), 400.0);
        assert_eq!(e[1], None);
        let (a0, a1) = e[0].unwrap();
        let (b0, b1) = e[2].unwrap();
        let (c0, c1) = e[3].unwrap();
        assert_eq!(a0, 0.0);
        assert!((a1 - b0).abs() < 1e-4 && (b1 - c0).abs() < 1e-4);
        assert!((c1 - 400.0).abs() < 0.01);
        assert!(c1 - c0 >= 2.0, "a tiny value stays visible");
        assert!((a1 - a0) / (b1 - b0) > 2.9 && (a1 - a0) / (b1 - b0) < 3.1);
        assert!(segment_edges(&slices(&[0.0]), 100.0)[0].is_none());
        assert!(segment_edges(&slices(&[1.0]), 0.0)[0].is_none());
        assert!(segment_edges(&[], 100.0).is_empty());
    }
}
