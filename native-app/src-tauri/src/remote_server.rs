//! Unified async HTTP/LAN/WebSocket remote server (axum + tokio).
//! Shared between Android TV (`tv_host.rs`) and desktop opt-in (`VOXSTAGE_RUST_SERVER=1`).
#![allow(dead_code)]

use std::{
    collections::{HashMap, HashSet},
    io::SeekFrom,
    net::{IpAddr, SocketAddr, UdpSocket},
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path as AxumPath, Request, State,
    },
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::{
    fs::{self, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpListener,
    sync::{broadcast, Mutex, RwLock},
};

use super::phone_microphone::Microphone;
use super::sidecar::SidecarClient;

const STATIC_ROOT_FILES: [&str; 26] = [
    "index.html", "remote.html", "build-info.js", "build-info.json",
    "qr-code.js", "lyrics-model.js", "interface-bootstrap.js",
    "app.js", "auto-sync.js", "vocal-fx.js", "scoring.js", "scoring.css",
    "microphone-input.js", "phone-microphone.js", "onboarding.js", "onboarding.css",
    "android-tv.js", "android-tv.css", "menu-shell.js", "menu-shell.css",
    "menu-pages.js", "menu-pages.css", "stage-shell.js", "stage-shell.css",
    "stage-celebration.js", "mobile-stage.css",
];

const MAX_LIBRARY_POST_BYTES: usize = 10 * 1024 * 1024;
const MAX_ALIGN_JOBS: usize = 32;
const ALIGN_JOB_TTL_SECS: f64 = 900.0;

pub const MEDIA_KEYS: [&str; 7] = [
    "source",
    "inst",
    "lead",
    "back",
    "cover",
    "background",
    "backgroundVideo",
];

pub const ALLOWED_MEDIA_EXTS: [&str; 19] = [
    "mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma",
    "mp4", "mov", "mkv", "webm", "m4v",
    "png", "jpg", "jpeg", "webp", "gif", "avif",
];

pub const ALLOWED_SONG_FIELDS: [&str; 42] = [
    "id", "title", "artist", "created", "favorite", "hidden", "separationStatus", "separationEngine",
    "source", "inst", "lead", "back", "cover", "background", "backgroundVideo",
    "syncedLyrics", "plainLyrics", "lyricTrack", "lyricArtist", "lyricProvider", "wordTimings",
    "parallelWordTimings", "parallelLineStarts", "wordByWordEnabled", "vocalSilenceEnds",
    "manualVocalSilences", "lyricLineEnds", "backingSyncedLyrics", "backingPlainLyrics",
    "backingWordTimings", "backingLineEnds", "backingWordByWordEnabled", "backingLyricAdjustments",
    "backingLyricProvider", "profanityWords", "profanityMarks", "profanityCues",
    "lyricAdjustments", "lyricVoices", "parallelSyncedLyrics", "parallelPlainLyrics", "parallelLineEnds",
];

const MAX_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const MAX_MEDIA_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_CONCURRENT_TRANSFERS: usize = 4;
const STALE_TRANSFER_SECS: u64 = 600;
const MAX_COMMANDS: usize = 50;
const MAX_PENDING_REQUESTS: usize = 40;
const MAX_REQUESTS: usize = 100;
const MAX_ICE_CANDIDATES: usize = 64;
const WEBRTC_OWNER_LEASE_SECS: f64 = 15.0;

pub type MvsepSaveHook = Arc<dyn Fn(String) -> Result<(), String> + Send + Sync>;
pub type MvsepReadHook = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;

pub struct HostConfig {
    pub data_dir: PathBuf,
    pub host_type: String,
    pub port: u16,
    pub remote_html: Vec<u8>,
    pub static_root: Option<PathBuf>,
    pub allow_loopback_admin: bool,
    pub on_save_mvsep_key: Option<MvsepSaveHook>,
    pub on_read_mvsep_key: Option<MvsepReadHook>,
    pub sidecar: Option<Arc<SidecarClient>>,
}

#[derive(Clone)]
struct TransferEntry {
    id: String,
    status: String,
    song: Value,
    files: HashMap<String, (u64, u64)>, // name -> (received, total)
    last_active: u64,
    error: String,
}

#[derive(Default)]
struct WebRtcSession {
    active: bool,
    offer: Option<Value>,
    answer: Option<Value>,
    phone_candidates: Vec<Value>,
    host_candidates: Vec<Value>,
    offer_id: Option<String>,
    updated: f64,
}

pub struct ServerState {
    data_dir: PathBuf,
    host_type: String,
    port: u16,
    remote_html: Vec<u8>,
    static_root: Option<PathBuf>,
    allow_loopback_admin: bool,
    on_save_mvsep_key: Option<MvsepSaveHook>,
    on_read_mvsep_key: Option<MvsepReadHook>,
    sidecar: Option<Arc<SidecarClient>>,
    token: RwLock<String>,
    address: RwLock<String>,
    playback_state: RwLock<Value>,
    commands: Mutex<Vec<Value>>,
    requests: Mutex<Vec<Value>>,
    transfers: Mutex<HashMap<String, TransferEntry>>,
    align_jobs: Mutex<HashMap<String, Value>>,
    webrtc: Mutex<WebRtcSession>,
    microphone: StdMutex<Microphone>,
    library_lock: Mutex<()>,
    events: broadcast::Sender<Value>,
}

#[derive(Clone)]
pub struct HostHandle {
    state: Arc<ServerState>,
    local_addr: SocketAddr,
}

fn new_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn now_secs_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn tokens_equal(supplied: &str, expected: &str) -> bool {
    let a = supplied.as_bytes();
    let b = expected.as_bytes();
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

pub fn lan_address() -> String {
    UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|socket| {
            socket.connect("192.0.2.1:8000").ok()?;
            Some(socket.local_addr().ok()?.ip().to_string())
        })
        .unwrap_or_default()
}

pub fn valid_safe_media_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if uuid::Uuid::parse_str(stem).is_err() {
        return false;
    }
    let ext_lower = ext.to_ascii_lowercase();
    ALLOWED_MEDIA_EXTS.contains(&ext_lower.as_str())
}

fn short_text(body: &Value, name: &str) -> String {
    body[name]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

fn host_header_allowed(raw: &str, lan_ip: &str, allow_lan: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let host = if trimmed.starts_with('[') {
        trimmed
            .split(']')
            .next()
            .unwrap_or_default()
            .trim_start_matches('[')
    } else {
        trimmed.split(':').next().unwrap_or_default()
    };
    if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1" {
        return true;
    }
    allow_lan && !lan_ip.is_empty() && host == lan_ip
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty())
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn mime_for_media(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" | "mp4" | "m4v" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "opus" => "audio/ogg",
        "webm" => "audio/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    }
}

impl ServerState {
    pub fn new(config: HostConfig) -> Arc<Self> {
        let (events, _) = broadcast::channel(128);
        let addr = lan_address();
        let initial_state = json!({
            "songId": Value::Null,
            "title": "",
            "artist": "",
            "singer": "",
            "playing": false,
            "time": 0,
            "duration": 0,
            "hostType": config.host_type,
        });
        Arc::new(Self {
            data_dir: config.data_dir,
            host_type: config.host_type,
            port: config.port,
            remote_html: config.remote_html,
            static_root: config.static_root,
            allow_loopback_admin: config.allow_loopback_admin,
            on_save_mvsep_key: config.on_save_mvsep_key,
            on_read_mvsep_key: config.on_read_mvsep_key,
            sidecar: config.sidecar,
            token: RwLock::new(new_token()),
            address: RwLock::new(addr),
            playback_state: RwLock::new(initial_state),
            commands: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            transfers: Mutex::new(HashMap::new()),
            align_jobs: Mutex::new(HashMap::new()),
            webrtc: Mutex::new(WebRtcSession::default()),
            microphone: StdMutex::new(Microphone::default()),
            library_lock: Mutex::new(()),
            events,
        })
    }

    fn library_path(&self) -> PathBuf {
        self.data_dir.join("library.json")
    }

    fn music_dir(&self) -> PathBuf {
        self.data_dir.join("music")
    }

