//! Reusable Fluent-style components drawn on top of egui.

use std::{
    f32::consts::{PI, TAU},
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Frame, Margin, Mesh, Pos2, Rect, Response,
    RichText, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2, WidgetInfo, WidgetType, pos2,
    vec2,
};

use crate::theme::{Palette, ease_out, icon, icon_font, mix, palette, semibold, size};

/// Requests a frame for animations at a steady, modest rate.
pub fn animate(ui: &Ui) {
    ui.ctx().request_repaint_after(Duration::from_millis(16));
}

pub fn page_header(ui: &mut Ui, title: &str, subtitle: &str) {
    let p = palette(ui.ctx());
    ui.label(RichText::new(title).font(semibold(28.0)).color(p.text));
    ui.add_space(-size::XS);
    ui.label(RichText::new(subtitle).color(p.text_secondary));
    ui.add_space(size::L);
}

pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.stroke))
        .corner_radius(CornerRadius::same(size::RADIUS_CARD))
        .inner_margin(Margin::same(size::L as i8))
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = palette(ui.ctx());
    let inner = card_frame(p)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner;
    ui.add_space(size::M);
    inner
}

/// Title row of a card: tinted icon square, title and optional subtitle.
pub fn card_title(ui: &mut Ui, glyph: char, title: &str, subtitle: &str) {
    let p = palette(ui.ctx());
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.accent_soft);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            icon_font(18.0),
            p.accent,
        );
        ui.add_space(size::XS);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(RichText::new(title).font(semibold(15.0)).color(p.text));
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).size(12.5).color(p.text_secondary));
            }
        });
    });
    ui.add_space(size::M);
}

pub fn caption(ui: &mut Ui, text: impl Into<String>) -> Response {
    let p = palette(ui.ctx());
    ui.label(
        RichText::new(text.into())
            .size(12.5)
            .color(p.text_secondary),
    )
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Accent,
    Standard,
    Subtle,
    Danger,
}

/// Button with optional leading icon, animated hover and pressed states.
pub fn button(ui: &mut Ui, kind: Kind, glyph: Option<char>, text: &str) -> Response {
    let p = palette(ui.ctx());
    let painter = ui.painter();
    let galley = (!text.is_empty()).then(|| {
        painter.layout_no_wrap(
            text.to_owned(),
            FontId::proportional(14.0),
            Color32::PLACEHOLDER,
        )
    });
    let icon_galley =
        glyph.map(|g| painter.layout_no_wrap(g.to_string(), icon_font(14.0), Color32::PLACEHOLDER));
    let pad = if galley.is_some() { size::M + 2.0 } else { 9.0 };
    let gap = if galley.is_some() && icon_galley.is_some() {
        size::S
    } else {
        0.0
    };
    let width = pad * 2.0
        + gap
        + galley.as_ref().map_or(0.0, |g| g.size().x)
        + icon_galley.as_ref().map_or(0.0, |g| g.size().x);
    let (rect, response) = ui.allocate_exact_size(
        vec2(width.max(size::CONTROL_HEIGHT), size::CONTROL_HEIGHT),
        Sense::click(),
    );
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, text));
    if ui.is_rect_visible(rect) {
        let hover =
            ui.ctx()
                .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.1);
        let pressed = response.is_pointer_button_down_on();
        let (rest, hovered, down, fg, stroke) = match kind {
            Kind::Accent => (
                p.accent,
                p.accent_hover,
                p.accent_pressed,
                p.on_accent,
                Color32::TRANSPARENT,
            ),
            Kind::Standard => (
                p.control,
                p.control_hover,
                p.control_pressed,
                p.text,
                p.stroke,
            ),
            Kind::Subtle => (
                Color32::TRANSPARENT,
                p.subtle_hover,
                p.subtle_pressed,
                p.text,
                Color32::TRANSPARENT,
            ),
            Kind::Danger => (
                p.critical,
                p.critical_hover,
                p.critical_hover,
                p.on_accent_for_critical(),
                Color32::TRANSPARENT,
            ),
        };
        let fill = if pressed {
            down
        } else {
            mix(rest, hovered, hover)
        };
        let fg = if pressed && kind != Kind::Accent && kind != Kind::Danger {
            p.text_secondary
        } else {
            fg
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(size::RADIUS_CONTROL),
            fill,
            Stroke::new(1.0_f32, stroke),
            StrokeKind::Inside,
        );
        if kind == Kind::Standard && !p.dark {
            painter.hline(
                rect.x_range().shrink(3.0),
                rect.bottom() - 0.5,
                Stroke::new(1.0_f32, p.stroke_strong),
            );
        }
        let mut x = rect.left() + pad;
        if let Some(g) = icon_galley {
            let y = rect.center().y - g.size().y / 2.0;
            let w = g.size().x;
            painter.galley(pos2(x, y), g, fg);
            x += w + gap;
        }
        if let Some(g) = galley {
            let y = rect.center().y - g.size().y / 2.0;
            painter.galley(pos2(x, y), g, fg);
        }
    }
    response
}

