//! Platform activation, tray/status-bar commands, backdrop, and local timezone offset.

use async_channel::{Receiver, Sender};
use gpui::{AnyWindowHandle, App, Global, Subscription, Window};
use tray_icon::{
    TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

use crate::state::{appcfg, service};

#[derive(Clone, Copy)]
pub enum Command {
    Show,
    Toggle,
    Restart,
    Quit,
}

pub struct Tray {
    _icon: TrayIcon,
    _status: Subscription,
}
impl Global for Tray {}

pub fn primary_instance(hidden: bool, commands: Sender<Command>) -> std::io::Result<bool> {
    imp::primary_instance(hidden, commands)
}

pub fn install_tray(commands: Sender<Command>, cx: &mut App) -> anyhow::Result<()> {
    let show = MenuItem::with_id("show", "打开面板", true, None);
    let toggle_label = if cfg!(target_os = "macos") { "启动核心" } else { "启动服务" };
    let restart_label = if cfg!(target_os = "macos") { "重启核心" } else { "重启服务" };
    let toggle = MenuItem::with_id("toggle", toggle_label, false, None);
    let restart = MenuItem::with_id("restart", restart_label, false, None);
    let quit = MenuItem::with_id("quit", "退出", true, None);
    let menu = Menu::with_items(&[
        &show,
        &PredefinedMenuItem::separator(),
        &toggle,
        &restart,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;
    let icon = imp::tray_icon()?;
    let icon = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip("Singboard")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(cfg!(target_os = "macos"))
        .build()?;
    imp::bind_tray_click(commands.clone());
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let cmd = match event.id.as_ref() {
            "show" => Command::Show,
            "toggle" => Command::Toggle,
            "restart" => Command::Restart,
            "quit" => Command::Quit,
            _ => return,
        };
        let _ = commands.try_send(cmd);
    }));
    let status = cx.observe(&service::entity(cx), move |svc, cx| {
        let svc = svc.read(cx);
        toggle.set_text(if svc.running() {
            if cfg!(target_os = "macos") { "停止核心" } else { "停止服务" }
        } else if cfg!(target_os = "macos") {
            "启动核心"
        } else {
            "启动服务"
        });
        toggle.set_enabled(
            svc.busy.is_none()
                && matches!(svc.status.state, service::CoreState::Running | service::CoreState::Stopped),
        );
        restart.set_enabled(svc.running() && svc.busy.is_none());
    });
    cx.set_global(Tray { _icon: icon, _status: status });
    Ok(())
}

pub fn sync_visibility(window: &Window, cx: &mut App) {
    imp::sync_visibility(window, cx);
}

pub fn set_visible(show: bool, window: &mut Window, cx: &mut App) -> bool {
    imp::set_visible(show, window, cx)
}

pub fn should_close(window: &mut Window, cx: &mut App) -> bool {
    crate::save_window_state(window, cx);
    if cx.has_global::<Tray>() && appcfg::with(cx, |c| c.close_to_tray) && set_visible(false, window, cx) {
        return false;
    }
    quit_with_guard(window, cx)
}

fn quit_with_guard(window: &mut Window, cx: &mut App) -> bool {
    if crate::pages::config::allow_leave(cx, |cx| cx.quit()) {
        cx.quit();
        true
    } else {
        set_visible(true, window, cx);
        false
    }
}