    fn incoming_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("incoming").join(id)
    }

    async fn read_library_raw(&self) -> Result<Vec<Value>, String> {
        let path = self.library_path();
        let raw = match fs::read_to_string(&path).await {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.to_string()),
        };
        let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        match serde_json::from_str::<Value>(cleaned) {
            Ok(Value::Array(items)) => Ok(items),
            _ => {
                let backup = self
                    .data_dir
                    .join(format!("library.json.corrupt.{}", now_secs_u64()));
                let _ = fs::copy(&path, &backup).await;
                Err(format!(
                    "library.json está corrompido. Backup salvo em {}.",
                    backup.file_name().unwrap_or_default().to_string_lossy()
                ))
            }
        }
    }

    async fn write_library_atomic(&self, items: &[Value]) -> Result<(), String> {
        let path = self.library_path();
        if fs::metadata(&path).await.is_ok() {
            let _ = fs::copy(&path, self.data_dir.join("library.json.bak")).await;
        }
        let temp = self.data_dir.join("library.json.tmp");
        let payload =
            serde_json::to_vec_pretty(items).map_err(|err| format!("Falha ao serializar biblioteca: {err}"))?;
        fs::write(&temp, payload)
            .await
            .map_err(|err| err.to_string())?;
        fs::rename(&temp, &path).await.map_err(|err| {
            let _ = std::fs::remove_file(&temp);
            err.to_string()
        })
    }

    async fn visible_library(&self) -> Vec<Value> {
        let allow: HashSet<&str> = ALLOWED_SONG_FIELDS.iter().copied().collect();
        let items = self.read_library_raw().await.unwrap_or_default();
        items
            .into_iter()
            .filter(|song| song["hidden"] != true)
            .filter_map(|song| {
                song.as_object().map(|map| {
                    let filtered: serde_json::Map<String, Value> = map
                        .iter()
                        .filter(|(k, _)| allow.contains(k.as_str()))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    Value::Object(filtered)
                })
            })
            .collect()
    }

    async fn host_info(&self, port: u16) -> Value {
        let addr = self.address.read().await.clone();
        let token = self.token.read().await.clone();
        let usable = !addr.is_empty() && !addr.starts_with("127.") && addr != "0.0.0.0";
        let suffix = if self.host_type == "tv" {
            "?target=tv"
        } else {
            ""
        };
        json!({
            "address": addr,
            "port": port,
            "token": token,
            "hostType": self.host_type,
            "url": if usable {
                format!("http://{addr}:{port}/remote{suffix}#{token}")
            } else {
                String::new()
            },
            "httpsUrl": "",
            "ws": true
        })
    }

    fn emit(&self, event_type: &str, data: Value) {
        let _ = self.events.send(json!({ "type": event_type, "data": data }));
    }

    async fn is_authorized_bearer(&self, headers: &HeaderMap) -> bool {
        let Some(supplied) = bearer_token(headers) else {
            return false;
        };
        let expected = self.token.read().await;
        tokens_equal(supplied, &expected)
    }

    async fn check_peer_or_token(
        &self,
        headers: &HeaderMap,
        peer: IpAddr,
    ) -> Result<bool, Response> {
        if self.allow_loopback_admin && is_loopback_ip(peer) {
            return Ok(true);
        }
        if self.is_authorized_bearer(headers).await {
            return Ok(false);
        }
        Err(json_error(
            StatusCode::UNAUTHORIZED,
            "Sessão remota inválida. Leia o QR do host novamente.",
        ))
    }

    pub async fn admin_api(&self, path: &str, method: &str, body: Option<Value>) -> Result<Value, String> {
        let body = body.unwrap_or_else(|| json!({}));
        match (method, path) {
            ("GET", "/api/remote/host-info") => {
                let addr = lan_address();
                if !addr.is_empty() {
                    *self.address.write().await = addr;
                }
                Ok(self.host_info(self.port).await)
            }
            ("POST", "/api/remote/rotate") => {
                *self.token.write().await = new_token();
                self.commands.lock().await.clear();
                self.requests.lock().await.clear();
                *self.webrtc.lock().await = WebRtcSession::default();
                if let Ok(mut mic) = self.microphone.lock() {
                    let _ = mic.configure(json!({ "session": Value::Null }));
                }
                self.emit("webrtc_reset", json!({}));
                self.emit("token_rotated", json!({}));
                Ok(self.host_info(self.port).await)
            }
            ("POST", "/api/remote/microphone/session") => self
                .microphone
                .lock()
                .map_err(|_| "Microfone indisponível.".to_string())?
                .configure(body),
            ("GET", "/api/remote/microphone/frames") => Ok(self
                .microphone
                .lock()
                .map_err(|_| "Microfone indisponível.".to_string())?
                .drain()),
            ("POST", "/api/remote/state") => {
                let mut st = self.playback_state.write().await;
                if let Some(obj) = body.as_object() {
                    for key in ["songId", "title", "artist", "singer", "playing", "time", "duration", "lastScore"] {
                        if let Some(val) = obj.get(key) {
                            st[key] = val.clone();
                        }
                    }
                }
                st["hostType"] = json!(self.host_type);
                let snapshot = st.clone();
                drop(st);
                self.emit("state", snapshot);
                Ok(json!({ "ok": true }))
            }
            ("GET", "/api/remote/commands") => {
                let mut cmds = self.commands.lock().await;
                let drained = std::mem::take(&mut *cmds);
                Ok(json!({ "commands": drained }))
            }
            ("GET", "/api/remote/requests") => {
                let reqs = self.requests.lock().await;
                Ok(json!(*reqs))
            }
            ("GET", "/api/remote/transfers") => Ok(json!([])),
            ("POST", _) if path.starts_with("/api/remote/requests/") && path.ends_with("/decision") => {
                let id = path
                    .strip_prefix("/api/remote/requests/")
                    .and_then(|rest| rest.strip_suffix("/decision"))
                    .unwrap_or_default();
                let decision = body["decision"].as_str().unwrap_or_default().to_owned();
                if !matches!(decision.as_str(), "approve" | "reject") {
                    return Err("Decisão inválida.".into());
                }
                let mut reqs = self.requests.lock().await;
                let index = reqs
                    .iter()
                    .position(|item| item["id"] == id)
                    .ok_or("Pedido não encontrado.")?;
                if reqs[index]["status"] != "pending" {
                    return Ok(reqs[index].clone());
                }
                let song_id = reqs[index]["songId"].as_str().unwrap_or_default().to_owned();
                let singer_name = reqs[index]["singerName"]
                    .as_str()
                    .unwrap_or("Convidado")
                    .to_owned();
                if decision == "approve" && !song_id.is_empty() {
                    if !self
                        .visible_library()
                        .await
                        .iter()
                        .any(|song| song["id"] == song_id)
                    {
                        return Err("A música foi ocultada ou removida.".into());
                    }
                    let mut cmds = self.commands.lock().await;
                    if cmds.len() >= MAX_COMMANDS {
                        cmds.remove(0);
                    }
                    cmds.push(json!({
                        "action": "queue",
                        "songId": song_id,
                        "singerName": singer_name
                    }));
                }
                reqs[index]["status"] = json!(if decision == "approve" {
                    "approved"
                } else {
                    "rejected"
                });
                let updated = reqs[index].clone();
                drop(reqs);
                self.emit("request_updated", updated.clone());
                Ok(updated)
            }
            ("GET", "/api/remote/webrtc/offer") => {
                let rtc = self.webrtc.lock().await;
                Ok(json!({
                    "offerId": rtc.offer_id,
                    "offer": rtc.offer,
                    "candidates": rtc.phone_candidates
                }))
            }
            ("POST", "/api/remote/webrtc/answer") => {
                let mut rtc = self.webrtc.lock().await;
                if let Some(offer_id) = body.get("offerId").and_then(|v| v.as_str()) {
                    if rtc.offer_id.as_deref() != Some(offer_id) {
                        return Err("Oferta WebRTC desatualizada.".into());
                    }
                }
                rtc.answer = body.get("answer").cloned();
                if let Some(cands) = body.get("candidates").and_then(|v| v.as_array()) {
                    let room = MAX_ICE_CANDIDATES.saturating_sub(rtc.host_candidates.len());
                    for cand in cands.iter().take(room) {
                        if cand.is_object() {
                            rtc.host_candidates.push(cand.clone());
                        }
                    }
                }
                rtc.updated = now_secs_f64();
                let offer_id = rtc.offer_id.clone();
                let answer = rtc.answer.clone();
                let cands = rtc.host_candidates.clone();
                drop(rtc);
                self.emit("webrtc_answer", json!({ "offerId": offer_id, "answer": answer, "candidates": cands }));
                Ok(json!({ "ok": true }))
            }
            _ => Err("Operação do host inválida.".into()),
        }
    }
}

async fn security_middleware(
    State(state): State<Arc<ServerState>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let allow_lan = path == "/"
        || path == "/remote"
        || path == "/remote/"
        || path == "/api/health"
        || path == "/api/capabilities"
        || path.starts_with("/api/remote/");
    let lan_ip = state.address.read().await.clone();
    let host_raw = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !host_header_allowed(host_raw, &lan_ip, allow_lan) {
        return json_error(StatusCode::FORBIDDEN, "Invalid host");
    }
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

async fn handle_health() -> Json<Value> {
    Json(json!({ "ok": true, "server": "voxstage-rust", "version": env!("CARGO_PKG_VERSION") }))
}

async fn handle_capabilities(State(state): State<Arc<ServerState>>) -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "server": "voxstage-rust",
        "apiVersion": 1,
        "ws": true,
        "webrtc": true,
        "remoteMedia": true,
        "hostType": state.host_type,
    }))
}

async fn handle_remote_page(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    Html(state.remote_html.clone())
}

