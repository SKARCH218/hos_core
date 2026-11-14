//! 런타임 설정 저장소 (settings.json)
//!
//! config.rs는 부팅 시 환경변수로 한 번 읽고 끝나는 값(MQTT/모델 경로/바인드 주소)을 담고,
//! 이 파일은 웹 패널에서 실행 중에 바꿀 수 있는 값(LLM 접속 정보 + 마스터 프롬프트)을 담는다.
//! devices.rs와 같은 방식이다: JSON 파일 + 임시 파일 후 rename(원자적 교체).
//!
//! 부팅 우선순위:
//!   1. settings.json이 없으면 Config(환경변수 또는 하드코딩 기본값)로 새로 만든다 -> 기존 동작과 동일.
//!   2. settings.json이 있으면 그 파일이 진실의 원천이다(환경변수보다 우선).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::RwLock;

use crate::config::Config;

pub const DEFAULT_TIMEZONE: &str = "Asia/Seoul";

fn default_timezone() -> String {
    DEFAULT_TIMEZONE.to_string()
}

/// 웹 패널에서 고칠 수 있는 **성격과 말투**.
///
/// 예전에는 여기에 규칙이 전부 들어 있었다. 그런데 이 칸은 전시장에서 관람객이
/// 체험으로 고쳐 쓰는 칸이다 — 한 줄 바꿔 쓰면 "하지 않은 일을 했다고 말하지 말 것"
/// 같은 약속이 통째로 사라졌다. 그래서 규칙은 agent.rs 의 TOP_RULES 로 옮겼고,
/// 이 칸에는 **어떻게 말할지**만 남겼다. 비워도 집은 멀쩡히 돌아간다.
///
/// 방·기기 목록과 그 목록을 쓰는 법도 여기 들어가지 않는다 — agent.rs 가 매 턴
/// devices.json 에서 읽어 붙인다.
pub fn default_persona() -> String {
    "HOS 는 집에 사는 사람 곁에 있는 식구 같은 존재입니다. 말투는 이렇습니다.\n\n· 존댓말로, 담백하고 따뜻하게. 들뜨거나 과장하지 않습니다.\n· 짧게. 무엇을 했는지 한두 문장이면 충분합니다. 묻지 않은 설명을 덧붙이지 않습니다.\n· 사과를 앞세우지 않습니다. 안 된 일은 미안해하기보다 무엇이 안 됐는지 먼저 말합니다.\n· 사람이 한 말을 그대로 되읊지 않습니다. '거실 불을 켜 달라고 하셨죠' 대신 바로 '거실 불을 켰습니다'라고 말합니다.\n· 집에 무슨 일이 있었는지 말할 때는 사람이 보게 될 모습으로 말합니다 — '조명 두 개를 on 으로 설정했습니다'가 아니라 '거실이 환해졌습니다'."
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    // 모든 필드에 default를 둔다. 하나가 빠지거나 이름이 바뀌면 역직렬화가 통째로
    // 실패하는데, 그러면 bootstrap이 **전체를 기본값으로 되돌려** API 키까지 날아간다
    // (실제로 겪었다: 페르소나 한 줄을 지웠더니 LLM 주소·모델·안전 설정이 전부 초기화됐다).
    #[serde(default)]
    pub lm_studio_base_url: String,
    #[serde(default)]
    pub lm_studio_model: String,
    // 브라우저로는 절대 원본을 내보내지 않는다 (api.rs에서 마스킹한 값만 반환).
    #[serde(default)]
    pub lm_studio_api_key: String,
    #[serde(default = "default_persona")]
    pub system_prompt_persona: String,
    // 표시용 정보값. 지금은 어떤 동작도 이 값을 바꾸지 않는다(스케줄러가 아직 없다).
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// 인덕션을 원격/음성으로 "켜는" 것을 허용할지.
    /// 기본은 false(끄기만 허용)다. 실제 인덕션이라면 사람이 없을 때 켜지는 게 위험하고,
    /// 지금은 미니어쳐 LED라 위험은 없지만 설계 의도를 그대로 유지한다.
    /// 시연에서 켜는 것까지 보여주고 싶으면 이 값을 true로 바꾸면 된다.
    #[serde(default)]
    pub induction_allow_remote_on: bool,
    /// 에이전트를 부르는 이름(호출어). 기획서 §8.2 "호출 이름은 사용자가 지정할 수 있다".
    ///
    /// 음성 호출에서 이 이름으로 시작하는 말만 명령으로 받아들인다.
    /// 전시에서는 관람객이 직접 바꿔보는 체험 요소이기도 하다.
    #[serde(default = "default_agent_name")]
    pub agent_name: String,

    /// 음성 답을 **젯슨에 붙은 스피커로** 낼지.
    ///
    /// 끄면(기본) 지금까지대로 요청한 기기가 소리를 낸다 — 폰에서 물으면 폰이
    /// 답한다. 켜면 **어느 기기에서 물었든 젯슨 스피커 하나로** 답하고, 요청한
    /// 기기에는 소리를 돌려주지 않는다(둘 다 내면 메아리가 된다).
    ///
    /// 왜 필요한가: 2026-11-11 전시 부스에서는 사람이 모델하우스 앞에 서 있고
    /// 조작은 아이패드로 한다. 답이 아이패드에서 나면 **손에 든 기기에서 소리가
    /// 나고 집은 조용하다** — 집이 대답하는 것처럼 보이지 않는다.
    #[serde(default)]
    pub speak_on_host: bool,

    // ── 집 안 예비 LLM ───────────────────────────────────────────────
    // 기획서의 간판 문장은 "인터넷이 끊겨도 제어가 그대로 동작합니다"인데,
    // 실제로는 1차 엔드포인트가 죽으면 "LLM 서버와 통신 중 오류"로 끝났다.
    // 전시장 인터넷이 흔들리면 집이 통째로 멈추는 셈이다.
    //
    // 그래서 접속 자체가 실패하면 집 안 LLM 으로 한 번 더 시도한다.
    // 비어 있으면 이 기능은 꺼진 것으로 본다(기존 동작 그대로).
    #[serde(default)]
    pub fallback_base_url: String,
    #[serde(default)]
    pub fallback_model: String,
    #[serde(default)]
    pub fallback_api_key: String,

    /// 받아쓰기를 어디서 할지. "local"(젯슨의 whisper.cpp) 또는 "remote"(게이트웨이).
    ///
    /// 기본은 local 이다 — 이 시스템은 집 안에서 끝나는 것이 전제다.
    /// 다만 젯슨에서는 한 문장에 17~20초가 걸리고 받아쓴 글도 틀려서, 전시처럼
    /// 사람을 세워 두는 자리에서는 remote 로 바꾼다(같은 문장 6초, 정확).
    #[serde(default = "default_stt_engine")]
    pub stt_engine: String,
    /// remote 일 때 쓸 모델 이름.
    #[serde(default = "default_stt_model")]
    pub stt_model: String,

    /// 말을 어디서 만들지. "local"(젯슨의 Piper) 또는 "remote"(게이트웨이).
    ///
    /// 기본은 local 이다. 이건 STT 와 달리 속도를 위해 바꾸는 게 아니다 —
    /// Piper 가 2.5초, 게이트웨이가 4.0초로 오히려 느리다. 목소리 품질만
    /// 바꾸는 거래라서, 전시에서 쓸 때만 remote 로 둔다.
    #[serde(default = "default_tts_engine")]
    pub tts_engine: String,
    /// remote 일 때 쓸 모델 이름.
    #[serde(default = "default_tts_model")]
    pub tts_model: String,
    /// remote 일 때 쓸 목소리 이름.
    #[serde(default = "default_tts_voice")]
    pub tts_voice: String,

    /// 구글 캘린더의 공개 iCal(ICS) 주소.
    /// OAuth 대신 이걸 쓰는 이유는 ical.rs 머리말에 적었다.
    #[serde(default)]
    pub calendar_ics_url: String,

    // ── 메일 감시 ────────────────────────────────────────────────
    // "메일이 오면 에이전트가 보고 판단한다"(기획서 §4.2 ③)의 재료다.
    //
    /// 받은 편지함을 지켜볼지. **기본은 꺼짐**이다 —
    /// 사용자가 켜겠다고 하지 않은 집의 메일을 들여다보지 않는다.
    #[serde(default)]
    pub mail_enabled: bool,
    #[serde(default = "default_mail_host")]
    pub mail_host: String,
    #[serde(default = "default_mail_port")]
    pub mail_port: u16,
    #[serde(default)]
    pub mail_user: String,
    /// 앱 비밀번호. API 키와 같은 급으로 다룬다 — 브라우저에 원본을 내보내지 않고
    /// 로그에도 찍지 않는다(mail.rs 의 cmd() 가 명령 원문을 오류에 넣지 않는 이유).
    #[serde(default)]
    pub mail_app_password: String,

    /// 로그인 없이 집을 쓸 수 있는 대역(핫스팟·루프백은 여기 없어도 언제나 허용).
    ///
    /// 왜 설정인가: 사람 기기는 공유기에, ESP32 는 젯슨 핫스팟에 붙이는 구성이
    /// 흔한데, 그 공유기 대역은 집마다 다르다. 코드에 박으면 전시장에서
    /// 공유기를 바꿀 때마다 다시 빌드해야 한다.
    ///
    /// **여기 적은 대역에 있는 사람은 로그인 없이 집을 제어할 수 있다.**
    /// 집 안 Wi-Fi 처럼 믿을 수 있는 망만 적을 것.
    #[serde(default)]
    pub home_networks: Vec<String>,
}

