//! Windows 11 inspired design system: colour tokens, typography, icons and egui style.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow,
    Stroke, TextStyle, Theme, Visuals, style::WidgetVisuals,
};
use serde::{Deserialize, Serialize};

/// Theme preference stored with the user settings.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => tr!("Thème : Windows", "Theme: Windows"),
            Self::Light => tr!("Thème : clair", "Theme: light"),
            Self::Dark => tr!("Thème : sombre", "Theme: dark"),
        }
    }

    pub fn icon(self) -> char {
        match self {
            Self::System => icon::THEME,
            Self::Light => icon::SUN,
            Self::Dark => icon::MOON,
        }
    }

    pub fn apply(self, ctx: &egui::Context) {
        ctx.set_theme(match self {
            Self::System => egui::ThemePreference::System,
            Self::Light => egui::ThemePreference::Light,
            Self::Dark => egui::ThemePreference::Dark,
        });
    }
}

/// Semantic colour tokens (Fluent / WinUI 3 values).
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub background: Color32,
    pub sidebar: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub control: Color32,
    pub control_hover: Color32,
    pub control_pressed: Color32,
    pub input: Color32,
    pub stroke: Color32,
    pub stroke_strong: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub text_disabled: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_pressed: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub caution: Color32,
    pub caution_soft: Color32,
    pub critical: Color32,
    pub critical_soft: Color32,
    pub critical_hover: Color32,
    pub subtle_hover: Color32,
    pub subtle_pressed: Color32,
    pub track: Color32,
}

const fn rgb(value: u32) -> Color32 {
    Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

pub const LIGHT: Palette = Palette {
    dark: false,
    background: rgb(0xF3F3F3),
    sidebar: rgb(0xEBEBEB),
    card: rgb(0xFBFBFB),
    card_hover: rgb(0xF6F6F6),
    control: rgb(0xFDFDFD),
    control_hover: rgb(0xF6F6F6),
    control_pressed: rgb(0xF0F0F0),
    input: rgb(0xFFFFFF),
    stroke: rgb(0xE3E3E3),
    stroke_strong: rgb(0xC8C8C8),
    text: rgb(0x1B1B1B),
    text_secondary: rgb(0x5F5F5F),
    text_disabled: rgb(0xA0A0A0),
    accent: rgb(0x005FB8),
    accent_hover: rgb(0x1A6FC0),
    accent_pressed: rgb(0x3380C8),
    accent_soft: Color32::from_rgba_premultiplied(0, 24, 46, 25),
    on_accent: rgb(0xFFFFFF),
    success: rgb(0x0F7B0F),
    success_soft: rgb(0xDFF6DD),
    caution: rgb(0x9D5D00),
    caution_soft: rgb(0xFFF4CE),
    critical: rgb(0xC42B1C),
    critical_soft: rgb(0xFDE7E9),
    critical_hover: rgb(0xB12617),
    subtle_hover: Color32::from_rgba_premultiplied(0, 0, 0, 10),
    subtle_pressed: Color32::from_rgba_premultiplied(0, 0, 0, 6),
    track: rgb(0xE0E0E0),
};

pub const DARK: Palette = Palette {
    dark: true,
    background: rgb(0x202020),
    sidebar: rgb(0x1C1C1C),
    card: rgb(0x2B2B2B),
    card_hover: rgb(0x323232),
    control: rgb(0x2D2D2D),
    control_hover: rgb(0x323232),
    control_pressed: rgb(0x272727),
    input: rgb(0x1F1F1F),
    stroke: rgb(0x383838),
    stroke_strong: rgb(0x4A4A4A),
    text: rgb(0xFFFFFF),
    text_secondary: rgb(0xC5C5C5),
    text_disabled: rgb(0x787878),
    accent: rgb(0x60CDFF),
    accent_hover: rgb(0x5AB9E6),
    accent_pressed: rgb(0x52A5CC),
    accent_soft: Color32::from_rgba_premultiplied(19, 41, 51, 51),
    on_accent: rgb(0x000000),
    success: rgb(0x6CCB5F),
    success_soft: rgb(0x393D1B),
    caution: rgb(0xFCE100),
    caution_soft: rgb(0x433519),
    critical: rgb(0xFF99A4),
    critical_soft: rgb(0x442726),
    critical_hover: rgb(0xFFB3BB),
    subtle_hover: Color32::from_rgba_premultiplied(15, 15, 15, 15),
    subtle_pressed: Color32::from_rgba_premultiplied(10, 10, 10, 10),
    track: rgb(0x3C3C3C),
};

pub fn palette(ctx: &egui::Context) -> &'static Palette {
    match ctx.theme() {
        Theme::Dark => &DARK,
        Theme::Light => &LIGHT,
    }
}

