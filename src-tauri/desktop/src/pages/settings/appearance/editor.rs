use std::{rc::Rc, sync::Arc};

use futures::channel::oneshot;
use gpui::{
    App, AppContext, Context, CursorStyle, DispatchPhase, Div, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, ParentElement, Pixels, Point, Render, RenderImage, Size,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, img,
    prelude::FluentBuilder, px, rgba,
};
use image::GenericImageView;

use crate::{runtime, shell, state::modal, ui};

use super::{
    geometry::{Crop, Edit, Handle},
    picture::{Picture, SavedPicture},
};

const DIALOG_WIDTH: f32 = 708.;
const DIALOG_PADDING: f32 = 16.;
const PREVIEW_PADDING: f32 = 10.;
const CORNERS: [Handle; 4] = [Handle(-1, -1), Handle(1, -1), Handle(-1, 1), Handle(1, 1)];
const EDGES: [Handle; 4] = [Handle(-1, 0), Handle(1, 0), Handle(0, -1), Handle(0, 1)];

struct Drag {
    handle: Option<Handle>,
    start: Point<Pixels>,
    crop: Crop,
    frame: (f64, f64),
}

#[derive(Clone, Copy)]
enum Control {
    Rotate(bool),
    Flip(bool),
    WindowRatio(bool),
    Reset,
}

struct Editor {
    id: u64,
    focus: FocusHandle,
    picture: Picture,
    preview: Arc<RenderImage>,
    edit: Edit,
    locked: bool,
    viewport: Size<Pixels>,
    drag: Option<Drag>,
    sending: Option<oneshot::Sender<SavedPicture>>,
    saving: bool,
    error: Option<String>,
}

