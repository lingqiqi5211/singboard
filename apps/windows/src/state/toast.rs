//! Toasts (port of `stores/toast.ts`): bottom-right stack, hover pauses, progress bar.

use std::time::Duration;

use gpui::{App, AppContext, Entity, Global, SharedString, Task};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Error,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub message: SharedString,
    pub kind: ToastKind,
    pub duration_ms: u64,
    pub remaining_ms: u64,
    pub paused: bool,
}

#[derive(Default)]
pub struct Toasts {
    pub items: Vec<Toast>,
    next: u64,
    ticker: Option<Task<()>>,
}

pub struct ToastStore(pub Entity<Toasts>);
impl Global for ToastStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| Toasts::default());
    cx.set_global(ToastStore(e));
}

pub fn entity(cx: &App) -> Entity<Toasts> {
    cx.global::<ToastStore>().0.clone()
}

pub fn push(cx: &mut App, message: impl Into<SharedString>, kind: ToastKind, duration_ms: u64) {
    let e = entity(cx);
    e.update(cx, |t, cx| {
        t.next += 1;
        t.items.push(Toast {
            id: t.next,
            message: message.into(),
            kind,
            duration_ms,
            remaining_ms: duration_ms,
            paused: false,
        });
        if t.items.len() > 6 {
            t.items.remove(0);
        }
        if t.ticker.is_none() {
            t.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                    let alive = this
                        .update(cx, |t, cx| {
                            for i in t.items.iter_mut().filter(|i| !i.paused) {
                                i.remaining_ms = i.remaining_ms.saturating_sub(50);
                            }
                            t.items.retain(|i| i.remaining_ms > 0);
                            cx.notify();
                            if t.items.is_empty() {
                                t.ticker = None;
                                false
                            } else {
                                true
                            }
                        })
                        .unwrap_or(false);
                    if !alive {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    });
}

pub fn info(cx: &mut App, message: impl Into<SharedString>) {
    push(cx, message, ToastKind::Info, 5000);
}

pub fn error(cx: &mut App, message: impl Into<SharedString>) {
    push(cx, message, ToastKind::Error, 5000);
}

pub fn info_for(cx: &mut App, message: impl Into<SharedString>, ms: u64) {
    push(cx, message, ToastKind::Info, ms);
}

pub fn error_for(cx: &mut App, message: impl Into<SharedString>, ms: u64) {
    push(cx, message, ToastKind::Error, ms);
}

pub fn set_paused(cx: &mut App, id: u64, paused: bool) {
    entity(cx).update(cx, |t, cx| {
        if let Some(i) = t.items.iter_mut().find(|i| i.id == id) {
            if i.paused != paused {
                i.paused = paused;
                cx.notify();
            }
        }
    });
}

pub fn remove(cx: &mut App, id: u64) {
    entity(cx).update(cx, |t, cx| {
        t.items.retain(|i| i.id != id);
        cx.notify();
    });
}
