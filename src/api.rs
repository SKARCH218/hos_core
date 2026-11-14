//! HTTP API (voice_server.py의 Flask 라우트 1:1 대응)

use axum::{
    body::Bytes,
    extract::{ConnectInfo, Path, Request, State},
    http::{header, HeaderMap, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::agent::HosAgent;
use crate::auth::{self, AuthStore, Identity, Role};
use crate::config::Config;
use crate::devices::DeviceStore;
use crate::logbuf::LogBuffer;
use crate::mqtt::MqttState;
use crate::settings::{self, SettingsPatch, SettingsStore};
use crate::stt::Stt;
use crate::system;
use crate::tools;
use crate::tts;

pub struct AppState {
    pub cfg: Config,
    pub devices: DeviceStore,
    pub settings: Arc<SettingsStore>,
    pub agent: HosAgent,
    pub mqtt_state: Arc<MqttState>,
    pub stt: Stt,
    pub logs: Arc<LogBuffer>,
    pub mcp: Arc<crate::mcp::McpManager>,
    pub auth: Arc<AuthStore>,
    pub events: Arc<crate::proactive::EventStore>,
    pub proactive: Arc<crate::proactive::ProactiveState>,
    /// 사용자 수락을 기다리는 시스템 명령 (os_control).
    pub pending_cmd: Arc<crate::os_control::PendingCommands>,
    /// 키오스크 화면에 띄울 "무엇을 듣고 어떤 도구를 골랐는지" 기록.
    pub activity: Arc<crate::activity::ActivityLog>,
    /// 받은 편지함에서 막 올라온 메일. 능동 루프가 상황으로 집어 간다.
    pub mail: Arc<crate::mail::MailWatcher>,
}

/// static/ 전체를 **컴파일 시점에** 바이너리에 박는다. 배포가 파일 하나로 끝난다.
///
/// 주의: static/에 **새 파일을 추가해도 cargo는 변경을 알아채지 못한다.**
/// 그대로 `cargo build`를 돌리면 "Finished"만 뜨고 새 파일은 바이너리에 안 들어가
/// 전부 404가 된다(실제로 PWA 파일들을 추가하고 그렇게 됐다).
/// 파일을 추가했으면 이 파일을 `touch` 해서 재빌드를 강제할 것.
#[derive(rust_embed::RustEmbed)]
#[folder = "static/"]
struct Assets;

/// TV 가 그림을 받아갈 평문 HTTP 라우터. **읽기 전용이고 이것 하나뿐이다.**
///
/// 왜 HTTPS 가 아닌가:
///   TV(UNO R4)는 인증서를 제대로 검증할 수단이 없다. 검증을 끄고 HTTPS 를 쓰는 것은
///   HTTPS 를 쓰는 척하는 것일 뿐이라, 차라리 평문으로 두고 **무엇이 오가는지 분명히**
///   하는 편이 정직하다.
///
/// 왜 안전한가:
///   내보내는 것은 미리 그려 둔 화면 그림뿐이다. 집 안 핫스팟에서만 닿고,
///   API·설정·로그는 이 라우터에 아예 없다. 비밀이 샐 경로가 없다.
pub fn build_tv_router() -> Router {
    Router::new().route("/tv/{name}", get(api_tv_image))
}

/// 미리 그려 둔 RGB565 화면을 그대로 돌려준다.
///
/// 왜 JPEG 가 아닌가: TV 의 가용 램이 21KB 라 JPEG 를 통째로 받아 디코드할 수 없다.
/// 생 RGB565 는 한 줄이 960바이트라, 받는 족족 그리면 램을 거의 안 쓴다.
async fn api_tv_image(Path(name): Path<String>) -> impl IntoResponse {
    // 경로를 그대로 쓰지 않는다. 이름만 받아 고정된 자리에서 찾는다.
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        || name.contains("..")
    {
        return (StatusCode::BAD_REQUEST, "bad name").into_response();
    }
    match Assets::get(&format!("tv/{name}")) {
        Some(f) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
            f.data.into_owned(),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "no such screen").into_response(),
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    // 권한을 핸들러마다 확인하면 언젠가 하나를 빼먹는다. 그래서 라우트를 등급별로 묶고
    // 그룹 단위로 검사 미들웨어를 건다. 새 라우트는 반드시 어느 한 그룹에 들어가야 한다.

    // (1) 인증 없이 접근 가능: 로그인/상태 조회. 최초 설정도 여기서 한다.
    let public: Router<Arc<AppState>> = Router::new()
        .route("/api/auth/status", get(api_auth_status))
        .route("/api/auth/login", post(api_auth_login))
        .route("/api/auth/logout", post(api_auth_logout))
        .route("/api/auth/setup", post(api_auth_setup));

    // (2) 조회·기기 제어: 집 안(핫스팟)이면 로그인 없이도 되고, 밖에서는 로그인이 필요하다.
    let operate: Router<Arc<AppState>> = Router::new()
        .route("/api/devices", get(api_devices_get))
        .route("/api/rooms", get(api_rooms_get))
        .route("/api/aircon", get(api_aircon_get))
        .route("/api/washer", get(api_washer_get))
        .route("/api/system", get(api_system_get))
        .route("/api/logs", get(api_logs_get))
        .route("/api/activity", get(api_activity_get))
        .route("/api/mcp", get(api_mcp_get))
        .route("/api/settings", get(api_settings_get))
        .route("/api/rooms/{room_id}/light/control", post(api_light_control))
        .route("/api/rooms/{room_id}/curtain/control", post(api_curtain_control))
        .route("/api/rooms/{room_id}/tv/control", post(api_tv_control))
        .route("/api/curtains", get(api_curtains_get))
        .route("/api/room-states", get(api_room_states_get))
        .route("/api/aircon/control", post(api_aircon_control))
        .route("/api/washer/control", post(api_washer_control))
        .route("/api/induction", get(api_induction_get))
        .route("/api/induction/control", post(api_induction_control))
        .route("/api/dryer", get(api_dryer_get))
        .route("/api/dryer/control", post(api_dryer_control))
        .route("/api/appliances", get(api_appliances_get))
        .route("/api/appliances/control", post(api_appliance_control))
        .route("/api/suggestion", get(api_suggestion_get))
        .route("/api/suggestion/accept", post(api_suggestion_accept))
        .route("/api/suggestion/dismiss", post(api_suggestion_dismiss))
        .route("/api/events", get(api_events_get).post(api_events_post))
        .route("/api/events/{id}", delete(api_events_delete))
        .route("/api/automations", get(api_automations_get))
        .route("/api/automations/{id}", delete(api_automations_delete))
        .route("/api/voice", post(api_voice))
        .route("/api/voice/wake", post(api_voice_wake))
        .route("/api/voice/wake-text", post(api_voice_wake_text))
        .route("/api/text", post(api_text))
        .layer(middleware::from_fn_with_state(state.clone(), require_operate));

    // (3) 시스템 변경: 어디서 접속했든 마스터 로그인이 필요하다.
    let master: Router<Arc<AppState>> = Router::new()
        .route("/api/rooms", post(api_rooms_post))
        .route("/api/rooms/{room_id}", delete(api_rooms_delete))
        .route("/api/rooms/{room_id}/devices", post(api_room_devices_post))
        .route("/api/rooms/{room_id}/devices/{device_id}", delete(api_room_devices_delete))
        .route("/api/standalone-devices", post(api_standalone_devices_post))
        .route("/api/standalone-devices/{device_id}", delete(api_standalone_devices_delete))
        .route("/api/settings", post(api_settings_post))
        .route("/api/settings/ping", post(api_settings_ping))
        .route("/api/settings/tts-test", post(api_tts_test))
        .route("/api/calendar/sync", post(api_calendar_sync))
        .route("/api/mail/test", post(api_mail_test))
        .route("/api/mail/simulate", post(api_mail_simulate))
        .route("/api/settings/wake-test", post(api_wake_test))
        .route("/api/users", get(api_users_get).post(api_users_post))
        .route("/api/users/{username}", delete(api_users_delete))
        .route("/api/mcp/servers", post(api_mcp_add))
        .route("/api/mcp/computers", post(api_mcp_add_computer))
        .route("/api/command/pending", get(api_command_pending))
        .route("/api/command/approve", post(api_command_approve))
        .route("/api/command/dismiss", post(api_command_dismiss))
        .route("/api/mcp/servers/{id}", delete(api_mcp_delete))
        .route("/api/mcp/servers/{id}/reconnect", post(api_mcp_reconnect))
        // Node-RED는 플로우로 무엇이든 할 수 있으므로 마스터 전용이다.
        .route("/nodered", any(crate::nodered::proxy))
        .route("/nodered/", any(crate::nodered::proxy))
        .route("/nodered/{*rest}", any(crate::nodered::proxy))
        .route("/nodered-api/", any(crate::nodered::proxy))
        .route("/nodered-api/{*rest}", any(crate::nodered::proxy))
        .layer(middleware::from_fn_with_state(state.clone(), require_master));

    Router::new()
        .merge(public)
        .merge(operate)
        .merge(master)
        .fallback(static_handler)
        .with_state(state)
}

/// 요청의 신원을 판별한다. 쿠키의 세션이 우선이고, 없으면 접속 IP로 집 안 여부를 본다.
fn identify_from(state: &AppState, headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> Identity {
    let cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    if let Some(token) = auth::session_token_from_cookies(cookie) {
        if let Some(user) = state.auth.user_for_token(&token) {
            return Identity::User(user);
        }
    }
    // 핫스팟·루프백 + 설정에 적힌 집 안 대역(예: 집 공유기)까지 집 안으로 본다.
    let home = state.settings.get().home_networks;
    match peer {
        Some(addr) if auth::is_home_network_with(addr.ip(), &home) => Identity::LocalGuest,
        _ => Identity::Anonymous,
    }
}

fn identify(state: &AppState, req: &Request) -> Identity {
    let peer = req.extensions().get::<ConnectInfo<std::net::SocketAddr>>().map(|ConnectInfo(a)| *a);
    identify_from(state, req.headers(), peer)
}

/// 조회·제어 그룹 관문. 판별한 신원을 뒤쪽 핸들러가 쓸 수 있게 확장에 넣어 둔다.
async fn require_operate(State(state): State<Arc<AppState>>, mut req: Request, next: Next) -> Response {
    let identity = identify(&state, &req);
    if !identity.may_operate() {
        return unauthorized("로그인이 필요합니다.");
    }
    req.extensions_mut().insert(identity);
    next.run(req).await
}

/// 시스템 변경 그룹 관문.
async fn require_master(State(state): State<Arc<AppState>>, mut req: Request, next: Next) -> Response {
    let identity = identify(&state, &req);
    if !identity.is_master() {
        return unauthorized("이 작업은 마스터 계정으로 로그인해야 합니다.");
    }
    req.extensions_mut().insert(identity);
    next.run(req).await
}

fn unauthorized(msg: &str) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"success": false, "error": msg}))).into_response()
}