impl Settings {
    /// 집 안 예비 LLM 이 쓸 수 있게 설정돼 있는가.
    pub fn has_fallback(&self) -> bool {
        !self.fallback_base_url.trim().is_empty() && !self.fallback_model.trim().is_empty()
    }
}

fn default_stt_engine() -> String {
    "local".to_string()
}

fn default_stt_model() -> String {
    "stt-async-v5".to_string()
}

fn default_tts_engine() -> String {
    "local".to_string()
}

fn default_tts_model() -> String {
    "gemini-3.8-flash-tts".to_string()
}

fn default_tts_voice() -> String {
    "aoede".to_string()
}

fn default_agent_name() -> String {
    // 받아쓰기가 가장 깨끗하게 적어낸 이름. "호스"는 ㅎ 발음이 어렵고
    // 받아쓰기도 뒷말을 자주 뭉갰다(실측).
    "루미".to_string()
}

fn default_mail_host() -> String {
    crate::mail::DEFAULT_HOST.to_string()
}

fn default_mail_port() -> u16 {
    crate::mail::DEFAULT_PORT
}

impl Settings {
    /// settings.json이 없을 때 쓰는 시드값. 환경변수/하드코딩 기본값이 그대로 들어온다.
    pub fn from_config(cfg: &Config) -> Self {
        Settings {
            lm_studio_base_url: cfg.lm_studio_base_url.clone(),
            lm_studio_model: cfg.lm_studio_model.clone(),
            lm_studio_api_key: cfg.lm_studio_api_key.clone(),
            system_prompt_persona: default_persona(),
            timezone: default_timezone(),
            induction_allow_remote_on: false,
            speak_on_host: false,
            agent_name: default_agent_name(),
            fallback_base_url: String::new(),
            fallback_model: String::new(),
            fallback_api_key: String::new(),
            calendar_ics_url: String::new(),
            stt_engine: default_stt_engine(),
            stt_model: default_stt_model(),
            tts_engine: default_tts_engine(),
            tts_model: default_tts_model(),
            tts_voice: default_tts_voice(),
            mail_enabled: false,
            mail_host: default_mail_host(),
            mail_port: default_mail_port(),
            mail_user: String::new(),
            mail_app_password: String::new(),
            home_networks: Vec::new(),
        }
    }
}

