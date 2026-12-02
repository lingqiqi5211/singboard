//! Persisted desktop UI preferences (`%APPDATA%\singboard\desktop.json`).

use std::path::PathBuf;

use gpui::{App, AppContext, Context, Entity, Global};
use serde::{Deserialize, Serialize};

use crate::{
    theme::{Accent, Preset},
    wallpaper::Builtin,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub preset: Preset,
    pub accent: Accent,
    /// Switch to `Light` while the system is light, keep `preset` otherwise.
    pub follow_system: bool,
    /// UI zoom in percent; 0 = follow system.
    pub zoom: u32,
    pub wallpaper_on: bool,
    pub wallpaper: Builtin,
    /// Custom picture; when set and `wallpaper_custom` is true it wins over `wallpaper`.
    pub wallpaper_path: Option<PathBuf>,
    pub wallpaper_custom: bool,
    pub wallpaper_blur: u32,
    pub wallpaper_mask: u32,
    pub mica: bool,
    pub mica_tint: u32,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            preset: Preset::Dark,
            accent: Accent::Default,
            follow_system: true,
            zoom: 0,
            wallpaper_on: false,
            wallpaper: Builtin::Dusk,
            wallpaper_path: None,
            wallpaper_custom: false,
            wallpaper_blur: 16,
            wallpaper_mask: 70,
            mica: false,
            mica_tint: 60,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub maximized: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub appearance: Appearance,
    pub window: WindowState,
    /// Free-form per-page UI state (sort orders, filters, collapsed groups...).
    pub ui: serde_json::Map<String, serde_json::Value>,
}

pub fn data_dir() -> PathBuf {
    desktop_core::CoreContext::default_data_dir().unwrap_or_else(|_| {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("singboard")
    })
}

fn prefs_path() -> PathBuf {
    data_dir().join("desktop.json")
}

impl Prefs {
    pub fn load() -> Self {
        std::fs::read(prefs_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        crate::persistence::save(prefs_path(), self);
    }

    pub fn ui_get<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Option<T> {
        self.ui.get(key).and_then(|v| serde_json::from_value(v.clone()).ok())
    }
}

/// App-wide handle to the preferences entity.
pub struct PrefsStore(pub Entity<Prefs>);
impl Global for PrefsStore {}

pub fn init(cx: &mut App) -> Entity<Prefs> {
    let entity = cx.new(|_| Prefs::load());
    cx.set_global(PrefsStore(entity.clone()));
    entity
}

pub fn prefs(cx: &App) -> Entity<Prefs> {
    cx.global::<PrefsStore>().0.clone()
}

/// Mutate preferences, persist them and notify observers.
pub fn update(cx: &mut App, f: impl FnOnce(&mut Prefs)) {
    let entity = prefs(cx);
    entity.update(cx, |p, cx: &mut Context<Prefs>| {
        f(p);
        p.save();
        cx.notify();
    });
}

/// Store a per-page UI value.
pub fn set_ui<T: Serialize>(cx: &mut App, key: &str, value: T) {
    if let Ok(v) = serde_json::to_value(value) {
        let key = key.to_string();
        update(cx, move |p| {
            p.ui.insert(key, v);
        });
    }
}
