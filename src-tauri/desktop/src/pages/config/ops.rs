use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, AsyncWindowContext, Context, Task, WeakEntity, Window};
use singboard_core::config as core;

use crate::{
    backend, runtime,
    state::{
        appcfg::{self, AppConfig, ConfigProfile, ProfileType},
        configops::{self, OpKind},
        service, toast,
    },
};

use super::jsonc;

pub fn in_window<T: 'static, R>(
    entity: &WeakEntity<T>,
    cx: &mut AsyncWindowContext,
    update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
) -> gpui::Result<R> {
    cx.update(|window, cx| entity.update(cx, |state, cx| update(state, window, cx)))?
}

pub async fn path(profile: &ConfigProfile) -> Result<String, String> {
    match profile.kind {
        ProfileType::Local => Ok(profile.source.clone()),
        ProfileType::Remote => backend::remote_config_path(profile.id.clone()).await,
    }
}

pub async fn has_backup(path: String) -> bool {
    runtime::io(core::has_config_backup(path)).await
}

pub fn set_backup(cx: &mut App, id: &str, present: bool) {
    configops::entity(cx).update(cx, |ops, cx| {
        let changed = if present {
            ops.backup_ids.insert(id.into())
        } else {
            ops.backup_ids.remove(id)
        };
        if changed {
            cx.notify();
        }
    });
}

pub fn busy(cx: &App) -> bool {
    !configops::entity(cx).read(cx).running.is_empty()
        || service::entity(cx).read(cx).busy.is_some()
}

pub fn begin(cx: &mut App, id: &str, kind: OpKind) -> bool {
    if busy(cx) {
        return false;
    }
    configops::entity(cx).update(cx, |ops, cx| {
        ops.running.insert(id.into(), kind);
        cx.notify();
    });
    true
}

pub fn finish(cx: &mut App, id: &str) {
    configops::entity(cx).update(cx, |ops, cx| {
        ops.running.remove(id);
        cx.notify();
    });
}

pub async fn validate(cfg: &AppConfig, path: &str, text: &str) -> Result<(), String> {
    jsonc::check(text)?;
    if cfg.singbox_path.trim().is_empty() {
        return Err("请先在设置中配置 sing-box 路径".into());
    }
    runtime::io(core::validate_config_content(
        cfg.singbox_path.clone(),
        path.into(),
        text.into(),
        (!cfg.working_dir.is_empty()).then(|| cfg.working_dir.clone()),
    ))
    .await
    .map(|_| ())
    .map_err(|error| format!("sing-box 校验未通过：{error}"))
}

pub async fn apply(path: String) -> Result<bool, String> {
    backend::copy_to_running_config(path).await
}

pub async fn replace(path: String, text: String) -> Result<bool, String> {
    runtime::io(core::replace_config(path, text)).await
}

pub async fn read_subscription(url: String) -> Result<String, String> {
    let content = backend::fetch_url(url.clone(), Some("sing-box".into()))
        .await
        .map_err(|error| error.replace(&url, "订阅地址"))?;
    jsonc::check(&content).map_err(|error| format!("订阅内容不是 sing-box JSONC：{error}"))?;
    Ok(content)
}

pub fn subscription_url(text: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(text.trim()).map_err(|_| "请输入有效的订阅地址")?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err("订阅地址须为 HTTP 或 HTTPS URL".into());
    }
    Ok(url.into())
}

pub fn local_path(cfg: &AppConfig, text: &str) -> Result<String, String> {
    let text = appcfg::normalize_windows_path(text.trim());
    if text.is_empty() {
        return Err("请选择配置文件".into());
    }
    let path = PathBuf::from(&text);
    let path = if path.is_absolute() {
        path
    } else if cfg.working_dir.is_empty()
        || path.has_root()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::Prefix(_)))
    {
        return Err("请输入绝对路径，或先配置工作目录再使用相对路径".into());
    } else {
        Path::new(&cfg.working_dir).join(path)
    };
    if !path.is_absolute() {
        return Err("工作目录必须为绝对路径".into());
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if !["json", "jsonc"]
        .iter()
        .any(|e| extension.eq_ignore_ascii_case(e))
    {
        return Err("请选择 .json 或 .jsonc 文件".into());
    }
    Ok(path.to_string_lossy().into_owned())
}