/// Spacing scale and radii.
pub mod size {
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
    pub const RADIUS_CONTROL: u8 = 4;
    pub const RADIUS_CARD: u8 = 8;
    pub const CONTROL_HEIGHT: f32 = 32.0;
}

/// Segoe Fluent Icons / Segoe MDL2 Assets code points.
pub mod icon {
    pub const UPLOAD: char = '\u{E898}';
    pub const DOWNLOAD: char = '\u{E896}';
    pub const SYNC: char = '\u{E895}';
    pub const CLOUD: char = '\u{E753}';
    pub const FOLDER: char = '\u{E8B7}';
    pub const FOLDER_OPEN: char = '\u{E838}';
    pub const ADD: char = '\u{E710}';
    pub const EDIT: char = '\u{E70F}';
    pub const DELETE: char = '\u{E74D}';
    pub const SAVE: char = '\u{E74E}';
    pub const COPY: char = '\u{E8C8}';
    pub const LINK: char = '\u{E71B}';
    pub const PAUSE: char = '\u{E769}';
    pub const PLAY: char = '\u{E768}';
    pub const CANCEL: char = '\u{E711}';
    pub const CHECK: char = '\u{E73E}';
    pub const SUCCESS: char = '\u{E930}';
    pub const ERROR: char = '\u{EA39}';
    pub const WARNING: char = '\u{E7BA}';
    pub const INFO: char = '\u{E946}';
    pub const SERVER: char = '\u{E968}';
    pub const SPEED: char = '\u{EC4A}';
    pub const CLOCK: char = '\u{E917}';
    pub const COMPRESS: char = '\u{E73F}';
    pub const THEME: char = '\u{E790}';
    pub const SUN: char = '\u{E706}';
    pub const MOON: char = '\u{E708}';
    pub const LANGUAGE: char = '\u{F2B7}';
    pub const LOCK: char = '\u{E72E}';
    pub const PACKAGE: char = '\u{E7B8}';
}

pub const ICON_FAMILY: &str = "icons";
pub const SEMIBOLD_FAMILY: &str = "semibold";

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICON_FAMILY.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD_FAMILY.into()))
}

/// Loads Segoe UI and the Windows icon font from the system, keeping egui's
/// embedded fonts as fallback. Nothing is bundled in the binary.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let windows = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let load = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| std::fs::read(windows.join(name)).ok())
            .map(|bytes| Arc::new(FontData::from_owned(bytes)))
    };
    let fallbacks = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut regular = Vec::new();
    if let Some(data) = load(&["segoeui.ttf"]) {
        fonts.font_data.insert("segoe".into(), data);
        regular.push("segoe".to_owned());
    }
    let mut semibold = Vec::new();
    if let Some(data) = load(&["seguisb.ttf", "segoeuib.ttf"]) {
        fonts.font_data.insert("segoe-semibold".into(), data);
        semibold.push("segoe-semibold".to_owned());
    }
    let mut icons = Vec::new();
    if let Some(data) = load(&["SegoeIcons.ttf", "segmdl2.ttf"]) {
        fonts.font_data.insert("segoe-icons".into(), data);
        icons.push("segoe-icons".to_owned());
    }
    if let Some(data) = load(&["seguisym.ttf"]) {
        fonts.font_data.insert("segoe-symbol".into(), data);
    }
    let symbol = fonts
        .font_data
        .contains_key("segoe-symbol")
        .then(|| "segoe-symbol".to_owned());
    let chain = |first: Vec<String>| -> Vec<String> {
        first
            .into_iter()
            .chain(regular.iter().cloned())
            .chain(symbol.iter().cloned())
            .chain(fallbacks.iter().cloned())
            .collect()
    };
    fonts
        .families
        .insert(FontFamily::Proportional, chain(Vec::new()));
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD_FAMILY.into()), chain(semibold));
    fonts
        .families
        .insert(FontFamily::Name(ICON_FAMILY.into()), chain(icons));
    ctx.set_fonts(fonts);
}