impl Palette {
    fn on_accent_for_critical(&self) -> Color32 {
        if self.dark {
            Color32::BLACK
        } else {
            Color32::WHITE
        }
    }
}

/// Square subtle icon button with a tooltip.
pub fn icon_button(ui: &mut Ui, glyph: char, tooltip: &str) -> Response {
    button(ui, Kind::Subtle, Some(glyph), "").on_hover_text(tooltip)
}

/// Labelled single-line field with a Fluent focus underline.
pub fn text_field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    password: bool,
) -> Response {
    let p = palette(ui.ctx());
    let label = ui.label(RichText::new(label).size(13.0).color(p.text));
    ui.add_space(-size::XS);
    let response = edit(ui, value, hint, password, f32::INFINITY).labelled_by(label.id);
    ui.add_space(size::XS);
    response
}

fn edit(ui: &mut Ui, value: &mut String, hint: &str, password: bool, width: f32) -> Response {
    let p = palette(ui.ctx());
    let response = ui.add(
        TextEdit::singleline(value)
            .hint_text(RichText::new(hint).color(p.text_disabled))
            .password(password)
            .desired_width(width)
            .min_size(vec2(0.0, size::CONTROL_HEIGHT))
            .margin(Margin::symmetric(10, 7))
            .vertical_align(egui::Align::Center),
    );
    let focus =
        ui.ctx()
            .animate_bool_with_time(response.id.with("focus"), response.has_focus(), 0.15);
    let rect = response.rect;
    let bottom = rect.bottom() - 1.0;
    let thickness = 1.0 + focus;
    let half = rect.width() / 2.0 - size::RADIUS_CONTROL as f32;
    let color = mix(p.stroke_strong, p.accent, focus);
    ui.painter().line_segment(
        [
            pos2(rect.center().x - half, bottom - thickness / 2.0 + 0.5),
            pos2(rect.center().x + half, bottom - thickness / 2.0 + 0.5),
        ],
        Stroke::new(thickness, color),
    );
    response
}

/// Field followed by a folder picker button on the same row.
pub fn folder_field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    pick: impl FnOnce() -> Option<String>,
) {
    let p = palette(ui.ctx());
    let title = (!label.is_empty()).then(|| {
        let title = ui.label(RichText::new(label).size(13.0).color(p.text));
        ui.add_space(-size::XS);
        title.id
    });
    right_row(ui, size::CONTROL_HEIGHT, |ui| {
        if button(
            ui,
            Kind::Standard,
            Some(icon::FOLDER_OPEN),
            tr!("Parcourir", "Browse"),
        )
        .on_hover_text(tr!("Choisir un dossier", "Choose a folder"))
        .clicked()
            && let Some(path) = pick()
        {
            *value = path;
        }
        let width = ui.available_width();
        let field = edit(ui, value, hint, false, width);
        if let Some(title) = title {
            field.labelled_by(title);
        }
    });
    ui.add_space(size::XS);
}

/// Row laid out from the right edge, limited to `height` so it does not
/// stretch over the remaining vertical space.
pub fn right_row<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), height),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    )
    .inner
}

#[derive(Clone, Copy, PartialEq)]
pub enum Severity {
    Info,
    Success,
    Warning,
    Error,
}

impl Severity {
    fn colors(self, p: &Palette) -> (Color32, Color32, char) {
        match self {
            Self::Info => (p.accent, p.accent_soft, icon::INFO),
            Self::Success => (p.success, p.success_soft, icon::SUCCESS),
            Self::Warning => (p.caution, p.caution_soft, icon::WARNING),
            Self::Error => (p.critical, p.critical_soft, icon::ERROR),
        }
    }
}