async fn handle_ws(
    State(state): State<Arc<ServerState>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| ws_session(state, socket))
}

async fn ws_session(state: Arc<ServerState>, socket: WebSocket) {
    let (mut sender, mut receiver) = socket.split();
    // Require explicit auth frame within 5s so the Bearer token never appears in URLs or logs.
    let authed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(msg)) = receiver.next().await {
            if let Message::Text(text) = msg {
                if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                    if parsed["type"] == "auth" {
                        if let Some(tok) = parsed["token"].as_str() {
                            let expected = state.token.read().await;
                            return tokens_equal(tok, &expected);
                        }
                    }
                }
                return false;
            }
        }
        false
    })
    .await
    .unwrap_or(false);

    if !authed {
        let _ = sender
            .send(Message::Text(
                json!({ "type": "error", "error": "Unauthorized" })
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = sender.close().await;
        return;
    }

    let mut rx = state.events.subscribe();
    let initial = state.playback_state.read().await.clone();
    let _ = sender
        .send(Message::Text(
            json!({ "type": "state", "data": initial })
                .to_string()
                .into(),
        ))
        .await;

    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Ok(payload) => {
                        if sender.send(Message::Text(payload.to_string().into())).await.is_err() {
                            break;
                        }
                        if payload["type"] == "token_rotated" {
                            let _ = sender.close().await;
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let snap = state.playback_state.read().await.clone();
                        if sender.send(Message::Text(json!({ "type": "state", "data": snap }).to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            if parsed["type"] == "ping" {
                                if sender.send(Message::Text(json!({ "type": "pong" }).to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if sender.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

async fn handle_get_state(State(state): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    Json(state.playback_state.read().await.clone()).into_response()
}

async fn handle_get_library(State(state): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    Json(state.visible_library().await).into_response()
}

async fn handle_root_or_desktop(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if state.allow_loopback_admin && is_loopback_ip(addr.ip()) {
        if let Some(root) = &state.static_root {
            if let Ok(html) = fs::read(root.join("index.html")).await {
                return (
                    [(
                        header::CONTENT_SECURITY_POLICY,
                        HeaderValue::from_static(
                            "default-src 'self' data: blob:; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' https: data: blob:; media-src 'self' blob: data:; connect-src 'self' ws: wss: https://lrclib.net https://www.mvsep.com https://itunes.apple.com https://coverartarchive.org https://archive.org; font-src 'self' data:; worker-src 'self' blob:; frame-ancestors 'none'; object-src 'none'; base-uri 'self'",
                        ),
                    )],
                    Html(html),
                )
                    .into_response();
            }
        }
    }
    Html(state.remote_html.clone()).into_response()
}

async fn handle_build_mode(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let debug = std::env::var("VOXSTAGE_DEBUG_BUILD").ok().as_deref() == Some("1");
    Json(json!({ "debug": debug })).into_response()
}

async fn handle_desktop_library_get(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.read_library_raw().await {
        Ok(items) => Json(items).into_response(),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn handle_desktop_music(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !valid_safe_media_name(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    stream_media_file(state.music_dir().join(&name), &name, &headers, true).await
}

async fn stream_media_file(path: PathBuf, name: &str, headers: &HeaderMap, sandbox_csp: bool) -> Response {
    let mut file = match fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let size = match file.metadata().await {
        Ok(m) if m.is_file() => m.len(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if size == 0 {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut start = 0u64;
    let mut end = size - 1;
    let mut partial = false;
    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range_hdr.strip_prefix("bytes=") {
            if let Some((s, e)) = spec.split_once('-') {
                partial = true;
                if !s.is_empty() {
                    start = s.parse::<u64>().unwrap_or(size);
                    if !e.is_empty() {
                        end = e.parse::<u64>().unwrap_or(size - 1);
                    }
                } else if let Ok(suffix) = e.parse::<u64>() {
                    start = size.saturating_sub(suffix);
                }
                if start >= size || end < start {
                    return (
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        [(header::CONTENT_RANGE, format!("bytes */{size}"))],
                    )
                        .into_response();
                }
                end = end.min(size - 1);
            }
        }
    }
    let len = end - start + 1;
    if file.seek(SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let stream = futures_util::stream::unfold((file, len), |(mut f, rem)| async move {
        if rem == 0 {
            return None;
        }
        let chunk_len = rem.min(256 * 1024) as usize;
        let mut buf = vec![0u8; chunk_len];
        match f.read(&mut buf).await {
            Ok(0) | Err(_) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (f, rem - n as u64)))
            }
        }
    });
    let mut resp = axum::response::Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, mime_for_media(name))
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(header::ACCEPT_RANGES, "bytes");
    if partial {
        resp = resp.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    if sandbox_csp {
        resp = resp.header(header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'");
    }
    resp.body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn handle_get_remote_media(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    if !valid_safe_media_name(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    stream_media_file(state.music_dir().join(&name), &name, &headers, true).await
}

async fn handle_get_microphone(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let status = state
        .microphone
        .lock()
        .map(|m| m.status())
        .unwrap_or_else(|_| json!({ "active": false }));
    Json(status).into_response()
}

async fn handle_post_microphone(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let res = state
        .microphone
        .lock()
        .map_err(|_| "Microfone indisponível.".to_string())
        .and_then(|mut m| m.receive(body));
    match res {
        Ok(val) => Json(val).into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, err),
    }
}

async fn handle_post_mvsep_config(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let Some(hook) = state.on_save_mvsep_key.clone() else {
        return json_error(StatusCode::NOT_FOUND, "Recurso indisponível neste host.");
    };
    let token = body["token"].as_str().unwrap_or_default().to_string();
    if token.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Cole sua chave MVSEP antes de enviar.");
    }
    match tokio::task::spawn_blocking(move || hook(token)).await {
        Ok(Ok(())) => {
            let mut cmds = state.commands.lock().await;
            cmds.retain(|cmd| cmd["action"] != "mvsep-configured");
            cmds.push(json!({ "action": "mvsep-configured" }));
            drop(cmds);
            state.emit("mvsep_configured", json!({ "configured": true }));
            Json(json!({ "configured": true })).into_response()
        }
        Ok(Err(err)) => json_error(StatusCode::BAD_REQUEST, err),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn handle_create_transfer(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let Some(raw_song) = body["song"].as_object() else {
        return json_error(StatusCode::BAD_REQUEST, "Música inválida.");
    };
    let allow: HashSet<&str> = ALLOWED_SONG_FIELDS.iter().copied().collect();
    let mut song = serde_json::Map::new();
    for (k, v) in raw_song {
        if allow.contains(k.as_str()) {
            song.insert(k.clone(), v.clone());
        }
    }
    let Some(song_id) = song.get("id").and_then(|v| v.as_str()).map(str::to_owned) else {
        return json_error(StatusCode::BAD_REQUEST, "Música sem identificador.");
    };
    if uuid::Uuid::parse_str(&song_id).is_err() {
        return json_error(StatusCode::BAD_REQUEST, "Identificador de música inválido.");
    }
    if song
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        return json_error(StatusCode::BAD_REQUEST, "Música sem título.");
    }
    let mut files = HashMap::new();
    for key in MEDIA_KEYS {
        match song.get(key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(name)) if name.is_empty() => continue,
            Some(Value::String(name)) if valid_safe_media_name(name) => {
                files.insert(name.clone(), (0u64, 0u64));
            }
            _ => {
                return json_error(StatusCode::BAD_REQUEST, "Nome ou extensão de arquivo inválido.");
            }
        }
    }
    if files.is_empty()
        || (song.get("source").and_then(|v| v.as_str()).is_none()
            && song.get("inst").and_then(|v| v.as_str()).is_none())
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "A música não contém uma faixa completa ou instrumental.",
        );
    }
    song.insert("hidden".to_string(), json!(false));

    let now = now_secs_u64();
    let mut stale_dirs = Vec::new();
    let id = {
        let mut transfers = state.transfers.lock().await;
        let stale_ids: Vec<String> = transfers
            .iter()
            .filter(|(_, item)| {
                item.status == "uploading"
                    && (now.saturating_sub(item.last_active) > STALE_TRANSFER_SECS
                        || item.song["id"] == song_id)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for sid in stale_ids {
            transfers.remove(&sid);
            stale_dirs.push(state.incoming_dir(&sid));
        }
        if transfers
            .values()
            .filter(|item| item.status == "uploading")
            .count()
            >= MAX_CONCURRENT_TRANSFERS
        {
            return json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Aguarde os envios em andamento.",
            );
        }
        if transfers.len() >= 100 {
            transfers.retain(|_, item| item.status == "uploading");
        }
        let id = uuid::Uuid::new_v4().to_string();
        transfers.insert(
            id.clone(),
            TransferEntry {
                id: id.clone(),
                status: "uploading".to_string(),
                song: Value::Object(song),
                files,
                last_active: now,
                error: String::new(),
            },
        );
        id
    };
    for dir in stale_dirs {
        let _ = fs::remove_dir_all(dir).await;
    }
    if let Err(err) = fs::create_dir_all(state.incoming_dir(&id)).await {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
    }
    (StatusCode::CREATED, Json(json!({ "id": id, "status": "uploading" }))).into_response()
}

async fn handle_upload_chunk(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath((id, name)): AxumPath<(String, String)>,
    body: Bytes,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    if uuid::Uuid::parse_str(&id).is_err() || !valid_safe_media_name(&name) {
        return json_error(StatusCode::BAD_REQUEST, "Arquivo inválido.");
    }
    let offset = headers
        .get("x-offset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(u64::MAX);
    let total = headers
        .get("x-total")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if total == 0
        || total > MAX_MEDIA_BYTES
        || body.is_empty()
        || body.len() > MAX_CHUNK_BYTES
        || offset == u64::MAX
        || offset.saturating_add(body.len() as u64) > total
    {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Trecho de arquivo inválido.");
    }
    {
        let transfers = state.transfers.lock().await;
        let Some(entry) = transfers.get(&id) else {
            return json_error(StatusCode::NOT_FOUND, "Envio não encontrado.");
        };
        if entry.status != "uploading" {
            return json_error(StatusCode::CONFLICT, "Este envio já foi concluído.");
        }
        let Some(&(received, expected)) = entry.files.get(&name) else {
            return json_error(StatusCode::BAD_REQUEST, "Arquivo não solicitado.");
        };
        if offset != received || (expected != 0 && expected != total) {
            return json_error(StatusCode::CONFLICT, "Trecho fora de ordem.");
        }
    }
    // Perform disk I/O outside any mutex so stalled uploads never block other requests.
    let target = state.incoming_dir(&id).join(&name);
    let write_res = async {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target)
            .await
            .map_err(|e| e.to_string())?;
        let current_len = file.metadata().await.map_err(|e| e.to_string())?.len();
        if current_len != offset {
            return Err("Envio interrompido; envie a música novamente.".to_string());
        }
        file.write_all(&body).await.map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    }
    .await;
    if let Err(err) = write_res {
        return json_error(StatusCode::CONFLICT, err);
    }
    {
        let mut transfers = state.transfers.lock().await;
        if let Some(entry) = transfers.get_mut(&id) {
            if let Some(slot) = entry.files.get_mut(&name) {
                *slot = (offset + body.len() as u64, total);
            }
            entry.last_active = now_secs_u64();
        }
    }
    Json(json!({ "ok": true, "name": name, "received": offset + body.len() as u64 })).into_response()
}

async fn handle_transfer_ready(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let snapshot = {
        let mut transfers = state.transfers.lock().await;
        let Some(entry) = transfers.get_mut(&id) else {
            return json_error(StatusCode::NOT_FOUND, "Envio não encontrado.");
        };
        if entry.status == "approved" {
            return Json(json!({ "id": entry.id, "status": "approved", "songId": entry.song["id"] })).into_response();
        }
        if entry.status != "uploading" {
            return json_error(StatusCode::CONFLICT, "Transferência indisponível.");
        }
        if entry
            .files
            .values()
            .any(|&(received, total)| total == 0 || received != total)
        {
            return json_error(StatusCode::CONFLICT, "Ainda faltam arquivos para concluir o envio.");
        }
        entry.status = "saving".to_string();
        entry.clone()
    };

    let dir = state.incoming_dir(&id);
    let music = state.music_dir();
    let _ = fs::create_dir_all(&music).await;
    let mut song = snapshot.song.clone();
    let mut copied = Vec::new();
    let mut copy_err: Option<String> = None;

    for name in snapshot.files.keys() {
        let Some((_, ext)) = name.rsplit_once('.') else {
            copy_err = Some("Arquivo sem extensão.".into());
            break;
        };
        let dest_name = format!("{}.{}", uuid::Uuid::new_v4(), ext.to_ascii_lowercase());
        let dest_path = music.join(&dest_name);
        if let Err(err) = fs::copy(dir.join(name), &dest_path).await {
            copy_err = Some(err.to_string());
            break;
        }
        copied.push(dest_path);
        for key in MEDIA_KEYS {
            if song[key] == *name {
                song[key] = json!(dest_name);
            }
        }
    }

    if copy_err.is_none() {
        let _lib_guard = state.library_lock.lock().await;
        match state.read_library_raw().await {
            Ok(mut items) => {
                if !items.iter().any(|existing| existing["id"] == song["id"]) {
                    items.push(song.clone());
                    if let Err(err) = state.write_library_atomic(&items).await {
                        copy_err = Some(err);
                    }
                }
            }
            Err(err) => copy_err = Some(err),
        }
    }

    if let Some(err) = copy_err {
        for path in copied {
            let _ = fs::remove_file(path).await;
        }
        let mut transfers = state.transfers.lock().await;
        if let Some(entry) = transfers.get_mut(&id) {
            entry.status = "error".to_string();
            entry.error = err.clone();
        }
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, err);
    }

    let _ = fs::remove_dir_all(&dir).await;
    {
        let mut transfers = state.transfers.lock().await;
        if let Some(entry) = transfers.get_mut(&id) {
            entry.status = "approved".to_string();
            entry.song = song.clone();
        }
    }
    {
        let mut cmds = state.commands.lock().await;
        cmds.retain(|cmd| cmd["action"] != "library-changed");
        cmds.push(json!({ "action": "library-changed" }));
    }
    state.emit("library_changed", json!({ "songId": song["id"] }));
    Json(json!({ "id": id, "status": "approved", "songId": song["id"] })).into_response()
}

async fn handle_get_transfer(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let transfers = state.transfers.lock().await;
    match transfers.get(&id) {
        Some(entry) => Json(json!({
            "id": entry.id,
            "status": entry.status,
            "error": entry.error,
        }))
        .into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Envio não encontrado."),
    }
}

async fn handle_post_control(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let action = short_text(&body, "action");
    if !matches!(action.as_str(), "play" | "pause" | "next" | "previous") {
        return json_error(StatusCode::BAD_REQUEST, "Comando remoto inválido.");
    }
    let id = short_text(&body, "songId");
    if !id.is_empty()
        && !state
            .visible_library()
            .await
            .iter()
            .any(|song| song["id"] == id)
    {
        return json_error(StatusCode::NOT_FOUND, "Música indisponível ou oculta.");
    }
    let cmd = json!({
        "action": action,
        "songId": if id.is_empty() { Value::Null } else { json!(id) }
    });
    let mut cmds = state.commands.lock().await;
    if cmds.len() >= MAX_COMMANDS {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "Aguarde o host executar os comandos.");
    }
    cmds.push(cmd.clone());
    drop(cmds);
    state.emit("command", cmd);
    Json(json!({ "ok": true })).into_response()
}

async fn handle_post_request(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let mut song_id = short_text(&body, "songId");
    let req_title = short_text(&body, "title");
    let req_artist = short_text(&body, "artist");
    let raw_singer = short_text(&body, "singerName");
    let singer_name = if raw_singer.trim().is_empty() {
        "Convidado".to_string()
    } else {
        raw_singer.trim().to_string()
    };

    let library = state.visible_library().await;
    let found = library.into_iter().find(|song| {
        if !song_id.is_empty() {
            return song["id"] == song_id;
        }
        !req_title.trim().is_empty()
            && short_text(song, "title")
                .trim()
                .eq_ignore_ascii_case(req_title.trim())
            && (req_artist.trim().is_empty()
                || short_text(song, "artist")
                    .trim()
                    .eq_ignore_ascii_case(req_artist.trim()))
    });
    if let Some(song) = found.as_ref() {
        song_id = short_text(song, "id");
    }
    if !song_id.is_empty() && found.is_none() {
        return json_error(StatusCode::NOT_FOUND, "Música indisponível ou oculta.");
    }
    let (title, artist) = if let Some(song) = found.as_ref() {
        (short_text(song, "title"), short_text(song, "artist"))
    } else {
        (req_title, req_artist)
    };
    if title.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Digite o nome da música.");
    }
    let item = {
        let mut reqs = state.requests.lock().await;
        if found.is_none()
            && reqs.iter().filter(|r| r["status"] == "pending").count() >= MAX_PENDING_REQUESTS
        {
            return json_error(StatusCode::TOO_MANY_REQUESTS, "Muitos pedidos pendentes.");
        }
        if reqs.len() >= MAX_REQUESTS {
            if let Some(idx) = reqs.iter().position(|r| r["status"] != "pending") {
                reqs.remove(idx);
            }
        }
        let item = json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "songId": if song_id.is_empty() { Value::Null } else { json!(song_id) },
            "title": title,
            "artist": artist,
            "singerName": singer_name,
            "status": if found.is_some() { "approved" } else { "pending" },
            "created": now_secs_f64(),
        });
        reqs.push(item.clone());
        item
    };
    if found.is_some() {
        let mut cmds = state.commands.lock().await;
        if cmds.len() >= MAX_COMMANDS {
            cmds.remove(0);
        }
        cmds.push(json!({
            "action": "queue",
            "songId": song_id,
            "singerName": singer_name,
        }));
    }
    state.emit("request_updated", item.clone());
    (StatusCode::CREATED, Json(item)).into_response()
}

async fn handle_get_request(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let reqs = state.requests.lock().await;
    match reqs.iter().find(|r| r["id"] == id) {
        Some(item) => Json(item.clone()).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Pedido não encontrado."),
    }
}

// --- Authenticated, offerId-scoped WebRTC signaling ---

async fn handle_webrtc_session(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = state.check_peer_or_token(&headers, addr.ip()).await {
        return resp;
    }
    let rtc = state.webrtc.lock().await;
    Json(json!({
        "active": rtc.active,
        "hasOffer": rtc.offer.is_some(),
        "hasAnswer": rtc.answer.is_some(),
        "offerId": rtc.offer_id,
        "updated": rtc.updated,
    }))
    .into_response()
}

async fn handle_webrtc_offer_post(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let raw_cands = body.get("candidates").and_then(|v| v.as_array());
    let mut cands = Vec::new();
    if let Some(arr) = raw_cands {
        for cand in arr.iter().take(MAX_ICE_CANDIDATES) {
            if cand.is_object() {
                cands.push(cand.clone());
            }
        }
    }
    let mut rtc = state.webrtc.lock().await;
    let is_live = rtc.active && (now_secs_f64() - rtc.updated) < WEBRTC_OWNER_LEASE_SECS;
    let takeover = body["takeover"] == true;
    let prev_matches = body.get("previousOfferId").and_then(|v| v.as_str()) == rtc.offer_id.as_deref()
        && rtc.offer_id.is_some();
    if is_live && !takeover && !prev_matches {
        return json_error(
            StatusCode::CONFLICT,
            "Outro celular está usando o microfone ao vivo no momento.",
        );
    }
    let offer_id = uuid::Uuid::new_v4().to_string();
    rtc.active = true;
    rtc.offer = body.get("offer").cloned();
    rtc.answer = None;
    rtc.host_candidates.clear();
    rtc.phone_candidates = cands;
    rtc.offer_id = Some(offer_id.clone());
    rtc.updated = now_secs_f64();
    drop(rtc);
    state.emit("webrtc_offer", json!({ "offerId": offer_id }));
    Json(json!({ "ok": true, "offerId": offer_id })).into_response()
}

async fn handle_webrtc_offer_get(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let rtc = state.webrtc.lock().await;
    Json(json!({
        "offerId": rtc.offer_id,
        "offer": rtc.offer,
        "candidates": rtc.phone_candidates,
    }))
    .into_response()
}

async fn handle_webrtc_answer_post(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut rtc = state.webrtc.lock().await;
    if let Some(offer_id) = body.get("offerId").and_then(|v| v.as_str()) {
        if rtc.offer_id.as_deref() != Some(offer_id) {
            return json_error(StatusCode::CONFLICT, "Oferta WebRTC desatualizada.");
        }
    }
    rtc.answer = body.get("answer").cloned();
    if let Some(cands) = body.get("candidates").and_then(|v| v.as_array()) {
        let room = MAX_ICE_CANDIDATES.saturating_sub(rtc.host_candidates.len());
        for cand in cands.iter().take(room) {
            if cand.is_object() {
                rtc.host_candidates.push(cand.clone());
            }
        }
    }
    rtc.updated = now_secs_f64();
    let offer_id = rtc.offer_id.clone();
    let answer = rtc.answer.clone();
    let cands = rtc.host_candidates.clone();
    drop(rtc);
    state.emit(
        "webrtc_answer",
        json!({ "offerId": offer_id, "answer": answer, "candidates": cands }),
    );
    Json(json!({ "ok": true })).into_response()
}

async fn handle_webrtc_answer_get(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Response {
    if !state.is_authorized_bearer(&headers).await {
        return json_error(StatusCode::UNAUTHORIZED, "Sessão remota inválida.");
    }
    let rtc = state.webrtc.lock().await;
    Json(json!({
        "offerId": rtc.offer_id,
        "answer": rtc.answer,
        "candidates": rtc.host_candidates,
    }))
    .into_response()
}

async fn handle_webrtc_candidate(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = state.check_peer_or_token(&headers, addr.ip()).await {
        return resp;
    }
    let role = body["role"].as_str().unwrap_or("phone");
    let Some(cand) = body.get("candidate").filter(|v| v.is_object()) else {
        return json_error(StatusCode::BAD_REQUEST, "Candidato ICE inválido.");
    };
    if !matches!(role, "phone" | "host") {
        return json_error(StatusCode::BAD_REQUEST, "Role inválida.");
    }
    let mut rtc = state.webrtc.lock().await;
    if let Some(offer_id) = body.get("offerId").and_then(|v| v.as_str()) {
        if rtc.offer_id.as_deref() != Some(offer_id) {
            return Json(json!({ "ok": true, "ignored": true })).into_response();
        }
    }
    let list = if role == "phone" {
        &mut rtc.phone_candidates
    } else {
        &mut rtc.host_candidates
    };
    if list.len() >= MAX_ICE_CANDIDATES {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "Limite de candidatos ICE atingido.");
    }
    list.push(cand.clone());
    rtc.updated = now_secs_f64();
    let offer_id = rtc.offer_id.clone();
    drop(rtc);
    state.emit(
        "webrtc_candidate",
        json!({ "role": role, "offerId": offer_id, "candidate": cand }),
    );
    Json(json!({ "ok": true })).into_response()
}

async fn handle_webrtc_reset(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let is_loopback = match state.check_peer_or_token(&headers, addr.ip()).await {
        Ok(val) => val,
        Err(resp) => return resp,
    };
    let offer_id = body
        .as_ref()
        .and_then(|b| b.get("offerId"))
        .and_then(|v| v.as_str());
    let is_phone_request = !is_loopback || bearer_token(&headers).is_some();
    let mut rtc = state.webrtc.lock().await;
    if is_phone_request {
        if let Some(oid) = offer_id {
            if rtc.offer_id.as_deref() != Some(oid) {
                return Json(json!({ "ok": true, "ignored": true })).into_response();
            }
        }
    }
    *rtc = WebRtcSession::default();
    drop(rtc);
    state.emit("webrtc_reset", json!({}));
    Json(json!({ "ok": true })).into_response()
}

// --- Loopback-only admin wrappers (used when allow_loopback_admin == true) ---

async fn loopback_admin(
    state: Arc<ServerState>,
    addr: SocketAddr,
    path: &str,
    method: &str,
    body: Option<Value>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.admin_api(path, method, body).await {
        Ok(val) => Json(val).into_response(),
        Err(err) => json_error(StatusCode::BAD_REQUEST, err),
    }
}

async fn handle_admin_host_info(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    loopback_admin(state, addr, "/api/remote/host-info", "GET", None).await
}

async fn handle_admin_rotate(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    loopback_admin(state, addr, "/api/remote/rotate", "POST", None).await
}

async fn handle_admin_commands(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    loopback_admin(state, addr, "/api/remote/commands", "GET", None).await
}

async fn handle_admin_requests(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    loopback_admin(state, addr, "/api/remote/requests", "GET", None).await
}

async fn handle_admin_transfers(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    loopback_admin(state, addr, "/api/remote/transfers", "GET", None).await
}

async fn handle_admin_state_post(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    loopback_admin(state, addr, "/api/remote/state", "POST", Some(body)).await
}

async fn handle_admin_request_decision(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let path = format!("/api/remote/requests/{id}/decision");
    loopback_admin(state, addr, &path, "POST", Some(body)).await
}

fn check_loopback_origin(headers: &HeaderMap, require_json: bool) -> Result<(), Response> {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let host = origin
            .split("://")
            .nth(1)
            .unwrap_or(origin)
            .split('/')
            .next()
            .unwrap_or_default();
        let host_only = if host.starts_with('[') {
            host.split(']').next().unwrap_or_default().trim_start_matches('[')
        } else {
            host.split(':').next().unwrap_or_default()
        };
        if !matches!(host_only.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1") {
            return Err(json_error(StatusCode::FORBIDDEN, "Origem da requisição não permitida."));
        }
        if require_json {
            let ctype = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if ctype != "application/json" {
                return Err(json_error(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "Content-Type inválido. Use application/json.",
                ));
            }
        }
    }
    Ok(())
}

fn valid_song_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn handle_desktop_library_post(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, true) {
        return resp;
    }
    if body.is_empty() || body.len() > MAX_LIBRARY_POST_BYTES {
        return json_error(StatusCode::BAD_REQUEST, "Payload da biblioteca inválido ou grande demais.");
    }
    let Ok(item) = serde_json::from_slice::<Value>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "JSON inválido.");
    };
    let Some(song_id) = item.get("id").and_then(|v| v.as_str()).filter(|id| valid_song_id(id)) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid song metadata");
    };
    for key in MEDIA_KEYS {
        match item.get(key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(name)) if name.is_empty() || valid_safe_media_name(name) => continue,
            _ => return json_error(StatusCode::BAD_REQUEST, format!("Invalid media filename for {key}")),
        }
    }
    let _guard = state.library_lock.lock().await;
    let mut library = match state.read_library_raw().await {
        Ok(items) => items,
        Err(err) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let previous = library.iter().find(|s| s["id"] == song_id).cloned();
    library.retain(|s| s["id"] != song_id);
    library.push(item.clone());
    if let Err(err) = state.write_library_atomic(&library).await {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, err);
    }
    if let Some(prev) = previous {
        let still_used: HashSet<String> = library
            .iter()
            .flat_map(|s| MEDIA_KEYS.iter().filter_map(move |k| s[*k].as_str().map(str::to_owned)))
            .collect();
        for key in MEDIA_KEYS {
            if let Some(old_name) = prev[key].as_str() {
                if !still_used.contains(old_name) && valid_safe_media_name(old_name) {
                    let _ = fs::remove_file(state.music_dir().join(old_name)).await;
                }
            }
        }
    }
    (StatusCode::CREATED, Json(item)).into_response()
}

async fn handle_desktop_library_delete(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(song_id): AxumPath<String>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, false) {
        return resp;
    }
    if uuid::Uuid::parse_str(&song_id).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let _guard = state.library_lock.lock().await;
    let mut library = match state.read_library_raw().await {
        Ok(items) => items,
        Err(err) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let removed: Vec<Value> = library
        .iter()
        .filter(|s| s["id"] == song_id)
        .cloned()
        .collect();
    library.retain(|s| s["id"] != song_id);
    if let Err(err) = state.write_library_atomic(&library).await {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, err);
    }
    let still_used: HashSet<String> = library
        .iter()
        .flat_map(|s| MEDIA_KEYS.iter().filter_map(move |k| s[*k].as_str().map(str::to_owned)))
        .collect();
    for song in removed {
        for key in MEDIA_KEYS {
            if let Some(name) = song[key].as_str() {
                if !still_used.contains(name) && valid_safe_media_name(name) {
                    let _ = fs::remove_file(state.music_dir().join(name)).await;
                }
            }
        }
    }
    Json(json!({ "deleted": song_id })).into_response()
}

