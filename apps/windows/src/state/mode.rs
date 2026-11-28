//! Clash proxy mode (port of `useClashMode`): rule / global / direct.

use gpui::{App, AppContext, Context, Entity, Global, SharedString, Task};

use super::clash::{self, Endpoint};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeStatus {
    Stopped,
    Loading,
    Ready,
    Error,
}

pub struct Mode {
    pub status: ModeStatus,
    pub mode: String,
    pub options: Vec<String>,
    pub switching: bool,
    pub error: Option<String>,
    task: Option<Task<()>>,
}

pub fn label(mode: &str) -> SharedString {
    match mode.to_lowercase().as_str() {
        "rule" => "规则".into(),
        "global" => "全局".into(),
        "direct" => "直连".into(),
        "" => "—".into(),
        _ => SharedString::from(mode.to_string()),
    }
}

fn parse_options(c: &clash::ClashConfigs) -> Result<(String, Vec<String>), String> {
    let current = c.mode.clone().filter(|m| !m.is_empty()).ok_or_else(|| "核心没有返回当前模式".to_string())?;
    let list = c.mode_list.clone().or_else(|| c.modes.clone()).unwrap_or_default();
    let options = if list.iter().any(|m| m.eq_ignore_ascii_case(&current)) {
        list
    } else {
        let mut v = vec![current.clone()];
        v.extend(list);
        v
    };
    let options = if options.len() <= 1 {
        let mut v: Vec<String> = ["rule", "global", "direct"].iter().map(|s| s.to_string()).collect();
        if !v.iter().any(|m| m.eq_ignore_ascii_case(&current)) {
            v.insert(0, current.clone());
        }
        v
    } else {
        options
    };
    Ok((current, options))
}

impl Mode {
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.status = ModeStatus::Stopped;
        self.task = None;
        self.switching = false;
        cx.notify();
    }

    pub fn load(&mut self, cx: &mut Context<Self>) {
        let ep = Endpoint::current(cx);
        if self.status != ModeStatus::Ready {
            self.status = ModeStatus::Loading;
        }
        self.task = Some(cx.spawn(async move |this, cx| {
            let r = clash::configs(ep).await;
            let _ = this.update(cx, |m, cx| {
                match r.map_err(|e| e.reason()).and_then(|c| parse_options(&c)) {
                    Ok((mode, options)) => {
                        m.mode = mode;
                        m.options = options;
                        m.status = ModeStatus::Ready;
                        m.error = None;
                    }
                    Err(e) => {
                        m.status = ModeStatus::Error;
                        m.error = Some(e);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn change(&mut self, next: String, cx: &mut Context<Self>) {
        if self.status != ModeStatus::Ready || self.switching || next == self.mode {
            return;
        }
        let prev = std::mem::replace(&mut self.mode, next.clone());
        self.switching = true;
        cx.notify();
        let ep = Endpoint::current(cx);
        cx.spawn(async move |this, cx| {
            let r = clash::patch_configs(ep, serde_json::json!({ "mode": next })).await;
            let _ = this.update(cx, |m, cx| {
                m.switching = false;
                match r {
                    Ok(()) => m.load(cx),
                    Err(e) => {
                        m.mode = prev;
                        let msg = format!("切换到「{}」失败：{}", label(&next), e.reason());
                        cx.notify();
                        cx.defer(move |cx| super::toast::error(cx, msg));
                    }
                }
            });
        })
        .detach();
    }
}

pub struct ModeStore(pub Entity<Mode>);
impl Global for ModeStore {}

pub fn init(cx: &mut App) {
    let e = cx.new(|_| Mode {
        status: ModeStatus::Stopped,
        mode: String::new(),
        options: vec![],
        switching: false,
        error: None,
        task: None,
    });
    cx.set_global(ModeStore(e));
}

pub fn entity(cx: &App) -> Entity<Mode> {
    cx.global::<ModeStore>().0.clone()
}
