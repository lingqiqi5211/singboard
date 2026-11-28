//! Non-GUI process entries shared by the Windows panels. A panel's `main`
//! calls [`dispatch`] first and only starts its GUI when it returns `None`.

use std::path::PathBuf;

pub use crate::autolaunch::HIDDEN_FLAG;
pub use crate::self_update::{APPLY_UPDATE_FLAG, cleanup_staging, launch_panel, run_apply_update};
pub use crate::service::elevation::{ADMIN_FLAG, run_child};

/// First argument that runs the Windows service host in-process.
pub const SERVICE_ARG: &str = "service";

/// Runs the elevated management child (`--admin-operation <pipe> <pid>`),
/// the service host (`service`) or the panel update coordinator
/// (`--apply-update <target> <pid> [source] [data_dir]`). Returns `None` for
/// a normal GUI launch; otherwise the process should exit with code 1 on
/// `Err` (after printing it to stderr) and 0 on `Ok`.
///
/// `helper_exe` is the release `singboard-service` image embedded by the app.
pub fn dispatch(args: &[String], helper_exe: &'static [u8]) -> Option<Result<(), String>> {
    let first = args.get(1).map(String::as_str)?;

    // No GUI, tray or single-instance handling in the elevated management child.
    if first == ADMIN_FLAG {
        return Some(
            match (args.get(2), args.get(3).and_then(|p| p.parse().ok())) {
                (Some(pipe), Some(pid)) => run_child(pipe, pid, helper_exe),
                _ => Err("管理入口参数无效".to_string()),
            },
        );
    }

    if first == SERVICE_ARG {
        return Some(
            singboard_service::wrapper::run_service(singboard_service::SERVICE_NAME)
                .map_err(|e| format!("Service error: {}", e)),
        );
    }

    // Must return before the GUI starts: single-instance would kill this process.
    if first == APPLY_UPDATE_FLAG {
        let Some(target) = args.get(2).map(PathBuf::from) else {
            return Some(Err("--apply-update requires <target> <pid>".to_string()));
        };
        let pid: u32 = args.get(3).and_then(|p| p.parse().ok()).unwrap_or(0);
        let source = args
            .get(4)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_exe().expect("updater path"));
        let data_dir = args.get(5).map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default())
                .join(crate::APP_IDENTIFIER)
        });
        let result = run_apply_update(&target, pid, &source, &data_dir);
        let launched = launch_panel(&target);
        return Some(result.and(launched).map_err(|e| format!("Update error: {}", e)));
    }

    None
}