async fn handle_desktop_file_put(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    body: axum::body::Body,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, false) {
        return resp;
    }
    if !valid_safe_media_name(&name) {
        return json_error(StatusCode::BAD_REQUEST, "Invalid file name");
    }
    let music = state.music_dir();
    let _ = fs::create_dir_all(&music).await;
    let temp = music.join(format!(".{name}.{}.part", uuid::Uuid::new_v4().simple()));
    let mut stream = body.into_data_stream();
    let mut total = 0u64;
    let write_res: Result<(), String> = async {
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .await
            .map_err(|e| e.to_string())?;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| e.to_string())?;
            total = total.saturating_add(bytes.len() as u64);
            if total > MAX_MEDIA_BYTES {
                return Err("File exceeds 2 GB".to_string());
            }
            out.write_all(&bytes).await.map_err(|e| e.to_string())?;
        }
        out.flush().await.map_err(|e| e.to_string())?;
        if total == 0 {
            return Err("File is empty".to_string());
        }
        drop(out);
        fs::rename(&temp, music.join(&name))
            .await
            .map_err(|e| e.to_string())
    }
    .await;
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp).await;
        let status = if err.contains("exceeds") {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        };
        return json_error(status, err);
    }
    (StatusCode::CREATED, Json(json!({ "name": name }))).into_response()
}