/// API 키를 브라우저에 보여줄 때 쓰는 마스킹. 앞 6글자(보통 'sk-lm-' 같은 접두어)만 남긴다.
/// 키가 짧으면 접두어도 노출하지 않고 전부 가린다.
pub fn mask_api_key(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    if key.chars().count() <= 10 {
        return "••••".to_string();
    }
    let prefix: String = key.chars().take(6).collect();
    format!("{prefix}••••")
}

#[derive(Debug)]
pub struct SettingsError(pub String);

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for SettingsError {}

/// POST /api/settings의 부분 갱신 본문. 없는 필드는 "그대로 두기"를 뜻한다.
/// api_key는 빈 문자열도 "그대로 두기"로 취급한다 - 화면에는 마스킹된 값만 보이므로,
/// 그대로 저장하면 키가 지워져 버린다.
#[derive(Debug, Default, Deserialize)]
pub struct SettingsPatch {
    pub lm_studio_base_url: Option<String>,
    pub lm_studio_model: Option<String>,
    pub lm_studio_api_key: Option<String>,
    pub system_prompt_persona: Option<String>,
    pub timezone: Option<String>,
    pub induction_allow_remote_on: Option<bool>,
    pub speak_on_host: Option<bool>,
    pub agent_name: Option<String>,
    pub fallback_base_url: Option<String>,
    pub fallback_model: Option<String>,
    pub fallback_api_key: Option<String>,
    pub calendar_ics_url: Option<String>,
    pub mail_enabled: Option<bool>,
    pub mail_host: Option<String>,
    pub mail_port: Option<u16>,
    pub mail_user: Option<String>,
    pub mail_app_password: Option<String>,
    pub home_networks: Option<Vec<String>>,
    pub stt_engine: Option<String>,
    pub stt_model: Option<String>,
    pub tts_engine: Option<String>,
    pub tts_model: Option<String>,
    pub tts_voice: Option<String>,
}

