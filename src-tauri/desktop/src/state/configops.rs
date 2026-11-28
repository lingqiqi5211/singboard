//! Shared config-operation state (port of `stores/configOps.ts`): per-profile
//! busy markers, backup flags and the "restart to apply" banner.

use std::collections::{HashMap, HashSet};

use gpui::{App, AppContext, Context, Entity, Global};

use crate::backend;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Select,
    Update,
    AutoUpdate,
    Delete,
    Restore,
}

#[derive(Default)]
pub struct ConfigOps {
    pub running: HashMap<String, OpKind>,
    pub editing_profile_id: String,
    /// Non-empty → show the pending-restart banner with this message.
    pub pending_restart: String,
    pub backup_ids: HashSet<String>,
    pub loaded_hash: Option<String>,
}

impl ConfigOps {
    pub fn is_busy(&self, id: &str) -> bool {
        self.running.contains_key(id)
    }
}

pub struct ConfigOpsStore(pub Entity<ConfigOps>);
impl Global for ConfigOpsStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| ConfigOps::default());
    cx.set_global(ConfigOpsStore(e));
}

pub fn entity(cx: &App) -> Entity<ConfigOps> {
    cx.global::<ConfigOpsStore>().0.clone()
}

async fn running_config_hash() -> Option<String> {
    let p = backend::running_config_path().await.ok()?;
    backend::file_hash(p).await.ok()
}

/// After a successful start/restart: remember which running config is loaded.
pub fn record_loaded_config(cx: &mut App) {
    let e = entity(cx);
    cx.spawn(async move |cx| {
        let h = running_config_hash().await;
        let _ = e.update(cx, |o, cx: &mut Context<ConfigOps>| {
            o.loaded_hash = h;
            o.pending_restart.clear();
            cx.notify();
        });
    })
    .detach();
}

/// The running config was rewritten; show `msg` unless it matches what's loaded.
pub fn note_running_changed(cx: &mut App, msg: String) {
    if !super::service::entity(cx).read(cx).running() {
        return;
    }
    let e = entity(cx);
    cx.spawn(async move |cx| {
        let h = running_config_hash().await;
        let _ = e.update(cx, |o, cx: &mut Context<ConfigOps>| {
            if h.is_some() && h == o.loaded_hash {
                o.pending_restart.clear();
            } else {
                o.pending_restart = msg;
            }
            cx.notify();
        });
    })
    .detach();
}

pub fn note_applied(cx: &mut App, msg: String) {
    if !super::service::entity(cx).read(cx).running() {
        return;
    }
    entity(cx).update(cx, |o, cx| {
        o.pending_restart = msg;
        cx.notify();
    });
}

pub fn clear_pending(cx: &mut App) {
    entity(cx).update(cx, |o, cx| {
        o.pending_restart.clear();
        cx.notify();
    });
}

/// Called by the lifecycle when the core stops.
pub fn on_core_down(cx: &mut App) {
    entity(cx).update(cx, |o, cx| {
        o.pending_restart.clear();
        o.loaded_hash = None;
        cx.notify();
    });
}

/// Called when the core is seen running without a recorded hash, or its pid changed.
pub fn on_core_up(cx: &mut App, pid_changed: bool) {
    let need = pid_changed || entity(cx).read(cx).loaded_hash.is_none();
    if need {
        record_loaded_config(cx);
    }
}