pub async fn protect_managed_path(
    path: &str,
    cfg: &AppConfig,
    exclude: Option<&str>,
) -> Result<(), String> {
    let target = PathBuf::from(path);
    let local_paths: Vec<_> = cfg
        .config_profiles
        .iter()
        .filter(|p| p.kind == ProfileType::Local && exclude != Some(p.id.as_str()))
        .map(|p| PathBuf::from(&p.source))
        .collect();
    let running = PathBuf::from(backend::running_config_path().await?);
    let remote = PathBuf::from(backend::remote_config_dir().await?);
    runtime::blocking(move || {
        fn canonical(path: &Path) -> PathBuf {
            std::fs::canonicalize(path).unwrap_or_else(|_| {
                match (path.parent(), path.file_name()) {
                    (Some(parent), Some(file)) => std::fs::canonicalize(parent)
                        .map(|p| p.join(file))
                        .unwrap_or_else(|_| path.into()),
                    _ => path.into(),
                }
            })
        }
        let target = canonical(&target);
        let key = |p: &Path| p.to_string_lossy().to_lowercase();
        let target_key = key(&target);
        let remote_key = key(&canonical(&remote));
        if target_key == key(&canonical(&running))
            || target_key == key(&canonical(&core::config_backup_path(&running)))
            || target_key
                .strip_prefix(&remote_key)
                .is_some_and(|rest| rest.starts_with('\\'))
        {
            return Err("请选择独立于运行配置和订阅缓存的文件".into());
        }
        if local_paths.iter().any(|p| key(&canonical(p)) == target_key) {
            return Err("此文件已在配置列表中".into());
        }
        Ok(())
    })
    .await
}

pub async fn create_local(path: String) -> Result<(), String> {
    runtime::io(async move {
        use tokio::io::AsyncWriteExt as _;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(|error| format!("创建配置文件失败：{error}"))?;
        let written = file.write_all(b"{\r\n}\r\n").await;
        drop(file);
        if let Err(error) = written {
            let _ = tokio::fs::remove_file(path).await;
            return Err(format!("写入新配置文件失败：{error}"));
        }
        Ok(())
    })
    .await
}

pub async fn restore(path: String) -> Result<(), String> {
    runtime::io(core::restore_config_backup(path)).await
}

pub async fn delete_cache(profile: &ConfigProfile) -> Result<(), String> {
    if profile.kind == ProfileType::Local {
        return Ok(());
    }
    let path = path(profile).await?;
    let backup = core::config_backup_path(Path::new(&path))
        .to_string_lossy()
        .into_owned();
    runtime::io(async move {
        core::delete_file(backup).await?;
        core::delete_file(path).await
    })
    .await
}

#[derive(Clone, Copy)]
pub enum SourceChange {
    Edit,
    Refresh { changed: bool },
    Restore,
}