fn widget(fill: Color32, stroke: Color32, text: Color32, radius: u8) -> WidgetVisuals {
    WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(1.0_f32, stroke),
        corner_radius: CornerRadius::same(radius),
        fg_stroke: Stroke::new(1.0_f32, text),
        expansion: 0.0,
    }
}

fn visuals(p: &Palette) -> Visuals {
    let mut v = if p.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let r = size::RADIUS_CONTROL;
    v.override_text_color = None;
    v.panel_fill = p.background;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0_f32, p.stroke);
    v.window_corner_radius = CornerRadius::same(size::RADIUS_CARD);
    v.menu_corner_radius = CornerRadius::same(size::RADIUS_CARD);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 32,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 110 } else { 45 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 90 } else { 30 }),
    };
    v.extreme_bg_color = p.input;
    v.faint_bg_color = p.card_hover;
    v.code_bg_color = p.control;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.caution;
    v.error_fg_color = p.critical;
    v.selection.bg_fill = if p.dark {
        Color32::from_rgb(0x1F, 0x5F, 0x80)
    } else {
        Color32::from_rgb(0xBF, 0xDB, 0xF2)
    };
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.text_cursor.stroke = Stroke::new(1.5_f32, p.accent);
    v.widgets.noninteractive = widget(p.card, p.stroke, p.text, r);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.inactive = widget(p.control, p.stroke, p.text, r);
    v.widgets.hovered = widget(p.control_hover, p.stroke_strong, p.text, r);
    v.widgets.active = widget(p.control_pressed, p.stroke, p.text_secondary, r);
    v.widgets.open = widget(p.control_pressed, p.stroke_strong, p.text, r);
    v.slider_trailing_fill = true;
    v.striped = false;
    v.indent_has_left_vline = false;
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
    v
}

pub fn install(ctx: &egui::Context, choice: ThemeChoice) {
    install_fonts(ctx);
    for (theme, palette) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals(palette);
            style.text_styles = [
                (TextStyle::Small, FontId::proportional(11.0)),
                (TextStyle::Body, FontId::proportional(14.0)),
                (TextStyle::Button, FontId::proportional(14.0)),
                (TextStyle::Monospace, FontId::monospace(13.0)),
                (TextStyle::Heading, semibold(28.0)),
            ]
            .into();
            let spacing = &mut style.spacing;
            spacing.item_spacing = egui::vec2(size::S, size::S);
            spacing.button_padding = egui::vec2(size::M, 6.0);
            spacing.interact_size.y = size::CONTROL_HEIGHT;
            spacing.combo_height = 320.0;
            spacing.menu_margin = Margin::same(6);
            spacing.window_margin = Margin::same(size::XL as i8);
            spacing.scroll = egui::style::ScrollStyle::thin();
            style.animation_time = 0.12;
        });
    }
    choice.apply(ctx);
}

/// Mixes two colours, `t` from 0 (a) to 1 (b).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

/// Cubic ease-out.
pub fn ease_out(t: f32) -> f32 {
    let t = 1.0 - t.clamp(0.0, 1.0);
    1.0 - t * t * t
}
