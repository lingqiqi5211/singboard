use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;
use tauri::Manager;
use singboard_core::{autolaunch, launch};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(false);
static LAUNCHED_HIDDEN: AtomicBool = AtomicBool::new(false);

#[tauri::command]
fn set_close_to_tray(enabled: bool) {
    CLOSE_TO_TRAY.store(enabled, Ordering::Relaxed);
}

#[tauri::command]
fn is_launched_hidden() -> bool {
    LAUNCHED_HIDDEN.load(Ordering::Relaxed)
}

#[tauri::command]
fn get_auto_launch() -> bool {
    autolaunch::get_auto_launch()
}

#[tauri::command]
fn set_auto_launch(enabled: bool) -> Result<(), String> {
    autolaunch::set_auto_launch(enabled)
}

#[tauri::command]
fn show_main_window(app: tauri::AppHandle) {
    show_window(&app);
}

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn set_window_material(window: tauri::WebviewWindow, dark: bool) -> bool {
    use tauri::window::{Effect, EffectsBuilder};

    if !singboard_core::system::supports_mica() {
        let _ = window.set_effects(None);
        return false;
    }
    let effect = if dark { Effect::MicaDark } else { Effect::MicaLight };
    match window.set_effects(EffectsBuilder::new().effect(effect).build()) {
        Ok(()) => true,
        Err(_) => {
            let _ = window.set_effects(None);
            false
        }
    }
}

pub fn main() {
    let args: Vec<String> = env::args().collect();

    // Elevated management child, service host and update coordinator: no GUI,
    // tray or single-instance plugin (single-instance would kill this process).
    if let Some(result) = launch::dispatch(&args, crate::core_ctx::EMBEDDED_HELPER) {
        if let Err(e) = result {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == launch::HIDDEN_FLAG) {
        LAUNCHED_HIDDEN.store(true, Ordering::Relaxed);
    }

    launch::cleanup_staging();
    autolaunch::repair_auto_launch_path();

    run_gui();
}

fn show_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        let _ = window.emit("window-visibility", true);
    }
}

fn show_tray_menu(app: &tauri::AppHandle, position: tauri::PhysicalPosition<f64>) {
    if let Some(window) = app.get_webview_window("tray") {
        let size = window
            .outer_size()
            .unwrap_or_else(|_| tauri::PhysicalSize::new(0, 0));
        let (w, h) = (size.width as i32, size.height as i32);
        let (px, py) = (position.x as i32, position.y as i32);

        let monitor = app
            .monitor_from_point(position.x, position.y)
            .ok()
            .flatten()
            .or_else(|| app.primary_monitor().ok().flatten());
        let (mx, my, mw, mh) = monitor
            .map(|m| {
                (
                    m.position().x,
                    m.position().y,
                    m.size().width as i32,
                    m.size().height as i32,
                )
            })
            .unwrap_or((0, 0, i32::MAX, i32::MAX));

        let x = if px + w <= mx + mw { px } else { px - w };
        let y = if py - h >= my { py - h } else { py };
        let x = x.max(mx).min(mx + mw - w);
        let y = y.max(my).min(my + mh - h);

        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn run_gui() {
    if tauri::webview_version().is_err() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let title: Vec<u16> = "singboard\0".encode_utf16().collect();
        let message: Vec<u16> = "未检测到当前用户可用的 Microsoft Edge WebView2 Runtime。\n\n请安装后重新启动 singboard：\nhttps://developer.microsoft.com/microsoft-edge/webview2/\n\n点击确定后程序将退出。\0"
            .encode_utf16()
            .collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args.iter().any(|a| a == "--hidden") {
                show_window(app);
            }
        }))
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        .difference(tauri_plugin_window_state::StateFlags::VISIBLE),
                )
                .with_denylist(&["tray"])
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_handle = app.handle().clone();

            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("app icon"))
                .tooltip("singboard")
                .on_tray_icon_event(move |_tray, event| {
                    if let TrayIconEvent::Click {
                        button,
                        button_state: MouseButtonState::Up,
                        position,
                        ..
                    } = event
                    {
                        match button {
                            MouseButton::Left => show_window(&app_handle),
                            MouseButton::Right => show_tray_menu(&app_handle, position),
                            _ => {}
                        }
                    }
                })
                .build(&app.handle().clone())
                .expect("tray icon");

            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if window.label() == "main" {
                    if CLOSE_TO_TRAY.load(Ordering::Relaxed) {
                        api.prevent_close();
                        let _ = window.emit("window-visibility", false);
                        let _ = window.hide();
                    } else {
                        let _ = window.app_handle().exit(0);
                    }
                }
            }
            tauri::WindowEvent::Focused(false) => {
                if window.label() == "tray" {
                    let _ = window.hide();
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            set_close_to_tray,
            is_launched_hidden,
            get_auto_launch,
            set_auto_launch,
            show_main_window,
            quit_app,
            set_window_material,
            crate::commands::service::service_status,
            crate::commands::service::service_start,
            crate::commands::service::service_stop,
            crate::commands::service::service_restart,
            crate::commands::service::service_install,
            crate::commands::service::service_uninstall,
            crate::commands::service::service_component_sync,
            crate::commands::service::service_error_log,
            crate::commands::service::service_startup_task_exists,
            crate::commands::service::service_create_startup_task,
            crate::commands::service::service_delete_startup_task,
            crate::commands::config::read_config,
            crate::commands::config::write_config,
            crate::commands::config::replace_config,
            crate::commands::config::restore_config_backup,
            crate::commands::config::has_config_backup,
            crate::commands::config::validate_config,
            crate::commands::config::validate_config_content,
            crate::commands::config::detect_runtime_files,
            crate::commands::config::get_running_config_path,
            crate::commands::config::copy_to_running_config,
            crate::commands::config::get_remote_config_dir,
            crate::commands::config::get_remote_config_path,
            crate::commands::config::delete_file,
            crate::commands::binary::get_singbox_version,
            crate::commands::binary::get_file_hash,
            crate::commands::srs::srs_match,
            crate::commands::srs::srs_match_provider,
            crate::commands::srs::srs_list_provider,
            crate::commands::network::fetch_url,
            crate::commands::network::http_ping,
            crate::commands::network::dns_query,
            crate::commands::update::check_core_update,
            crate::commands::update::platform::probe_asset_core_hash,
            crate::commands::update::platform::perform_core_update,
            crate::commands::update::open_release_page,
            crate::commands::self_update::check_panel_update,
            crate::commands::self_update::perform_panel_update,
            crate::commands::self_update::take_panel_update_error,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            use tauri_plugin_window_state::AppHandleExt;
            let state_flags = tauri_plugin_window_state::StateFlags::all()
                .difference(tauri_plugin_window_state::StateFlags::VISIBLE);
            match event {
                tauri::RunEvent::WindowEvent {
                    label,
                    event: tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Moved(_),
                    ..
                } => {
                    if label == "main" {
                        let _ = app.save_window_state(state_flags);
                    }
                }
                tauri::RunEvent::ExitRequested { .. } => {}
                _ => {}
            }
        });
}
