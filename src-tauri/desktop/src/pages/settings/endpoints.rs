use std::{collections::HashMap, time::Instant};

use gpui::{
    App, AppContext, Context, Div, Entity, InteractiveElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_kit::component::input::InputState;
use reqwest::Url;

use crate::{
    state::{
        appcfg::{self, AppConfig, ClashApi},
        clash::{self, Endpoint},
        modal, service, toast,
    },
    ui,
};

use super::{Settings, description_text, field, input_state};

#[derive(Default)]
pub(super) struct Endpoints {
    checking: bool,
    active_probe: Option<gpui::Task<()>>,
    probes: HashMap<String, (Endpoint, Result<u128, String>)>,
}

pub(super) fn parse_http_url(value: &str) -> Result<Url, &'static str> {
    let input = value.trim();
    let url = Url::parse(input).map_err(|_| "请填写有效的 HTTP 或 HTTPS 地址")?;
    if !(input.starts_with("http://") || input.starts_with("https://")) || url.host().is_none() {
        return Err("请填写以 http:// 或 https:// 开头的完整地址");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("地址中不能包含用户名或密码");
    }
    Ok(url)
}

pub(super) fn normalize_endpoint(value: &str) -> Result<String, &'static str> {
    let url = parse_http_url(value)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Clash API 地址不能包含查询参数或片段");
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn endpoint(api: &ClashApi) -> Endpoint {
    Endpoint {
        url: api.url.clone(),
        secret: api.secret.clone(),
    }
}

impl Settings {
    pub(super) fn probe_active_endpoint(&mut self, cx: &mut Context<Self>) {
        if self.endpoints.checking || !service::entity(cx).read(cx).running() { return; }
        let active = appcfg::with(cx, |cfg| cfg.active_api().clone());
        self.endpoints.probes.remove(&active.id);
        self.endpoints.active_probe = Some(cx.spawn(async move |this, cx| {
            let (id, endpoint, result) = probe_endpoint(active).await;
            let _ = this.update(cx, |this, cx| {
                this.endpoints.probes.insert(id, (endpoint, result));
                this.endpoints.active_probe = None;
                cx.notify();
            });
        }));
    }