/// Inline message bar (WinUI InfoBar).
pub fn info_bar(ui: &mut Ui, severity: Severity, title: &str, body: &str) {
    let p = palette(ui.ctx());
    let (color, soft, glyph) = severity.colors(p);
    Frame::new()
        .fill(soft)
        .stroke(Stroke::new(1.0_f32, p.stroke))
        .corner_radius(CornerRadius::same(size::RADIUS_CONTROL))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.label(RichText::new(glyph).font(icon_font(16.0)).color(color));
                ui.add_space(size::XS);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if !title.is_empty() {
                        ui.label(RichText::new(title).font(semibold(14.0)).color(p.text));
                    }
                    if !body.is_empty() {
                        ui.add(egui::Label::new(RichText::new(body).color(p.text)).wrap());
                    }
                });
            });
        });
}

/// Small rounded label.
pub fn pill(ui: &mut Ui, text: &str, fg: Color32, fill: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), fg);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(16.0, 6.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(255), fill);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
    response
}

fn arc_points(center: Pos2, radius: f32, start: f32, sweep: f32) -> Vec<Pos2> {
    let steps = ((sweep.abs() / TAU) * 120.0).ceil().max(2.0) as usize;
    (0..=steps)
        .map(|i| {
            let a = start + sweep * i as f32 / steps as f32;
            center + radius * vec2(a.cos(), a.sin())
        })
        .collect()
}

/// Circular progress; `None` draws an indeterminate spinning arc.
pub fn progress_ring(
    ui: &mut Ui,
    fraction: Option<f32>,
    diameter: f32,
    color: Color32,
    center: &str,
    sub: &str,
) {
    let p = palette(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let width = (diameter / 14.0).max(5.0);
    let c = rect.center();
    let r = diameter / 2.0 - width;
    painter.circle_stroke(c, r, Stroke::new(width, p.track));
    let time = ui.input(|i| i.time) as f32;
    let (start, sweep) = match fraction {
        Some(f) => (-PI / 2.0, f.clamp(0.0, 1.0) * TAU),
        None => {
            animate(ui);
            let phase = time * 1.6;
            (
                (time * 4.0) % TAU,
                (0.15 + 0.35 * (0.5 + 0.5 * phase.sin())) * TAU,
            )
        }
    };
    if sweep > 0.002 {
        let points = arc_points(c, r, start, sweep);
        let first = points[0];
        let last = *points.last().unwrap();
        painter.add(Shape::line(points, Stroke::new(width, color)));
        painter.circle_filled(first, width / 2.0, color);
        painter.circle_filled(last, width / 2.0, color);
    }
    painter.text(
        c - vec2(0.0, if sub.is_empty() { 0.0 } else { 9.0 }),
        Align2::CENTER_CENTER,
        center,
        semibold(diameter / 5.5),
        p.text,
    );
    if !sub.is_empty() {
        painter.text(
            c + vec2(0.0, diameter / 8.0),
            Align2::CENTER_CENTER,
            sub,
            FontId::proportional(12.0),
            p.text_secondary,
        );
    }
}

/// Metric tile: icon and label, prominent value, detail line.
pub fn stat_tile(ui: &mut Ui, glyph: char, label: &str, value: &str, detail: &str) {
    let p = palette(ui.ctx());
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.stroke))
        .corner_radius(CornerRadius::same(size::RADIUS_CARD))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(72.0);
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(glyph).font(icon_font(13.0)).color(p.accent));
                ui.label(RichText::new(label).size(12.0).color(p.text_secondary));
            });
            ui.label(RichText::new(value).font(semibold(20.0)).color(p.text));
            if !detail.is_empty() {
                ui.label(RichText::new(detail).size(11.5).color(p.text_secondary));
            }
        });
}

/// Area chart of recent samples, newest on the right.
pub fn sparkline(ui: &mut Ui, samples: &[f32], capacity: usize, height: f32, color: Color32) {
    let p = palette(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    for i in 0..=3 {
        let y = rect.top() + rect.height() * i as f32 / 3.0;
        painter.hline(
            rect.x_range(),
            y,
            Stroke::new(1.0_f32, mix(p.stroke, p.card, 0.4)),
        );
    }
    if samples.len() < 2 {
        return;
    }
    let max = samples.iter().copied().fold(0.0_f32, f32::max).max(0.001) * 1.15;
    let step = rect.width() / (capacity.max(2) - 1) as f32;
    let points: Vec<Pos2> = samples
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.right() - (samples.len() - 1 - i) as f32 * step;
            pos2(x, rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height())
        })
        .collect();
    let mut mesh = Mesh::default();
    let top = color.gamma_multiply(if p.dark { 0.35 } else { 0.22 });
    let bottom = color.gamma_multiply(0.0);
    for pair in points.windows(2) {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(pair[0], top);
        mesh.colored_vertex(pair[1], top);
        mesh.colored_vertex(pos2(pair[1].x, rect.bottom()), bottom);
        mesh.colored_vertex(pos2(pair[0].x, rect.bottom()), bottom);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    painter.add(Shape::mesh(mesh));
    let last = *points.last().unwrap();
    painter.add(Shape::line(points, Stroke::new(2.0_f32, color)));
    painter.circle_filled(last, 3.5, color);
    painter.circle_stroke(last, 3.5, Stroke::new(1.5_f32, p.card));
}

