//! Per-user logon auto-launch:
//! - Windows: `HKCU\...\Run\singboard` = `"<exe>" --hidden`
//! - macOS: `~/Library/LaunchAgents/com.singboard.desktop.plist`

use std::env;

/// Argument the auto-launch entry passes; the panel starts without a window.
pub const HIDDEN_FLAG: &str = "--hidden";

#[cfg(windows)]
mod platform {
    use super::{HIDDEN_FLAG, env};

    const AUTO_LAUNCH_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const AUTO_LAUNCH_NAME: &str = "singboard";
    const AUTO_LAUNCH_APPROVED_KEY: &str =
        r"Software\Microsoft\Windows\Explorer\StartupApproved\Run";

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

    /// StartupApproved 首字节 0x02（或 0x00）表示启用，其余值（0x03/0x06/0x07 等）都是被任务管理器或系统禁用
    pub(super) fn is_disabled_approval(bytes: &[u8]) -> bool {
        bytes.first().is_some_and(|&flag| flag != 0x02 && flag != 0x00)
    }

    fn auto_launch_disabled_by_system() -> bool {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(AUTO_LAUNCH_APPROVED_KEY)
            .and_then(|key| key.get_raw_value(AUTO_LAUNCH_NAME))
            .is_ok_and(|value| is_disabled_approval(&value.bytes))
    }

    /// 开启时显式写入“已启用”标记，覆盖任务管理器里的禁用状态；关闭时删除标记
    fn write_auto_launch_approval(enabled: bool) {
        if let Ok((key, _)) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(AUTO_LAUNCH_APPROVED_KEY)
        {
            if enabled {
                let value = winreg::RegValue {
                    bytes: vec![0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                    vtype: winreg::enums::RegType::REG_BINARY,
                };
                if key.set_raw_value(AUTO_LAUNCH_NAME, &value).is_err() {
                    let _ = key.delete_value(AUTO_LAUNCH_NAME);
                }
            } else {
                let _ = key.delete_value(AUTO_LAUNCH_NAME);
            }
        }
    }

    fn write_auto_launch(command: &str) -> Result<(), String> {
        let (key, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(AUTO_LAUNCH_KEY)
            .map_err(|e| format!("打开注册表失败: {}", e))?;
        key.set_value(AUTO_LAUNCH_NAME, &command)
            .map_err(|e| format!("写入注册表失败: {}", e))
    }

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
        write_auto_launch_approval(enabled);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::{Path, PathBuf};

    use super::{HIDDEN_FLAG, env};

    const LAUNCH_AGENT_LABEL: &str = "com.singboard.desktop";
    const LAUNCH_AGENT_FILE: &str = "com.singboard.desktop.plist";

    fn plist_path() -> Result<PathBuf, String> {
        let home = env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "获取用户主目录失败".to_string())?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join(LAUNCH_AGENT_FILE))
    }

    fn xml_escape(input: &str) -> String {
        input
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    fn render_plist(exe: &Path) -> String {
        let exe_escaped = xml_escape(&exe.to_string_lossy());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCH_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_escaped}</string>
        <string>{HIDDEN_FLAG}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
</dict>
</plist>
"#
        )
    }

    pub fn repair_auto_launch_path() {
        if cfg!(debug_assertions) {
            return;
        }
        let (Ok(path), Ok(exe)) = (plist_path(), env::current_exe()) else {
            return;
        };
        if !path.is_file() {
            return;
        }
        let expected = render_plist(&exe);
        if std::fs::read_to_string(&path).is_ok_and(|content| content != expected) {
            let _ = std::fs::write(&path, expected);
        }
    }

    pub fn get_auto_launch() -> bool {
        let (Ok(path), Ok(exe)) = (plist_path(), env::current_exe()) else {
            return false;
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            return false;
        };
        let exe_tag = format!("<string>{}</string>", xml_escape(&exe.to_string_lossy()));
        let flag_tag = format!("<string>{HIDDEN_FLAG}</string>");
        content.contains(&exe_tag) && content.contains(&flag_tag)
    }

    pub fn set_auto_launch(enabled: bool) -> Result<(), String> {
        let path = plist_path()?;
        if enabled {
            let exe = env::current_exe().map_err(|e| format!("获取程序路径失败: {}", e))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("创建 LaunchAgents 目录失败: {}", e))?;
            }
            std::fs::write(&path, render_plist(&exe))
                .map_err(|e| format!("写入自启配置失败: {}", e))?;
        } else if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("删除自启配置失败: {}", e));
            }
        }
        Ok(())
    }
}

pub use platform::{get_auto_launch, repair_auto_launch_path, set_auto_launch};

#[cfg(all(test, windows))]
mod tests {
    use super::platform::is_disabled_approval;

    #[test]
    fn recognizes_odd_and_even_startup_approved_disable_flags() {
        assert!(!is_disabled_approval(&[]));
        assert!(!is_disabled_approval(&[0x00, 0, 0, 0]));
        assert!(!is_disabled_approval(&[0x02, 0, 0, 0]));
        assert!(is_disabled_approval(&[0x03, 0, 0, 0]));
        assert!(is_disabled_approval(&[0x06, 0, 0, 0]));
        assert!(is_disabled_approval(&[0x07, 0, 0, 0]));
    }
}
