//! 사용자 계정 · 로그인 세션 · 권한
//!
//! 권한 모델 (실제 집의 작동 방식을 따른다):
//!  - 젯슨 핫스팟(10.0.0.0/24)이나 루프백에서 온 요청 = "집 안에 있는 사람".
//!    로그인 없이도 조회와 기기 제어가 된다. 집 안에 있으면 전등 스위치를 누를 수 있는 것과 같다.
//!  - 그 밖의 경로(VPN·외부)는 로그인해야 아무것도 할 수 있다.
//!  - 설정 변경·기기 등록·MCP 서버 등록·Node-RED처럼 시스템을 바꾸는 작업은
//!    어디서 접속했든 마스터 로그인이 필요하다.
//!  - 일반 계정은 허용된 방의 기기만 제어할 수 있다(ACL). 이 제한은 특히 외부 접속에서 의미가 있다.
//!
//! 비밀번호는 argon2로 해싱해서 저장한다. 세션 토큰은 users.json 옆
//! sessions.json에 남기므로 **서비스가 재시작돼도 로그인이 유지된다**.
//! 그 파일은 사실상 로그인 그 자체라서(토큰 한 줄이면 그 계정으로 들어온다)
//! 0600으로 두고, os_control의 읽기 금지 목록에도 올려 뒀다.

use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::RwLock;
use std::time::Duration;

/// 세션 유효 기간. 시연 중에 자꾸 풀리면 곤란하니 넉넉하게 잡는다.
const SESSION_TTL: Duration = Duration::from_secs(60 * 60 * 24 * 7);
pub const SESSION_COOKIE: &str = "hos_session";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// 모든 권한. 설정·계정·MCP·Node-RED까지.
    Master,
    /// 허용된 방의 기기만 제어. 시스템 설정은 불가.
    Member,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub username: String,
    pub display_name: String,
    pub role: Role,
    /// 주의: 이 필드는 디스크 저장에 반드시 포함되어야 한다.
    /// 예전에 serde(skip_serializing)을 걸었다가, API 응답뿐 아니라 users.json에서도
    /// 해시가 빠져 재시작 시 계정이 전부 사라지는 버그가 있었다.
    /// 외부로 내보낼 때는 아래 redacted()를 써서 가린다.
    pub password_hash: String,
    /// ["*"]이면 전체 허용. 그 외에는 방 id 목록.
    #[serde(default)]
    pub allowed_rooms: Vec<String>,
}

impl User {
    /// 비밀번호 해시를 뺀 표현. 웹으로 나가는 건 항상 이걸 쓴다.
    pub fn redacted(&self) -> serde_json::Value {
        serde_json::json!({
            "username": self.username,
            "display_name": self.display_name,
            "role": self.role,
            "allowed_rooms": self.allowed_rooms,
        })
    }

    pub fn may_control_room(&self, room_id: &str) -> bool {
        match self.role {
            Role::Master => true,
            Role::Member => self.allowed_rooms.iter().any(|r| r == "*" || r == room_id),
        }
    }
}

/// 요청 하나의 신원. 미들웨어가 판별해 request extensions에 넣는다.
#[derive(Debug, Clone)]
pub enum Identity {
    /// 집 안(핫스팟/루프백)에서 온 비로그인 요청.
    LocalGuest,
    /// 로그인한 사용자.
    User(User),
    /// 외부에서 온 비로그인 요청. 아무것도 할 수 없다.
    Anonymous,
}

impl Identity {
    /// 조회·기기 제어가 가능한가.
    pub fn may_operate(&self) -> bool {
        !matches!(self, Identity::Anonymous)
    }

    /// 시스템을 바꾸는 작업이 가능한가 (마스터 전용).
    pub fn is_master(&self) -> bool {
        matches!(self, Identity::User(u) if u.role == Role::Master)
    }

    /// 이 방의 기기를 제어할 수 있는가.
    pub fn may_control_room(&self, room_id: &str) -> bool {
        match self {
            // 집 안에 있는 사람은 모든 방을 제어할 수 있다.
            Identity::LocalGuest => true,
            Identity::User(u) => u.may_control_room(room_id),
            Identity::Anonymous => false,
        }
    }

