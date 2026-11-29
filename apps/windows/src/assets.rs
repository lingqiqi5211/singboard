//! Asset source: the app's own icons first, then GPUI Kit's default component icons.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        &[$((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")) as &[u8])),*]
    };
}

static ICONS: &[(&str, &[u8])] = icons![
    "activity", "arrow-down", "arrow-right-left", "arrow-up", "check", "chevron-down",
    "chevron-right", "circle-alert", "circle-check", "circle-x", "clock-3", "command", "copy",
    "cpu", "download", "external-link", "eye", "eye-off", "file-code", "folder-open", "funnel",
    "gauge", "globe", "image", "info", "layers", "layout-dashboard", "list-filter", "lock",
    "minus", "monitor", "moon", "network", "panel-left-close", "panel-left-open", "pause", "pin", "pin-off", "play", "plus", "power",
    "redo-2", "refresh-cw", "rotate-ccw", "save", "scroll-text", "search", "server", "settings",
    "shield-check", "sliders-horizontal", "square", "sun", "trash", "triangle-alert", "undo-2",
    "upload", "wand-sparkles", "x", "zap",
];

/// Prototype fonts (SIL OFL 1.1, licences next to the files).
static FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
];

pub fn register_fonts(cx: &gpui::App) {
    let fonts = FONTS.iter().map(|f| Cow::Borrowed(*f)).collect();
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        eprintln!("failed to register bundled fonts: {e}");
    }
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, data)) = ICONS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*data)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect();
        out.extend(gpui_kit::assets::Assets.list(path)?);
        out.sort();
        out.dedup();
        Ok(out)
    }
}
