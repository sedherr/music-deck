//! Client for `music-core` (`http://127.0.0.1:7700/v1`).
//!
//! * Boot: `POST /v1/sync/incremental` (music-core is the catalog writer; we only read).
//! * Live: `WS ws://127.0.0.1:7700/v1/events`, forwarded to the WebView as `core://event`.
//! * On demand: `POST /v1/search/semantic` (CLAP text->audio) and `POST /v1/geodesic`.
//!
//! Response parsing is tolerant of the exact envelope (`results` / `hits` / bare array,
//! `track_id` / `id`), so minor contract revisions do not break the player.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use crate::ipc_events::EmitEvent;
use tauri::AppHandle;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::header::{HeaderValue, AUTHORIZATION},
        Message,
    },
};

pub const DEFAULT_CORE_URL: &str = "http://127.0.0.1:7700";

pub fn core_token() -> Option<String> {
    std::env::var("MUSIC_CORE_BEARER_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            crate::config::get()
                .core_bearer_token
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

pub fn build_ws_request(
    ws_url: &str,
    token: Option<&str>,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, String> {
    let mut req = ws_url
        .into_client_request()
        .map_err(|e| format!("invalid ws url: {e}"))?;
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        let val = HeaderValue::from_str(&format!("Bearer {tok}"))
            .map_err(|e| format!("invalid bearer token header: {e}"))?;
        req.headers_mut().insert(AUTHORIZATION, val);
    }
    Ok(req)
}

pub fn core_base() -> String {
    let raw = std::env::var("MUSIC_CORE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| crate::config::get().core_url.filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| DEFAULT_CORE_URL.to_string());
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

pub fn core_ws() -> String {
    let base = core_base();
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base
    };
    format!("{ws_base}/events")
}

pub fn resolve_core_dir() -> Option<std::path::PathBuf> {
    if let Ok(v) = std::env::var("MUSIC_CORE_DIR") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(std::path::PathBuf::from(trimmed));
        }
    }
    if let Some(cfg_dir) = crate::config::get().core_dir.filter(|s| !s.trim().is_empty()) {
        let p = std::path::PathBuf::from(cfg_dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    let managed = crate::config::local_data_dir().join("sidecar").join("music-core");
    if managed.is_dir() {
        return Some(managed);
    }
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().take(4) {
            let cand = ancestor.join("music-core");
            if cand.is_dir() {
                return Some(cand);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(6) {
            let cand = ancestor.join("music-core");
            if cand.is_dir() {
                return Some(cand);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Default, ts_rs::TS)]
pub struct CoreStatus {
    pub reachable: bool,
    pub ws_connected: bool,
    pub last_sync: Option<Value>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct SearchHit {
    pub track_id: String,
    pub score: Option<f64>,
}

#[derive(Clone)]
pub struct CoreClient {
    http: reqwest::Client,
    pub status: Arc<Mutex<CoreStatus>>,
    child: Arc<Mutex<Option<std::process::Child>>>,
}

impl Default for CoreClient {
    fn default() -> Self {
        Self::new()
    }
}

fn as_id(v: &Value) -> Option<String> {
    v.as_str()
        .map(|s| s.to_string())
        .or_else(|| v.as_i64().map(|n| n.to_string()))
        .or_else(|| ["track_id", "id", "trackId"].iter().find_map(|k| v.get(*k).and_then(as_id)))
}

fn first_array<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Vec<Value>> {
    v.as_array().or_else(|| keys.iter().find_map(|k| v.get(*k).and_then(|x| x.as_array())))
}

pub fn parse_hits(v: &Value) -> Vec<SearchHit> {
    first_array(v, &["results", "hits", "tracks", "items"])
        .map(|arr| {
            arr.iter()
                .filter_map(|it| {
                    Some(SearchHit {
                        track_id: as_id(it)?,
                        score: ["csls_score", "score", "similarity", "sim", "distance"]
                            .iter()
                            .find_map(|k| it.get(*k)?.as_f64()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_path(v: &Value) -> Vec<String> {
    first_array(v, &["path", "track_ids", "tracks", "hops", "nodes"])
        .map(|arr| arr.iter().filter_map(as_id).collect())
        .unwrap_or_default()
}

impl CoreClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(2))
            .build()
            .expect("reqwest client");
        Self { http, status: Arc::new(Mutex::new(CoreStatus::default())), child: Arc::new(Mutex::new(None)) }
    }

    pub fn snapshot(&self) -> CoreStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn note(&self, f: impl FnOnce(&mut CoreStatus)) {
        if let Ok(mut s) = self.status.lock() {
            f(&mut s);
        }
    }

    pub fn authed_get_with_token(&self, url: &str, token: Option<&str>) -> reqwest::RequestBuilder {
        let rb = self.http.get(url);
        if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
            rb.bearer_auth(tok)
        } else {
            rb
        }
    }

    pub fn authed_post_with_token(&self, url: &str, token: Option<&str>) -> reqwest::RequestBuilder {
        let rb = self.http.post(url);
        if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
            rb.bearer_auth(tok)
        } else {
            rb
        }
    }

    pub fn authed_get(&self, url: &str) -> reqwest::RequestBuilder {
        self.authed_get_with_token(url, core_token().as_deref())
    }

    pub fn authed_post(&self, url: &str) -> reqwest::RequestBuilder {
        self.authed_post_with_token(url, core_token().as_deref())
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        self.post_with_timeout(path, body, None).await
    }

    pub async fn post_with_timeout(
        &self,
        path: &str,
        body: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let url = format!("{}{path}", core_base());
        let mut rb = self.authed_post(&url).json(&body);
        if let Some(t) = timeout {
            rb = rb.timeout(t);
        }
        let res = rb.send().await;
        let res = match res {
            Ok(r) => r,
            Err(e) => {
                if e.is_timeout() && !e.is_connect() {
                    let msg = format!("music-core timed out ({url}) — still indexing in background: {e}");
                    self.note(|s| {
                        s.last_error = Some(msg.clone());
                    });
                    return Err(msg);
                }
                let msg = format!("music-core unreachable ({url}): {e}");
                self.note(|s| {
                    s.reachable = false;
                    s.last_error = Some(msg.clone());
                });
                return Err(msg);
            }
        };
        self.note(|s| s.reachable = true);
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let msg = format!("music-core {path} -> {status}: {}", text.chars().take(300).collect::<String>());
            self.note(|s| s.last_error = Some(msg.clone()));
            return Err(msg);
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    pub async fn health(&self) -> Result<Value, String> {
        let url = format!("{}/health", core_base());
        let res = self
            .authed_get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| format!("music-core unreachable: {e}"))?;
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!(
                "/health -> {status}: {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    pub async fn sync_incremental(&self) -> Result<Value, String> {
        let v = self
            .post_with_timeout(
                "/sync/incremental",
                json!({ "source": "music-deck" }),
                Some(Duration::from_secs(300)),
            )
            .await?;
        self.note(|s| {
            s.last_sync = Some(v.clone());
            s.last_sync_at = Some(chrono::Utc::now().to_rfc3339());
        });
        Ok(v)
    }

    pub async fn enrich_delta(&self) -> Result<Value, String> {
        self.post("/enrich/delta", json!({})).await
    }

    pub async fn semantic_search(&self, query: &str, k: usize) -> Result<Vec<SearchHit>, String> {
        let v = self
            .post(
                "/search/semantic",
                json!({ "query_text": query, "k": k, "avoid_negative_poles": true }),
            )
            .await?;
        Ok(parse_hits(&v))
    }

    pub async fn geodesic(&self, from: &str, to: &str, hops: usize, avoid_negative_poles: bool) -> Result<Vec<String>, String> {
        let v = self
            .post(
                "/geodesic",
                json!({
                    "source_track_id": from,
                    "target_track_id": to,
                    "hops": hops,
                    "avoid_negative_poles": avoid_negative_poles
                }),
            )
            .await?;
        Ok(parse_path(&v))
    }

    pub async fn track_neighbors(&self, track_id: &str, k: usize, exclude: &[String]) -> Result<Vec<SearchHit>, String> {
        let url = format!("{}/tracks/{}/neighbors", core_base(), track_id);
        let mut params: Vec<(String, String)> = vec![("k".into(), k.to_string())];
        if !exclude.is_empty() {
            params.push(("exclude".into(), exclude.join(",")));
        }
        let res = self
            .authed_get(&url)
            .query(&params)
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .map_err(|e| format!("music-core unreachable ({url}): {e}"))?;
        self.note(|s| s.reachable = true);
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("music-core /tracks/{track_id}/neighbors -> {status}"));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(parse_hits(&v))
    }

    pub async fn radio_crates(&self) -> Result<Value, String> {
        let url = format!("{}/radio/crates", core_base());
        let res = self.authed_get(&url).send().await.map_err(|e| format!("music-core unreachable ({url}): {e}"))?;
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("music-core /radio/crates -> {status}"));
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub async fn search_loops(&self, params: &[(String, String)]) -> Result<Value, String> {
        let url = format!("{}/loops/search", core_base());
        let res = self
            .authed_get(&url)
            .query(params)
            .send()
            .await
            .map_err(|e| format!("music-core unreachable ({url}): {e}"))?;
        self.note(|s| s.reachable = true);
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("music-core /loops/search -> {status}: {}", text.chars().take(200).collect::<String>()));
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub async fn request_stems(&self, body: Value) -> Result<Value, String> {
        self.post("/stems/request", body).await
    }

    pub async fn get_stem_job(&self, job_id: &str) -> Result<Value, String> {
        let url = format!("{}/stems/{job_id}", core_base());
        let res = self
            .authed_get(&url)
            .send()
            .await
            .map_err(|e| format!("music-core unreachable ({url}): {e}"))?;
        self.note(|s| s.reachable = true);
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("music-core /stems/{job_id} -> {status}: {}", text.chars().take(200).collect::<String>()));
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub async fn plan_radio_arc(&self, body: Value) -> Result<Value, String> {
        let url = format!("{}/radio/plan-arc", core_base());
        let timeout_ms = if body.get("horizon").and_then(|x| x.as_u64()).unwrap_or(8) > 16 { 15_000 } else { 8_000 };
        let res = self
            .authed_post(&url)
            .timeout(Duration::from_millis(timeout_ms))
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("music-core unreachable ({url}): {e}"))?;
        self.note(|s| s.reachable = true);
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("music-core /radio/plan-arc -> {status}: {}", text.chars().take(200).collect::<String>()));
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub async fn ensure_daemon_running(&self) {
        let health_url = format!("{}/health", core_base());
        if self
            .authed_get(&health_url)
            .timeout(Duration::from_millis(700))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            self.note(|s| s.reachable = true);
            return;
        }
        let Some(core_dir) = resolve_core_dir() else {
            return;
        };
        let (exe, py) = if cfg!(windows) {
            (
                core_dir.join(r".venv\Scripts\music-core.exe"),
                core_dir.join(r".venv\Scripts\python.exe"),
            )
        } else {
            (
                core_dir.join(".venv/bin/music-core"),
                core_dir.join(".venv/bin/python"),
            )
        };
        let mut cmd = if exe.exists() {
            let mut c = std::process::Command::new(exe);
            c.arg("serve");
            c
        } else if py.exists() {
            let mut c = std::process::Command::new(py);
            c.args(["-m", "music_core.cli", "serve"]);
            c
        } else {
            return;
        };
        cmd.current_dir(&core_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(tok) = core_token() {
            cmd.env("MUSIC_CORE_BEARER_TOKEN", tok);
        }
        let cfg = crate::config::get();
        if cfg.core_tailscale_enabled {
            if let Some(ts_ip) = cfg.core_tailscale_ip.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                cmd.env("MUSIC_CORE_EXTRA_HOSTS", ts_ip);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(child) = cmd.spawn() {
            if let Ok(mut g) = self.child.lock() {
                *g = Some(child);
            }
            for _ in 0..36 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if self
                    .authed_get(&health_url)
                    .timeout(Duration::from_millis(500))
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    self.note(|s| s.reachable = true);
                    return;
                }
            }
        }
    }

    pub async fn restart_daemon(&self) {
        self.shutdown_daemon();
        self.ensure_daemon_running().await;
    }

    pub fn shutdown_daemon(&self) {
        if let Ok(mut g) = self.child.lock() {
            if let Some(mut c) = g.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

pub fn is_core_enabled() -> bool {
    if std::env::var("MUSIC_CORE_URL").ok().is_some_and(|s| !s.trim().is_empty()) {
        return true;
    }
    let cfg = crate::config::get();
    cfg.mode == crate::config::CatalogMode::ExternalCore
        || cfg.core_url.as_deref().is_some_and(|s| !s.trim().is_empty())
}

    /// Boot sequence: ensure daemon is running, incremental sync, then a reconnecting event stream.
    /// In Standalone mode (no music-core configured), stays silent until the user opts in.
    pub fn spawn_boot(&self, app: AppHandle) {
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            if Self::is_core_enabled() {
                me.ensure_daemon_running().await;
                match me.sync_incremental().await {
                    Ok(v) => {
                        app.emit_event(crate::ipc_events::CORE_SYNC, &v);
                    }
                    Err(e) => {
                        app.emit_event(crate::ipc_events::CORE_ERROR, &e);
                    }
                }
                app.emit_event(crate::ipc_events::CORE_STATUS, &me.snapshot());
            }
            me.events_loop(app).await;
        });
    }

    async fn events_loop(&self, app: AppHandle) {
        let mut backoff = 1u64;
        loop {
            if !Self::is_core_enabled() {
                tokio::time::sleep(Duration::from_secs(3)).await;
                backoff = 1;
                continue;
            }
            let ws_req = match build_ws_request(&core_ws(), core_token().as_deref()) {
                Ok(r) => r,
                Err(e) => {
                    self.note(|s| {
                        s.ws_connected = false;
                        s.last_error = Some(e);
                    });
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(30);
                    continue;
                }
            };
            match connect_async(ws_req).await {
                Ok((mut ws, _)) => {
                    backoff = 1;
                    self.note(|s| {
                        s.ws_connected = true;
                        s.reachable = true;
                    });
                    app.emit_event(crate::ipc_events::CORE_STATUS, &self.snapshot());
                    while let Some(msg) = ws.next().await {
                        match msg {
                            Ok(Message::Text(t)) => {
                                let v: Value =
                                    serde_json::from_str(t.as_str()).unwrap_or_else(|_| Value::String(t.as_str().to_string()));
                                app.emit_event(crate::ipc_events::CORE_EVENT, &v);
                            }
                            Ok(Message::Close(_)) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    self.note(|s| s.ws_connected = false);
                    app.emit_event(crate::ipc_events::CORE_STATUS, &self.snapshot());
                }
                Err(e) => self.note(|s| {
                    s.ws_connected = false;
                    s.last_error = Some(format!("events ws: {e}"));
                }),
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(30);
        }
    }
}

/// Blocking incremental sync for the CLI verifier (no async runtime there).
pub fn sync_incremental_blocking() -> Result<Value, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;
    let mut rb = client
        .post(format!("{}/sync/incremental", core_base()))
        .json(&json!({ "source": "music-deck/verify-stage2" }));
    if let Some(tok) = core_token() {
        rb = rb.bearer_auth(tok);
    }
    let res = rb
        .send()
        .map_err(|e| format!("music-core unreachable: {e}"))?;
    let status = res.status();
    let text = res.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("sync/incremental -> {status}: {}", text.chars().take(300).collect::<String>()));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_header_injected_on_http_and_ws_requests() {
        let client = CoreClient::new();
        let get_req = client
            .authed_get_with_token("http://127.0.0.1:7700/v1/health", Some("unit-test-token-123"))
            .build()
            .expect("get req");
        assert_eq!(
            get_req.headers().get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer unit-test-token-123")
        );

        let post_req = client
            .authed_post_with_token("http://127.0.0.1:7700/v1/stems/request", Some("unit-test-token-123"))
            .build()
            .expect("post req");
        assert_eq!(
            post_req.headers().get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer unit-test-token-123")
        );

        let ws_req = build_ws_request("ws://127.0.0.1:7700/v1/events", Some("unit-test-token-123")).expect("ws req");
        assert_eq!(
            ws_req.headers().get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer unit-test-token-123")
        );
    }
}