// ===================== 인증 =====================

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct SetupBody {
    username: String,
    display_name: Option<String>,
    password: String,
}

#[derive(Deserialize)]
struct CreateUserBody {
    username: String,
    display_name: Option<String>,
    password: String,
    role: Option<String>,
    allowed_rooms: Option<Vec<String>>,
}

/// 지금 이 요청이 어떤 신원인지, 최초 설정이 필요한지 알려준다.
/// 프론트엔드는 이걸 보고 로그인 화면/설정 화면/정상 화면을 고른다.
async fn api_auth_status(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Json<Value> {
    let from_home = auth::is_home_network(peer.ip());
    let identity = identify_from(&state, &headers, Some(peer));
    let (kind, username) = match &identity {
        Identity::User(u) => ("user", Some(u.username.clone())),
        Identity::LocalGuest => ("local_guest", None),
        Identity::Anonymous => ("anonymous", None),
    };
    Json(json!({
        "needs_setup": state.auth.needs_setup(),
        "kind": kind,
        "username": username,
        "label": identity.label(),
        "is_master": identity.is_master(),
        "may_operate": identity.may_operate(),
        "allowed_rooms": identity.allowed_rooms(),
        "from_home_network": from_home,
    }))
}

async fn api_auth_login(State(state): State<Arc<AppState>>, Json(body): Json<LoginBody>) -> Response {
    match state.auth.login(&body.username, &body.password) {
        Ok(token) => {
            // HttpOnly로 스크립트가 못 읽게 하고, HTTPS 전용(Secure)으로 둔다.
            let cookie = format!(
                "{}={}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={}",
                auth::SESSION_COOKIE,
                token,
                60 * 60 * 24 * 7
            );
            (
                StatusCode::OK,
                [(header::SET_COOKIE, cookie)],
                Json(json!({"success": true})),
            )
                .into_response()
        }
        Err(e) => (StatusCode::UNAUTHORIZED, Json(json!({"success": false, "error": e.to_string()}))).into_response(),
    }
}

async fn api_auth_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    if let Some(token) = auth::session_token_from_cookies(cookie) {
        state.auth.logout(&token);
    }
    let clear = format!("{}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0", auth::SESSION_COOKIE);
    (StatusCode::OK, [(header::SET_COOKIE, clear)], Json(json!({"success": true}))).into_response()
}

/// 최초 1회 마스터 계정 생성. 계정이 이미 있으면 거부한다(이 경로로 권한을 새로 만들 수 없게).
async fn api_auth_setup(State(state): State<Arc<AppState>>, Json(body): Json<SetupBody>) -> Response {
    if !state.auth.needs_setup() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"success": false, "error": "이미 계정이 있습니다. 로그인해 주세요."})),
        )
            .into_response();
    }
    match state.auth.create_user(
        &body.username,
        body.display_name.as_deref().unwrap_or(""),
        &body.password,
        Role::Master,
        vec!["*".to_string()],
    ) {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e.to_string()}))).into_response(),
    }
}

async fn api_users_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    // 해시가 절대 밖으로 나가지 않도록 redacted 표현만 쓴다.
    let users: Vec<Value> = state.auth.list_users().iter().map(|u| u.redacted()).collect();
    Json(json!({"users": users}))
}

async fn api_users_post(State(state): State<Arc<AppState>>, Json(body): Json<CreateUserBody>) -> Response {
    let role = match body.role.as_deref() {
        Some("master") => Role::Master,
        _ => Role::Member,
    };
    let rooms = body.allowed_rooms.unwrap_or_default();
    match state.auth.create_user(
        &body.username,
        body.display_name.as_deref().unwrap_or(""),
        &body.password,
        role,
        rooms,
    ) {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e.to_string()}))).into_response(),
    }
}

async fn api_users_delete(State(state): State<Arc<AppState>>, Path(username): Path<String>) -> Response {
    match state.auth.delete_user(&username) {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e.to_string()}))).into_response(),
    }
}


#[derive(Deserialize)]
struct McpServerBody {
    id: String,
    name: Option<String>,
    command: String,
    args: Option<Vec<String>>,
    enabled: Option<bool>,
}

async fn api_mcp_add(State(state): State<Arc<AppState>>, Json(body): Json<McpServerBody>) -> Response {
    let name = body.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| body.id.clone());
    let cfg = crate::mcp::McpServerConfig {
        id: body.id,
        name,
        command: body.command,
        args: body.args.unwrap_or_default(),
        enabled: body.enabled.unwrap_or(true),
    };
    match state.mcp.add_server(cfg).await {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

/// 집 안의 다른 컴퓨터를 등록한다 (기획서 §5.2 컴퓨터 목록).
///
/// 사용자가 ssh 명령을 손으로 쓰게 하지 않는 이유가 있다. BatchMode를 빠뜨리면
/// ssh가 비밀번호를 물어 MCP stdin을 먹고 기동이 멈추고, StrictHostKeyChecking을
/// no로 쓰면 중간자 공격이 그냥 통과한다. 그래서 주소와 공개할 경로만 받고
/// 명령은 HOS가 조립한다.
#[derive(Deserialize)]
struct RemoteComputerBody {
    id: String,
    name: Option<String>,
    /// user@host 형태. 예: kimtaehun@192.168.8.186
    host: String,
    /// 그 컴퓨터에서 에이전트에게 열어줄 경로. 여기 밖은 보이지 않는다.
    allowed_path: String,
}

async fn api_mcp_add_computer(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RemoteComputerBody>,
) -> Response {
    let path = body.allowed_path.trim();
    if path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": "에이전트에게 열어줄 경로를 입력해주세요."})),
        )
            .into_response();
    }
    let name = body.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| body.id.clone());

    let cfg = match crate::mcp::build_ssh_server(
        body.id,
        name,
        &body.host,
        "npx",
        &[
            "-y".to_string(),
            "@modelcontextprotocol/server-filesystem".to_string(),
            path.to_string(),
        ],
    ) {
        Ok(c) => c,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response()
        }
    };

    match state.mcp.add_server(cfg).await {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

async fn api_mcp_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match state.mcp.remove_server(&id).await {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

async fn api_mcp_reconnect(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match state.mcp.reconnect(&id).await {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

async fn static_handler(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(content) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string())], content.data.into_owned()).into_response()
        }
        None => (StatusCode::NOT_FOUND, "404 Not Found").into_response(),
    }
}

/// 관제 대시보드의 CPU/RAM/온도/가동시간 카드용. /proc, /sys에서 읽은 실제 값만 담는다
/// (읽을 수 없는 항목은 null이고, 프론트는 그 카드를 숨긴다).
/// MCP 서버 목록과 각 서버가 제공하는 도구를 보여준다.
/// 조회는 집 안이면 되지만, 추가/삭제는 마스터 전용 그룹에 있다
/// (서버 등록은 곧 젯슨에서 임의 명령을 실행하는 것이라서).
async fn api_mcp_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let statuses = state.mcp.statuses();
    let connected = statuses.iter().filter(|s| s.state == "connected").count();
    let tool_count: usize = statuses.iter().map(|s| s.tool_names.len()).sum();
    Json(json!({
        "servers": statuses,
        "connected_count": connected,
        "tool_count": tool_count,
        "config_path": state.mcp.config_path(),
        "editable_from_web": true,
    }))
}


async fn api_induction_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let st = state.mqtt_state.induction_state.lock().await;
    Json(json!({
        "action": st.action.clone().unwrap_or_else(|| "unknown".to_string()),
        "burners": st.burners,
        // 이 값이 false면 UI가 "켜기" 버튼을 비활성으로 보여준다(안 되는 버튼을 두지 않기 위해).
        "allow_remote_on": state.settings.get().induction_allow_remote_on,
    }))
}

async fn api_induction_control(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Json<Value> {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    tracing::info!("[직접 제어] control_induction {args}");
    let allow_on = state.settings.get().induction_allow_remote_on;
    Json(tools::control_induction(&args, &state.cfg, &state.devices, &state.mqtt_state, allow_on).await)
}


async fn api_dryer_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let s = state.mqtt_state.dryer_state.lock().await.clone();
    Json(json!({"power": if s.power.is_empty() { "unknown".to_string() } else { s.power }, "progress": s.progress}))
}

async fn api_dryer_control(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Json<Value> {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    tracing::info!("[직접 제어] control_dryer {args}");
    Json(tools::control_dryer(&args, &state.cfg, &state.devices, &state.mqtt_state).await)
}


// ===================== 집 컴퓨터 명령 (os_control) =====================

async fn api_command_pending(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"pending": state.pending_cmd.get().await}))
}