async fn handle_desktop_mvsep_get(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let configured = match state.on_read_mvsep_key.clone() {
        Some(hook) => tokio::task::spawn_blocking(move || hook())
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten()
            .is_some(),
        None => false,
    };
    Json(json!({ "configured": configured })).into_response()
}

async fn handle_desktop_mvsep_post(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, true) {
        return resp;
    }
    let Some(hook) = state.on_save_mvsep_key.clone() else {
        return json_error(StatusCode::NOT_IMPLEMENTED, "Armazenamento MVSep indisponível.");
    };
    let token = body["token"].as_str().unwrap_or_default().trim().to_string();
    if !token.is_empty() && (token.len() < 12 || token.len() > 300 || token.chars().any(char::is_whitespace)) {
        return json_error(StatusCode::BAD_REQUEST, "A chave MVSep parece inválida.");
    }
    let configured = !token.is_empty();
    match tokio::task::spawn_blocking(move || hook(token)).await {
        Ok(Ok(())) => Json(json!({ "configured": configured })).into_response(),
        Ok(Err(err)) => json_error(StatusCode::BAD_REQUEST, err),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn handle_desktop_youtube_status(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(sidecar) = state.sidecar.clone() else {
        return Json(json!({ "ready": false, "installed": false, "sidecar": false })).into_response();
    };
    match sidecar.call("ping", json!({}), Duration::from_secs(5)).await {
        Ok(data) => Json(json!({
            "ready": data["ytDlpAvailable"] == true,
            "installed": data["ytDlpAvailable"] == true,
            "whisperAvailable": data["whisperAvailable"] == true,
            "sidecar": true,
        }))
        .into_response(),
        Err(err) => json_error(StatusCode::SERVICE_UNAVAILABLE, err),
    }
}

async fn handle_desktop_youtube_search(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, true) {
        return resp;
    }
    let Some(sidecar) = state.sidecar.clone() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "Sidecar Python indisponível.");
    };
    match sidecar.call("youtube_search", body, Duration::from_secs(30)).await {
        Ok(data) => Json(data).into_response(),
        Err(err) => json_error(StatusCode::SERVICE_UNAVAILABLE, err),
    }
}