#[derive(Clone, Copy, PartialEq)]
pub enum StepState {
    Running,
    Paused,
    Done,
    Failed,
}

/// Horizontal step indicator; the current step pulses while running.
pub fn stepper(ui: &mut Ui, labels: &[&str], current: usize, state: StepState) {
    let p = palette(ui.ctx());
    let height = 58.0;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    if !ui.is_rect_visible(rect) || labels.is_empty() {
        return;
    }
    let n = labels.len();
    let target = if state == StepState::Done {
        n as f32
    } else {
        current as f32
    };
    let progress = ui
        .ctx()
        .animate_value_with_time(response.id.with("progress"), target, 0.45);
    if (progress - target).abs() > 0.001 || state == StepState::Running {
        animate(ui);
    }
    let segment = rect.width() / n as f32;
    let y = rect.top() + 14.0;
    let radius = 11.0;
    let center = |i: usize| pos2(rect.left() + segment * (i as f32 + 0.5), y);
    let painter = ui.painter();
    for i in 0..n.saturating_sub(1) {
        let a = center(i) + vec2(radius + 4.0, 0.0);
        let b = center(i + 1) - vec2(radius + 4.0, 0.0);
        painter.line_segment([a, b], Stroke::new(2.0_f32, p.track));
        let t = ease_out((progress - i as f32 - 0.5).clamp(0.0, 1.0));
        if t > 0.0 {
            painter.line_segment([a, a + (b - a) * t], Stroke::new(2.0_f32, p.accent));
        }
    }
    let time = ui.input(|i| i.time) as f32;
    for (i, label) in labels.iter().enumerate() {
        let c = center(i);
        let done = progress >= i as f32 + 0.999;
        let active = i == current && !matches!(state, StepState::Done);
        if active && state == StepState::Failed {
            painter.circle_filled(c, radius, p.critical);
            painter.text(
                c,
                Align2::CENTER_CENTER,
                icon::CANCEL,
                icon_font(10.0),
                p.on_accent_for_critical(),
            );
        } else if done {
            let pop = ui
                .ctx()
                .animate_bool_with_time(response.id.with(("done", i)), true, 0.25);
            painter.circle_filled(c, radius * (0.6 + 0.4 * ease_out(pop)), p.accent);
            painter.text(
                c,
                Align2::CENTER_CENTER,
                icon::CHECK,
                icon_font(11.0),
                p.on_accent,
            );
        } else if active {
            let pulse = if state == StepState::Running {
                0.5 + 0.5 * (time * 3.5).sin()
            } else {
                0.0
            };
            painter.circle_filled(
                c,
                radius + 3.0 + 3.0 * pulse,
                p.accent.gamma_multiply(0.18 * (1.0 - pulse) + 0.06),
            );
            painter.circle_filled(c, radius, p.card);
            painter.circle_stroke(c, radius - 1.0, Stroke::new(2.0_f32, p.accent));
            if state == StepState::Paused {
                painter.text(
                    c,
                    Align2::CENTER_CENTER,
                    icon::PAUSE,
                    icon_font(9.0),
                    p.accent,
                );
            } else {
                painter.circle_filled(c, 4.0, p.accent);
            }
        } else {
            painter.circle_filled(c, radius, p.card);
            painter.circle_stroke(c, radius - 0.5, Stroke::new(1.0_f32, p.stroke_strong));
            painter.text(
                c,
                Align2::CENTER_CENTER,
                (i + 1).to_string(),
                FontId::proportional(11.0),
                p.text_secondary,
            );
        }
        let font = if active {
            semibold(12.5)
        } else {
            FontId::proportional(12.5)
        };
        let color = if active || done {
            p.text
        } else {
            p.text_secondary
        };
        painter.text(
            pos2(c.x, y + radius + 10.0),
            Align2::CENTER_TOP,
            *label,
            font,
            color,
        );
    }
}