/// 수락했을 때만 실제로 명령이 돈다. 이 경로 밖에서는 변경 명령이 실행되지 않는다.
async fn api_command_approve(State(state): State<Arc<AppState>>) -> Json<Value> {
    let Some(p) = state.pending_cmd.take().await else {
        return Json(json!({"success": false, "error": "수락할 명령이 없습니다."}));
    };
    // 대기열에 들어간 뒤 설정이 바뀌었을 수 있으므로 실행 직전에 한 번 더 본다.
    if let crate::os_control::Classification::Denied(reason) = crate::os_control::classify(&p.argv) {
        tracing::warn!("[OS 수락] 거부된 명령이라 실행하지 않음: {reason}");
        return Json(json!({"success": false, "error": reason}));
    }
    tracing::info!("[OS 수락] {}", crate::os_control::render(&p.argv));
    match crate::os_control::execute(&p.argv).await {
        Ok(out) => Json(json!({
            "success": true,
            "command": crate::os_control::render(&p.argv),
            "result": crate::os_control::outcome_to_value(&out),
        })),
        Err(e) => Json(json!({"success": false, "error": e})),
    }
}

async fn api_command_dismiss(State(state): State<Arc<AppState>>) -> Json<Value> {
    let had = state.pending_cmd.take().await.is_some();
    Json(json!({"success": had}))
}

// ===================== 자동화 (기획서 §5.6) =====================

/// HOS가 만든 자동화 목록. 사용자가 Node-RED에서 직접 만든 플로우는 보여주지 않는다.
async fn api_automations_get() -> Json<Value> {
    let client = crate::automation::NodeRedClient::default();
    match client.list_automations().await {
        Ok(list) => Json(json!({"automations": list})),
        // Node-RED가 죽어 있어도 패널 전체가 깨지면 안 된다. 이유를 같이 준다.
        Err(e) => Json(json!({"automations": [], "error": e})),
    }
}

async fn api_automations_delete(Path(id): Path<String>) -> Json<Value> {
    let client = crate::automation::NodeRedClient::default();
    match client.delete_automation(&id).await {
        Ok(()) => {
            tracing::info!("[자동화] 삭제됨: {id}");
            Json(json!({"success": true}))
        }
        Err(e) => Json(json!({"success": false, "error": e})),
    }
}

// ===================== 능동 제안 =====================

async fn api_suggestion_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"suggestion": state.proactive.get().await}))
}

/// 제안을 수락했을 때만 실제로 도구가 실행된다.
/// 기획서는 "먼저 제안"이지 "먼저 실행"이 아니므로, 이 경로 밖에서는 절대 실행되지 않는다.
async fn api_suggestion_accept(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Json<Value> {
    let Some(sug) = state.proactive.take().await else {
        return Json(json!({"success": false, "error": "수락할 제안이 없습니다."}));
    };
    let allowed = identity.allowed_rooms();
    let induction_on = state.settings.get().induction_allow_remote_on;

    let mut results = Vec::new();
    for action in &sug.actions {
        // 제안 생성 단계에서 제어 도구만 넘기지만, 수락은 실제 실행이므로 여기서 한 번 더 막는다.
        // 제안에 MCP 같은 도구가 섞여 들어오면 수락 한 번으로 그게 실행되기 때문이다.
        if !tools::CONTROL_TOOL_NAMES.contains(&action.tool.as_str()) {
            tracing::warn!("[능동 수락] 제어 도구가 아니어서 거부함: {}", action.tool);
            results.push(json!({
                "tool": action.tool,
                "result": "제안으로 실행할 수 없는 도구입니다."
            }));
            continue;
        }
        tracing::info!("[능동 수락] {} {}", action.tool, action.args);
        let r = tools::execute_tool(
            &action.tool,
            &action.args,
            &state.cfg,
            &state.devices,
            &state.mqtt_state,
            &state.mcp,
            allowed.as_deref(),
            induction_on,
            // 제안 수락은 제어 도구만 통과한다(위 화이트리스트). 명령 실행 권한은 주지 않는다.
            false,
            &state.pending_cmd,
            &state.settings,
            &state.events,
        )
        .await;
        results.push(json!({"tool": action.tool, "result": r}));
    }
    Json(json!({"success": true, "executed": results}))
}

async fn api_suggestion_dismiss(State(state): State<Arc<AppState>>) -> Json<Value> {
    let had = state.proactive.take().await.is_some();
    Json(json!({"success": had}))
}

#[derive(Deserialize)]
struct EventBody {
    title: String,
    date: String,
    time: Option<String>,
    note: Option<String>,
}

async fn api_events_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"events": state.events.list()}))
}

async fn api_events_post(State(state): State<Arc<AppState>>, Json(body): Json<EventBody>) -> Response {
    match state.events.add(&body.title, &body.date, body.time, body.note) {
        Ok(ev) => Json(json!({"success": true, "event": ev})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

async fn api_events_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match state.events.remove(&id) {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

/// 키오스크 화면이 1초마다 읽는다. seq 가 그대로면 화면을 다시 그리지 않는다.
async fn api_activity_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let (seq, items) = state.activity.snapshot();
    Json(json!({ "seq": seq, "items": items }))
}

async fn api_system_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let mut snap = system::snapshot(&state.cfg, &state.settings.get()).await;
    // 마지막 응답을 어느 LLM 이 만들었는지 함께 돌려준다.
    // 전시에서 인터넷을 끊어 보일 때 "집 안으로 넘어갔다"를 눈으로 보여주는 근거다.
    if let Some(agent) = snap.get_mut("agent").and_then(|v| v.as_object_mut()) {
        let s = state.settings.get();
        agent.insert("has_fallback".into(), json!(s.has_fallback()));
        agent.insert("fallback_base_url".into(), json!(s.fallback_base_url));
        agent.insert("fallback_model".into(), json!(s.fallback_model));
        agent.insert(
            "in_use".into(),
            match state.agent.last_used().await {
                Some(u) => serde_json::to_value(u).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
    }
    Json(snap)
}

/// AI & 시스템 설정 페이지용. 실행 중 바꿀 수 있는 값(settings.json)과,
/// 참고용으로만 보여주는 부팅 시점 값(config.rs)을 함께 돌려준다.
/// API 키 원본은 절대 내보내지 않는다 - 마스킹된 문자열과 has_api_key만 준다.
async fn api_settings_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(settings_response(&state))
}

fn settings_response(state: &Arc<AppState>) -> Value {
    let s = state.settings.get();
    json!({
        "lm_studio_base_url": s.lm_studio_base_url,
        "lm_studio_model": s.lm_studio_model,
        "stt_engine": s.stt_engine,
        "stt_model": s.stt_model,
        "tts_engine": s.tts_engine,
        "tts_model": s.tts_model,
        "tts_voice": s.tts_voice,
        "api_key_masked": settings::mask_api_key(&s.lm_studio_api_key),
        "has_api_key": !s.lm_studio_api_key.is_empty(),
        "system_prompt_persona": s.system_prompt_persona,
        // 바꿀 수 없는 최상위 규칙. 화면에 **읽기 전용으로 보여주기 위해서만** 내보낸다 —
        // 무엇이 고칠 수 있는 부분이고 무엇이 아닌지가 화면에 드러나야, 말투를 고치러
        // 들어온 사람이 규칙을 지웠다는 걸 모른 채 지우는 일이 없다.
        "top_rules": crate::agent::TOP_RULES,
        "timezone": s.timezone,
        "agent_name": s.agent_name,
        "induction_allow_remote_on": s.induction_allow_remote_on,
        "fallback_base_url": s.fallback_base_url,
        "fallback_model": s.fallback_model,
        "fallback_api_key_masked": settings::mask_api_key(&s.fallback_api_key),
        "has_fallback": s.has_fallback(),
        // 비공개 iCal 주소는 **절대 그대로 내보내지 않는다.**
        // 이 응답은 집 안(핫스팟)에서 로그인 없이도 읽을 수 있고, 그 주소 한 줄이면
        // 누구나 이 사람의 일정을 전부 읽는다 — API 키와 같은 급이다.
        // 화면이 캘린더를 끼워 넣는 데 필요한 것은 캘린더 id 뿐이다.
        "has_calendar": !s.calendar_ics_url.trim().is_empty(),
        "calendar_embed_id": crate::ical::embed_id(&s.calendar_ics_url).unwrap_or_default(),
        "mail_enabled": s.mail_enabled,
        "mail_host": s.mail_host,
        "mail_port": s.mail_port,
        "mail_user": s.mail_user,
        // 앱 비밀번호는 가린 값조차 내보내지 않는다. 있다/없다만 알려 준다 —
        // 화면이 알아야 하는 건 그것뿐이고, 내보내지 않은 것은 샐 수도 없다.
        "has_mail_password": !s.mail_app_password.is_empty(),
        "home_networks": s.home_networks,
        // 아래는 전부 읽기 전용. 바꾸려면 환경변수를 고치고 프로세스를 재시작해야 한다.
        "boot": {
            "mqtt_broker_host": state.cfg.mqtt_broker_host,
            "mqtt_broker_port": state.cfg.mqtt_broker_port,
            "mqtt_mock_mode": state.cfg.mqtt_mock_mode,
            "devices_file": state.cfg.devices_file,
            "whisper_model_path": state.cfg.whisper_model_path,
            "piper_model_path": state.cfg.piper_model_path,
            "piper_binary_path": state.cfg.piper_binary_path,
            "bind_addr": state.cfg.bind_addr,
            "bind_port": state.cfg.bind_port,
        }
    })
}

/// 부분 갱신. 보낸 필드만 바뀌고, api_key는 비어 있으면 "그대로 두기"다
/// (화면에는 마스킹된 값만 보이므로 그대로 저장하면 키가 지워진다).
async fn api_settings_post(State(state): State<Arc<AppState>>, body: Option<Json<SettingsPatch>>) -> impl IntoResponse {
    let patch = body.map(|Json(b)| b).unwrap_or_default();
    match state.settings.update(patch) {
        Ok(updated) => {
            // 키/프롬프트 본문은 로그에 남기지 않는다.
            tracing::info!(
                "[설정] 저장됨 (model={}, base_url={})",
                updated.lm_studio_model,
                updated.lm_studio_base_url
            );
            (StatusCode::OK, Json(settings_response(&state))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// 목소리를 저장하기 전에 들어본다.
///
/// 저장하고 나서야 들을 수 있으면, 전시 직전에 목소리를 고르다가 설정을
/// 망가뜨린 상태로 남을 수 있다. 그래서 목소리와 방식을 요청으로 받아 설정은
/// 건드리지 않고 그 조합으로만 한 번 만들어 본다.
async fn api_tts_test(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> impl IntoResponse {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    let s = state.settings.get();
    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or(
        "에어컨을 켜고 거실 커튼을 열었습니다. 내일 저녁 6시에 삼촌 방문이 있어요.",
    );
    let engine = args.get("engine").and_then(|v| v.as_str()).unwrap_or(&s.tts_engine);
    let voice = args.get("voice").and_then(|v| v.as_str()).unwrap_or(&s.tts_voice);
    let model = args.get("model").and_then(|v| v.as_str()).unwrap_or(&s.tts_model);

    let t0 = std::time::Instant::now();
    let made = if engine == "remote" {
        tts::synthesize_remote(text, &s.lm_studio_base_url, &s.lm_studio_api_key, model, voice).await
    } else {
        tts::synthesize(text, &state.cfg.piper_binary_path, &state.cfg.piper_model_path).await
    };
    match made {
        Ok(bytes) => Json(json!({
            "success": true,
            "ms": t0.elapsed().as_millis(),
            "engine": engine,
            "voice": if engine == "remote" { voice } else { "piper" },
            "audio_base64": BASE64.encode(bytes),
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"success": false, "error": e.to_string()})),
        )
            .into_response(),
    }
}

/// 캘린더를 지금 당장 한 번 읽어온다. 설정 화면에서 주소를 넣고 바로 확인하는 용도.
/// 10분 주기 동기화를 기다리지 않아도 되게 한다.
async fn api_calendar_sync(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let url = state.settings.get().calendar_ics_url;
    if url.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": "캘린더 주소가 설정되어 있지 않습니다."})),
        )
            .into_response();
    }
    match crate::ical::sync_once(&url, &state.events).await {
        Ok(n) => (StatusCode::OK, Json(json!({"success": true, "imported": n}))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"success": false, "error": e}))).into_response(),
    }
}

/// 메일 계정이 실제로 되는지 지금 확인한다.
///
/// 앱 비밀번호는 저장해 봐도 맞는지 알 수 없고, 1분 주기 감시가 조용히
/// 실패하면 사용자는 "기능이 없는 것"으로 받아들인다. 그래서 넣자마자
/// 한 번 로그인해 보고 결과를 그 자리에서 보여 준다.
async fn api_mail_test(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let s = state.settings.get();
    if s.mail_user.trim().is_empty() || s.mail_app_password.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "메일 주소와 앱 비밀번호를 먼저 저장해 주세요."
            })),
        )
            .into_response();
    }
    // 켜기 전에도 확인할 수 있어야 하므로 mail_enabled 와 무관하게 계정을 만든다.
    let acct = crate::mail::Account {
        host: if s.mail_host.trim().is_empty() {
            crate::mail::DEFAULT_HOST.to_string()
        } else {
            s.mail_host.trim().to_string()
        },
        port: if s.mail_port == 0 { crate::mail::DEFAULT_PORT } else { s.mail_port },
        user: s.mail_user.trim().to_string(),
        password: s.mail_app_password.clone(),
    };
    let t0 = std::time::Instant::now();
    match crate::mail::check_login(&acct).await {
        Ok(unseen) => Json(json!({
            "success": true,
            "ms": t0.elapsed().as_millis(),
            "unseen": unseen,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"success": false, "error": e.to_string()})),
        )
            .into_response(),
    }
}

