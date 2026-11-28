//! Per-user logon auto-launch (`HKCU\...\Run\singboard` = `"<exe>" --hidden`).

use std::env;

const AUTO_LAUNCH_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTO_LAUNCH_NAME: &str = "singboard";
const AUTO_LAUNCH_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Argument the auto-launch entry passes; the panel starts without a window.
pub const HIDDEN_FLAG: &str = "--hidden";

fn auto_launch_command() -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| format!("获取程序路径失败: {}", e))?;
    Ok(format!("\"{}\" {HIDDEN_FLAG}", exe.display()))
}

fn registered_auto_launch() -> Option<String> {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(AUTO_LAUNCH_KEY)
        .and_then(|key| key.get_value::<String, _>(AUTO_LAUNCH_NAME))
        .ok()
}

fn auto_launch_disabled_by_system() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(AUTO_LAUNCH_APPROVED_KEY)
        .and_then(|key| key.get_raw_value(AUTO_LAUNCH_NAME))
        .is_ok_and(|value| value.bytes.first().is_some_and(|flag| flag & 1 == 1))
}

fn clear_auto_launch_approval() {
    if let Ok((key, _)) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(AUTO_LAUNCH_APPROVED_KEY)
    {
        let _ = key.delete_value(AUTO_LAUNCH_NAME);
    }
}

fn write_auto_launch(command: &str) -> Result<(), String> {
    let (key, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(AUTO_LAUNCH_KEY)
        .map_err(|e| format!("打开注册表失败: {}", e))?;
    key.set_value(AUTO_LAUNCH_NAME, &command)
        .map_err(|e| format!("写入注册表失败: {}", e))
}

/// Points an existing entry at the current exe after it moved. No-op in
/// debug builds so a dev binary never takes over the release entry.
pub fn repair_auto_launch_path() {
    if cfg!(debug_assertions) {
        return;
    }
    let (Some(registered), Ok(expected)) = (registered_auto_launch(), auto_launch_command())
    else {
        return;
    };
    if !registered.eq_ignore_ascii_case(&expected) {
        let _ = write_auto_launch(&expected);
    }
}

/// Whether the entry points at this exe and is not disabled in Task Manager.
pub fn get_auto_launch() -> bool {
    let (Some(registered), Ok(expected)) = (registered_auto_launch(), auto_launch_command())
    else {
        return false;
    };
    registered.eq_ignore_ascii_case(&expected) && !auto_launch_disabled_by_system()
}

pub fn set_auto_launch(enabled: bool) -> Result<(), String> {
    if enabled {
        write_auto_launch(&auto_launch_command()?)?;
    } else {
        let (key, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(AUTO_LAUNCH_KEY)
            .map_err(|e| format!("打开注册表失败: {}", e))?;
        if let Err(e) = key.delete_value(AUTO_LAUNCH_NAME) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("删除注册表值失败: {}", e));
            }
        }
    }
    clear_auto_launch_approval();
    Ok(())
}