async fn handle_desktop_youtube_metadata(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, true) {
        return resp;
    }
    let Some(sidecar) = state.sidecar.clone() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "Sidecar Python indisponível.");
    };
    match sidecar.call("youtube_metadata", body, Duration::from_secs(30)).await {
        Ok(data) => Json(data).into_response(),
        Err(err) => json_error(StatusCode::SERVICE_UNAVAILABLE, err),
    }
}

async fn handle_desktop_align_post(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(resp) = check_loopback_origin(&headers, true) {
        return resp;
    }
    let Some(sidecar) = state.sidecar.clone() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "Sidecar Whisper indisponível.");
    };
    let audio_filename = body["audioFilename"].as_str().unwrap_or_default().trim().to_string();
    let plain_lyrics = body["plainLyrics"].as_str().unwrap_or_default().trim().to_string();
    if !valid_safe_media_name(&audio_filename) || plain_lyrics.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Arquivo de áudio ou letra inválidos.");
    }
    let audio_path = state.music_dir().join(&audio_filename);
    if fs::metadata(&audio_path).await.is_err() {
        return json_error(StatusCode::NOT_FOUND, "Arquivo de áudio não encontrado.");
    }
    let job_id = uuid::Uuid::new_v4().to_string();
    let now = now_secs_f64();
    {
        let mut jobs = state.align_jobs.lock().await;
        jobs.retain(|_, v| {
            let terminal = matches!(v["stage"].as_str(), Some("done" | "error" | "missing"));
            !terminal || (now - v["created"].as_f64().unwrap_or(0.0)) <= ALIGN_JOB_TTL_SECS
        });
        if jobs.len() >= MAX_ALIGN_JOBS {
            let drop_key = jobs
                .iter()
                .find(|(_, v)| matches!(v["stage"].as_str(), Some("done" | "error" | "missing")))
                .map(|(k, _)| k.clone());
            if let Some(k) = drop_key {
                jobs.remove(&k);
            }
        }
        jobs.insert(
            job_id.clone(),
            json!({
                "id": job_id,
                "stage": "starting",
                "progress": 10,
                "message": "Iniciando alinhamento em subprocesso isolado…",
                "created": now,
            }),
        );
    }
    let state_bg = state.clone();
    let job_id_bg = job_id.clone();
    tokio::spawn(async move {
        let res = sidecar
            .call(
                "whisper_align",
                json!({ "audioPath": audio_path.to_string_lossy(), "plainLyrics": plain_lyrics }),
                Duration::from_secs(330),
            )
            .await;
        let mut jobs = state_bg.align_jobs.lock().await;
        if let Some(entry) = jobs.get_mut(&job_id_bg) {
            match res {
                Ok(data) => {
                    entry["stage"] = json!("done");
                    entry["progress"] = json!(100);
                    entry["message"] = json!("Alinhamento concluído.");
                    entry["result"] = data;
                }
                Err(err) => {
                    entry["stage"] = json!("error");
                    entry["message"] = json!(err);
                }
            }
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "id": job_id, "stage": "starting" }))).into_response()
}

async fn handle_desktop_align_get(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    AxumPath(job_id): AxumPath<String>,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let jobs = state.align_jobs.lock().await;
    match jobs.get(&job_id) {
        Some(job) => Json(job.clone()).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Processamento não encontrado."),
    }
}