/// 호출어가 실제로 맞는지만 본다. **아무것도 실행하지 않는다.**
///
/// 왜 필요한가: 어떤 이름이 잘 들리는지는 발음해 봐야 안다. "호스"처럼 짧고
/// ㅎ 으로 시작하는 말은 받아쓰기가 "호수", "오스", "호시"로 적는 일이 잦은데,
/// 그러면 호출어가 영영 안 맞는다. 그런데 지금은 **안 맞았다는 사실조차
/// 화면에 안 나온다** — 불러도 아무 일이 없을 뿐이다.
/// 그래서 들린 글과 맞았는지를 그대로 보여 주는 자리를 따로 둔다.
async fn api_wake_test(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> impl IntoResponse {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    let heard = args.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    // 저장하기 전에 시험해 볼 수 있어야 한다. 이름을 주면 그 이름으로 맞춰 본다.
    let name = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| state.settings.get().agent_name);

    if heard.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": "들린 말이 없습니다."})),
        )
            .into_response();
    }
    let matched = crate::stt::match_wake_word(&heard, &name);
    Json(json!({
        "success": true,
        "heard": heard,
        "name": name,
        "matched": matched.is_some(),
        "command": matched,
    }))
    .into_response()
}

/// 늘 같은 말은 한 번만 만들어 두고 다시 쓴다.
///
/// "네, 말씀하세요."는 이름을 부를 때마다 토씨 하나 안 바뀌는데, 매번 Piper 를
/// 돌려 2.3초(실측)를 쓰고 있었다. 깨우는 데 2.3초가 걸리면 부르는 맛이 없다.
///
/// 열쇠에 방식·모델·목소리를 함께 넣는 이유: 설정에서 목소리를 바꿨는데
/// 예전 목소리가 계속 나오면, 바꾼 사람은 "저장이 안 됐나" 하고 헤맨다.
static FIXED_SPEECH: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>> =
    std::sync::OnceLock::new();

/// 이름만 불렀을 때의 대답. 바뀌지 않는 문장이라 미리 만들어 둘 수 있다.
pub const WAKE_ACK: &str = "네, 말씀하세요.";

fn fixed_speech_key(s: &settings::Settings, text: &str) -> String {
    format!("{}|{}|{}|{}", s.tts_engine, s.tts_model, s.tts_voice, text)
}

/// 고정 문장을 말소리로. 이미 만들어 둔 것이 있으면 그걸 그대로 쓴다.
async fn speak_fixed(state: &Arc<AppState>, text: &str) -> Option<Vec<u8>> {
    let key = fixed_speech_key(&state.settings.get(), text);
    let cache = FIXED_SPEECH.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return Some(hit);
    }
    let bytes = speak(state, text).await.ok()?;
    if let Ok(mut m) = cache.lock() {
        // 고정 문장만 들어오므로 몇 개를 넘지 않는다. 그래도 한도를 둔다 —
        // 설정을 여러 번 바꾸면 옛 열쇠가 쌓인다.
        if m.len() > 8 {
            m.clear();
        }
        m.insert(key, bytes.clone());
    }
    Some(bytes)
}

/// 기동 직후에 고정 문장을 미리 만들어 둔다.
///
/// 이게 없으면 전시장에서 **처음 부른 사람만** 2.3초를 기다린다. 하필 그 한 번이
/// 심사위원일 수 있다.
pub async fn warm_fixed_speech(state: &Arc<AppState>) {
    if speak_fixed(state, WAKE_ACK).await.is_some() {
        tracing::info!("[음성] 고정 대답을 미리 만들어 두었습니다");
    }
}

/// 메일이 온 것처럼 한 통 집어넣는다. **시연·점검용**이다.
///
/// 전시에서 "메일이 오면 AI 가 판단한다"를 보여주려면 그 자리에서 메일이 와야
/// 하는데, 남이 때맞춰 보내 주기를 기다릴 수는 없다. 넣은 메일은 진짜 메일과
/// 똑같은 길을 간다 — 상황으로 올라가고, 에이전트가 말할지 말지 고른다.
/// 받은 편지함은 건드리지 않는다.
async fn api_mail_simulate(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> impl IntoResponse {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("담임 선생님").trim().to_string();
    let subject = args
        .get("subject")
        .and_then(|v| v.as_str())
        .unwrap_or("현장실습 서류 제출 안내")
        .trim()
        .to_string();
    if from.is_empty() || subject.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": "보낸 사람과 제목을 모두 적어주세요."})),
        )
            .into_response();
    }
    let m = state.mail.inject(&from, &subject).await;
    tracing::info!("[메일] 시연용 메일을 넣었습니다: {} — {}", m.from, m.subject);
    Json(json!({"success": true, "uid": m.uid, "from": m.from, "subject": m.subject}))
        .into_response()
}

/// 설정된 LM Studio 엔드포인트에 실제로 GET {base_url}/models를 날려 도달 가능 여부와
/// 실측 왕복 시간을 돌려준다. 만들어낸 숫자가 아니라 진짜 측정값이다.
async fn api_settings_ping(State(state): State<Arc<AppState>>) -> Json<Value> {
    let s = state.settings.get();
    let url = format!("{}/models", s.lm_studio_base_url.trim_end_matches('/'));

    let client = match reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).build() {
        Ok(c) => c,
        Err(e) => {
            return Json(json!({"ok": false, "latency_ms": Value::Null, "status": Value::Null, "error": e.to_string()}))
        }
    };

    let started = std::time::Instant::now();
    let result = client.get(&url).bearer_auth(&s.lm_studio_api_key).send().await;
    let latency_ms = started.elapsed().as_millis() as u64;

    match result {
        Ok(resp) => {
            let status = resp.status();
            let ok = status.is_success();
            tracing::info!("[핑] {url} -> {status} ({latency_ms}ms)");
            Json(json!({
                "ok": ok,
                "latency_ms": latency_ms,
                "status": status.as_u16(),
                "base_url": s.lm_studio_base_url,
                "error": if ok { Value::Null } else { json!(format!("HTTP {status}")) },
            }))
        }
        Err(e) => {
            tracing::warn!("[핑] {url} 실패 ({latency_ms}ms): {e}");
            Json(json!({
                "ok": false,
                "latency_ms": latency_ms,
                "status": Value::Null,
                "base_url": s.lm_studio_base_url,
                "error": e.to_string(),
            }))
        }
    }
}

