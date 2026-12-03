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
use tauri::{AppHandle, Emitter};
use tokio_tungstenite::{connect_async, tungstenite::Message};

pub const CORE_BASE: &str = "http://127.0.0.1:7700/v1";
pub const CORE_WS: &str = "ws://127.0.0.1:7700/v1/events";

#[derive(Debug, Clone, Serialize, Default)]
pub struct CoreStatus {
    pub reachable: bool,
    pub ws_connected: bool,
    pub last_sync: Option<Value>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub track_id: String,
    pub score: Option<f64>,
}

#[derive(Clone)]
pub struct CoreClient {
    http: reqwest::Client,
    pub status: Arc<Mutex<CoreStatus>>,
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
        Self { http, status: Arc::new(Mutex::new(CoreStatus::default())) }
    }

    pub fn snapshot(&self) -> CoreStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn note(&self, f: impl FnOnce(&mut CoreStatus)) {
        if let Ok(mut s) = self.status.lock() {
            f(&mut s);
        }
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        let url = format!("{CORE_BASE}{path}");
        let res = self.http.post(&url).json(&body).send().await;
        let res = match res {
            Ok(r) => r,
            Err(e) => {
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

    pub async fn sync_incremental(&self) -> Result<Value, String> {
        let v = self.post("/sync/incremental", json!({ "source": "music-deck" })).await?;
        self.note(|s| {
            s.last_sync = Some(v.clone());
            s.last_sync_at = Some(chrono::Utc::now().to_rfc3339());
        });
        Ok(v)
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

    /// Boot sequence: incremental sync, then a reconnecting event stream.
    pub fn spawn_boot(&self, app: AppHandle) {
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            match me.sync_incremental().await {
                Ok(v) => {
                    let _ = app.emit("core://sync", v);
                }
                Err(e) => {
                    let _ = app.emit("core://error", e);
                }
            }
            let _ = app.emit("core://status", me.snapshot());
            me.events_loop(app).await;
        });
    }

    async fn events_loop(&self, app: AppHandle) {
        let mut backoff = 1u64;
        loop {
            match connect_async(CORE_WS).await {
                Ok((mut ws, _)) => {
                    backoff = 1;
                    self.note(|s| {
                        s.ws_connected = true;
                        s.reachable = true;
                    });
                    let _ = app.emit("core://status", self.snapshot());
                    while let Some(msg) = ws.next().await {
                        match msg {
                            Ok(Message::Text(t)) => {
                                let v: Value =
                                    serde_json::from_str(t.as_str()).unwrap_or_else(|_| Value::String(t.as_str().to_string()));
                                let _ = app.emit("core://event", v);
                            }
                            Ok(Message::Close(_)) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    self.note(|s| s.ws_connected = false);
                    let _ = app.emit("core://status", self.snapshot());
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
    let res = client
        .post(format!("{CORE_BASE}/sync/incremental"))
        .json(&json!({ "source": "music-deck/verify-stage2" }))
        .send()
        .map_err(|e| format!("music-core unreachable: {e}"))?;
    let status = res.status();
    let text = res.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("sync/incremental -> {status}: {}", text.chars().take(300).collect::<String>()));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}
