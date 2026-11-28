//! Design tokens from the approved prototype: five presets plus optional accent override.

use gpui::{App, Global, Hsla, Rgba, rgb, rgba};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    #[default]
    Dark,
    Midnight,
    Forest,
    Light,
    Warm,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Preset::Dark,
        Preset::Midnight,
        Preset::Forest,
        Preset::Light,
        Preset::Warm,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Dark => "石墨",
            Preset::Midnight => "午夜",
            Preset::Forest => "森林",
            Preset::Light => "浅色",
            Preset::Warm => "暖纸",
        }
    }

    pub fn is_light(self) -> bool {
        matches!(self, Preset::Light | Preset::Warm)
    }

    /// Preview swatch: bg, sidebar, block, accent, line.
    pub fn swatch(self) -> [u32; 5] {
        match self {
            Preset::Dark => [0x0E0F11, 0x141619, 0x1A1D21, 0x5B9BFF, 0x30353C],
            Preset::Midnight => [0x0B1020, 0x11182E, 0x172040, 0x8B98FF, 0x2E3A60],
            Preset::Forest => [0x0C1210, 0x121A17, 0x18221E, 0x4CC38A, 0x2D3D36],
            Preset::Light => [0xF4F5F7, 0xFFFFFF, 0xFFFFFF, 0x1F6FEB, 0xE2E5E9],
            Preset::Warm => [0xF5F1EA, 0xFFFDF9, 0xFFFDF9, 0xB8541C, 0xE3DACD],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    #[default]
    Default,
    Blue,
    Indigo,
    Teal,
    Green,
    Amber,
    Rose,
}

impl Accent {
    pub const ALL: [Accent; 7] = [
        Accent::Default,
        Accent::Blue,
        Accent::Indigo,
        Accent::Teal,
        Accent::Green,
        Accent::Amber,
        Accent::Rose,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Default => "跟随风格",
            Accent::Blue => "蓝",
            Accent::Indigo => "靛紫",
            Accent::Teal => "青",
            Accent::Green => "绿",
            Accent::Amber => "琥珀",
            Accent::Rose => "玫红",
        }
    }

    /// (dark variant, light variant)
    pub fn colors(self) -> Option<(u32, u32)> {
        match self {
            Accent::Default => None,
            Accent::Blue => Some((0x5B9BFF, 0x1F6FEB)),
            Accent::Indigo => Some((0x8B98FF, 0x4F5BD5)),
            Accent::Teal => Some((0x3CC6C6, 0x0E8585)),
            Accent::Green => Some((0x4CC38A, 0x167A4A)),
            Accent::Amber => Some((0xF2A13B, 0xB35C00)),
            Accent::Rose => Some((0xF06A9A, 0xC2185B)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    pub light: bool,
    pub bg: Hsla,
    pub panel: Hsla,
    pub raised: Hsla,
    pub hover: Hsla,
    pub line: Hsla,
    pub line2: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub accent: Hsla,
    pub accent_ink: Hsla,
    pub accent_weak: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub err: Hsla,
    pub down: Hsla,
    pub up: Hsla,
}

impl Global for Tokens {}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla { a, ..color }
}

pub fn hex_alpha(hex: u32, a: f32) -> Hsla {
    let mut rgba: Rgba = rgb(hex);
    rgba.a = a;
    rgba.into()
}

impl Tokens {
    pub fn build(preset: Preset, accent: Accent) -> Self {
        let dark = Tokens {
            light: false,
            bg: c(0x0E0F11),
            panel: c(0x141619),
            raised: c(0x1A1D21),
            hover: c(0x21252A),
            line: c(0x24282E),
            line2: c(0x30353C),
            text: c(0xE7E9EC),
            muted: c(0xA0A8B3),
            faint: c(0x7D8590),
            accent: c(0x5B9BFF),
            accent_ink: c(0x0B1220),
            accent_weak: hex_alpha(0x5B9BFF, 0.14),
            ok: c(0x56D08F),
            warn: c(0xF2A13B),
            err: c(0xFF7A7A),
            down: c(0x5B9BFF),
            up: c(0xF2A13B),
        };
        let light = Tokens {
            light: true,
            bg: c(0xF4F5F7),
            panel: c(0xFFFFFF),
            raised: c(0xF3F4F6),
            hover: c(0xE9ECEF),
            line: c(0xE2E5E9),
            line2: c(0xCFD4DA),
            text: c(0x15171A),
            muted: c(0x535B66),
            faint: c(0x666E79),
            accent: c(0x1F6FEB),
            accent_ink: c(0xFFFFFF),
            accent_weak: hex_alpha(0x1F6FEB, 0.10),
            ok: c(0x167A4A),
            warn: c(0xA35400),
            err: c(0xC42B2B),
            down: c(0x1F6FEB),
            up: c(0xB35C00),
        };
        let mut t = match preset {
            Preset::Dark => dark,
            Preset::Light => light,
            Preset::Midnight => Tokens {
                bg: c(0x0B1020),
                panel: c(0x11182E),
                raised: c(0x172040),
                hover: c(0x1E2950),
                line: c(0x222C4A),
                line2: c(0x2E3A60),
                text: c(0xE6EAF5),
                muted: c(0x9BA6C4),
                faint: c(0x7A85A6),
                accent: c(0x8B98FF),
                accent_ink: c(0x0B1020),
                accent_weak: hex_alpha(0x8B98FF, 0.16),
                down: c(0x8B98FF),
                ..dark
            },
            Preset::Forest => Tokens {
                bg: c(0x0C1210),
                panel: c(0x121A17),
                raised: c(0x18221E),
                hover: c(0x1F2B26),
                line: c(0x22302A),
                line2: c(0x2D3D36),
                text: c(0xE4ECE8),
                muted: c(0x9DB0A7),
                faint: c(0x7A8C84),
                accent: c(0x4CC38A),
                accent_ink: c(0x07140E),
                accent_weak: hex_alpha(0x4CC38A, 0.15),
                down: c(0x5BB8D6),
                ..dark
            },
            Preset::Warm => Tokens {
                bg: c(0xF5F1EA),
                panel: c(0xFFFDF9),
                raised: c(0xF0EAE1),
                hover: c(0xE8E0D4),
                line: c(0xE3DACD),
                line2: c(0xD2C7B8),
                text: c(0x2A241D),
                muted: c(0x5F5447),
                faint: c(0x776C5F),
                accent: c(0xB8541C),
                accent_ink: c(0xFFFFFF),
                accent_weak: hex_alpha(0xB8541C, 0.10),
                down: c(0x2F6DB5),
                up: c(0xB8541C),
                ..light
            },
        };
        if let Some((d, l)) = accent.colors() {
            let col = if t.light { l } else { d };
            t.accent = c(col);
            t.down = c(col);
            t.accent_weak = hex_alpha(col, if t.light { 0.10 } else { 0.15 });
            t.accent_ink = if t.light { c(0xFFFFFF) } else { c(0x0B1220) };
        }
        t
    }

    /// Latency colour: ok < 150ms, warn < 400ms, err otherwise / timeout.
    pub fn latency(&self, ms: Option<u32>) -> Hsla {
        match ms {
            Some(v) if v > 0 && v < 150 => self.ok,
            Some(v) if v > 0 && v < 400 => self.warn,
            Some(v) if v > 0 => self.err,
            _ => self.faint,
        }
    }
}

pub fn tokens(cx: &App) -> &Tokens {
    cx.global::<Tokens>()
}

/// Translucent variant used when a wallpaper / Mica sits behind the surface.
pub fn surface(color: Hsla, translucent: bool, alpha: f32) -> Hsla {
    if translucent { with_alpha(color, alpha) } else { color }
}

#[allow(dead_code)]
pub fn rgba_hex(v: u32) -> Hsla {
    rgba(v).into()
}

/// Push the tokens into gpui-component's theme so stock components match.
/// `see_through`: the window backdrop (Mica) must show through the root surface.
pub fn apply_component_theme(t: &Tokens, see_through: bool, cx: &mut App) {
    use gpui_kit::component::theme::{Theme, ThemeMode};
    let mode = if t.light { ThemeMode::Light } else { ThemeMode::Dark };
    if Theme::global(cx).mode != mode {
        Theme::change(mode, None, cx);
    }
    Theme::update(cx, |th| fill_component_theme(th, t, see_through));
}

fn fill_component_theme(th: &mut gpui_kit::component::theme::Theme, t: &Tokens, see_through: bool) {
    th.radius = gpui::px(10.);
    th.radius_lg = gpui::px(14.);
    th.font_size = gpui::px(14.);
    th.font_family = crate::ui::SANS.into();
    th.mono_font_family = crate::ui::MONO.into();
    let col = &mut th.colors;
    col.background = if see_through { gpui::transparent_black() } else { t.bg };
    col.foreground = t.text;
    col.border = t.line2;
    col.input = t.line2;
    col.ring = t.accent;
    col.caret = t.accent;
    col.selection = with_alpha(t.accent, 0.3);
    col.muted = t.raised;
    col.muted_foreground = t.muted;
    col.accent = t.hover;
    col.accent_foreground = t.text;
    col.primary = t.accent;
    col.primary_hover = with_alpha(t.accent, 0.9);
    col.primary_active = with_alpha(t.accent, 0.8);
    col.primary_foreground = t.accent_ink;
    col.secondary = t.raised;
    col.secondary_hover = t.hover;
    col.secondary_active = t.hover;
    col.secondary_foreground = t.text;
    col.popover = t.panel;
    col.popover_foreground = t.text;
    col.list = t.panel;
    col.list_hover = t.hover;
    col.list_active = t.accent_weak;
    col.list_active_border = t.accent_weak;
    col.list_even = t.panel;
    col.list_head = t.panel;
    col.table = t.panel;
    col.table_hover = t.hover;
    col.table_active = t.accent_weak;
    col.table_active_border = t.accent_weak;
    col.table_even = t.panel;
    col.table_head = t.panel;
    col.table_head_foreground = t.faint;
    col.table_row_border = t.line;
    col.switch = t.line2;
    col.switch_thumb = gpui::white();
    col.slider_bar = t.accent;
    col.slider_thumb = gpui::white();
    col.scrollbar = gpui::transparent_black();
    col.scrollbar_thumb = with_alpha(t.faint, 0.35);
    col.scrollbar_thumb_hover = with_alpha(t.faint, 0.6);
    col.tab_bar = t.raised;
    col.tab_bar_segmented = t.raised;
    col.tab = gpui::transparent_black();
    col.tab_active = t.panel;
    col.tab_active_foreground = t.text;
    col.tab_foreground = t.muted;
    col.danger = t.err;
    col.danger_foreground = gpui::white();
    col.success = t.ok;
    col.warning = t.warn;
    col.info = t.accent;
    col.link = t.accent;
    col.title_bar = gpui::transparent_black();
    col.title_bar_border = gpui::transparent_black();
    col.overlay = with_alpha(gpui::black(), 0.4);
    col.window_border = t.line;
    col.chart_1 = t.down;
    col.chart_2 = t.up;
    col.chart_grid = t.line;
    col.progress_bar = t.accent;
    col.skeleton = t.raised;
    col.drop_target = t.accent_weak;
    col.drag_border = t.accent;
    col.sidebar = t.panel;
    col.sidebar_foreground = t.text;
    col.sidebar_border = t.line;
    col.sidebar_accent = t.hover;
    col.sidebar_accent_foreground = t.text;
    col.sidebar_primary = t.accent;
    col.sidebar_primary_foreground = t.accent_ink;
    col.group_box = t.panel;
    col.group_box_foreground = t.text;
}