/// 관제 대시보드의 "실시간 로그" 패널용. 프로세스가 실제로 남긴 최근 tracing 이벤트를
/// 오래된 것부터 순서대로 돌려준다.
async fn api_logs_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(state.logs.snapshot()))
}

async fn api_devices_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let data = state.devices.load();
    // ESP32 노드의 온라인 여부를 함께 내보낸다. 각 노드가 LWT로 남기는 값이라
    // 전원이 빠진 기기를 살아있는 것처럼 보여주지 않는다.
    let availability = state.mqtt_state.node_availability.lock().await.clone();
    Json(json!({
        "rooms": data.rooms,
        "standalone_devices": data.standalone_devices,
        "node_availability": availability,
    }))
}

/// 방의 조명을 **등별로** 모은다.
///
/// 한 방에 등이 여러 개다(거실 = 거실등 + 복도등, 방마다 스탠드가 더 붙는다).
/// 등별 상태는 hos/state/{room}/light/{id} 로 올라오고, 방 요약은
/// hos/state/{room}/light 로 올라온다. 등별 값이 하나라도 있으면 그걸로
/// 요약을 다시 계산한다 — 브로커에 남은 옛 방 요약보다 등별 값이 늘 더 정확하다.
///
/// 돌려주는 것: (등 목록, 방 요약 action)
async fn lights_of_room(state: &AppState, room: &crate::devices::Room) -> (Vec<Value>, Option<String>) {
    let registered: Vec<_> = room.devices.iter().filter(|d| d.device_type == "light").collect();
    if registered.is_empty() {
        return (vec![], None);
    }

    let per_light = state.mqtt_state.light_states.lock().await;
    let room_states = state.mqtt_state.room_states.lock().await;
    let availability = state.mqtt_state.node_availability.lock().await;

    let mut rows = Vec::new();
    let mut known_on = 0usize;
    let mut known = 0usize;
    for d in &registered {
        let st = per_light.get(&format!("{}/{}", room.id, d.id));
        let action = st.map(|s| s.action.clone()).unwrap_or_else(|| "unknown".to_string());
        if action == "on" || action == "off" {
            known += 1;
            if action == "on" {
                known_on += 1;
            }
        }
        // 노드를 모르는 기기는 가용성을 판단하지 않는다(모르는 것을 아는 척하지 않는다).
        let online = d.node.as_ref().map(|n| availability.get(n) == Some(&true));
        let mut o = serde_json::Map::new();
        o.insert("id".into(), json!(d.id));
        o.insert("name".into(), json!(d.name));
        o.insert("action".into(), json!(action));
        o.insert("protocol".into(), json!(d.protocol));
        if let Some(n) = &d.node {
            o.insert("node".into(), json!(n));
        }
        if let Some(on) = online {
            o.insert("online".into(), json!(on));
        }
        rows.push(Value::Object(o));
    }

    let summary = if known > 0 {
        Some(if known_on > 0 { "on".to_string() } else { "off".to_string() })
    } else if registered.iter().any(|d| d.protocol == "pico") {
        // pico 조명은 **반드시** 등별 상태를 올린다. 그게 없다는 건 보드가
        // 안 붙어 있다는 뜻이고, 그럴 때 방 요약을 쓰면 안 된다 —
        // 브로커에는 예전 ESP32 가 남긴 retained 방 요약이 그대로 있어서,
        // 릴레이가 꺼져 있는데 화면이 "켜짐"으로 뜬다.
        None
    } else {
        // 등별 상태를 올리지 않는 노드(기존 ESP32)는 방 요약만 있다.
        room_states.get(&room.id).map(|s| s.action.clone())
    };

    (rows, summary)
}

async fn api_rooms_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let data = state.devices.load();
    let mut result = serde_json::Map::new();
    for room in &data.rooms {
        let (lights, summary) = lights_of_room(&state, room).await;
        result.insert(
            room.id.clone(),
            json!({
                "name": room.name,
                "action": summary.unwrap_or_else(|| "unknown".to_string()),
                "lights": lights,
            }),
        );
    }
    Json(Value::Object(result))
}

#[derive(Deserialize, Default)]
struct RoomCreateBody {
    id: Option<String>,
    name: Option<String>,
}

