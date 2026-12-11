#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

extern crate gpui_kit as gpui;

mod assets;
mod backend;
mod motion;
mod native;
mod notice;
mod overlay;
mod pages;
mod palette;
mod persistence;
mod prefs;
mod runtime;
mod shell;
mod state;
mod theme;
mod ui;
mod wallpaper;

use gpui::{
    App, AppContext, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds, WindowOptions,
    point, px, size,
};

#[cfg(target_os = "macos")]
gpui::actions!(macos_menu, [QuitApp, HideApp, Undo, Redo, Cut, Copy, Paste, SelectAll]);

#[cfg(target_os = "macos")]
fn init_macos_menus(cx: &mut App) {
    use gpui::{Menu, MenuItem, OsAction, SystemMenuType};
    cx.on_action(|_: &QuitApp, cx| cx.quit());
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.set_menus([
        Menu::new("Singboard").items([
            MenuItem::os_submenu("服务", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("隐藏 Singboard", HideApp),
            MenuItem::separator(),
            MenuItem::action("退出 Singboard", QuitApp),
        ]),
        Menu::new("编辑").items([
            MenuItem::os_action("撤销", Undo, OsAction::Undo),
            MenuItem::os_action("重做", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("剪切", Cut, OsAction::Cut),
            MenuItem::os_action("复制", Copy, OsAction::Copy),
            MenuItem::os_action("粘贴", Paste, OsAction::Paste),
            MenuItem::os_action("全选", SelectAll, OsAction::SelectAll),
        ]),
    ]);
}

const DEFAULT_W: f32 = 1100.;
const DEFAULT_H: f32 = 700.;

fn window_bounds(cx: &App) -> WindowBounds {
    let w = prefs::prefs(cx).read(cx).window.clone();
    let sz = size(
        px(w.width.unwrap_or(DEFAULT_W).max(800.)),
        px(w.height.unwrap_or(DEFAULT_H).max(500.)),
    );
    let bounds = match (w.x, w.y) {
        (Some(x), Some(y)) if on_some_display(cx, x, y) => Bounds::new(point(px(x), px(y)), sz),
        _ => Bounds::centered(None, sz, cx),
    };
    if w.maximized { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) }
}

/// The saved origin must still be visible (monitors may have been unplugged).
fn on_some_display(cx: &App, x: f32, y: f32) -> bool {
    let p = point(px(x + 40.), px(y + 20.));
    cx.displays().iter().any(|d| d.bounds().contains(&p))
}

fn save_window_state(window: &gpui::Window, cx: &mut App) {
    let (b, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, false),
        WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, true),
    };
    prefs::update(cx, |p| {
        p.window = prefs::WindowState {
            x: Some(f32::from(b.origin.x)),
            y: Some(f32::from(b.origin.y)),
            width: Some(f32::from(b.size.width)),
            height: Some(f32::from(b.size.height)),
            maximized,
        };
    });
}

fn main() {
    use desktop_core::autolaunch;
    let args: Vec<_> = std::env::args().collect();
    #[cfg(windows)]
    if let Some(result) = desktop_core::launch::dispatch(&args, backend::EMBEDDED_HELPER) {
        if let Err(e) = result { eprintln!("{e}"); std::process::exit(1); }
        return;
    }
    let hidden = args.iter().any(|s| s == autolaunch::HIDDEN_FLAG);
    let (commands, receiver) = async_channel::unbounded();
    match native::primary_instance(hidden, commands.clone()) {
        Ok(false) => return,
        Err(e) => { eprintln!("启动失败：{e}"); std::process::exit(1); }
        Ok(true) => {}
    }
    #[cfg(windows)]
    desktop_core::launch::cleanup_staging();
    #[cfg(not(windows))]
    desktop_core::self_update::cleanup_staging();
    autolaunch::repair_auto_launch_path();
    let app = gpui_kit::application().with_assets(assets::Assets);
    #[cfg(target_os = "macos")]
    {
        let reopen_tx = commands.clone();
        app.on_reopen(move |_| {
            let _ = reopen_tx.try_send(native::Command::Show);
        });
    }
    app.run(move |cx| {
        gpui_kit::init(cx);
        assets::register_fonts(cx);
        cx.on_app_quit(|_| persistence::flush()).detach();
        prefs::init(cx);
        state::init(cx);
        pages::connections::init(cx);
        pages::logs::init(cx);
        pages::config::start_auto_updates(cx);
        palette::init(cx);
        pages::proxies::register_palette(cx);
        shell::bind_keys(cx);
        // Provisional tokens until the window reports the system appearance.
        let a = prefs::prefs(cx).read(cx).appearance.clone();
        let t = theme::Tokens::build(a.preset, a.accent);
        cx.set_global(t);
        theme::apply_component_theme(&t, false, cx);

        #[cfg(target_os = "macos")]
        init_macos_menus(cx);
        let hidden = match native::install_tray(commands, cx) {
            Ok(()) => hidden,
            Err(e) => { eprintln!("创建托盘失败：{e}"); false }
        };
        let options = WindowOptions {
            focus: !hidden,
            show: !hidden,
            window_bounds: Some(window_bounds(cx)),
            titlebar: Some(TitlebarOptions {
                title: Some("Singboard".into()),
                appears_transparent: true,
                traffic_light_position: if cfg!(target_os = "macos") {
                    Some(point(px(12.), px(14.)))
                } else {
                    None
                },
            }),
            window_min_size: Some(size(px(800.), px(500.))),
            app_owns_titlebar_drag: true,
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: Some("singboard".into()),
            ..Default::default()
        };
        let opened = gpui_kit::open_window(options, cx, |window, cx| {
            shell::apply_appearance(window, cx);
            window.on_window_should_close(cx, native::should_close);
            let shell = cx.new(|cx| shell::Shell::new(window, cx));
            pages::settings::on_window_open(window, cx);
            shell
        });
        cx.spawn(async move |cx| match opened.await {
            Ok((handle, _)) => {
                let _ = cx.update(|cx| {
                    if hidden {
                        state::lifecycle::set_visible(cx, false);
                    }
                    native::listen(handle, receiver, cx);
                });
            }
            Err(e) => {
                eprintln!("打开窗口失败：{e:?}");
                let _ = cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