    /// 제어 가능한 방 목록. None이면 제한 없음.
    /// 에이전트에게 넘겨서 도구 실행 단계에서도 같은 규칙을 적용한다.
    pub fn allowed_rooms(&self) -> Option<Vec<String>> {
        match self {
            Identity::LocalGuest => None,
            Identity::Anonymous => Some(Vec::new()),
            Identity::User(u) => match u.role {
                Role::Master => None,
                Role::Member => {
                    if u.allowed_rooms.iter().any(|r| r == "*") {
                        None
                    } else {
                        Some(u.allowed_rooms.clone())
                    }
                }
            },
        }
    }

    pub fn label(&self) -> String {
        match self {
            Identity::LocalGuest => "집 안 사용자".into(),
            Identity::Anonymous => "비로그인".into(),
            Identity::User(u) => u.display_name.clone(),
        }
    }
}

struct Session {
    username: String,
    /// 만료 시각(에포크 초).
    ///
    /// Instant가 아니라 벽시계를 쓰는 이유: Instant는 부팅 기준이라
    /// 재시작하면 뜻이 사라진다. 디스크에 남기려면 벽시계여야 한다.
    expires_unix: i64,
}

/// 디스크에 남기는 세션 한 줄.
#[derive(Serialize, Deserialize)]
struct StoredSession {
    token: String,
    username: String,
    expires_unix: i64,
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub struct AuthStore {
    path: std::path::PathBuf,
    sessions_path: std::path::PathBuf,
    users: RwLock<Vec<User>>,
    sessions: RwLock<HashMap<String, Session>>,
}

#[derive(Debug)]
pub struct AuthError(pub String);

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AuthStore {
    pub fn load(path: std::path::PathBuf) -> Self {
        let users: Vec<User> = match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
                tracing::error!("[인증] {} 해석 실패, 계정 없음 상태로 시작합니다: {e}", path.display());
                Vec::new()
            }),
            Err(_) => {
                tracing::info!("[인증] {} 가 없습니다. 최초 실행이면 마스터 계정을 만들어야 합니다.", path.display());
                Vec::new()
            }
        };
        let sessions_path = path.with_file_name("sessions.json");
        let sessions = Self::load_sessions(&sessions_path);
        AuthStore {
            path,
            sessions_path,
            users: RwLock::new(users),
            sessions: RwLock::new(sessions),
        }
    }

    /// 디스크에 남아 있던 세션을 되살린다. 만료된 것은 버린다.
    ///
    /// 이게 없으면 전시장에서 젯슨을 한 번만 재부팅해도 부스의 모든 기기가
    /// 로그아웃된다 — 키오스크·아이패드·폰에서 각각 다시 로그인해야 한다.
    /// 토큰 수명(7일)은 그대로 두고 **프로세스 수명과 떼어 놓는다**.
    fn load_sessions(path: &std::path::Path) -> HashMap<String, Session> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return HashMap::new();
        };
        let stored: Vec<StoredSession> = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                // 세션 파일이 깨진 건 집이 멈출 일이 아니다. 다시 로그인하면 된다.
                tracing::warn!("[인증] {} 해석 실패, 세션 없이 시작합니다: {e}", path.display());
                return HashMap::new();
            }
        };
        let now = now_unix();
        let total = stored.len();
        let live: HashMap<String, Session> = stored
            .into_iter()
            .filter(|s| s.expires_unix > now)
            .map(|s| (s.token, Session { username: s.username, expires_unix: s.expires_unix }))
            .collect();
        if total > 0 {
            tracing::info!("[인증] 세션 {}개 복원 (만료 {}개 버림)", live.len(), total - live.len());
        }
        live
    }

    /// 세션 목록을 디스크에 쓴다.
    ///
    /// **이 파일은 로그인 그 자체다.** 토큰 한 줄이면 비밀번호 없이 그 계정으로
    /// 들어온다. 그래서 rename 전에 0600으로 잠근다 — 먼저 옮기고 나중에
    /// 권한을 고치면 그 틈에 읽힌다.
    fn save_sessions(&self, sessions: &HashMap<String, Session>) {
        let now = now_unix();
        let stored: Vec<StoredSession> = sessions
            .iter()
            .filter(|(_, s)| s.expires_unix > now)
            .map(|(t, s)| StoredSession {
                token: t.clone(),
                username: s.username.clone(),
                expires_unix: s.expires_unix,
            })
            .collect();
        let Ok(json) = serde_json::to_string(&stored) else { return };
        let tmp = self.sessions_path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, json) {
            tracing::warn!("[인증] 세션 저장 실패: {e}");
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        if let Err(e) = std::fs::rename(&tmp, &self.sessions_path) {
            tracing::warn!("[인증] 세션 저장 실패: {e}");
        }
    }

    /// 계정이 하나도 없으면 최초 설정이 필요한 상태다.
    pub fn needs_setup(&self) -> bool {
        self.users.read().unwrap().is_empty()
    }

    fn save(&self, users: &[User]) -> Result<(), AuthError> {
        let json = serde_json::to_string_pretty(users).map_err(|e| AuthError(e.to_string()))?;
        // devices.json과 같은 방식: 임시 파일에 쓰고 rename으로 원자적 교체.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| AuthError(format!("계정 저장 실패: {e}")))?;
        // 권한은 rename **전에** 잠근다. 먼저 옮기고 나중에 고치면 그 틈에 읽힌다.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| AuthError(format!("계정 저장 실패: {e}")))?;
        Ok(())
    }

    pub fn hash_password(password: &str) -> Result<String, AuthError> {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| AuthError(format!("비밀번호 해싱 실패: {e}")))
    }

    pub fn create_user(
        &self,
        username: &str,
        display_name: &str,
        password: &str,
        role: Role,
        allowed_rooms: Vec<String>,
    ) -> Result<(), AuthError> {
        let username = username.trim();
        if username.is_empty() {
            return Err(AuthError("아이디를 입력하세요.".into()));
        }
        if !username.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(AuthError("아이디는 영문·숫자·_·- 만 쓸 수 있습니다.".into()));
        }
        if password.chars().count() < 8 {
            return Err(AuthError("비밀번호는 8자 이상이어야 합니다.".into()));
        }
        let mut users = self.users.write().unwrap();
        if users.iter().any(|u| u.username == username) {
            return Err(AuthError("이미 있는 아이디입니다.".into()));
        }
        users.push(User {
            username: username.to_string(),
            display_name: if display_name.trim().is_empty() { username.to_string() } else { display_name.trim().to_string() },
            role,
            password_hash: Self::hash_password(password)?,
            allowed_rooms,
        });
        self.save(&users)?;
        tracing::info!("[인증] 계정 생성: {username}");
        Ok(())
    }

    pub fn delete_user(&self, username: &str) -> Result<(), AuthError> {
        let mut users = self.users.write().unwrap();
        let before = users.len();
        // 마지막 마스터 계정은 지울 수 없다. 지우면 아무도 설정을 못 바꾸게 된다.
        let masters = users.iter().filter(|u| u.role == Role::Master).count();
        if let Some(target) = users.iter().find(|u| u.username == username) {
            if target.role == Role::Master && masters <= 1 {
                return Err(AuthError("마지막 마스터 계정은 삭제할 수 없습니다.".into()));
            }
        }
        users.retain(|u| u.username != username);
        if users.len() == before {
            return Err(AuthError("없는 계정입니다.".into()));
        }
        self.save(&users)?;
        // 그 계정의 세션도 모두 끊는다 — 디스크에서도.
        {
            let mut sessions = self.sessions.write().unwrap();
            sessions.retain(|_, s| s.username != username);
            self.save_sessions(&sessions);
        }
        tracing::info!("[인증] 계정 삭제: {username}");
        Ok(())
    }

    pub fn list_users(&self) -> Vec<User> {
        self.users.read().unwrap().clone()
    }

    /// 아이디/비밀번호를 확인하고 세션 토큰을 발급한다.
    pub fn login(&self, username: &str, password: &str) -> Result<String, AuthError> {
        let user = self
            .users
            .read()
            .unwrap()
            .iter()
            .find(|u| u.username == username)
            .cloned();

        // 아이디가 없어도 해시 검증과 비슷한 시간을 쓰도록 한다(존재 여부가 응답 시간으로 새지 않게).
        let user = match user {
            Some(u) => u,
            None => {
                let _ = Self::hash_password(password);
                return Err(AuthError("아이디 또는 비밀번호가 올바르지 않습니다.".into()));
            }
        };

        let parsed = PasswordHash::new(&user.password_hash)
            .map_err(|_| AuthError("저장된 비밀번호 형식이 올바르지 않습니다.".into()))?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map_err(|_| AuthError("아이디 또는 비밀번호가 올바르지 않습니다.".into()))?;

        let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        {
            let mut sessions = self.sessions.write().unwrap();
            sessions.insert(
                token.clone(),
                Session {
                    username: user.username.clone(),
                    expires_unix: now_unix() + SESSION_TTL.as_secs() as i64,
                },
            );
            self.save_sessions(&sessions);
        }
        tracing::info!("[인증] 로그인: {}", user.username);
        Ok(token)
    }

    pub fn logout(&self, token: &str) {
        let mut sessions = self.sessions.write().unwrap();
        sessions.remove(token);
        self.save_sessions(&sessions);
    }

    /// 토큰으로 사용자를 찾는다. 만료된 세션은 지운다.
    pub fn user_for_token(&self, token: &str) -> Option<User> {
        let mut sessions = self.sessions.write().unwrap();
        match sessions.get(token) {
            Some(s) if s.expires_unix > now_unix() => {
                let username = s.username.clone();
                drop(sessions);
                self.users.read().unwrap().iter().find(|u| u.username == username).cloned()
            }
            Some(_) => {
                sessions.remove(token);
                self.save_sessions(&sessions);
                None
            }
            None => None,
        }
    }
}

