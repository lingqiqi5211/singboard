use singboard_core::network::{self, DnsQueryResult};

#[tauri::command]
pub async fn fetch_url(url: String, user_agent: Option<String>) -> Result<String, String> {
    network::fetch_url(url, user_agent).await
}

#[tauri::command]
pub async fn http_ping(url: String, count: u32) -> Result<f64, String> {
    network::http_ping(url, count).await
}

#[tauri::command]
pub async fn dns_query(
    app: tauri::AppHandle,
    domain: String,
    record_type: String,
    server: Option<String>,
) -> Result<DnsQueryResult, String> {
    #[cfg(windows)]
    {
        let _ = app;
        network::dns_query(domain, record_type, server).await
    }
    #[cfg(not(windows))]
    {
        network::dns_query(domain, record_type, server, || {
            crate::native::dns_servers(&app)
        })
        .await
    }
}