async fn api_rooms_post(State(state): State<Arc<AppState>>, body: Option<Json<RoomCreateBody>>) -> impl IntoResponse {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    match state.devices.add_room(body.id.as_deref().unwrap_or(""), body.name.as_deref().unwrap_or("")) {
        Ok(data) => (StatusCode::OK, Json(json!(data))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

async fn api_rooms_delete(State(state): State<Arc<AppState>>, Path(room_id): Path<String>) -> impl IntoResponse {
    match state.devices.remove_room(&room_id) {
        Ok(data) => {
            state.mqtt_state.room_states.lock().await.remove(&room_id);
            // 등별 상태도 같이 지운다. 남겨 두면 방을 다시 만들었을 때
            // 없는 등이 켜진 채로 화면에 뜬다.
            let prefix = format!("{room_id}/");
            state.mqtt_state.light_states.lock().await.retain(|k, _| !k.starts_with(&prefix));
            (StatusCode::OK, Json(json!(data))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

#[derive(Deserialize, Default)]
struct DeviceCreateBody {
    id: Option<String>,
    #[serde(rename = "type")]
    device_type: Option<String>,
    name: Option<String>,
    protocol: Option<String>,
}

async fn api_room_devices_post(
    State(state): State<Arc<AppState>>,
    Path(room_id): Path<String>,
    body: Option<Json<DeviceCreateBody>>,
) -> impl IntoResponse {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    match state.devices.add_device(
        &room_id,
        body.id.as_deref().unwrap_or(""),
        body.device_type.as_deref().unwrap_or("light"),
        body.name.as_deref().unwrap_or(""),
        body.protocol.as_deref().unwrap_or(""),
    ) {
        Ok(data) => (StatusCode::OK, Json(json!(data))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

async fn api_room_devices_delete(
    State(state): State<Arc<AppState>>,
    Path((room_id, device_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match state.devices.remove_device(&room_id, &device_id) {
        Ok(data) => (StatusCode::OK, Json(json!(data))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

async fn api_standalone_devices_post(
    State(state): State<Arc<AppState>>,
    body: Option<Json<DeviceCreateBody>>,
) -> impl IntoResponse {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    match state.devices.add_standalone_device(
        body.id.as_deref().unwrap_or(""),
        body.device_type.as_deref().unwrap_or(""),
        body.name.as_deref().unwrap_or(""),
        body.protocol.as_deref().unwrap_or(""),
    ) {
        Ok(data) => (StatusCode::OK, Json(json!(data))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

async fn api_standalone_devices_delete(State(state): State<Arc<AppState>>, Path(device_id): Path<String>) -> impl IntoResponse {
    match state.devices.remove_standalone_device(&device_id) {
        Ok(data) => (StatusCode::OK, Json(json!(data))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// 대시보드 토글/슬라이더에서 직접 호출하는 제어 API. LLM 에이전트를 거치지 않고
/// tools.rs의 같은 검증·MQTT 발행 로직을 바로 호출한다(SmartThings/Google Home류
/// 앱에서 탭 한 번으로 기기를 조작하는 것과 동일한 경로 - 자연어 명령은 여전히
/// /api/voice, /api/text로 에이전트를 거친다).
/// 방에 달린 기기(조명·커튼·TV)의 상태를 방별로 한 번에 돌려준다.
///
/// 왜 따로 두나:
///   /api/devices 는 **무엇이 등록돼 있는지**만 알려주고 켜짐/꺼짐은 모른다.
///   그래서 화면이 방 기기를 그릴 수가 없었다 — 조명을 어둡게 해도 화면은 그대로였다.
///   독립 기기(에어컨 등)는 기기마다 전용 엔드포인트가 있지만, 방 기기는
///   방 수만큼 요청이 늘어나므로 한 번에 모아 준다.
async fn api_room_states_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let data = state.devices.load();

    let mut rooms: Vec<Value> = Vec::new();
    for r in &data.rooms {
        // 조명은 등별로 낸다. lights_of_room 이 자기 안에서 잠금을 잡으므로
        // 커튼/TV 잠금을 들고 들어가지 않는다(같은 뮤텍스를 두 번 잡지 않게).
        let (lights, summary) = lights_of_room(&state, r).await;

        let curtains = state.mqtt_state.curtain_states.lock().await;
        let tvs = state.mqtt_state.tv_states.lock().await;
        let state_avail = state.mqtt_state.node_availability.lock().await;

        let mut o = serde_json::Map::new();
        o.insert("id".into(), json!(r.id));
        o.insert("name".into(), json!(r.name));
        // 등록돼 있지 않은 기기의 상태는 내보내지 않는다. 브로커에 예전
        // retained 메시지가 남아 있어, 그대로 내보내면 없는 조명이 화면에 뜬다.
        if !lights.is_empty() {
            o.insert("lights".into(), json!(lights));
            // light 는 방 요약이다. 화면이 방 한 줄로 보여줄 때와,
            // 등별 상태가 아직 안 올라온 기존 ESP32 노드를 위해 남겨 둔다.
            if let Some(action) = summary {
                o.insert("light".into(), json!({"action": action}));
            }
        }
        // 커튼은 **등록돼 있으면 늘 내보낸다.** 예전엔 MQTT 로 상태가 올라온
        // 것만 내보냈는데, 그러면 보드가 빠진 동안 화면에서 커튼 줄이 아예
        // 사라져서 손으로 만질 길이 없었다. 소식이 없으면 position 은 null 이다 —
        // 0 으로 적으면 닫혀 있다고 단정하는 셈이다.
        if let Some(d) = r.devices.iter().find(|d| d.device_type == "curtain") {
            let online = d.node.as_deref().map(|n| {
                state_avail.get(n).copied().unwrap_or(false)
            });
            o.insert(
                "curtain".into(),
                json!({
                    "id": d.id,
                    "name": d.name,
                    "position": curtains.get(&r.id).map(|st| st.position),
                    "online": online,
                }),
            );
        }
        if r.devices.iter().any(|d| d.device_type == "tv") {
            if let Some(st) = tvs.get(&r.id) {
                o.insert("tv".into(), json!({"action": st.action, "content": st.content}));
            }
        }
        rooms.push(Value::Object(o));
    }
    Json(json!({ "rooms": rooms }))
}

/// 패널에서 손으로 TV 를 다루는 길. 말이 안 통할 때의 대비책이다.
/// 설정에 따라 집 안에서 받아쓰거나 게이트웨이에 맡긴다.
///
/// 멀리 맡긴 쪽이 실패하면 **집 안 것으로 되돌아간다.** 전시장 인터넷이 흔들려도
/// 느릴지언정 말은 알아들어야 한다 — 아무 반응이 없는 것이 제일 나쁘다.
/// 올라온 소리가 실제로 어떤지 한 줄로 남긴다.
///
/// 왜 필요한가: 받아쓰기가 빈 글을 돌려주면 모델을 의심하게 되는데, 실제로는
/// **올라간 소리가 비어 있었던** 적이 있었다. 그때 게이트웨이도 빈 글을 주고
/// 집 안 whisper 도 "감사합니다"(무음에서 나오는 헛소리)를 적어서, 두 엔진이
/// 똑같이 틀린 것처럼 보였다. 길이와 크기를 찍어 두면 그 자리에서 갈라진다.
fn describe_audio(wav: &[u8]) -> String {
    let mut reader = match hound::WavReader::new(std::io::Cursor::new(wav)) {
        Ok(r) => r,
        Err(e) => return format!("{}바이트 · WAV 로 읽지 못함({e})", wav.len()),
    };
    let spec = reader.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => reader
            .samples::<i16>()
            .filter_map(|s| s.ok())
            .map(|s| s as f32 / 32768.0)
            .collect(),
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(|s| s.ok()).collect(),
    };
    if samples.is_empty() {
        return format!("{}바이트 · 표본 0개", wav.len());
    }
    let n = samples.len() as f32;
    let secs = n / (spec.sample_rate as f32 * spec.channels as f32).max(1.0);
    let rms = (samples.iter().map(|x| x * x).sum::<f32>() / n).sqrt();
    let peak = samples.iter().fold(0.0f32, |a, x| a.max(x.abs()));
    format!(
        "{:.1}초 · {}Hz · 크기 rms {:.4} / 최대 {:.3}{}",
        secs,
        spec.sample_rate,
        rms,
        peak,
        // 사람 말이 들어 있으면 rms 는 보통 0.01 을 넘는다.
        if rms < 0.004 { " ← 사실상 무음" } else { "" }
    )
}

/// 사실상 무음인가.
///
/// 디지털 무음은 정확히 0이고, 조용한 방의 진짜 마이크도 0.001 쯤은 나온다(실측).
/// 그 사이에 선을 긋는다 — 진짜 마이크를 무음으로 잘못 보는 일은 없어야 한다.
///
/// 왜 이게 필요한가: 크롬이 가상 오디오 장치를 마이크로 골라 두면 **아무 소리도
/// 담기지 않은 녹음**이 올라온다. 그때 게이트웨이는 빈 글을 주고 집 안 whisper 는
/// "감사합니다"(무음에서 나오는 헛소리)를 적는다. 그러면 집은 "천만에요"라고
/// 대답한다 — 사용자는 마이크가 고장 난 줄도 모르고 인식이 나쁘다고 생각한다.
/// **못 들었으면 못 들었다고 말해야 한다.**
pub fn is_silent(wav: &[u8]) -> bool {
    let Ok(mut reader) = hound::WavReader::new(std::io::Cursor::new(wav)) else {
        return false;   // 읽지 못하는 것은 무음이 아니라 다른 문제다
    };
    let spec = reader.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => reader
            .samples::<i16>()
            .filter_map(|s| s.ok())
            .map(|s| s as f32 / 32768.0)
            .collect(),
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(|s| s.ok()).collect(),
    };
    if samples.is_empty() {
        return true;
    }
    let rms = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt();
    rms < 0.0008
}

/// 받아쓰기. `for_wake` 면 **호출어만 듣는 자리**이므로 건네는 낱말이 다르다.
///
/// 2026-11-10 에 기기 이름을 전부 건네기 시작했는데, 그게 호출어 감시에까지
/// 적용돼서 "루미"를 밀어냈다. 쓰임새를 나눈다 — tools::wake_hint 주석 참고.
async fn transcribe(state: &Arc<AppState>, wav: &[u8], for_wake: bool) -> anyhow::Result<String> {
    tracing::info!("[STT] 받은 소리: {}", describe_audio(wav));
    let s = state.settings.get();
    if s.stt_engine == "remote" && !s.lm_studio_api_key.is_empty() {
        let t0 = std::time::Instant::now();
        match crate::stt::transcribe_remote(wav, &s.lm_studio_base_url, &s.lm_studio_api_key, &s.stt_model).await {
            Ok(t) if !t.trim().is_empty() => {
                tracing::info!("[STT] 게이트웨이 {}ms", t0.elapsed().as_millis());
                return Ok(t);
            }
            Ok(_) => tracing::warn!("[STT] 게이트웨이가 빈 글을 돌려줬습니다. 집 안에서 다시 받아씁니다."),
            Err(e) => tracing::warn!("[STT] 게이트웨이 실패({e}). 집 안에서 다시 받아씁니다."),
        }
    }
    // whisper.cpp 는 CPU 를 오래 점유하는 블로킹 작업이라 block_in_place 로 뺀다.
    let t0 = std::time::Instant::now();
    // 건넬 낱말은 쓰임새에 따라 다르다. 명령이면 기기·방 이름까지(등록부에서
    // 뽑으므로 기기를 더 달면 저절로 따라온다 — '세탁기'를 '세특기'로 적던 고장),
    // 호출어 감시면 **이름만**(기기 이름이 "루미"를 밀어낸다).
    let name = s.agent_name.clone();
    let hint = if for_wake {
        crate::tools::wake_hint(&name)
    } else {
        crate::tools::command_hint(&name, &state.devices)
    };
    let r = tokio::task::block_in_place(|| state.stt.transcribe_wav_with_hint(wav, &hint));
    tracing::info!("[STT] 집 안 whisper {}ms", t0.elapsed().as_millis());
    r
}

/// 답을 소리로 만든다. 설정이 remote 면 게이트웨이를, 실패하거나 local 이면 Piper 를 쓴다.
///
/// 게이트웨이가 죽어도 말은 나와야 한다 — 전시 중에 소리가 끊기면 화면만 남는다.
/// 그래서 어떤 실패든 집 안 Piper 로 되돌아간다.
async fn speak(state: &Arc<AppState>, text: &str) -> anyhow::Result<Vec<u8>> {
    let s = state.settings.get();
    if s.tts_engine == "remote" && !s.lm_studio_api_key.is_empty() {
        let t0 = std::time::Instant::now();
        match tts::synthesize_remote(
            text, &s.lm_studio_base_url, &s.lm_studio_api_key, &s.tts_model, &s.tts_voice,
        )
        .await
        {
            Ok(bytes) => {
                tracing::info!("[TTS] 게이트웨이({}) {}ms", s.tts_voice, t0.elapsed().as_millis());
                return Ok(bytes);
            }
            Err(e) => tracing::warn!("[TTS] 게이트웨이 실패({e}). 집 안 Piper 로 만듭니다."),
        }
    }
    let t0 = std::time::Instant::now();
    let r = tts::synthesize(text, &state.cfg.piper_binary_path, &state.cfg.piper_model_path).await;
    if r.is_ok() {
        tracing::info!("[TTS] 집 안 Piper {}ms", t0.elapsed().as_millis());
    }
    r
}

async fn api_tv_control(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(room_id): Path<String>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    if !identity.may_control_room(&room_id) {
        return Json(json!({"success": false, "error": format!("'{room_id}' 방을 제어할 권한이 없습니다.")}));
    }
    let mut args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    if let Some(obj) = args.as_object_mut() {
        obj.insert("room".to_string(), json!(room_id));
    }
    tracing::info!("[직접 제어] control_tv {args}");
    Json(tools::control_tv(&args, &state.cfg, &state.devices).await)
}

/// 방마다 커튼이 얼마나 열렸는지. 화면이 그려야 하므로 한 번에 돌려준다.
async fn api_curtains_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    // **등록된 커튼을 기준으로 돈다.** 전에는 MQTT 로 올라온 것만 내보냈는데,
    // 보드가 빠져 있으면 빈 목록이 나가서 화면에 커튼이 한 개도 없는 것처럼 보였다.
    // 커튼이 여덟 개로 늘면서 그게 더 아팠다 — 등록은 됐고 보드만 안 붙은 것과,
    // 등록조차 안 된 것은 사용자가 할 일이 다르다.
    let data = state.devices.load();
    let st = state.mqtt_state.curtain_states.lock().await;
    let avail = state.mqtt_state.node_availability.lock().await;

    let mut curtains: Vec<Value> = Vec::new();
    for r in &data.rooms {
        for d in r.devices.iter().filter(|d| d.device_type == "curtain") {
            let online = d.node.as_deref().map(|n| avail.get(n).copied().unwrap_or(false));
            curtains.push(json!({
                "room": r.id,
                "room_name": r.name,
                "id": d.id,
                "name": d.name,
                "protocol": d.protocol,
                "node": d.node,
                "online": online,
                // 아직 소식이 없으면 null. 0 으로 적으면 닫혀 있다고 단정하는 셈이다.
                "position": st.get(&r.id).map(|c| c.position),
            }));
        }
    }
    Json(json!({"curtains": curtains}))
}

async fn api_curtain_control(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(room_id): Path<String>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    if !identity.may_control_room(&room_id) {
        return Json(json!({"success": false, "error": format!("'{room_id}' 방을 제어할 권한이 없습니다.")}));
    }
    let mut args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    if let Some(obj) = args.as_object_mut() {
        obj.insert("room".to_string(), json!(room_id));
    }
    tracing::info!("[직접 제어] control_curtain {args}");
    if let Some(err) = tools::offline_node_error("control_curtain", &args, &state.devices, &state.mqtt_state).await {
        return Json(err);
    }
    Json(tools::control_curtain(&args, &state.cfg, &state.devices).await)
}

async fn api_light_control(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(room_id): Path<String>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    if !identity.may_control_room(&room_id) {
        return Json(json!({"success": false, "error": format!("'{room_id}' 방을 제어할 권한이 없습니다.")}));
    }
    let mut args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    if let Some(obj) = args.as_object_mut() {
        obj.insert("room".to_string(), json!(room_id));
    }
    tracing::info!("[직접 제어] control_light {args}");
    // 화면에서 눌러 들어온 길도 같은 관문을 지난다. 보드가 빠져 있으면
    // 발행하지 않고 거절한다 — 발행은 듣는 사람이 없어도 성공하기 때문이다.
    if let Some(err) = tools::offline_node_error("control_light", &args, &state.devices, &state.mqtt_state).await {
        return Json(err);
    }
    Json(tools::control_light(&args, &state.cfg, &state.devices).await)
}

async fn api_aircon_control(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Json<Value> {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    tracing::info!("[직접 제어] control_aircon {args}");
    if let Some(err) = tools::offline_node_error("control_aircon", &args, &state.devices, &state.mqtt_state).await {
        return Json(err);
    }
    Json(tools::control_aircon(&args, &state.cfg, &state.devices).await)
}

async fn api_washer_control(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Json<Value> {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    tracing::info!("[직접 제어] control_washer {args}");
    if let Some(err) = tools::offline_node_error("control_washer", &args, &state.devices, &state.mqtt_state).await {
        return Json(err);
    }
    Json(tools::control_washer(&args, &state.cfg, &state.devices, &state.mqtt_state).await)
}

async fn api_aircon_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let aircon_states = state.mqtt_state.aircon_states.lock().await;
    let get_fan = |fan: &str| -> Value {
        match aircon_states.get(fan) {
            Some(s) => json!({"action": s.action}),
            None => json!({"action": "unknown"}),
        }
    };
    Json(json!({"upper": get_fan("upper"), "lower": get_fan("lower")}))
}

async fn api_washer_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let s = state.mqtt_state.washer_state.lock().await.clone();
    Json(json!({"power": s.power, "course": s.course, "door": s.door, "progress": s.progress, "running": s.running}))
}

/// 공용 가전 목록과 지금 상태.
///
/// **등록된 기기를 기준으로 돈다.** MQTT 에 올라온 것만 내보내면, 보드가 아직
/// 안 붙은 기기는 화면에서 아예 사라진다 — 그러면 사용자는 등록을 잘못한 줄 안다.
/// 줄은 늘 보여주고, 소식이 없으면 `action: "unknown"` 으로 모른다고 적는다.
async fn api_appliances_get(State(state): State<Arc<AppState>>) -> Json<Value> {
    let data = state.devices.load();
    let st = state.mqtt_state.appliance_states.lock().await;
    let avail = state.mqtt_state.node_availability.lock().await;

    let items: Vec<Value> = data
        .standalone_devices
        .iter()
        .filter(|d| d.device_type == "appliance")
        .map(|d| {
            let room_name = d
                .room
                .as_deref()
                .and_then(|rid| data.rooms.iter().find(|r| r.id == rid))
                .map(|r| r.name.as_str());
            // 노드를 모르는 기기는 가용성을 판단하지 않는다(모르는 것을 아는 척하지 않는다).
            let online = d.node.as_deref().map(|n| avail.get(n).copied().unwrap_or(false));
            json!({
                "id": d.id,
                "name": d.name,
                "room": d.room,
                "room_name": room_name,
                "protocol": d.protocol,
                "node": d.node,
                "online": online,
                "hint": d.hint,
                "action": st.get(&d.id).map(|a| a.action.clone()).unwrap_or_else(|| "unknown".to_string()),
            })
        })
        .collect();
    Json(json!({"appliances": items}))
}

async fn api_appliance_control(State(state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Json<Value> {
    let args = body.map(|Json(b)| b).unwrap_or_else(|| json!({}));
    tracing::info!("[직접 제어] control_appliance {args}");
    if let Some(err) =
        tools::offline_node_error("control_appliance", &args, &state.devices, &state.mqtt_state).await
    {
        return Json(err);
    }
    Json(tools::control_appliance(&args, &state.cfg, &state.devices).await)
}

async fn api_voice(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    body: Bytes,
) -> impl IntoResponse {
    if body.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "오디오 데이터가 없습니다."}))).into_response();
    }

    let wav_bytes = body.to_vec();

    // 소리가 비어 있으면 받아쓰기를 돌리지 않는다. 돌려 봐야 무음에서 나오는
    // 헛소리를 명령으로 받아 엉뚱한 대답을 하게 된다(실제로 "감사합니다" →
    // "천만에요"가 나왔다). 마이크가 잘못 잡혀 있다고 **그 자리에서** 말해 준다.
    if is_silent(&wav_bytes) {
        tracing::warn!("[STT] 소리가 비어 있어 받아쓰기를 건너뜁니다: {}", describe_audio(&wav_bytes));
        return Json(json!({
            "transcript": "",
            "reply": "마이크에서 소리가 들어오지 않습니다. 브라우저가 쓰는 마이크를 확인해 주세요.",
            "audio_base64": Value::Null,
            "silent": true,
        }))
        .into_response();
    }

    let stt_result = transcribe(&state, &wav_bytes, false).await;

    let transcript = match stt_result {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("[오류] STT 실패: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": format!("음성 인식 실패: {e}")})))
                .into_response();
        }
    };

    if transcript.is_empty() {
        return Json(json!({"transcript": "", "reply": "잘 못 들었어요. 다시 말씀해주세요.", "audio_base64": Value::Null}))
            .into_response();
    }

    tracing::info!("[STT] 인식된 텍스트: {transcript}");
    let (reply, audio_base64, tools) = handle_command(&state, &transcript, &identity).await;
    Json(json!({"transcript": transcript, "reply": reply, "audio_base64": audio_base64, "tools": tools}))
        .into_response()
}

/// 음성 호출(항상 듣기) 경로.
///
/// 브라우저가 "소리가 났다" 싶을 때마다 짧은 녹음을 보낸다. 대부분은 지나가는
/// 말소리라 **호출어로 시작하지 않으면 조용히 무시**한다. 이때 에이전트를 부르지
/// 않는 것이 중요하다 — 안 그러면 옆 사람 대화에 집이 반응한다.
async fn api_voice_wake(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    body: Bytes,
) -> impl IntoResponse {
    if body.is_empty() {
        return Json(json!({"woke": false})).into_response();
    }
    let wav_bytes = body.to_vec();
    // 호출어 감시에서는 무음이 흔하다(방이 조용할 때). 조용히 넘긴다 —
    // 다만 받아쓰기를 돌리지는 않는다. 무음을 받아쓰면 헛소리가 나오고,
    // 그 헛소리가 우연히 호출어와 닮으면 집이 혼자 깨어난다.
    if is_silent(&wav_bytes) {
        return Json(json!({"woke": false, "silent": true})).into_response();
    }
    let stt_result = transcribe(&state, &wav_bytes, true).await;
    let transcript = match stt_result {
        Ok(t) => t,
        // 호출어 감시는 계속 돌아가므로, 실패를 사용자에게 띄우지 않고 조용히 넘긴다.
        Err(e) => {
            tracing::debug!("[호출] STT 실패(무시): {e}");
            return Json(json!({"woke": false})).into_response();
        }
    };

    wake_from_transcript(&state, &identity, transcript).await
}

/// 브라우저가 **직접 받아쓴 글**로 호출어를 판정한다.
///
/// 크롬에는 말하는 중에 글자를 만들어 주는 받아쓰기가 들어 있다. 그걸 쓰면
/// 깨어나는 데 5.6초(실측) 걸리던 것이 즉시가 된다. 오디오를 올릴 일도 없다.
///
/// 판정을 브라우저로 옮기지 않고 **글만 받는** 이유: 같은 규칙을 두 언어로
/// 적어 두면 조용히 어긋난다. 호출어 규칙은 match_wake_word 한 곳에만 둔다.
async fn api_voice_wake_text(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    body: Option<Json<TextCommandBody>>,
) -> impl IntoResponse {
    let text = body.map(|Json(b)| b).unwrap_or_default().text.unwrap_or_default();
    let text = text.trim().to_string();
    if text.is_empty() {
        return Json(json!({"woke": false})).into_response();
    }
    wake_from_transcript(&state, &identity, text).await
}

/// 받아쓴 글 한 줄에서 호출어를 가려내고, 호출됐으면 명령까지 처리한다.
///
/// 소리로 들어왔든 브라우저가 적어 보냈든 **여기서부터는 완전히 같은 길**이다.
/// 두 입구가 각자 판정하면 한쪽만 고쳐져서 어긋난다.
async fn wake_from_transcript(
    state: &Arc<AppState>,
    identity: &Identity,
    transcript: String,
) -> Response {
    let agent_name = state.settings.get().agent_name;
    let Some(command) = crate::stt::match_wake_word(&transcript, &agent_name) else {
        // 받아적은 글을 **돌려준다**. 집은 이름이 아니면 조용히 넘어가지만,
        // 부른 사람은 "뭐로 들렸는지"를 알아야 한다 — 마이크가 못 들은 건지
        // 이름이 다르게 적힌 건지는 이 값으로만 갈린다. 보낸 쪽에만 간다.
        return Json(json!({"woke": false, "transcript": transcript})).into_response();
    };

    tracing::info!("[호출] '{agent_name}' 호출됨 · 명령: {}", if command.is_empty() { "(없음)" } else { &command });

    // 이름만 불렀으면 실행할 명령이 없다. 대답만 하고 다음 말을 기다린다.
    if command.is_empty() {
        let reply = WAKE_ACK.to_string();
        // 늘 같은 문장이라 미리 만들어 둔 것을 쓴다. 매번 만들면 2.3초가 든다.
        let audio = match speak_fixed(state, &reply).await {
            // "네, 말씀하세요"도 집이 말해야 한다. 이 한마디만 손에 든 기기에서
            // 나면, 이름을 부른 사람이 집이 아니라 기기를 쳐다보게 된다.
            Some(bytes) if state.settings.get().speak_on_host => {
                play_on_host(bytes);
                Value::Null
            }
            Some(bytes) => Value::String(BASE64.encode(bytes)),
            None => Value::Null,
        };
        return Json(json!({"woke": true, "transcript": transcript, "reply": reply, "audio_base64": audio, "listening": true}))
            .into_response();
    }

    let (reply, audio_base64, tools) = handle_command(state, &command, identity).await;
    Json(json!({"woke": true, "transcript": transcript, "command": command, "reply": reply, "audio_base64": audio_base64, "tools": tools}))
        .into_response()
}

#[derive(Deserialize, Default)]
struct TextCommandBody {
    text: Option<String>,
}

async fn api_text(
    State(state): State<Arc<AppState>>,
    axum::Extension(identity): axum::Extension<Identity>,
    body: Option<Json<TextCommandBody>>,
) -> impl IntoResponse {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let text = body.text.unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "명령을 입력해주세요."}))).into_response();
    }
    tracing::info!("[텍스트 입력] {text}");
    let (reply, audio_base64, tools) = handle_command(&state, &text, &identity).await;
    Json(json!({"transcript": text, "reply": reply, "audio_base64": audio_base64, "tools": tools})).into_response()
}

/// 텍스트 명령을 에이전트에 넘겨 처리하고, (응답 텍스트, TTS 오디오 base64 or null)을 반환한다.
/// 음성 입력(STT로 텍스트화한 것)과 텍스트 입력이 이 지점부터 동일한 경로를 탄다.
/// 돌려주는 것: (답, 소리, 이번에 고른 도구들).
///
/// 도구 목록을 같이 주는 이유: 앱이 답 밑에 "AI 가 고른 도구"를 띄운다.
/// 한 문장이 기기 두 개를 움직였다는 것은 답글만 봐서는 알 수 없고,
/// 그게 안 보이면 "리모컨 아니냐"는 말을 다시 듣는다.
/// wav 파일 하나를 스피커로 낸다. 어느 길로 나가는지가 까다로워서 따로 뺐다.
///
/// 젯슨의 소리 사정 (2026-11-11 전시장에서 확인):
///   - USB 마이크(card 0)는 **녹음 전용**이다. 거기로는 소리가 안 난다.
///   - 스피커는 Creative Stage SE mini(card 3)이고 **pipewire 가 쥐고 있다.**
///     그래서 `aplay -D plughw:CARD=mini` 는 "Device or resource busy" 로 막힌다.
///   - `aplay` 를 기본 장치로 쓰면 HDMI 쪽으로 가서 아무 소리도 안 난다.
///   → 결론: **pipewire 를 거쳐야 한다**(`pw-play`).
///
/// 그런데 systemd 서비스에는 `XDG_RUNTIME_DIR` 이 없어서, 그대로 부르면
/// `pw_context_connect() failed: Host is down` 으로 조용히 실패한다. 사람이
/// 셸에서 돌리면 되는데 서비스에서만 안 되는, 알아차리기 어려운 종류다.
/// 그래서 **여기서 직접 찾아 넣는다** — 서비스 파일을 고치는 것보다 코드가
/// 자기 사정을 들고 다니는 쪽이 낫다(젯슨을 다시 설치해도 따라온다).
fn play_wav_file(path: &std::path::Path) -> std::io::Result<bool> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").ok().or_else(|| {
        // /run/user/<uid> 하나를 찾는다. 전시 젯슨에는 로그인 사용자가 하나뿐이다.
        std::fs::read_dir("/run/user").ok()?.flatten().find_map(|e| {
            let p = e.path();
            p.is_dir().then(|| p.to_string_lossy().into_owned())
        })
    });

    if let Some(dir) = runtime_dir.as_deref() {
        let out = std::process::Command::new("pw-play")
            .arg(path)
            .env("XDG_RUNTIME_DIR", dir)
            .output();
        match out {
            Ok(o) if o.status.success() => return Ok(true),
            Ok(o) => tracing::warn!(
                "[스피커] pw-play 실패: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => tracing::warn!("[스피커] pw-play 를 못 돌렸습니다: {e}"),
        }
    } else {
        tracing::warn!("[스피커] XDG_RUNTIME_DIR 를 못 찾았습니다 — pipewire 로 못 갑니다");
    }

    // 마지막 수단. pipewire 가 없는 기계에서는 이쪽이 맞다.
    std::process::Command::new("aplay")
        .arg("-q")
        .arg(path)
        .output()
        .map(|o| o.status.success())
}

/// 만든 소리를 **젯슨에 붙은 스피커로** 직접 낸다.
///
/// 왜 서버가 내는가: 지금까지는 소리를 요청한 기기에 돌려주고 그 브라우저가
/// 재생했다. 그러면 아이패드에서 물으면 **손에 든 기기에서 소리가 나고 집은
/// 조용하다** — 부스에서는 집이 대답하는 것처럼 보이지 않는다.
/// 2026-11-11 전시에서 "어느 기기에서 묻든 답은 젯슨 스피커로"로 정했다.
///
/// 막지 않는다: 재생은 따로 띄워 두고 바로 돌아간다. 여기서 기다리면 답변이
/// 소리 길이만큼 늦어지고, 화면의 글도 그만큼 늦게 뜬다.
///
/// 한 번에 하나씩: 자물쇠로 줄을 세운다. 두 답이 겹치면 두 목소리가 동시에
/// 나와 둘 다 못 알아듣는다.
fn play_on_host(wav: Vec<u8>) {
    static SPEAKER: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let lock = SPEAKER.get_or_init(|| tokio::sync::Mutex::new(()));
    tokio::spawn(async move {
        let _guard = lock.lock().await;
        let path = std::env::temp_dir().join(format!(
            "hos-say-{}.wav",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        let p2 = path.clone();
        let r = tokio::task::spawn_blocking(move || {
            std::fs::write(&p2, &wav)?;
            let out = play_wav_file(&p2);
            let _ = std::fs::remove_file(&p2);
            out
        })
        .await;
        match r {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => tracing::warn!("[스피커] aplay 가 실패했습니다 — 소리 장치를 확인하세요"),
            Ok(Err(e)) => tracing::warn!("[스피커] 소리를 내지 못했습니다: {e}"),
            Err(e) => tracing::warn!("[스피커] 재생 작업이 깨졌습니다: {e}"),
        }
    });
}

async fn handle_command(state: &Arc<AppState>, text: &str, identity: &Identity) -> (String, Value, Value) {
    // 에이전트를 통한 제어에도 같은 권한 규칙이 걸린다. 일반 계정이 허용되지 않은 방을
    // 자연어로 요청하면 도구 단계에서 막힌다.
    let allowed = identity.allowed_rooms();
    // 집 컴퓨터에서 명령을 실행하는 건 마스터만 할 수 있다.
    // 부스의 핫스팟으로 들어온 관람객이 자연어로 젯슨에 명령을 내리면 안 된다.
    let can_run_commands = identity.is_master();
    // 이번 명령으로 고른 도구만 뽑아내기 위한 표식.
    let seq_before = state.activity.seq();
    let reply = state
        .agent
        .handle_user_input(
            text,
            &state.cfg,
            &state.devices,
            &state.settings,
            &state.mqtt_state,
            &state.mcp,
            allowed.as_deref(),
            can_run_commands,
            &state.pending_cmd,
            &state.events,
            &state.activity,
        )
        .await;
    // 답변 전문을 그대로 찍으면 여러 문단짜리 응답이 실시간 로그 패널을 통째로 덮어
    // 실제 시스템 로그를 밀어낸다(화면에서 그렇게 됐다). 한 줄로 줄여 남긴다.
    tracing::info!("[에이전트 응답] {}", crate::logbuf::one_line(&reply, 160));
    state.activity.reply(&reply);

    // 에이전트가 도구를 쓴 뒤에 읽어야 한다. 말 만들기 앞에 두는 이유는
    // 소리 만드는 데 몇 초가 걸리고, 그 사이에 다른 명령이 도구를 더 쓸 수 있어서다.
    let tools = Value::Array(
        state
            .activity
            .tools_since(seq_before)
            .into_iter()
            .map(|e| json!({"name": e.title, "detail": e.detail, "ok": e.ok}))
            .collect(),
    );

    let audio_base64 = match speak(&state, &reply).await {
        Ok(bytes) => {
            if state.settings.get().speak_on_host {
                // 집이 말한다. 요청한 기기에는 소리를 **돌려주지 않는다** —
                // 둘 다 내면 같은 말이 두 번 겹쳐 들린다.
                play_on_host(bytes);
                Value::Null
            } else {
                Value::String(BASE64.encode(bytes))
            }
        }
        Err(e) => {
            tracing::error!("[오류] TTS 실패: {e}");
            Value::Null
        }
    };

    (reply, audio_base64, tools)
}