/// 이 IP가 "집 안"으로 볼 수 있는 주소인가.
///
/// 젯슨 핫스팟 대역(10.0.0.0/24)과 루프백은 **언제나** 집 안이다. 이 둘은
/// 설정이 깨져도 남아 있어야 한다 — 그래야 설정을 고치러 들어갈 수 있다.
/// VPN(10.8.2.x)은 집 밖으로 본다.
///
/// 집에 공유기를 따로 두는 구성(사람 기기는 공유기, ESP32 는 젯슨 핫스팟)에서는
/// 그 공유기 대역도 집 안이어야 하는데, 그건 집마다 다르므로 코드에 박지 않고
/// 설정(`home_networks`)으로 받는다. is_home_network_with 를 쓸 것.
pub fn is_home_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback() || (o[0] == 10 && o[1] == 0 && o[2] == 0)
        }
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// 기본 대역 + 설정에 적힌 대역까지 본다.
pub fn is_home_network_with(ip: IpAddr, extra: &[String]) -> bool {
    is_home_network(ip) || extra.iter().any(|c| ip_in_cidr(ip, c))
}

/// "172.16.1.0/24" 같은 표기에 이 주소가 드는가.
///
/// 모양이 이상하면 **false** 다. 못 읽은 설정을 "통과"로 치면, 오타 하나가
/// 집을 통째로 열어 버린다. 의심스러우면 막는 쪽.
pub fn ip_in_cidr(ip: IpAddr, cidr: &str) -> bool {
    let cidr = cidr.trim();
    if cidr.is_empty() {
        return false;
    }
    let (base, bits) = match cidr.split_once('/') {
        Some((b, p)) => match p.trim().parse::<u32>() {
            Ok(n) => (b.trim(), n),
            Err(_) => return false,
        },
        None => (cidr, 32),
    };
    if bits > 32 {
        return false;
    }
    let (IpAddr::V4(got), Ok(want)) = (ip, base.parse::<std::net::Ipv4Addr>()) else {
        // IPv6 는 아직 다루지 않는다. 모르면 막는다.
        return false;
    };
    if bits == 0 {
        // 0.0.0.0/0 은 "전부"다. 실수로 적었을 가능성이 높아 받아들이지 않는다 —
        // 그걸 원하면 로그인 없이 쓰겠다는 뜻이고, 그건 다른 설정이어야 한다.
        return false;
    }
    let mask = u32::MAX << (32 - bits);
    (u32::from(got) & mask) == (u32::from(want) & mask)
}

