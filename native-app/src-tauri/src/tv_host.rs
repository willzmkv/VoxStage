//! LAN playback remote for Android TV, powered by the shared async `remote_server` (axum + WS).
#![cfg_attr(not(mobile), allow(dead_code))]
use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
};

use serde_json::Value;
use tauri::{AppHandle, Manager};

use super::remote_server::{self, HostConfig, HostHandle};

struct TvHostSlot {
    runtime: tokio::runtime::Runtime,
    handle: HostHandle,
}

static TV_HOST: OnceLock<tokio::sync::Mutex<Option<TvHostSlot>>> = OnceLock::new();

fn slot() -> &'static tokio::sync::Mutex<Option<TvHostSlot>> {
    TV_HOST.get_or_init(|| tokio::sync::Mutex::new(None))
}

async fn ensure_started(app: &AppHandle) -> Result<HostHandle, String> {
    let mut guard = slot().lock().await;
    if let Some(existing) = guard.as_ref() {
        existing.handle.refresh_address().await;
        return Ok(existing.handle.clone());
    }
    let data_dir = app.path().app_data_dir().map_err(|err| err.to_string())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("voxstage-tv-axum")
        .build()
        .map_err(|err| format!("Não consegui iniciar o servidor da TV: {err}"))?;
    let app_for_mvsep = app.clone();
    let hook: remote_server::MvsepSaveHook = Arc::new(move |token: String| {
        super::mobile_mvsep_save_config(app_for_mvsep.clone(), token).map(|_| ())
    });
    let bind: SocketAddr = "0.0.0.0:8000".parse().expect("valid bind addr");
    let config = HostConfig {
        data_dir,
        host_type: "tv".to_string(),
        port: 8000,
        remote_html: include_bytes!("../../web-dist/remote.html").to_vec(),
        static_root: None,
        allow_loopback_admin: false,
        on_save_mvsep_key: Some(hook),
        on_read_mvsep_key: None,
        sidecar: None,
    };
    let handle = runtime
        .spawn(async move { remote_server::start_listener(bind, config).await })
        .await
        .map_err(|err| err.to_string())??;
    let cloned = handle.clone();
    *guard = Some(TvHostSlot { runtime, handle });
    Ok(cloned)
}

#[tauri::command]
pub async fn mobile_tv_host_api(
    app: AppHandle,
    path: String,
    method: String,
    body: Option<Value>,
) -> Result<Value, String> {
    // Host administration uses only the trusted native bridge, never LAN HTTP.
    let handle = if path == "/api/remote/host-info" {
        ensure_started(&app).await?
    } else {
        let guard = slot().lock().await;
        guard
            .as_ref()
            .ok_or("Abra Conectar com o celular para ativar o controle da TV.")?
            .handle
            .clone()
    };
    handle.admin_api(&path, &method, body).await
}