    fn test_endpoints(&mut self, cx: &mut Context<Self>) {
        if self.endpoints.checking {
            return;
        }
        self.endpoints.checking = true;
        self.endpoints.active_probe = None;
        self.endpoints.probes.clear();
        let endpoints = appcfg::with(cx, |cfg| cfg.clash_apis.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut probes = futures::stream::iter(endpoints.into_iter().map(probe_endpoint))
            .buffer_unordered(4);
            while let Some((id, endpoint, result)) = probes.next().await {
                if this
                    .update(cx, |this, cx| {
                        this.endpoints.probes.insert(id, (endpoint, result));
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.endpoints.checking = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_endpoint(&mut self, api: ClashApi, cx: &mut Context<Self>) {
        if appcfg::with(cx, |cfg| cfg.clash_apis.len() <= 1) {
            return;
        }
        let confirmed = modal::confirm(
            cx,
            modal::ConfirmOpts::new(format!("删除端点「{}」？", api.name))
                .message("如果这是当前端点，面板会切换至其他已保存的端点。")
                .confirm_label("删除端点")
                .danger(),
        );
        cx.spawn(async move |this, cx| {
            if confirmed.await {
                let _ = this.update(cx, |_, cx| {
                    if appcfg::update(cx, |cfg| cfg.remove_api(&api.id)) {
                        service::entity(cx).update(cx, |service, cx| service.refresh(cx));
                        toast::info(cx, "已删除端点");
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn render_endpoints(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        ui::col()
            .child(
                ui::panel(cx)
                    .overflow_hidden()
                    .children(cfg.clash_apis.iter().enumerate().map(|(index, api)| {
                        let active = api.id == cfg.active_clash_api_id;
                        let switch_id = api.id.clone();
                        let edit = api.clone();
                        let remove = api.clone();
                        let result = self.endpoints.probes.get(&api.id).filter(|(tested, _)| {
                            tested.url == api.url && tested.secret == api.secret
                        });
                        let (status, color) = match result.map(|(_, result)| result) {
                            Some(Ok(ms)) => (format!("可用 · {ms} ms"), t.ok),
                            Some(Err(error)) => (error.clone(), t.err),
                            None if self.endpoints.checking || (active && self.endpoints.active_probe.is_some()) => ("正在检测…".into(), t.warn),
                            None => ("未检测".into(), t.faint),
                        };
                        ui::row()
                            .gap(px(10.))
                            .items_center()
                            .flex_wrap()
                            .px(px(16.))
                            .py(px(12.))
                            .when(index + 1 != cfg.clash_apis.len(), |d| {
                                d.border_b_1().border_color(t.line)
                            })
                            .child(
                                div()
                                    .id(("settings-api-select", index))
                                    .flex()
                                    .justify_center()
                                    .items_center()
                                    .size(px(18.))
                                    .flex_none()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if active { t.accent } else { t.line2 })
                                    .cursor_pointer()
                                    .hover(|d| d.border_color(t.accent))
                                    .on_click(move |_, _, cx| {
                                        appcfg::update(cx, |cfg| cfg.set_active_api(&switch_id));
                                        service::entity(cx)
                                            .update(cx, |service, cx| service.refresh(cx));
                                    })
                                    .when(active, |d| d.child(ui::dot(t.accent, 8.))),
                            )
                            .child(
                                ui::col()
                                    .flex_1()
                                    .min_w(px(130.))
                                    .gap(px(3.))
                                    .child(
                                        ui::row()
                                            .gap(px(8.))
                                            .items_center()
                                            .child(div().font_weight(gpui::FontWeight::MEDIUM).child(api.name.clone()))
                                            .when(active, |d| {
                                                d.child(ui::tag("当前", t.accent, cx))
                                            }),
                                    )
                                    .child(
                                        ui::mono(description_text(api.url.clone(), cx)).truncate(),
                                    ),
                            )
                            .child(
                                ui::row()
                                    .items_center()
                                    .gap(px(6.))
                                    .max_w(px(215.))
                                    .text_color(color)
                                    .text_size(px(12.5))
                                    .child(ui::dot(color, 7.))
                                    .child(div().min_w_0().child(status)),
                            )
                            .child(
                                ui::row()
                                    .items_center()
                                    .gap(px(2.))
                                    .child(
                                        ui::btn(("settings-api-edit", index))
                                            .label("编辑")
                                            .ghost()
                                            .on_click(move |_, window, cx| {
                                                open_editor(Some(edit.clone()), window, cx)
                                            }),
                                    )
                                    .child(
                                        ui::btn(("settings-api-remove", index))
                                            .label("删除")
                                            .ghost()
                                            .disabled(cfg.clash_apis.len() <= 1)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_endpoint(remove.clone(), cx)
                                            })),
                                    ),
                            )
                    })),
            )
            .child(
                ui::row()
                    .mt(px(12.))
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        ui::btn("settings-api-add")
                            .label("添加端点")
                            .on_click(|_, window, cx| open_editor(None, window, cx)),
                    )
                    .child(
                        ui::btn("settings-api-test")
                            .label(if self.endpoints.checking {
                                "正在检测…"
                            } else {
                                "全部检测"
                            })
                            .ghost()
                            .disabled(self.endpoints.checking)
                            .on_click(cx.listener(|this, _, _, cx| this.test_endpoints(cx))),
                    ),
            )
    }
}

async fn probe_endpoint(api: ClashApi) -> (String, Endpoint, Result<u128, String>) {
    let endpoint = endpoint(&api);
    let start = Instant::now();
    let result = clash::configs(endpoint.clone()).await.map(|_| start.elapsed().as_millis()).map_err(|error| error.reason());
    (api.id, endpoint, result)
}

use futures::StreamExt;

struct EndpointEditor {
    modal: u64,
    endpoint: Option<ClashApi>,
    name: Entity<InputState>,
    url: Entity<InputState>,
    secret: Entity<InputState>,
    error: Option<String>,
}

fn open_editor(endpoint: Option<ClashApi>, window: &mut Window, cx: &mut App) {
    let name = endpoint
        .as_ref()
        .map(|api| api.name.clone())
        .unwrap_or_default();
    let url = endpoint
        .as_ref()
        .map(|api| api.url.clone())
        .unwrap_or_else(|| appcfg::DEFAULT_API_URL.to_owned());
    let secret = endpoint
        .as_ref()
        .map(|api| api.secret.clone())
        .unwrap_or_default();
    let view = cx.new(|cx| EndpointEditor {
        modal: 0,
        endpoint,
        name: input_state(window, cx, name, "端点名称", false),
        url: input_state(window, cx, url, "http://127.0.0.1:9090", false),
        secret: input_state(window, cx, secret, "可选", true),
        error: None,
    });
    let id = modal::open(cx, view.clone().into(), 480., None);
    view.update(cx, |editor, _| editor.modal = id);
}

impl EndpointEditor {
    fn save(&mut self, cx: &mut Context<Self>) {
        let url = match normalize_endpoint(&super::text(&self.url, cx)) {
            Ok(url) => url,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let name = super::text(&self.name, cx);
        let secret = super::text(&self.secret, cx);
        let existing = self.endpoint.as_ref().map(|api| api.id.as_str());
        let saved = appcfg::update(cx, |cfg| {
            if let Some(id) = existing {
                let Some(api) = cfg.clash_apis.iter_mut().find(|api| api.id == id) else {
                    return false;
                };
                if !name.trim().is_empty() {
                    api.name = name.trim().to_owned();
                }
                api.url = url;
                api.secret = secret;
            } else {
                let name = if name.trim().is_empty() {
                    format!("端点 {}", cfg.clash_apis.len() + 1)
                } else {
                    name.trim().to_owned()
                };
                let id = cfg.add_api(&name, &url, &secret);
                cfg.set_active_api(&id);
            }
            true
        });
        if !saved {
            self.error = Some("端点已删除".into());
            cx.notify();
            return;
        }
        service::entity(cx).update(cx, |service, cx| service.refresh(cx));
        modal::close(cx, self.modal);
    }
}

impl Render for EndpointEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let id = self.modal;
        ui::col()
            .gap(px(14.))
            .p(px(20.))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(if self.endpoint.is_some() {
                        "编辑 Clash API 端点"
                    } else {
                        "添加 Clash API 端点"
                    }),
            )
            .child(field("名称", &self.name, false, cx))
            .child(field("HTTP / HTTPS 地址", &self.url, false, cx))
            .child(field("访问密钥", &self.secret, false, cx))
            .when_some(self.error.as_ref(), |d, error| {
                d.child(
                    div()
                        .text_size(px(13.))
                        .text_color(ui::tk(cx).err)
                        .child(error.clone()),
                )
            })
            .child(
                ui::row()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        ui::btn("settings-endpoint-cancel")
                            .label("取消")
                            .on_click(move |_, _, cx| modal::close(cx, id)),
                    )
                    .child(
                        ui::btn("settings-endpoint-save")
                            .label("保存")
                            .primary()
                            .on_click(cx.listener(|editor, _, _, cx| editor.save(cx))),
                    ),
            )
    }
}