pub fn record_source_change(cx: &mut App, id: &str, backup: bool, change: SourceChange) {
    appcfg::update(cx, |cfg| {
        let Some(profile) = cfg.profile_mut(id) else {
            return;
        };
        let previous = profile
            .last_updated
            .iter()
            .chain(&profile.last_local_change_at)
            .max_by_key(|time| appcfg::parse_iso_ms(time))
            .cloned();
        let now = Some(appcfg::now_iso());
        match change {
            SourceChange::Refresh { changed } => {
                profile.last_updated = now;
                profile.last_fetch_error = None;
                profile.last_fetch_failed_at = None;
                if changed {
                    profile.last_local_change_at = None;
                }
            }
            SourceChange::Edit => match profile.kind {
                ProfileType::Local => profile.last_updated = now,
                ProfileType::Remote => profile.last_local_change_at = now,
            },
            SourceChange::Restore => match profile.kind {
                ProfileType::Local => {
                    profile.last_updated = profile.backup_updated_at.clone().or(now)
                }
                ProfileType::Remote => {
                    profile.last_local_change_at = now;
                    profile.last_fetch_error = None;
                    profile.last_fetch_failed_at = None;
                }
            },
        }
        if !backup {
            profile.backup_updated_at = None;
        } else if !matches!(change, SourceChange::Refresh { changed: false }) {
            profile.backup_updated_at = previous;
        }
    });
    set_backup(cx, id, backup);
}

pub fn record_application(cx: &mut App, changed: bool) {
    if changed {
        configops::note_running_changed(cx, "运行配置已更新，重启内核后生效".into());
    }
}

pub fn refresh(
    cx: &mut App,
    profile: ConfigProfile,
    automatic: bool,
) -> Option<Task<Result<(), String>>> {
    let id = profile.id.clone();
    if profile.kind != ProfileType::Remote
        || configops::entity(cx).read(cx).editing_profile_id == id
        || !begin(
            cx,
            &id,
            if automatic {
                OpKind::AutoUpdate
            } else {
                OpKind::Update
            },
        )
    {
        return None;
    }
    let cfg = appcfg::get(cx);
    let name = profile.name.clone();
    let had_local_changes = had_local_changes(&profile);
    Some(cx.spawn(async move |cx| {
        let result = async {
            let path = path(&profile).await?;
            let text = read_subscription(profile.source).await?;
            if !cfg.singbox_path.is_empty() {
                validate(&cfg, &path, &text).await?;
            }
            let changed = replace(path.clone(), text).await?;
            let backup = has_backup(path.clone()).await;
            let applied = if cfg.active_config_profile_id == id {
                if cfg.singbox_path.is_empty() {
                    Err("请先在设置中配置 sing-box 路径".into())
                } else {
                    apply(path).await
                }
            } else {
                Ok(false)
            };
            Ok::<_, String>((changed, backup, applied))
        }
        .await;
        let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
        let _ = cx.update(|cx| {
            match result {
                Ok((changed, backup, applied)) => {
                    record_source_change(cx, &id, backup, SourceChange::Refresh { changed });
                    match applied {
                        Ok(applied) => {
                            if applied {
                                configops::note_running_changed(
                                    cx,
                                    if automatic {
                                        format!("「{name}」自动更新了新内容，重启核心后生效。")
                                    } else {
                                        "运行配置已更新，重启内核后生效".into()
                                    },
                                );
                            }
                            if let Some((message, ms)) =
                                refresh_notice(&name, automatic, changed, applied, had_local_changes)
                            {
                                toast::info_for(cx, message, ms);
                            }
                        }
                        Err(error) => {
                            toast::error(cx, format!("订阅已更新，同步运行配置失败：{error}"))
                        }
                    }
                }
                Err(error) => {
                    appcfg::update(cx, |cfg| {
                        if let Some(profile) = cfg.profile_mut(&id) {
                            profile.last_fetch_error = Some(error.clone());
                            profile.last_fetch_failed_at = Some(appcfg::now_iso());
                        }
                    });
                    if !automatic {
                        toast::error(cx, format!("更新订阅失败：{error}"));
                    }
                }
            }
            finish(cx, &id);
        });
        outcome
    }))
}

/// `lastLocalChangeAt > lastUpdated` (ISO strings compare chronologically).
fn had_local_changes(profile: &ConfigProfile) -> bool {
    profile.last_local_change_at.as_deref().unwrap_or_default()
        > profile.last_updated.as_deref().unwrap_or_default()
}