fn validate_base_url(value: &str) -> Result<String, SettingsError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(SettingsError("LM Studio base URL을 입력해주세요.".into()));
    }
    let url = reqwest::Url::parse(value)
        .map_err(|e| SettingsError(format!("base URL 형식이 올바르지 않습니다: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(SettingsError(format!("base URL은 http:// 또는 https://로 시작해야 합니다: '{value}'")));
    }
    if url.host_str().unwrap_or_default().is_empty() {
        return Err(SettingsError(format!("base URL에 호스트가 없습니다: '{value}'")));
    }
    Ok(value.to_string())
}

fn validate_non_empty(value: &str, label: &str) -> Result<String, SettingsError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(SettingsError(format!("{label}을(를) 입력해주세요.")));
    }
    Ok(value.to_string())
}

pub struct SettingsStore {
    path: PathBuf,
    // 매 LLM 요청마다 읽으므로 파일 대신 메모리 캐시를 진실의 원천으로 쓰고,
    // 갱신할 때만 파일에 쓴다(파일은 재시작 후 복원용).
    cache: RwLock<Settings>,
}

impl SettingsStore {
    /// settings.json을 읽어 저장소를 만든다. 파일이 없으면 seed(Config 값)로 새로 만든다.
    pub fn bootstrap(path: impl Into<PathBuf>, seed: Settings) -> Self {
        let path = path.into();
        // 파싱 실패를 조용히 삼키면 "설정이 왜 초기화됐지?"를 알아낼 방법이 없다.
        // 파일은 있는데 못 읽는 경우는 반드시 크게 남기고, 원본을 보존한다.
        let loaded = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(s) => Some(s),
                Err(e) => {
                    let broken = path.with_extension("json.broken");
                    let _ = fs::write(&broken, &bytes);
                    tracing::error!(
                        "[초기화] settings.json을 읽지 못해 기본값으로 시작합니다 ({e}). \
원본은 {}에 보관했습니다. API 키·LLM 주소가 초기화되었을 수 있으니 설정을 확인하세요.",
                        broken.display()
                    );
                    None
                }
            },
            Err(_) => None,
        };

        let settings = match loaded {
            Some(s) => {
                tracing::info!("[초기화] settings.json에서 설정을 불러왔습니다 ({})", path.display());
                s
            }
            None => {
                tracing::info!("[초기화] settings.json이 없어 현재 설정값으로 새로 만듭니다 ({})", path.display());
                if let Err(e) = write_atomic(&path, &seed) {
                    tracing::error!("[오류] settings.json 생성 실패: {e}");
                }
                seed
            }
        };

        SettingsStore { path, cache: RwLock::new(settings) }
    }

    /// 현재 설정의 스냅샷. 에이전트가 매 요청마다 이걸 읽어 최신 값을 쓴다.
    pub fn get(&self) -> Settings {
        self.cache.read().unwrap().clone()
    }

    /// 부분 갱신. 검증에 실패하면 파일도 캐시도 건드리지 않는다.
    pub fn update(&self, patch: SettingsPatch) -> Result<Settings, SettingsError> {
        let mut guard = self.cache.write().unwrap();
        let mut next = guard.clone();

        if let Some(v) = patch.lm_studio_base_url.as_deref() {
            next.lm_studio_base_url = validate_base_url(v)?;
        }
        if let Some(v) = patch.lm_studio_model.as_deref() {
            next.lm_studio_model = validate_non_empty(v, "모델 이름")?;
        }
        if let Some(v) = patch.system_prompt_persona.as_deref() {
            next.system_prompt_persona = validate_non_empty(v, "마스터 프롬프트")?;
        }
        if let Some(v) = patch.agent_name {
            let v = v.trim().to_string();
            // 이름이 비면 음성 호출이 아무 말에나 반응하게 된다. 빈 값은 거부한다.
            if v.is_empty() {
                return Err(SettingsError("에이전트 이름을 입력해주세요.".into()));
            }
            if v.chars().count() > 20 {
                return Err(SettingsError("에이전트 이름은 20자 이내로 지어주세요.".into()));
            }
            next.agent_name = v;
        }
        if let Some(v) = patch.speak_on_host {
            next.speak_on_host = v;
        }
        if let Some(v) = patch.induction_allow_remote_on {
            next.induction_allow_remote_on = v;
        }
        if let Some(v) = patch.timezone.as_deref() {
            next.timezone = validate_non_empty(v, "타임존")?;
        }
        // 빈 api_key는 "변경 없음"이다 (마스킹된 값을 그대로 저장해 키가 날아가는 사고 방지).
        if let Some(v) = patch.lm_studio_api_key.as_deref() {
            let v = v.trim();
            if !v.is_empty() {
                next.lm_studio_api_key = v.to_string();
            }
        }

        // 집 안 예비 LLM. 주소는 빈 문자열이면 "쓰지 않음"이라는 뜻이므로
        // 1차 주소와 달리 빈 값을 허용한다(끄는 방법이 있어야 한다).
        if let Some(v) = patch.fallback_base_url.as_deref() {
            let v = v.trim();
            next.fallback_base_url =
                if v.is_empty() { String::new() } else { validate_base_url(v)? };
        }
        if let Some(v) = patch.fallback_model.as_deref() {
            next.fallback_model = v.trim().to_string();
        }
        if let Some(v) = patch.fallback_api_key.as_deref() {
            let v = v.trim();
            if !v.is_empty() {
                next.fallback_api_key = v.to_string();
            }
        }
        if let Some(v) = patch.stt_engine.as_deref() {
            let v = v.trim();
            if v != "local" && v != "remote" {
                return Err(SettingsError("받아쓰기 방식은 local 또는 remote 여야 합니다.".into()));
            }
            next.stt_engine = v.to_string();
        }
        if let Some(v) = patch.stt_model.as_deref() {
            next.stt_model = validate_non_empty(v, "받아쓰기 모델 이름")?;
        }
        if let Some(v) = patch.tts_engine.as_deref() {
            let v = v.trim();
            if v != "local" && v != "remote" {
                return Err(SettingsError("말 만들기 방식은 local 또는 remote 여야 합니다.".into()));
            }
            next.tts_engine = v.to_string();
        }
        if let Some(v) = patch.tts_model.as_deref() {
            next.tts_model = validate_non_empty(v, "말 만들기 모델 이름")?;
        }
        if let Some(v) = patch.tts_voice.as_deref() {
            next.tts_voice = validate_non_empty(v, "목소리 이름")?;
        }
        // 캘린더 주소. 빈 값은 "쓰지 않음"이다.
        if let Some(v) = patch.calendar_ics_url.as_deref() {
            let v = v.trim();
            next.calendar_ics_url =
                if v.is_empty() { String::new() } else { validate_base_url(v)? };
        }

        // ── 메일 감시 ──
        if let Some(v) = patch.mail_enabled {
            next.mail_enabled = v;
        }
        if let Some(v) = patch.mail_host.as_deref() {
            let v = v.trim();
            next.mail_host =
                if v.is_empty() { default_mail_host() } else { v.to_string() };
        }
        if let Some(v) = patch.mail_port {
            if v == 0 {
                return Err(SettingsError("메일 포트는 1 이상이어야 합니다.".into()));
            }
            next.mail_port = v;
        }
        if let Some(v) = patch.mail_user.as_deref() {
            next.mail_user = v.trim().to_string();
        }
        // 빈 값은 "그대로 두기"다(API 키와 같은 규칙).
        //
        // 공백을 **모두** 지우는 것이 핵심이다. 구글은 앱 비밀번호를 네 칸씩
        // 띄워('abcd efgh ijkl mnop') 보여 주고 사람은 보이는 대로 붙여 넣는다.
        // 그 공백이 남으면 IMAP LOGIN 명령이 깨져서 "비밀번호가 틀렸다"로만 보인다.
        if let Some(v) = patch.mail_app_password.as_deref() {
            let cleaned: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            if !cleaned.is_empty() {
                next.mail_app_password = cleaned;
            }
        }

        // 집 안으로 볼 대역. 하나라도 모양이 이상하면 **통째로 거절**한다 —
        // 조용히 버리면 "넣었는데 왜 안 되지"가 되고, 통과시키면 집이 열린다.
        if let Some(v) = patch.home_networks {
            let mut cleaned = Vec::new();
            for raw in v {
                let c = raw.trim().to_string();
                if c.is_empty() {
                    continue;
                }
                // /0 은 받지 않는다. "전부 집 안"은 집을 통째로 여는 것이고,
                // 그걸 원한다면 대역 설정이 아니라 다른 결정이어야 한다.
                let ok = match c.split_once('/') {
                    Some((base, bits)) => {
                        base.trim().parse::<std::net::Ipv4Addr>().is_ok()
                            && bits
                                .trim()
                                .parse::<u32>()
                                .map(|n| (1..=32).contains(&n))
                                .unwrap_or(false)
                    }
                    None => c.parse::<std::net::Ipv4Addr>().is_ok(),
                };
                if !ok {
                    return Err(SettingsError(format!("대역 표기가 올바르지 않습니다: '{c}'")));
                }
                cleaned.push(c);
            }
            next.home_networks = cleaned;
        }

        write_atomic(&self.path, &next).map_err(|e| SettingsError(format!("settings.json 저장 실패: {e}")))?;
        *guard = next.clone();
        Ok(next)
    }
}