/// Cookie 헤더에서 세션 토큰만 골라낸다.
pub fn session_token_from_cookies(cookie_header: Option<&str>) -> Option<String> {
    let header = cookie_header?;
    header.split(';').find_map(|part| {
        let (k, v) = part.split_once('=')?;
        if k.trim() == SESSION_COOKIE {
            Some(v.trim().to_string())
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store() -> AuthStore {
        let p = std::env::temp_dir().join(format!("hos-users-{}.json", uuid::Uuid::new_v4()));
        AuthStore::load(p)
    }

    #[test]
    fn fresh_store_needs_setup() {
        assert!(tmp_store().needs_setup());
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// 핫스팟과 루프백은 설정과 무관하게 언제나 집 안이어야 한다.
    /// 이게 깨지면 설정을 고치러 들어갈 길까지 막힌다.
    #[test]
    fn hotspot_and_loopback_are_always_home() {
        assert!(is_home_network_with(ip("10.0.0.42"), &[]));
        assert!(is_home_network_with(ip("127.0.0.1"), &[]));
        // VPN 은 집 밖이다.
        assert!(!is_home_network_with(ip("10.8.2.100"), &[]));
    }

    #[test]
    fn configured_subnet_counts_as_home() {
        let cfg = vec!["172.16.1.0/24".to_string()];
        assert!(is_home_network_with(ip("172.16.1.77"), &cfg));
        assert!(!is_home_network_with(ip("172.16.2.77"), &cfg), "옆 대역은 아니다");
    }

    /// 오타 하나가 집을 통째로 열면 안 된다. 못 읽는 값은 전부 막는다.
    #[test]
    fn broken_cidr_never_opens_the_house() {
        for bad in ["", "   ", "172.16.1.0/", "172.16.1.0/33", "172.16.1.0/abc",
                    "그냥글자", "0.0.0.0/0", "::1/0"] {
            assert!(!ip_in_cidr(ip("172.16.1.77"), bad), "{bad} 가 통과하면 안 된다");
            assert!(!ip_in_cidr(ip("8.8.8.8"), bad), "{bad} 가 통과하면 안 된다");
        }
    }

    #[test]
    fn plain_address_without_slash_matches_only_itself() {
        assert!(ip_in_cidr(ip("172.16.1.9"), "172.16.1.9"));
        assert!(!ip_in_cidr(ip("172.16.1.10"), "172.16.1.9"));
    }

    #[test]
    fn create_login_and_reject_wrong_password() {
        let s = tmp_store();
        s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        assert!(!s.needs_setup());
        let token = s.login("dad", "superSecret1").expect("로그인 성공해야 함");
        assert!(s.user_for_token(&token).is_some());
        assert!(s.login("dad", "wrongpass123").is_err());
        assert!(s.login("nobody", "superSecret1").is_err());
    }

    #[test]
    fn password_is_not_stored_in_plaintext() {
        let s = tmp_store();
        s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        let u = &s.list_users()[0];
        assert!(!u.password_hash.contains("superSecret1"));
        assert!(u.password_hash.starts_with("$argon2"));
    }

    #[test]
    fn short_password_is_rejected() {
        let s = tmp_store();
        assert!(s.create_user("dad", "아빠", "short", Role::Master, vec!["*".into()]).is_err());
    }

    #[test]
    fn last_master_cannot_be_deleted() {
        let s = tmp_store();
        s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        s.create_user("kid", "지훈", "anotherPass1", Role::Member, vec!["bedroom".into()]).unwrap();
        assert!(s.delete_user("dad").is_err(), "마지막 마스터는 삭제 불가여야 함");
        assert!(s.delete_user("kid").is_ok());
    }

    /// 예전에 users.json에 해시가 저장되지 않아 재시작하면 계정이 사라지는 버그가 있었다.
    /// 저장 후 다시 읽어서 로그인이 되는지 확인한다.
    #[test]
    fn accounts_survive_a_reload_from_disk() {
        let path = std::env::temp_dir().join(format!("hos-users-{}.json", uuid::Uuid::new_v4()));
        {
            let s = AuthStore::load(path.clone());
            s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        }
        let reloaded = AuthStore::load(path.clone());
        assert!(!reloaded.needs_setup(), "재시작 후에도 계정이 남아 있어야 함");
        assert!(reloaded.login("dad", "superSecret1").is_ok(), "재시작 후에도 로그인돼야 함");
        let _ = std::fs::remove_file(path);
    }

    /// 이게 이 변경의 이유다. 전에는 세션이 메모리에만 있어서, 전시장에서
    /// 젯슨을 한 번만 재부팅해도 부스의 모든 기기가 로그아웃됐다.
    #[test]
    fn sessions_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("hos-sess-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");

        let token = {
            let s = AuthStore::load(path.clone());
            s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
            s.login("dad", "superSecret1").unwrap()
        };

        // 프로세스가 죽었다 살아난 셈이다.
        let restarted = AuthStore::load(path.clone());
        let who = restarted.user_for_token(&token);
        assert!(who.is_some(), "재시작 후에도 로그인이 남아 있어야 한다");
        assert_eq!(who.unwrap().username, "dad");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn logout_is_remembered_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("hos-sess-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");

        let token = {
            let s = AuthStore::load(path.clone());
            s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
            let t = s.login("dad", "superSecret1").unwrap();
            s.logout(&t);
            t
        };

        let restarted = AuthStore::load(path.clone());
        assert!(restarted.user_for_token(&token).is_none(), "로그아웃이 되살아나면 안 된다");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// 만료된 토큰이 파일에 남아 있어도 되살아나면 안 된다.
    #[test]
    fn expired_sessions_are_not_restored() {
        let dir = std::env::temp_dir().join(format!("hos-sess-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");
        {
            let s = AuthStore::load(path.clone());
            s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        }
        // 어제 만료된 토큰을 손으로 심는다.
        std::fs::write(
            dir.join("sessions.json"),
            format!(
                r#"[{{"token":"stale","username":"dad","expires_unix":{}}}]"#,
                now_unix() - 86_400
            ),
        )
        .unwrap();

        let s = AuthStore::load(path.clone());
        assert!(s.user_for_token("stale").is_none(), "만료된 토큰이 되살아났다");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// 세션 파일이 깨져도 집은 그냥 돈다 — 다시 로그인하면 되는 일이다.
    #[test]
    fn a_broken_session_file_does_not_stop_startup() {
        let dir = std::env::temp_dir().join(format!("hos-sess-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");
        {
            let s = AuthStore::load(path.clone());
            s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        }
        std::fs::write(dir.join("sessions.json"), "{이건 json 이 아니다").unwrap();

        let s = AuthStore::load(path.clone());
        assert!(!s.needs_setup(), "계정은 멀쩡해야 한다");
        assert!(s.login("dad", "superSecret1").is_ok(), "로그인은 돼야 한다");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// 토큰 한 줄이면 비밀번호 없이 들어온다. 남이 읽으면 안 된다.
    #[cfg(unix)]
    #[test]
    fn the_session_file_is_not_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hos-sess-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");
        let s = AuthStore::load(path.clone());
        s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        s.login("dad", "superSecret1").unwrap();

        for f in ["users.json", "sessions.json"] {
            let mode = std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{f} 권한이 {mode:o}");
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn redacted_view_hides_the_password_hash() {
        let s = tmp_store();
        s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        let v = s.list_users()[0].redacted();
        assert!(v.get("password_hash").is_none(), "해시가 밖으로 나가면 안 된다");
        assert_eq!(v["username"], "dad");
    }

    #[test]
    fn logout_invalidates_session() {
        let s = tmp_store();
        s.create_user("dad", "아빠", "superSecret1", Role::Master, vec!["*".into()]).unwrap();
        let t = s.login("dad", "superSecret1").unwrap();
        s.logout(&t);
        assert!(s.user_for_token(&t).is_none());
    }

    #[test]
    fn member_acl_limits_rooms() {
        let member = User {
            username: "kid".into(),
            display_name: "지훈".into(),
            role: Role::Member,
            password_hash: String::new(),
            allowed_rooms: vec!["bedroom".into()],
        };
        assert!(member.may_control_room("bedroom"));
        assert!(!member.may_control_room("livingroom"));

        let id = Identity::User(member);
        assert_eq!(id.allowed_rooms(), Some(vec!["bedroom".to_string()]));
        assert!(!id.is_master());
        assert!(id.may_operate());
    }

    #[test]
    fn local_guest_may_control_but_not_administer() {
        let g = Identity::LocalGuest;
        assert!(g.may_operate());
        assert!(g.may_control_room("livingroom"));
        assert!(!g.is_master(), "집 안 사용자라도 설정 변경은 안 된다");
        assert_eq!(g.allowed_rooms(), None);
    }

    #[test]
    fn anonymous_can_do_nothing() {
        let a = Identity::Anonymous;
        assert!(!a.may_operate());
        assert!(!a.may_control_room("livingroom"));
        assert!(!a.is_master());
    }

    #[test]
    fn home_network_detection() {
        assert!(is_home_network("10.0.0.28".parse().unwrap()), "핫스팟 대역은 집 안");
        assert!(is_home_network("127.0.0.1".parse().unwrap()));
        assert!(!is_home_network("10.8.2.100".parse().unwrap()), "VPN은 외부로 본다");
        assert!(!is_home_network("192.168.0.5".parse().unwrap()));
    }

    #[test]
    fn cookie_parsing_picks_the_right_value() {
        assert_eq!(
            session_token_from_cookies(Some("other=1; hos_session=abc123; x=2")),
            Some("abc123".to_string())
        );
        assert_eq!(session_token_from_cookies(Some("other=1")), None);
        assert_eq!(session_token_from_cookies(None), None);
    }
}