/// Toast after a successful subscription refresh (useConfigAutoUpdate / ConfigPage wording).
fn refresh_notice(
    name: &str,
    automatic: bool,
    changed: bool,
    applied: bool,
    had_local_changes: bool,
) -> Option<(String, u64)> {
    if changed && had_local_changes {
        return Some((
            format!("「{name}」的订阅内容覆盖了你的本地修改，可以点「恢复上一版」找回"),
            8000,
        ));
    }
    if !automatic {
        return Some((
            if changed { "订阅已更新" } else { "订阅内容无变化" }.into(),
            5000,
        ));
    }
    if applied {
        Some((format!("远程配置「{name}」有新内容，已写入运行配置"), 5000))
    } else if changed {
        Some((format!("远程配置「{name}」有新内容，已自动更新"), 5000))
    } else {
        None
    }
}

/// One toast for a batch of automatic update failures.
fn failure_summary(failures: &[(String, String)]) -> Option<String> {
    match failures {
        [] => None,
        [(name, reason)] => Some(format!(
            "自动更新「{name}」失败，保留现有配置：{}",
            reason.lines().next().unwrap_or_default()
        )),
        many => Some(format!(
            "{} 个远程配置自动更新失败，各自保留现有配置：{}。详情见各自的卡片。",
            many.len(),
            many.iter()
                .map(|(name, _)| format!("「{name}」"))
                .collect::<Vec<_>>()
                .join("、")
        )),
    }
}

pub fn start_auto_updates(cx: &mut App) {
    cx.spawn(async move |cx| {
        use std::collections::HashMap;
        let mut retries: HashMap<String, (u32, i64)> = HashMap::new();
        // Failures are reported together once no new failure arrived for 12 s.
        let mut failures: Vec<(String, String)> = Vec::new();
        let mut last_failure = std::time::Instant::now();
        cx.background_executor()
            .timer(Duration::from_secs(15))
            .await;
        loop {
            let task = cx.update(|cx| {
                let cfg = appcfg::get(cx);
                let now = appcfg::now_ms();
                let editing = &configops::entity(cx).read(cx).editing_profile_id;
                retries.retain(|id, _| {
                    cfg.profile(id)
                        .is_some_and(|p| p.last_fetch_error.is_some())
                });
                let ready = cfg
                    .config_profiles
                    .iter()
                    .find(|p| {
                        let ms =
                            |s: Option<&str>| s.and_then(appcfg::parse_iso_ms).unwrap_or_default();
                        let version = ms(p.last_updated.as_deref())
                            .max(ms(p.last_local_change_at.as_deref()));
                        let failed = ms(p.last_fetch_failed_at.as_deref());
                        let retry_at = retries
                            .get(&p.id)
                            .map(|&(_, next)| next)
                            .unwrap_or(failed + 300_000);
                        p.kind == ProfileType::Remote
                            && p.auto_update_interval > 0
                            && &p.id != editing
                            && now >= version + i64::from(p.auto_update_interval) * 3_600_000
                            && now >= retry_at
                    })
                    .cloned();
                ready.and_then(|p| {
                    let id = p.id.clone();
                    let name = p.name.clone();
                    refresh(cx, p, true).map(|task| (id, name, task))
                })
            });
            if let Some((id, name, task)) = task {
                if let Err(reason) = task.await {
                    failures.push((name, reason));
                    last_failure = std::time::Instant::now();
                    let count = retries.get(&id).map(|&(count, _)| count + 1).unwrap_or(1);
                    let minutes = match count {
                        1 => 5,
                        2 => 15,
                        _ => 60,
                    };
                    retries.insert(id, (count, appcfg::now_ms() + minutes * 60_000));
                } else {
                    retries.remove(&id);
                }
            }
            if last_failure.elapsed() >= Duration::from_secs(12)
                && let Some(message) = failure_summary(&failures)
            {
                failures.clear();
                let _ = cx.update(|cx| toast::error_for(cx, message, 8000));
            }
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
        }
    })
    .detach();
}