pub(super) fn open(
    picture: Picture,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<SavedPicture> {
    let (sender, receiver) = oneshot::channel();
    let edit = Edit::default();
    let preview = picture.preview(edit.transform);
    let viewport = window.viewport_size();
    let view = cx.new(|cx| Editor {
        id: 0,
        focus: cx.focus_handle(),
        picture,
        preview,
        edit,
        locked: false,
        viewport,
        drag: None,
        sending: Some(sender),
        saving: false,
        error: None,
    });
    let weak = view.downgrade();
    let id = modal::open(
        cx,
        view.clone().into(),
        DIALOG_WIDTH,
        Some(Rc::new(move |window, cx| {
            if let Some(view) = weak.upgrade() {
                view.update(cx, |editor, cx| editor.cancel(window, cx));
            }
        })),
    );
    let focus = view.update(cx, |editor, _| {
        editor.id = id;
        editor.focus.clone()
    });
    window.defer(cx, move |window, cx| {
        if modal::entity(cx)
            .read(cx)
            .stack
            .last()
            .is_some_and(|top| top.id == id)
        {
            window.focus(&focus, cx);
        }
    });
    receiver
}

impl Editor {
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window.drop_image(self.preview.clone());
        modal::close(cx, self.id);
        shell::refocus(window, cx);
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.saving {
            self.sending.take();
            self.close(window, cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.drag = None;
        self.error = None;
        cx.notify();
        let edit = self.edit;
        let source = self.picture.source.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = runtime::blocking(move || SavedPicture::save(&source, edit)).await;
            let _ = this.update_in(cx, |editor, window, cx| {
                editor.saving = false;
                match result {
                    Ok(saved) => {
                        if let Some(sender) = editor.sending.take() {
                            let _ = sender.send(saved);
                        }
                        editor.close(window, cx);
                    }
                    Err(error) => {
                        editor.error = Some(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn dimensions(&self) -> (u32, u32) {
        self.edit.transform.size(self.picture.source.dimensions())
    }

    fn aspect(&self) -> Option<f64> {
        self.locked.then(|| {
            f64::from(self.viewport.width).max(1.) / f64::from(self.viewport.height).max(1.)
        })
    }

    fn fit_window(&mut self) {
        if let Some(ratio) = self.aspect() {
            self.edit.crop = Crop::centered(self.dimensions(), ratio);
        }
    }

    fn change(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.drag = None;
        match control {
            Control::WindowRatio(locked) => {
                if self.locked != locked {
                    self.locked = locked;
                    self.fit_window();
                    cx.notify();
                }
                return;
            }
            Control::Rotate(clockwise) => {
                self.edit.rotate(clockwise);
                self.fit_window();
            }
            Control::Flip(horizontal) => self.edit.flip(horizontal),
            Control::Reset => {
                self.edit = Edit::default();
                self.fit_window();
            }
        }
        let preview = self.picture.preview(self.edit.transform);
        let _ = window.drop_image(std::mem::replace(&mut self.preview, preview));
        cx.notify();
    }

    fn start_drag(
        &mut self,
        handle: Option<Handle>,
        frame: (f64, f64),
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving {
            return;
        }
        window.focus(&self.focus, cx);
        cx.stop_propagation();
        self.drag = Some(Drag {
            handle,
            start: event.position,
            crop: self.edit.crop,
            frame,
        });
    }

    fn update_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        let offset = position - drag.start;
        let (dx, dy) = (
            f64::from(offset.x) / drag.frame.0,
            f64::from(offset.y) / drag.frame.1,
        );
        self.adjust_crop(drag.crop, drag.handle, dx, dy, cx);
    }

    fn adjust_crop(
        &mut self,
        start: Crop,
        handle: Option<Handle>,
        dx: f64,
        dy: f64,
        cx: &mut Context<Self>,
    ) {
        let crop = match handle {
            Some(handle) => start.resized(handle, dx, dy, self.dimensions(), self.aspect()),
            None => start.moved(dx, dy),
        };
        if crop != self.edit.crop {
            self.edit.crop = crop;
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let (dx, dy) = match event.keystroke.key.as_str() {
            "left" => (-0.01, 0.),
            "right" => (0.01, 0.),
            "up" => (0., -0.01),
            "down" => (0., 0.01),
            "enter" => {
                cx.stop_propagation();
                self.save(window, cx);
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        self.drag = None;
        let handle = event.keystroke.modifiers.shift.then_some(Handle(1, 1));
        self.adjust_crop(self.edit.crop, handle, dx, dy, cx);
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> Div {
        let t = ui::tk(cx);
        let usable_width = f32::from(self.viewport.width) - 48.;
        let stage_width = (usable_width.min(DIALOG_WIDTH) - DIALOG_PADDING * 2. - 2.).max(1.);
        let stage_height = (f32::from(self.viewport.height) * 0.46).clamp(120., 380.);
        let (width, height) = self.dimensions();
        let (width, height) = (f64::from(width), f64::from(height));
        let scale = (f64::from(stage_width - 2. * PREVIEW_PADDING).max(1.) / width)
            .min(f64::from(stage_height - 2. * PREVIEW_PADDING).max(1.) / height);
        let frame = ((width * scale).max(1.), (height * scale).max(1.));
        let (w, h) = frame;
        let Crop {
            x,
            y,
            width,
            height,
        } = self.edit.crop;
        let (left, top, crop_w, crop_h) = (x * w, y * h, width * w, height * h);
        let (right, bottom) = (left + crop_w, top + crop_h);
        let shades = [
            (0., 0., w, top),
            (0., bottom, w, h - bottom),
            (0., top, left, crop_h),
            (right, top, w - right, crop_h),
        ];
        let grid = [
            (crop_w / 3., 0., 1., crop_h),
            (crop_w * 2. / 3., 0., 1., crop_h),
            (0., crop_h / 3., crop_w, 1.),
            (0., crop_h * 2. / 3., crop_w, 1.),
        ];
        let handles = CORNERS
            .into_iter()
            .chain(EDGES.into_iter().filter(|_| !self.locked));
        let weak = cx.weak_entity();
        let drag_events = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let editor = weak.clone();
                // Continue the drag over the rest of the window, including outside the preview.
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = editor.update(cx, |editor, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                editor.update_drag(event.position, cx);
                            } else {
                                editor.drag = None;
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = weak.update(cx, |editor, cx| {
                            if editor.drag.is_some() {
                                editor.update_drag(event.position, cx);
                                editor.drag = None;
                                cx.stop_propagation();
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full();
        ui::row()
            .relative()
            .w_full()
            .h(px(stage_height))
            .flex_none()
            .justify_center()
            .rounded(px(10.))
            .bg(t.raised)
            .child(drag_events)
            .child(
                div()
                    .relative()
                    .w(px(w as f32))
                    .h(px(h as f32))
                    .flex_none()
                    .child(
                        img(self.preview.clone())
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    )
                    .children(shades.map(|(x, y, w, h)| region(x, y, w, h).bg(rgba(0x00000088))))
                    .child(
                        region(left, top, crop_w, crop_h)
                            .border_1()
                            .border_color(gpui::white())
                            .cursor(CursorStyle::OpenHand)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |editor, event, window, cx| {
                                    editor.start_drag(None, frame, event, window, cx);
                                }),
                            )
                            .children(
                                grid.map(|(x, y, w, h)| region(x, y, w, h).bg(rgba(0xffffff55))),
                            ),
                    )
                    .children(handles.enumerate().map(|(index, handle)| {
                        let Handle(x, y) = handle;
                        let cursor = match (x, y) {
                            (0, _) => CursorStyle::ResizeUpDown,
                            (_, 0) => CursorStyle::ResizeLeftRight,
                            _ if x == y => CursorStyle::ResizeUpLeftDownRight,
                            _ => CursorStyle::ResizeUpRightDownLeft,
                        };
                        let x = left + crop_w * f64::from(x + 1) / 2.;
                        let y = top + crop_h * f64::from(y + 1) / 2.;
                        region(x - 6., y - 6., 12., 12.)
                            .id(("wallpaper-crop-handle", index))
                            .rounded(px(3.))
                            .bg(gpui::white())
                            .border_1()
                            .border_color(rgba(0x00000088))
                            .cursor(cursor)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |editor, event, window, cx| {
                                    editor.start_drag(Some(handle), frame, event, window, cx);
                                }),
                            )
                    })),
            )
    }
}

fn region(x: f64, y: f64, width: f64, height: f64) -> Div {
    div()
        .absolute()
        .left(px(x as f32))
        .top(px(y as f32))
        .w(px(width.max(0.) as f32))
        .h(px(height.max(0.) as f32))
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::tk(cx);
        let viewport = window.viewport_size();
        if viewport != self.viewport && !self.saving {
            let previous_aspect = self.aspect();
            self.viewport = viewport;
            self.drag = None;
            if self.aspect() != previous_aspect {
                self.fit_window();
            }
        }
        let crop = self.edit.crop.pixels(self.dimensions());
        let controls = [
            (
                "wallpaper-rotate-left",
                "向左旋转",
                false,
                Control::Rotate(false),
            ),
            (
                "wallpaper-rotate-right",
                "向右旋转",
                false,
                Control::Rotate(true),
            ),
            (
                "wallpaper-flip-x",
                "水平翻转",
                self.edit.transform.flip_x,
                Control::Flip(true),
            ),
            (
                "wallpaper-flip-y",
                "垂直翻转",
                self.edit.transform.flip_y,
                Control::Flip(false),
            ),
            (
                "wallpaper-aspect-free",
                "自由比例",
                !self.locked,
                Control::WindowRatio(false),
            ),
            (
                "wallpaper-aspect-window",
                "适配窗口",
                self.locked,
                Control::WindowRatio(true),
            ),
            ("wallpaper-reset", "重置", false, Control::Reset),
        ];
        ui::col()
            .id("wallpaper-editor")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(DIALOG_PADDING))
            .gap(px(10.))
            .child(
                div()
                    .text_color(t.text)
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("编辑背景"),
            )
            .child(self.render_preview(cx))
            .child(ui::row().flex_wrap().gap(px(6.)).children(controls.map(
                |(id, label, selected, control)| {
                    ui::btn(id)
                        .small()
                        .ghost()
                        .label(label)
                        .selected(selected)
                        .disabled(self.saving)
                        .on_click(cx.listener(move |editor, _, window, cx| {
                            editor.change(control, window, cx)
                        }))
                },
            )))
            .child(
                ui::row()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.muted)
                            .child("拖动裁剪框或手柄。方向键移动，Shift + 方向键调整大小。"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.muted)
                            .child(format!("{} × {} px", crop.width, crop.height)),
                    ),
            )
            .when_some(self.error.clone(), |body, error| {
                body.child(div().text_size(px(12.)).text_color(t.err).child(error))
            })
            .child(
                ui::row()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        ui::btn("wallpaper-cancel")
                            .label("取消")
                            .disabled(self.saving)
                            .on_click(
                                cx.listener(|editor, _, window, cx| editor.cancel(window, cx)),
                            ),
                    )
                    .child(
                        ui::btn("wallpaper-save")
                            .primary()
                            .disabled(self.saving)
                            .label(if self.saving {
                                "保存中…"
                            } else {
                                "使用这张背景"
                            })
                            .on_click(cx.listener(|editor, _, window, cx| editor.save(window, cx))),
                    ),
            )
    }
}