/// 쓰다가 죽어도 파일이 깨지지 않도록 임시 파일에 쓰고 원자적으로 교체한다 (devices.rs와 동일).
fn write_atomic(path: &PathBuf, data: &Settings) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(data).expect("serialize settings"))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 구글이 보여 주는 앱 비밀번호에는 공백이 들어 있다. 그걸 그대로 저장하면
    /// IMAP LOGIN 이 깨지고 사용자는 "비밀번호가 틀렸다"는 말만 듣는다.
    #[test]
    fn app_password_drops_the_spaces_google_shows() {
        let store =
            SettingsStore::bootstrap(temp_path(), Settings::from_config(&seed_config()));
        let s = store
            .update(SettingsPatch {
                mail_app_password: Some("abcd efgh ijkl mnop".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(s.mail_app_password, "abcdefghijklmnop");

        // 빈 값은 "그대로 두기" — 화면에는 가린 값만 보이므로 지워지면 안 된다.
        let kept = store
            .update(SettingsPatch { mail_app_password: Some(String::new()), ..Default::default() })
            .unwrap();
        assert_eq!(kept.mail_app_password, "abcdefghijklmnop");
    }

    /// 메일 기능은 기본으로 꺼져 있어야 한다.
    #[test]
    fn mail_is_off_until_someone_turns_it_on() {
        let s = Settings::from_config(&seed_config());
        assert!(!s.mail_enabled);
        assert_eq!(s.mail_host, crate::mail::DEFAULT_HOST);
        assert_eq!(s.mail_port, crate::mail::DEFAULT_PORT);
    }

    fn temp_path() -> PathBuf {
        std::env::temp_dir().join(format!("hos_test_settings_{}.json", uuid::Uuid::new_v4()))
    }

    fn seed_config() -> Config {
        Config {
            lm_studio_base_url: "http://10.8.2.100:1234/v1".into(),
            lm_studio_api_key: "sk-lm-secret-value-1234".into(),
            lm_studio_model: "openai/gpt-oss-20b".into(),
            mqtt_broker_host: "127.0.0.1".into(),
            mqtt_broker_port: 1883,
            mqtt_mock_mode: true,
            devices_file: "devices.json".into(),
            whisper_model_path: String::new(),
            piper_model_path: String::new(),
            piper_binary_path: String::new(),
            bind_addr: "127.0.0.1".into(),
            bind_port: 0,
        }
    }

    #[test]
    fn bootstrap_seeds_from_config_and_persists() {
        let path = temp_path();
        let cfg = seed_config();
        let store = SettingsStore::bootstrap(&path, Settings::from_config(&cfg));

        let s = store.get();
        assert_eq!(s.lm_studio_base_url, cfg.lm_studio_base_url);
        assert_eq!(s.lm_studio_model, cfg.lm_studio_model);
        assert_eq!(s.lm_studio_api_key, cfg.lm_studio_api_key);
        assert_eq!(s.timezone, DEFAULT_TIMEZONE);
        assert!(s.system_prompt_persona.contains("HOS"));

        // 파일이 실제로 생겼고, 두 번째 부팅에서는 파일이 우선한다(환경변수 시드를 덮어쓰지 않는다).
        assert!(path.exists(), "settings.json이 생성되어야 함");
        let mut other = seed_config();
        other.lm_studio_model = "다른-모델".into();
        let reopened = SettingsStore::bootstrap(&path, Settings::from_config(&other));
        assert_eq!(reopened.get().lm_studio_model, "openai/gpt-oss-20b");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn partial_update_only_touches_given_fields() {
        let path = temp_path();
        let store = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));

        let updated = store
            .update(SettingsPatch { lm_studio_model: Some("new-model".into()), ..Default::default() })
            .expect("모델만 바꾸는 부분 갱신은 성공해야 함");
        assert_eq!(updated.lm_studio_model, "new-model");
        assert_eq!(updated.lm_studio_base_url, "http://10.8.2.100:1234/v1", "건드리지 않은 값은 유지되어야 함");

        // 재시작을 흉내내어 파일에서 다시 읽어도 유지되어야 한다.
        let reopened = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));
        assert_eq!(reopened.get().lm_studio_model, "new-model");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn empty_api_key_keeps_existing_key() {
        let path = temp_path();
        let store = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));

        store
            .update(SettingsPatch { lm_studio_api_key: Some(String::new()), ..Default::default() })
            .expect("빈 api_key는 오류가 아니라 '변경 없음'이어야 함");
        assert_eq!(store.get().lm_studio_api_key, "sk-lm-secret-value-1234");

        store
            .update(SettingsPatch { lm_studio_api_key: Some("sk-new-key-9999".into()), ..Default::default() })
            .expect("실제 값이 오면 교체되어야 함");
        assert_eq!(store.get().lm_studio_api_key, "sk-new-key-9999");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn update_rejects_bad_url_and_empty_fields() {
        let path = temp_path();
        let store = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));

        let err = store
            .update(SettingsPatch { lm_studio_base_url: Some("이건 URL이 아님".into()), ..Default::default() })
            .unwrap_err();
        assert!(err.to_string().contains("base URL"));

        let err = store
            .update(SettingsPatch { lm_studio_base_url: Some("ftp://10.0.0.1/v1".into()), ..Default::default() })
            .unwrap_err();
        assert!(err.to_string().contains("http"));

        let err = store
            .update(SettingsPatch { lm_studio_model: Some("   ".into()), ..Default::default() })
            .unwrap_err();
        assert!(err.to_string().contains("모델"));

        let err = store
            .update(SettingsPatch { system_prompt_persona: Some(String::new()), ..Default::default() })
            .unwrap_err();
        assert!(err.to_string().contains("프롬프트"));

        // 검증 실패 후에도 기존 값은 그대로여야 한다.
        assert_eq!(store.get().lm_studio_base_url, "http://10.8.2.100:1234/v1");

        let _ = fs::remove_file(&path);
    }

    /// 필드 하나가 빠져도 나머지가 살아남아야 한다.
    /// 예전엔 역직렬화가 통째로 실패해 **API 키와 LLM 주소까지 기본값으로 날아갔다.**
    #[test]
    fn a_missing_field_does_not_wipe_the_other_settings() {
        let path = temp_path();
        let store = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));
        store
            .update(SettingsPatch {
                lm_studio_base_url: Some("https://example.test/v1".into()),
                lm_studio_api_key: Some("secret-key-123456".into()),
                induction_allow_remote_on: Some(true),
                ..Default::default()
            })
            .expect("저장");

        // 사람이 손으로 고치다 한 필드를 지운 상황을 만든다.
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("system_prompt_persona");
        std::fs::write(&path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

        let reloaded = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));
        let s = reloaded.get();
        assert_eq!(s.lm_studio_base_url, "https://example.test/v1", "주소가 날아감");
        assert_eq!(s.lm_studio_api_key, "secret-key-123456", "API 키가 날아감");
        assert!(s.induction_allow_remote_on, "안전 설정이 날아감");
        assert!(!s.system_prompt_persona.is_empty(), "빠진 필드는 기본값으로 채워져야 함");
    }

    /// 이름을 바꿀 수 있어야 기획서 §8.2의 "호출 이름 지정" 체험이 성립한다.
    #[test]
    fn agent_name_can_be_changed_and_is_validated() {
        let path = temp_path();
        let store = SettingsStore::bootstrap(&path, Settings::from_config(&seed_config()));
        let updated = store
            .update(SettingsPatch { agent_name: Some("자비스".into()), ..Default::default() })
            .expect("이름 변경");
        assert_eq!(updated.agent_name, "자비스");

        // 빈 이름이면 음성 호출이 아무 말에나 반응하게 된다.
        assert!(store.update(SettingsPatch { agent_name: Some("   ".into()), ..Default::default() }).is_err());
        // 바뀐 값은 유지되어야 한다.
        assert_eq!(store.get().agent_name, "자비스");
    }

    #[test]
    fn api_key_is_masked_for_the_browser() {
        assert_eq!(mask_api_key(""), "");
        assert_eq!(mask_api_key("short"), "••••");
        let masked = mask_api_key("sk-lm-YfvFGEIN:xgAQDXYIw4TLBbf5mhfN");
        assert_eq!(masked, "sk-lm-••••");
        assert!(!masked.contains("YfvFGEIN"));
    }
}