fn static_mime_for_file(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("webp") => "image/webp",
        Some("ttf") => "font/ttf",
        Some("woff2") => "font/woff2",
        Some("otf") => "font/otf",
        Some("txt") | Some("md") => "text/plain; charset=utf-8",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

fn resolve_allowed_static(root: &std::path::Path, raw_path: &str) -> Option<PathBuf> {
    if raw_path.contains('\\') || raw_path.contains('\0') || raw_path.contains("..") {
        return None;
    }
    let rel = raw_path.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || p.starts_with('.')) {
        return None;
    }
    let allowed = if parts.len() == 1 {
        STATIC_ROOT_FILES.contains(&parts[0])
    } else {
        let ext = parts
            .last()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match parts[0] {
            "audio" => matches!(ext.as_str(), "js" | "css" | "txt" | "md"),
            "fonts" => matches!(ext.as_str(), "ttf" | "woff2" | "otf" | "txt"),
            "branding" => matches!(ext.as_str(), "svg" | "png" | "ico" | "webp"),
            "sounds" => matches!(ext.as_str(), "mp3" | "wav" | "ogg"),
            _ => false,
        }
    };
    if !allowed {
        return None;
    }
    let mut candidate = root.to_path_buf();
    for p in parts {
        candidate.push(p);
    }
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

async fn handle_desktop_static(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    if !state.allow_loopback_admin || !is_loopback_ip(addr.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(root) = &state.static_root else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(file_path) = resolve_allowed_static(root, req.uri().path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match fs::read(&file_path).await {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, HeaderValue::from_static(static_mime_for_file(&file_path)))],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn build_router(state: Arc<ServerState>) -> Router {
    Router::new()
        .route("/", get(handle_root_or_desktop))
        .route("/remote", get(handle_remote_page))
        .route("/remote/", get(handle_remote_page))
        .route("/api/health", get(handle_health))
        .route("/api/capabilities", get(handle_capabilities))
        .route("/api/build-mode", get(handle_build_mode))
        .route(
            "/api/library",
            get(handle_desktop_library_get).post(handle_desktop_library_post),
        )
        .route("/api/library/{id}", delete(handle_desktop_library_delete))
        .route("/api/files/{name}", put(handle_desktop_file_put))
        .route(
            "/api/mvsep/config",
            get(handle_desktop_mvsep_get).post(handle_desktop_mvsep_post),
        )
        .route("/api/youtube/status", get(handle_desktop_youtube_status))
        .route("/api/youtube/search", post(handle_desktop_youtube_search))
        .route("/api/youtube/metadata", post(handle_desktop_youtube_metadata))
        .route("/api/auto-sync/align", post(handle_desktop_align_post))
        .route("/api/auto-sync/align/{id}", get(handle_desktop_align_get))
        .route("/music/{name}", get(handle_desktop_music))
        .route("/api/remote/ws", get(handle_ws))
        .fallback(handle_desktop_static)
        .route(
            "/api/remote/state",
            get(handle_get_state).post(handle_admin_state_post),
        )
        .route("/api/remote/library", get(handle_get_library))
        .route("/api/remote/media/{name}", get(handle_get_remote_media))
        .route(
            "/api/remote/microphone",
            get(handle_get_microphone).post(handle_post_microphone),
        )
        .route("/api/remote/mvsep/config", post(handle_post_mvsep_config))
        .route(
            "/api/remote/transfers",
            get(handle_admin_transfers).post(handle_create_transfer),
        )
        .route("/api/remote/transfers/{id}", get(handle_get_transfer))
        .route(
            "/api/remote/transfers/{id}/media/{name}",
            put(handle_upload_chunk),
        )
        .route(
            "/api/remote/transfers/{id}/ready",
            post(handle_transfer_ready),
        )
        .route("/api/remote/control", post(handle_post_control))
        .route("/api/remote/request", post(handle_post_request))
        .route("/api/remote/request/{id}", get(handle_get_request))
        .route("/api/remote/requests", get(handle_admin_requests))
        .route(
            "/api/remote/requests/{id}/decision",
            post(handle_admin_request_decision),
        )
        .route("/api/remote/host-info", get(handle_admin_host_info))
        .route("/api/remote/rotate", post(handle_admin_rotate))
        .route("/api/remote/commands", get(handle_admin_commands))
        .route("/api/remote/webrtc/session", get(handle_webrtc_session))
        .route(
            "/api/remote/webrtc/offer",
            get(handle_webrtc_offer_get).post(handle_webrtc_offer_post),
        )
        .route(
            "/api/remote/webrtc/answer",
            get(handle_webrtc_answer_get).post(handle_webrtc_answer_post),
        )
        .route("/api/remote/webrtc/candidate", post(handle_webrtc_candidate))
        .route("/api/remote/webrtc/reset", post(handle_webrtc_reset))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_middleware,
        ))
        .with_state(state)
}

impl HostHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn state(&self) -> &Arc<ServerState> {
        &self.state
    }

    pub async fn admin_api(&self, path: &str, method: &str, body: Option<Value>) -> Result<Value, String> {
        self.state.admin_api(path, method, body).await
    }

    pub async fn refresh_address(&self) {
        let addr = lan_address();
        if !addr.is_empty() {
            *self.state.address.write().await = addr;
        }
    }
}