/// Sidebar navigation entry. Returns the response so the caller can place the selection pill.
pub fn nav_item(
    ui: &mut Ui,
    glyph: char,
    label: &str,
    selected: bool,
    badge: Option<f32>,
) -> Response {
    let p = palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label));
    if ui.is_rect_visible(rect) {
        let hover =
            ui.ctx()
                .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.1);
        let fill = if selected {
            mix(p.subtle_hover, p.subtle_hover.gamma_multiply(1.6), hover)
        } else {
            mix(Color32::TRANSPARENT, p.subtle_hover, hover)
        };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(size::RADIUS_CONTROL), fill);
        let color = if selected {
            p.text
        } else {
            mix(p.text_secondary, p.text, hover)
        };
        painter.text(
            pos2(rect.left() + 18.0, rect.center().y),
            Align2::LEFT_CENTER,
            glyph,
            icon_font(16.0),
            if selected { p.accent } else { color },
        );
        painter.text(
            pos2(rect.left() + 46.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            if selected {
                semibold(14.0)
            } else {
                FontId::proportional(14.0)
            },
            color,
        );
        if let Some(fraction) = badge {
            let time = ui.input(|i| i.time) as f32;
            let c = pos2(rect.right() - 18.0, rect.center().y);
            let pulse = 0.5 + 0.5 * (time * 3.0).sin();
            painter.circle_filled(
                c,
                4.0 + 4.0 * pulse,
                p.accent.gamma_multiply(0.25 * (1.0 - pulse)),
            );
            painter.circle_filled(c, 4.0, p.accent);
            if fraction > 0.0 {
                painter.text(
                    c - vec2(10.0, 0.0),
                    Align2::RIGHT_CENTER,
                    format!("{:.0} %", fraction * 100.0),
                    FontId::proportional(11.0),
                    p.text_secondary,
                );
            }
            animate(ui);
        }
    }
    response
}

/// Animated selection indicator on the left edge of the selected navigation item.
pub fn nav_pill(ui: &Ui, target: Rect) {
    let p = palette(ui.ctx());
    let id = egui::Id::new("nav-pill");
    let y = ui
        .ctx()
        .animate_value_with_time(id, target.center().y, 0.22);
    let distance = (target.center().y - y).abs();
    let height = 16.0 + distance.min(28.0);
    if distance > 0.5 {
        animate(ui);
    }
    let rect = Rect::from_center_size(pos2(target.left() + 2.5, y), vec2(3.0, height));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(2), p.accent);
}

/// Toast notifications in the bottom-right corner.
#[derive(Default)]
pub struct Toasts {
    items: Vec<(Severity, String, Instant)>,
}

impl Toasts {
    const LIFETIME: f32 = 4.5;

    pub fn push(&mut self, severity: Severity, text: impl Into<String>) {
        self.items.push((severity, text.into(), Instant::now()));
        if self.items.len() > 4 {
            self.items.remove(0);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.items
            .retain(|(_, _, at)| now.duration_since(*at).as_secs_f32() < Self::LIFETIME);
        if self.items.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(16));
        let p = palette(ctx);
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-size::L, -size::L))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(380.0);
                for (severity, text, at) in &self.items {
                    let age = now.duration_since(*at).as_secs_f32();
                    let fade_in = ease_out(age / 0.25);
                    let fade_out = ((Self::LIFETIME - age) / 0.4).clamp(0.0, 1.0);
                    let (color, _, glyph) = severity.colors(p);
                    ui.scope(|ui| {
                        ui.set_opacity(fade_in.min(fade_out));
                        ui.add_space((1.0 - fade_in) * 12.0);
                        Frame::new()
                            .fill(p.card)
                            .stroke(Stroke::new(1.0_f32, p.stroke))
                            .corner_radius(CornerRadius::same(size::RADIUS_CARD))
                            .shadow(ctx.style().visuals.popup_shadow)
                            .inner_margin(Margin::symmetric(14, 12))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(glyph).font(icon_font(16.0)).color(color),
                                    );
                                    ui.add(
                                        egui::Label::new(RichText::new(text).color(p.text)).wrap(),
                                    );
                                });
                            });
                    });
                }
            });
    }
}

/// Fade and slide-in factor for content shown since `since`.
pub fn entrance(ui: &mut Ui, since: Instant) {
    let t = ease_out(since.elapsed().as_secs_f32() / 0.22);
    if t < 1.0 {
        animate(ui);
    }
    ui.set_opacity(t);
    ui.add_space((1.0 - t) * 14.0);
}
