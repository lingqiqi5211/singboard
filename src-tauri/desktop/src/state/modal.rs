//! App-level modal stack rendered by the shell: confirm dialogs (port of
//! `ConfirmDialog.vue`) and custom dialogs backed by any view.

use std::rc::Rc;

use futures::channel::oneshot;
use gpui::{AnyView, App, AppContext, Entity, Global, SharedString, Window};

pub type Action = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Detail {
    pub label: SharedString,
    pub value: SharedString,
    pub mono: bool,
}

#[derive(Clone)]
pub struct ConfirmOpts {
    pub title: SharedString,
    pub message: Option<SharedString>,
    pub details: Vec<Detail>,
    pub warning: Option<SharedString>,
    pub confirm: SharedString,
    pub cancel: SharedString,
    pub danger: bool,
    /// Optional left-aligned link button (label, action). Does not close the dialog.
    pub link: Option<(SharedString, Action)>,
}

impl ConfirmOpts {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            message: None,
            details: vec![],
            warning: None,
            confirm: "确定".into(),
            cancel: "取消".into(),
            danger: false,
            link: None,
        }
    }
    pub fn message(mut self, m: impl Into<SharedString>) -> Self {
        self.message = Some(m.into());
        self
    }
    pub fn detail(mut self, label: impl Into<SharedString>, value: impl Into<SharedString>, mono: bool) -> Self {
        self.details.push(Detail { label: label.into(), value: value.into(), mono });
        self
    }
    pub fn warning(mut self, w: impl Into<SharedString>) -> Self {
        self.warning = Some(w.into());
        self
    }
    pub fn confirm_label(mut self, l: impl Into<SharedString>) -> Self {
        self.confirm = l.into();
        self
    }
    pub fn cancel_label(mut self, l: impl Into<SharedString>) -> Self {
        self.cancel = l.into();
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn link(mut self, label: impl Into<SharedString>, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.link = Some((label.into(), Rc::new(f)));
        self
    }
}

pub enum ModalKind {
    Confirm(ConfirmOpts, Option<oneshot::Sender<bool>>),
    /// A custom dialog body. `width` in px. The view renders its own content;
    /// the shell supplies the scrim, card and Esc handling (Esc → `on_dismiss`).
    Custom { view: AnyView, width: f32, on_dismiss: Option<Action> },
}

pub struct Modal {
    pub id: u64,
    pub kind: ModalKind,
}

#[derive(Default)]
pub struct Modals {
    pub stack: Vec<Modal>,
    next: u64,
}

pub struct ModalStore(pub Entity<Modals>);
impl Global for ModalStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| Modals::default());
    cx.set_global(ModalStore(e));
}

pub fn entity(cx: &App) -> Entity<Modals> {
    cx.global::<ModalStore>().0.clone()
}

pub fn is_open(cx: &App) -> bool {
    !cx.global::<ModalStore>().0.read(cx).stack.is_empty()
}

/// Show a confirm dialog; resolves to `true` when confirmed.
pub fn confirm(cx: &mut App, opts: ConfirmOpts) -> impl Future<Output = bool> + 'static + use<> {
    let (tx, rx) = oneshot::channel();
    entity(cx).update(cx, |m, cx| {
        m.next += 1;
        let id = m.next;
        m.stack.push(Modal { id, kind: ModalKind::Confirm(opts, Some(tx)) });
        cx.notify();
    });
    async move { rx.await.unwrap_or(false) }
}

/// Open a custom dialog. Returns its id for [`close`].
pub fn open(cx: &mut App, view: AnyView, width: f32, on_dismiss: Option<Action>) -> u64 {
    entity(cx).update(cx, |m, cx| {
        m.next += 1;
        let id = m.next;
        m.stack.push(Modal { id, kind: ModalKind::Custom { view, width, on_dismiss } });
        cx.notify();
        id
    })
}

/// Close a modal by id (resolving a confirm as `false`).
pub fn close(cx: &mut App, id: u64) {
    entity(cx).update(cx, |m, cx| {
        if let Some(pos) = m.stack.iter().position(|x| x.id == id) {
            let modal = m.stack.remove(pos);
            if let ModalKind::Confirm(_, Some(tx)) = modal.kind {
                let _ = tx.send(false);
            }
            cx.notify();
        }
    });
}

/// Resolve the confirm dialog `id`.
pub fn resolve(cx: &mut App, id: u64, ok: bool) {
    entity(cx).update(cx, |m, cx| {
        if let Some(pos) = m.stack.iter().position(|x| x.id == id) {
            let modal = m.stack.remove(pos);
            if let ModalKind::Confirm(_, Some(tx)) = modal.kind {
                let _ = tx.send(ok);
            }
            cx.notify();
        }
    });
}

/// Esc on the top-most modal.
pub fn dismiss_top(window: &mut Window, cx: &mut App) -> bool {
    let top = entity(cx).read(cx).stack.last().map(|m| match &m.kind {
        ModalKind::Confirm(..) => (m.id, None),
        ModalKind::Custom { on_dismiss, .. } => (m.id, on_dismiss.clone()),
    });
    match top {
        Some((id, Some(f))) => {
            f(window, cx);
            let _ = id;
            true
        }
        Some((id, None)) => {
            close(cx, id);
            true
        }
        None => false,
    }
}