pub async fn start_listener(bind: SocketAddr, config: HostConfig) -> Result<HostHandle, String> {
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|err| format!("Não consegui abrir o servidor VoxStage em {bind}: {err}"))?;
    let local_addr = listener.local_addr().map_err(|err| err.to_string())?;
    let mut config = config;
    config.port = local_addr.port();
    let state = ServerState::new(config);
    let app = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Ok(HostHandle { state, local_addr })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    async fn spawn_test_server(allow_loopback_admin: bool) -> (HostHandle, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("voxstage-axum-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("music")).await.unwrap();
        let handle = start_listener(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            HostConfig {
                data_dir: dir.clone(),
                host_type: "tv".to_string(),
                port: 0,
                remote_html: b"<html>remote</html>".to_vec(),
                static_root: None,
                allow_loopback_admin,
                on_save_mvsep_key: None,
                on_read_mvsep_key: None,
                sidecar: None,
            },
        )
        .await
        .unwrap();
        let token = handle.state().token.read().await.clone();
        (handle, dir, token)
    }

    #[tokio::test]
    async fn capabilities_headers_and_auth() {
        let (handle, dir, token) = spawn_test_server(false).await;
        let base = format!("http://{}", handle.local_addr());
        let client = reqwest::Client::new();

        let cap = client.get(format!("{base}/api/capabilities")).send().await.unwrap();
        assert_eq!(cap.status(), 200);
        assert_eq!(cap.headers().get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(cap.headers().get("x-frame-options").unwrap(), "DENY");
        let body: Value = cap.json().await.unwrap();
        assert_eq!(body["ws"], true);
        assert_eq!(body["server"], "voxstage-rust");

        // Unauthenticated remote endpoints must return 401
        for path in ["/api/remote/state", "/api/remote/library", "/api/remote/webrtc/session"] {
            let resp = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(resp.status(), 401, "expected 401 for {path}");
        }

        // Valid bearer works
        let state_resp = client
            .get(format!("{base}/api/remote/state"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(state_resp.status(), 200);

        let _ = fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn transfer_uuid_ending_in_a_d_e_and_range_media() {
        let (handle, dir, token) = spawn_test_server(false).await;
        let base = format!("http://{}", handle.local_addr());
        let client = reqwest::Client::new();

        let song_id = "11111111-1111-4111-8111-11111111111a";
        let media_name = "22222222-2222-4222-8222-22222222222e.wav";
        // Reject .html extension
        let bad = client
            .post(format!("{base}/api/remote/transfers"))
            .bearer_auth(&token)
            .json(&json!({ "song": { "id": song_id, "title": "Bad", "inst": "33333333-3333-4333-8333-333333333333.html" } }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 400);

        let created: Value = client
            .post(format!("{base}/api/remote/transfers"))
            .bearer_auth(&token)
            .json(&json!({ "song": { "id": song_id, "title": "Hex Test", "inst": media_name } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tid = created["id"].as_str().unwrap();

        let chunk = b"0123456789abcdef";
        let put_resp = client
            .put(format!("{base}/api/remote/transfers/{tid}/media/{media_name}"))
            .bearer_auth(&token)
            .header("X-Offset", "0")
            .header("X-Total", chunk.len().to_string())
            .body(chunk.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(put_resp.status(), 200);

        let ready_resp = client
            .post(format!("{base}/api/remote/transfers/{tid}/ready"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(ready_resp.status(), 200);

        let lib: Vec<Value> = client
            .get(format!("{base}/api/remote/library"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib.len(), 1);
        let saved_media = lib[0]["inst"].as_str().unwrap();

        let range_resp = client
            .get(format!("{base}/api/remote/media/{saved_media}"))
            .bearer_auth(&token)
            .header("Range", "bytes=4-9")
            .send()
            .await
            .unwrap();
        assert_eq!(range_resp.status(), 206);
        assert_eq!(&range_resp.bytes().await.unwrap()[..], b"456789");

        let _ = fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn webrtc_ownership_and_reset_scoping() {
        let (handle, dir, token) = spawn_test_server(true).await;
        let base = format!("http://{}", handle.local_addr());
        let client = reqwest::Client::new();

        let offer1: Value = client
            .post(format!("{base}/api/remote/webrtc/offer"))
            .bearer_auth(&token)
            .json(&json!({ "offer": { "type": "offer", "sdp": "v=0" }, "candidates": [] }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let oid1 = offer1["offerId"].as_str().unwrap().to_string();

        // Second phone without takeover gets 409
        let hijack = client
            .post(format!("{base}/api/remote/webrtc/offer"))
            .bearer_auth(&token)
            .json(&json!({ "offer": { "type": "offer", "sdp": "v=0" }, "candidates": [] }))
            .send()
            .await
            .unwrap();
        assert_eq!(hijack.status(), 409);

        // Wrong offerId reset is ignored
        let ignored: Value = client
            .post(format!("{base}/api/remote/webrtc/reset"))
            .bearer_auth(&token)
            .json(&json!({ "offerId": "wrong" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ignored["ignored"], true);

        // Matching offerId reset clears session
        let cleared: Value = client
            .post(format!("{base}/api/remote/webrtc/reset"))
            .bearer_auth(&token)
            .json(&json!({ "offerId": oid1 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cleared["ok"], true);

        let _ = fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn request_decision_preserves_singer_and_queues() {
        let (handle, dir, token) = spawn_test_server(false).await;
        let base = format!("http://{}", handle.local_addr());
        let client = reqwest::Client::new();

        let song_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaad";
        fs::write(
            dir.join("library.json"),
            serde_json::to_vec(&json!([{ "id": song_id, "title": "Song", "artist": "Art", "hidden": false }])).unwrap(),
        )
        .await
        .unwrap();

        let req: Value = client
            .post(format!("{base}/api/remote/request"))
            .bearer_auth(&token)
            .json(&json!({ "songId": song_id, "singerName": "Mariana" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(req["singerName"], "Mariana");
        assert_eq!(req["status"], "approved");

        let cmds = handle
            .admin_api("/api/remote/commands", "GET", None)
            .await
            .unwrap();
        assert_eq!(cmds["commands"][0]["action"], "queue");
        assert_eq!(cmds["commands"][0]["singerName"], "Mariana");

        // Test pending decision path (also must queue, never interrupt active song with "play")
        let pending: Value = client
            .post(format!("{base}/api/remote/request"))
            .bearer_auth(&token)
            .json(&json!({ "title": "Nova Música", "singerName": "Carlos" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pending["status"], "pending");
        let pid = pending["id"].as_str().unwrap();
        let rejected = handle
            .admin_api(
                &format!("/api/remote/requests/{pid}/decision"),
                "POST",
                Some(json!({ "decision": "reject" })),
            )
            .await
            .unwrap();
        assert_eq!(rejected["status"], "rejected");

        let _ = fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn websocket_requires_auth_and_pushes_state() {
        use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};

        let (handle, dir, token) = spawn_test_server(false).await;
        let ws_url = format!("ws://{}/api/remote/ws", handle.local_addr());

        // 1. Wrong token must receive Unauthorized error and close
        let (mut bad_ws, _) = connect_async(&ws_url).await.expect("ws connect should succeed");
        bad_ws
            .send(WsMessage::Text(json!({ "type": "auth", "token": "wrong" }).to_string().into()))
            .await
            .unwrap();
        let reply = timeout(Duration::from_secs(2), bad_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let parsed: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        assert_eq!(parsed["type"], "error");
        assert_eq!(parsed["error"], "Unauthorized");

        // 2. Valid auth frame receives initial state snapshot + live broadcast push
        let (mut ok_ws, _) = connect_async(&ws_url).await.expect("ws connect should succeed");
        ok_ws
            .send(WsMessage::Text(json!({ "type": "auth", "token": token }).to_string().into()))
            .await
            .unwrap();
        let initial = timeout(Duration::from_secs(2), ok_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let initial_val: Value = serde_json::from_str(initial.to_text().unwrap()).unwrap();
        assert_eq!(initial_val["type"], "state");

        handle
            .admin_api(
                "/api/remote/state",
                "POST",
                Some(json!({ "title": "Ao Vivo", "playing": true, "singer": "João" })),
            )
            .await
            .unwrap();

        let pushed = timeout(Duration::from_secs(2), ok_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let pushed_val: Value = serde_json::from_str(pushed.to_text().unwrap()).unwrap();
        assert_eq!(pushed_val["type"], "state");
        assert_eq!(pushed_val["data"]["title"], "Ao Vivo");
        assert_eq!(pushed_val["data"]["singer"], "João");

        let _ = fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn desktop_static_library_upload_csrf_and_mvsep() {
        let dir = std::env::temp_dir().join(format!("voxstage-desktop-{}", uuid::Uuid::new_v4()));
        let static_dir = dir.join("static");
        fs::create_dir_all(dir.join("music")).await.unwrap();
        fs::create_dir_all(&static_dir).await.unwrap();
        fs::write(static_dir.join("index.html"), b"<html>ok</html>").await.unwrap();
        fs::write(static_dir.join("app.js"), b"console.log('ok');").await.unwrap();
        fs::write(static_dir.join("server.py"), b"# secret").await.unwrap();

        let saved_key = Arc::new(StdMutex::new(Option::<String>::None));
        let key_write = saved_key.clone();
        let key_read = saved_key.clone();
        let handle = start_listener(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            HostConfig {
                data_dir: dir.clone(),
                host_type: "pc".to_string(),
                port: 0,
                remote_html: b"<html>remote</html>".to_vec(),
                static_root: Some(static_dir),
                allow_loopback_admin: true,
                on_save_mvsep_key: Some(Arc::new(move |k| {
                    *key_write.lock().unwrap() = if k.is_empty() { None } else { Some(k) };
                    Ok(())
                })),
                on_read_mvsep_key: Some(Arc::new(move || Ok(key_read.lock().unwrap().clone()))),
                sidecar: None,
            },
        )
        .await
        .unwrap();
        let base = format!("http://{}", handle.local_addr());
        let client = reqwest::Client::new();

        // Allowlist serves app.js and blocks server.py
        assert_eq!(client.get(format!("{base}/app.js")).send().await.unwrap().status(), 200);
        assert_eq!(client.get(format!("{base}/server.py")).send().await.unwrap().status(), 404);

        // CSRF guard rejects foreign Origin and text/plain with Origin
        assert_eq!(
            client
                .post(format!("{base}/api/library"))
                .header("Origin", "https://evil.example")
                .header("Content-Type", "application/json")
                .body("{\"id\":\"abc\"}")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            client
                .post(format!("{base}/api/library"))
                .header("Origin", format!("{base}"))
                .header("Content-Type", "text/plain")
                .body("{\"id\":\"abc\"}")
                .send()
                .await
                .unwrap()
                .status(),
            415
        );

        // PUT /api/files rejects .html and accepts .wav
        let bad_name = format!("{}.html", uuid::Uuid::new_v4());
        assert_eq!(
            client.put(format!("{base}/api/files/{bad_name}")).body(b"<x>".to_vec()).send().await.unwrap().status(),
            400
        );
        let shared = format!("{}.wav", uuid::Uuid::new_v4());
        assert_eq!(
            client.put(format!("{base}/api/files/{shared}")).body(b"RIFFWAVE".to_vec()).send().await.unwrap().status(),
            201
        );

        // Reference-counted DELETE keeps shared media until last referencing song is gone
        let id1 = uuid::Uuid::new_v4().to_string();
        let id2 = uuid::Uuid::new_v4().to_string();
        for id in [&id1, &id2] {
            let resp = client
                .post(format!("{base}/api/library"))
                .json(&json!({ "id": id, "title": "Ref", "inst": shared }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 201);
        }
        assert_eq!(client.delete(format!("{base}/api/library/{id1}")).send().await.unwrap().status(), 200);
        assert!(dir.join("music").join(&shared).is_file());
        assert_eq!(client.delete(format!("{base}/api/library/{id2}")).send().await.unwrap().status(), 200);
        assert!(!dir.join("music").join(&shared).exists());

        // MVSep config hook
        let before: Value = client.get(format!("{base}/api/mvsep/config")).send().await.unwrap().json().await.unwrap();
        assert_eq!(before["configured"], false);
        assert_eq!(
            client.post(format!("{base}/api/mvsep/config")).json(&json!({ "token": "mvsep_secret_123456" })).send().await.unwrap().status(),
            200
        );
        let after: Value = client.get(format!("{base}/api/mvsep/config")).send().await.unwrap().json().await.unwrap();
        assert_eq!(after["configured"], true);

        let _ = fs::remove_dir_all(dir).await;
    }
}