pub fn listen(handle: AnyWindowHandle, commands: Receiver<Command>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(cmd) = commands.recv().await {
            if handle
                .update(cx, |_, window, cx| match cmd {
                    Command::Show => {
                        set_visible(true, window, cx);
                    }
                    Command::Toggle => service::toggle_with_toast(cx),
                    Command::Restart => service::restart_with_toast(cx),
                    Command::Quit => {
                        crate::save_window_state(window, cx);
                        quit_with_guard(window, cx);
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

pub fn supports_mica() -> bool {
    imp::supports_mica()
}

pub fn apply_backdrop(window: &Window, mica: bool, dark: bool) {
    imp::apply_backdrop(window, mica, dark);
}

pub fn local_offset_secs(unix_secs: i64) -> i64 {
    imp::local_offset_secs(unix_secs)
}

#[cfg(windows)]
mod imp {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };

    use async_channel::Sender;
    use gpui::{App, Window};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconEvent};
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, FILETIME, GetLastError, SYSTEMTIME, WAIT_OBJECT_0},
        Graphics::Dwm::{
            DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea,
            DwmSetWindowAttribute,
        },
        System::{
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
            Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime},
        },
        UI::{
            Controls::MARGINS,
            WindowsAndMessaging::{IsIconic, IsWindowVisible, SW_HIDE, SW_RESTORE, SW_SHOW, ShowWindow},
        },
    };

    use super::Command;
    use crate::state::lifecycle;

    pub fn primary_instance(hidden: bool, commands: Sender<Command>) -> io::Result<bool> {
        let name: Vec<_> = "Local\\singboard-gpui-activate\0".encode_utf16().collect();
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        if existing {
            if !hidden && unsafe { SetEvent(handle.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(false);
        }
        std::thread::Builder::new()
            .name("singboard-activation".into())
            .spawn(move || {
                while unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
                    if commands.send_blocking(Command::Show).is_err() {
                        break;
                    }
                }
            })?;
        Ok(true)
    }

    pub fn tray_icon() -> anyhow::Result<Icon> {
        Ok(Icon::from_resource(1, Some((32, 32)))?)
    }

    pub fn bind_tray_click(commands: Sender<Command>) {
        TrayIconEvent::set_event_handler(Some(move |event| {
            if matches!(
                event,
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
            ) {
                let _ = commands.try_send(Command::Show);
            }
        }));
    }

    pub fn sync_visibility(window: &Window, cx: &mut App) {
        let Ok(raw) = HasWindowHandle::window_handle(window) else { return };
        if let RawWindowHandle::Win32(raw) = raw.as_raw() {
            let hwnd = raw.hwnd.get() as _;
            let visible = unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 };
            lifecycle::set_visible(cx, visible);
        }
    }

    pub fn set_visible(show: bool, window: &mut Window, cx: &mut App) -> bool {
        let Ok(raw) = HasWindowHandle::window_handle(window) else { return false };
        let RawWindowHandle::Win32(raw) = raw.as_raw() else { return false };
        let hwnd = raw.hwnd.get() as _;
        unsafe {
            let how = if !show {
                SW_HIDE
            } else if IsIconic(hwnd) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            ShowWindow(hwnd, how);
        }
        lifecycle::set_visible(cx, show);
        if show {
            window.activate_window();
        }
        true
    }

    pub fn supports_mica() -> bool {
        static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SUPPORTED.get_or_init(desktop_core::system::supports_mica)
    }

    pub fn apply_backdrop(window: &Window, mica: bool, dark: bool) {
        let Ok(raw) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::Win32(raw) = raw.as_raw() else { return };
        let hwnd = raw.hwnd.get() as _;
        let margins = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 0, cyBottomHeight: mica as i32 };
        let dark = dark as i32;
        let backdrop: i32 = if mica { 3 } else { 1 };
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &margins);
            DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as _, &dark as *const i32 as _, 4);
            if DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE as _, &backdrop as *const i32 as _, 4) < 0 {
                let on = mica as i32;
                DwmSetWindowAttribute(hwnd, 1029, &on as *const i32 as _, 4);
            }
        }
    }

    pub fn local_offset_secs(unix_secs: i64) -> i64 {
        const EPOCH_DIFF: i64 = 11_644_473_600;
        let ticks = (unix_secs + EPOCH_DIFF).max(0) as u64 * 10_000_000;
        let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        unsafe {
            let mut utc: SYSTEMTIME = std::mem::zeroed();
            let mut local: SYSTEMTIME = std::mem::zeroed();
            let mut out: FILETIME = std::mem::zeroed();
            if FileTimeToSystemTime(&ft, &mut utc) == 0
                || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
                || SystemTimeToFileTime(&local, &mut out) == 0
            {
                return 0;
            }
            let local_ticks = ((out.dwHighDateTime as u64) << 32) | out.dwLowDateTime as u64;
            (local_ticks as i64 - ticks as i64) / 10_000_000
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::{
        io::{self, Write},
        os::unix::net::{UnixListener, UnixStream},
        path::PathBuf,
    };

    use async_channel::Sender;
    use gpui::{App, Window};
    use tray_icon::Icon;

    use super::Command;
    use crate::state::lifecycle;

    const TRAY_PNG: &[u8] = include_bytes!("../resources/icons/32x32.png");

    fn socket_path() -> PathBuf {
        let uid = unsafe { libc::getuid() };
        std::env::temp_dir().join(format!("singboard-gpui-{uid}.sock"))
    }

    pub fn primary_instance(hidden: bool, commands: Sender<Command>) -> io::Result<bool> {
        let sock = socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            if !hidden {
                let _ = stream.write_all(b"show");
            }
            return Ok(false);
        }
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock)?;
        std::thread::Builder::new()
            .name("singboard-activation".into())
            .spawn(move || {
                for conn in listener.incoming().flatten() {
                    drop(conn);
                    if commands.send_blocking(Command::Show).is_err() {
                        break;
                    }
                }
            })?;
        Ok(true)
    }

    pub fn tray_icon() -> anyhow::Result<Icon> {
        let img = image::load_from_memory(TRAY_PNG)?.into_rgba8();
        let (w, h) = img.dimensions();
        Ok(Icon::from_rgba(img.into_raw(), w, h)?)
    }

    pub fn bind_tray_click(_commands: Sender<Command>) {}

    pub fn sync_visibility(_window: &Window, _cx: &mut App) {}

    pub fn set_visible(show: bool, window: &mut Window, cx: &mut App) -> bool {
        lifecycle::set_visible(cx, show);
        if show {
            cx.activate(true);
            window.activate_window();
        } else {
            cx.hide();
        }
        true
    }

    pub fn supports_mica() -> bool {
        false
    }

    pub fn apply_backdrop(_window: &Window, _mica: bool, _dark: bool) {}

    pub fn local_offset_secs(unix_secs: i64) -> i64 {
        unsafe {
            let t = unix_secs as libc::time_t;
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&t, &mut tm).is_null() {
                0
            } else {
                tm.tm_gmtoff as i64
            }
        }
    }
}
