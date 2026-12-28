pub use super::managed::current_service_name;
use super::{SERVICE_NAME, elevation, helper, install, managed, scm};
use crate::CoreContext;

static STARTUP_SYNC: tokio::sync::Mutex<Option<String>> = tokio::sync::Mutex::const_new(None);

fn sync_operation(
    data_dir: &std::path::Path,
    elapsed: u64,
) -> Result<(Option<elevation::Operation>, bool), String> {
    let operation = if scm::query_service_status(SERVICE_NAME)?.state == "not_installed" {
        managed::legacy_service_name(data_dir)?
            .map(|service| elevation::Operation::Migrate { service })
    } else {
        match helper::sync_needed(SERVICE_NAME)? {
            helper::SyncNeed::UpToDate => None,
            _ => Some(elevation::Operation::Sync {
                service: SERVICE_NAME.into(),
            }),
        }
    };
    let waiting = match &operation {
        Some(
            elevation::Operation::Sync { service } | elevation::Operation::Migrate { service },
        ) => install::sync_waiting(service, elapsed),
        _ => false,
    };
    Ok((operation, waiting))
}

pub async fn sync(ctx: &CoreContext) -> Result<String, String> {
    let mut guard = STARTUP_SYNC.lock().await;
    if let Some(cached) = guard.as_ref() {
        return Ok(cached.clone());
    }
    let started = std::time::Instant::now();
    let operation = loop {
        let dir = ctx.data_dir.clone();
        let (operation, waiting) =
            tokio::task::spawn_blocking(move || sync_operation(&dir, started.elapsed().as_secs()))
                .await
                .map_err(|e| e.to_string())??;
        if !waiting {
            break operation;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    };
    let outcome = if let Some(operation) = operation {
        let result = elevation::request(ctx, operation).await?;
        result.as_str().unwrap_or("updated").to_string()
    } else {
        "ok".into()
    };
    *guard = Some(outcome.clone());
    Ok(outcome)
}
