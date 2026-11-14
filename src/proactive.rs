//! 능동적 제어 — 시키기 전에 먼저 제안한다
//!
//! 기획서 §4.2 ③, §6.1에서 HOS의 1순위 차별점으로 못박은 기능이다.
//! 설계에서 반드시 지켜야 하는 두 가지가 기획서에 명시되어 있다:
//!
//!  1. **몰래 학습하지 않는다.** 생활 패턴을 추론하는 게 아니라, 사용자가 직접 등록한
//!     일정 같은 *명시적 정보*와 현재 시각·기기 상태만 근거로 삼는다. (§6.1)
//!  2. **먼저 "제안"한다.** 기획서 어디에도 자동 실행이라는 말은 없다. 그래서 이 모듈은
//!     절대 스스로 기기를 건드리지 않는다. 제안을 만들어 두고, 사용자가 수락해야 실행된다.
//!
//! 동작 순서:
//!   규칙이 "상황"을 감지 → 에이전트(LLM)가 그 상황을 보고 제안 문구와 실행할 도구를 구성
//!   → 제안으로 보관 → 사용자가 수락하면 그때 도구 실행
//!
//! 규칙이 상황을 감지하고 LLM이 판단·작문을 맡는 분담인 이유: 규칙만 쓰면 "에이전트가
//! 판단한다"는 기획서의 전제가 깨지고, 전부 LLM에 맡기면 매 분 LLM을 깨워야 해서 낭비다.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, RwLock};
use tokio::sync::Mutex;

/// 사용자가 웹 패널에 직접 등록하는 일정. 이게 "명시적 정보"의 실체다.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub title: String,
    /// YYYY-MM-DD
    pub date: String,
    /// HH:MM (선택)
    #[serde(default)]
    pub time: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// 어디서 온 일정인가. None 이면 사용자가 직접 넣은 것, Some("calendar") 면
    /// 구글 캘린더에서 들여온 **읽기 전용 사본**이다.
    ///
    /// 이 구분이 없으면 동기화할 때마다 사용자가 말로 넣은 일정까지 지워지거나,
    /// 캘린더 일정이 두 배로 늘어난다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// 제안이 수락됐을 때 실행할 도구 호출. 수락 전까지는 실행되지 않는다.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestedAction {
    pub tool: String,
    pub args: Value,
}

/// 알림인가 제안인가.
///
/// 전에는 이 구분이 없어서 `actions` 가 비면 통째로 버렸다. 그래서 기획서의
/// 대표 예시인 "내일 어머님 방문 예정입니다" 같은 **기기를 건드리지 않는 알림**을
/// 아예 만들 수 없었다. 일정 규칙이 거의 침묵했던 이유다.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SuggestionKind {
    /// 알려만 준다. 수락할 것이 없다.
    Notify,
    /// 기기를 어떻게 할지 제안한다. 수락해야 실행된다.
    Suggest,
}

#[derive(Debug, Clone, Serialize)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    pub id: String,
    /// 사용자에게 보여줄 문장 (에이전트가 작성)
    pub text: String,
    /// 왜 이 제안을 했는지 — 근거를 숨기지 않는다
    pub reason: String,
    pub actions: Vec<SuggestedAction>,
    pub created_at: String,
    /// 언제 세웠는지. 화면에 보여줄 값은 `created_at` 이고, 이건 **얼마나
    /// 오래 서 있었는지**를 재려고 둔다(아래 `has_fresh_suggestion`).
    /// HH:MM 문자열로는 자정을 넘기면 계산이 깨진다.
    #[serde(skip)]
    pub made_at: std::time::Instant,
}

/// 같은 상황으로 계속 같은 제안을 반복하지 않기 위한 열쇠.
/// 예: "night-lights-2026-10-06" 은 그날 밤에 한 번만 제안한다.
type SituationKey = String;

pub struct ProactiveState {
    pub current: Mutex<Option<Suggestion>>,
    /// 이미 제안했거나 사용자가 물린 상황. 재부팅하면 비워진다(그 정도면 충분하다).
    handled: Mutex<std::collections::HashSet<SituationKey>>,
    /// handled 중 "상황이 사라지면 잊어야 하는" 것들.
    repeatable: Mutex<std::collections::HashSet<SituationKey>>,
}

impl Default for ProactiveState {
    fn default() -> Self {
        ProactiveState {
            current: Mutex::new(None),
            handled: Mutex::new(std::collections::HashSet::new()),
            repeatable: Mutex::new(std::collections::HashSet::new()),
        }
    }
}

// ===================== 일정 저장소 =====================

pub struct EventStore {
    path: std::path::PathBuf,
    events: RwLock<Vec<Event>>,
}

impl EventStore {
    pub fn load(path: std::path::PathBuf) -> Arc<Self> {
        let events: Vec<Event> = match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
                tracing::error!("[능동] {} 해석 실패, 빈 일정으로 시작합니다: {e}", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Arc::new(EventStore { path, events: RwLock::new(events) })
    }

    pub fn list(&self) -> Vec<Event> {
        self.events.read().unwrap().clone()
    }

    fn save(&self, events: &[Event]) -> Result<(), String> {
        let json = serde_json::to_string_pretty(events).map_err(|e| e.to_string())?;
        // devices.json과 같은 원자적 교체 방식
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("일정 저장 실패: {e}"))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("일정 저장 실패: {e}"))?;
        Ok(())
    }

    pub fn add(&self, title: &str, date: &str, time: Option<String>, note: Option<String>) -> Result<Event, String> {
        if title.trim().is_empty() {
            return Err("일정 제목을 입력하세요.".into());
        }
        if !is_valid_date(date) {
            return Err("날짜는 YYYY-MM-DD 형식이어야 합니다.".into());
        }
        if let Some(t) = &time {
            if !t.is_empty() && !is_valid_time(t) {
                return Err("시각은 HH:MM 형식이어야 합니다.".into());
            }
        }
        let ev = Event {
            id: uuid::Uuid::new_v4().simple().to_string()[..8].to_string(),
            title: title.trim().to_string(),
            date: date.to_string(),
            time: time.filter(|t| !t.is_empty()),
            note: note.filter(|n| !n.trim().is_empty()),
            source: None,
        };
        let mut events = self.events.write().unwrap();
        events.push(ev.clone());
        self.save(&events)?;
        Ok(ev)
    }

    /// 특정 출처에서 온 일정만 통째로 갈아끼운다.
    /// 사용자가 직접 넣은 일정(source 없음)은 건드리지 않는다.
    pub fn replace_source(&self, source: &str, incoming: Vec<Event>) -> Result<(), String> {
        let mut events = self.events.write().unwrap();
        events.retain(|e| e.source.as_deref() != Some(source));
        events.extend(incoming);
        events.sort_by(|a, b| (&a.date, &a.time).cmp(&(&b.date, &b.time)));
        self.save(&events)
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut events = self.events.write().unwrap();
        let before = events.len();
        events.retain(|e| e.id != id);
        if events.len() == before {
            return Err("없는 일정입니다.".into());
        }
        self.save(&events)
    }
}

pub fn is_valid_date(s: &str) -> bool {
    let p: Vec<&str> = s.split('-').collect();
    p.len() == 3
        && p[0].len() == 4
        && p[1].len() == 2
        && p[2].len() == 2
        && p.iter().all(|x| x.chars().all(|c| c.is_ascii_digit()))
}

pub fn is_valid_time(s: &str) -> bool {
    let p: Vec<&str> = s.split(':').collect();
    p.len() == 2
        && p[0].len() == 2
        && p[1].len() == 2
        && p.iter().all(|x| x.chars().all(|c| c.is_ascii_digit()))
}

// ===================== 시간 =====================

pub struct LocalNow {
    pub date: String,      // YYYY-MM-DD
    pub tomorrow: String,  // YYYY-MM-DD
    pub hour: i32,
    pub hm: String,        // HH:MM
    pub weekday: String,   // 월~일
}

/// 젯슨의 현재 시각. 에이전트 프롬프트도 이 값을 쓴다 —
/// 오늘이 며칠인지 알려주지 않으면 모델이 학습 시점 날짜를 지어내서
/// 엉뚱한 날에 일정을 넣는다.
pub fn local_now() -> LocalNow {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as libc::time_t;
    const WEEKDAYS: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];
    let fmt = |t: libc::time_t| -> (String, i32, String, String) {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&t, &mut tm).is_null() } {
            return ("1970-01-01".to_string(), 0, "00:00".to_string(), "목".to_string());
        }
        (
            format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
            tm.tm_hour,
            format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
            WEEKDAYS[(tm.tm_wday.clamp(0, 6)) as usize].to_string(),
        )
    };
    let (date, hour, hm, weekday) = fmt(secs);
    let (tomorrow, _, _, _) = fmt(secs + 86_400);
    LocalNow { date, tomorrow, hour, hm, weekday }
}

/// 오늘부터 n일치의 (날짜, 요일). 시스템 프롬프트에 그대로 붙인다.
///
/// 왜 필요한가:
///   예전에는 '오늘'과 '내일'만 알려줬다. 그랬더니 모델이 '모레'를 직접 계산하다
///   하루 틀려서 11월 4일 약속을 11월 3일에 넣었다. 일정 기능에서 날짜가 하루
///   틀리는 건 기능이 없는 것보다 나쁘다 — 틀린 날에 먼저 챙기기 때문이다.
///   '이번 주 금요일' 같은 말도 요일이 적혀 있어야 짚을 수 있다.
pub fn upcoming_days(n: usize) -> Vec<(String, String)> {
    const WEEKDAYS: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    (0..n as i64)
        .filter_map(|i| {
            let t = (now + i * 86_400) as libc::time_t;
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            if unsafe { libc::localtime_r(&t, &mut tm).is_null() } {
                return None;
            }
            Some((
                format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
                WEEKDAYS[tm.tm_wday.clamp(0, 6) as usize].to_string(),
            ))
        })
        .collect()
}

// ===================== 상황 감지 =====================

/// 능동 제안에서만 쓰는 두 도구. 기기 제어 도구와 함께 넘긴다.
///
/// 집 안 기기 제어 도구와 달리 이 둘은 아무것도 실행하지 않는다 —
/// 모델이 **무엇을 하기로 했는지 말하게 하는** 용도다.
pub fn build_decision_tool_schemas() -> Vec<Value> {
    vec![
        serde_json::json!({
            "type": "function",
            "function": {
                "name": SPEAK_TOOL,
                "description": "사용자에게 말을 건다. 알려만 줄 때도, 기기 제어를 권할 때도 이것으로 말한다.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "message": {
                            "type": "string",
                            "description": "사용자에게 그대로 보여줄 한국어 한두 문장."
                        }
                    },
                    "required": ["message"]
                }
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": SILENT_TOOL,
                "description": "지금은 말을 걸지 않기로 한다. 참견할 상황이 아니면 이쪽을 고르는 것이 맞다.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "reason": {
                            "type": "string",
                            "description": "왜 말하지 않기로 했는지 한 문장. 화면에 그대로 보여 준다."
                        }
                    },
                    "required": ["reason"]
                }
            }
        }),
    ]
}

pub const SPEAK_TOOL: &str = "speak_to_user";
pub const SILENT_TOOL: &str = "stay_silent";

/// 규칙이 찾아낸 "지금 사용자에게 말을 걸 만한 상황".
pub struct Situation {
    pub key: SituationKey,
    /// LLM에게 넘길 상황 설명
    pub context: String,
    /// 사용자에게 보여줄 근거
    pub reason: String,
    /// 상황이 사라졌다가 다시 생기면 또 제안할지.
    ///
    /// 인덕션처럼 "켤 때마다" 알려야 하는 안전 상황은 true다. 시각으로 키를
    /// 나누면(예: 시간 단위) 같은 시간대에 다시 켠 불을 놓치기 때문에,
    /// 꺼졌을 때 기억을 지우고 다시 켜지면 또 알리는 쪽이 맞다.
    /// "오늘 밤에 한 번"처럼 하루 한 번이면 false.
    pub repeat_on_recurrence: bool,
    /// **방금 일어난 일**인가. 사람이 기기를 켰거나, 세탁이 끝났거나, 메일이 왔거나.
    ///
    /// 이런 상황은 서 있던 제안을 기다리지 않는다. 인덕션을 켰는데 2분 동안
    /// 아무 말이 없으면 집이 눈치챈 게 아니다 — 실제로 그렇게 됐다. 일정 알림
    /// 하나가 자리를 잡고 있어서, 불을 켜도 2분을 기다려야 했다.
    ///
    /// 반대로 '밤인데 불이 켜져 있다'나 '내일 일정이 있다'는 계속 참인 배경이라
    /// 급할 것이 없다. 그런 것이 먼저 뜬 알림을 밀어내면 그게 소음이다.
    pub urgent: bool,
}

/// 명시적 정보(등록된 일정, 현재 시각, 기기 상태)만으로 상황을 찾는다.
/// 메일 상황마다 똑같이 붙는 판단 지침.
///
/// 받은 편지함의 대부분은 광고다. 이걸 빼면 모델이 "쿠폰이 도착했어요"까지
/// 전부 말해 버려서, 능동 알림이 알림이 아니라 소음이 된다. 반대로 "중요한
/// 메일만 알려라"라고만 쓰면 무엇이 중요한지는 모델이 혼자 정하게 되므로,
/// **놓치면 곤란한 것**이라는 기준을 사람 말로 적어 준다.
const MAIL_JUDGEMENT_HINT: &str = "광고, 자동 발송, 영수증, 소셜 알림처럼 지금 당장 알 필요가 없는 메일이면 가만있는 쪽이 맞다. 일정·제출 기한·약속처럼 사람이 놓치면 곤란한 내용일 때만 말을 걸어라.";

pub async fn detect_situations(
    events: &EventStore,
    devices: &crate::devices::DeviceStore,
    mqtt_state: &crate::mqtt::MqttState,
    mail: &crate::mail::MailWatcher,
) -> Vec<Situation> {
    let now = local_now();
    let mut found = Vec::new();

    // 상황 1: 내일 일정이 있다 (기획서 예시 - "내일 어머님 방문 예정입니다")
    for ev in events.list() {
        if ev.date == now.tomorrow {
            let when = ev.time.as_deref().map(|t| format!(" {t}")).unwrap_or_default();
            found.push(Situation {
                urgent: false,
                key: format!("event-{}-{}", ev.id, now.date),
                context: format!(
                    "내일({}{}) '{}' 일정이 등록되어 있다.{}",
                    ev.date,
                    when,
                    ev.title,
                    ev.note.as_deref().map(|n| format!(" 메모: {n}")).unwrap_or_default()
                ),
                reason: format!("등록된 일정: {} ({}{})", ev.title, ev.date, when),
                repeat_on_recurrence: false,
            });
        }
    }

    // 상황 2: 밤이 늦었는데 조명이 켜져 있다 (기획서 예시 - "밤이 늦었네요, 불을 줄일까요?")
    if now.hour >= 23 || now.hour < 5 {
        let per_light = mqtt_state.light_states.lock().await;
        let room_states = mqtt_state.room_states.lock().await;
        let data = devices.load();
        // 등 단위로 본다. 거실 요약만 보면 복도등 하나만 켜져 있어도
        // "거실 조명이 켜져 있다"가 되어, 사용자가 보는 것과 어긋난다.
        let mut on_rooms: Vec<String> = Vec::new();
        for r in &data.rooms {
            let lights: Vec<_> = r.devices.iter().filter(|d| d.device_type == "light").collect();
            if lights.is_empty() {
                continue;
            }
            let on_names: Vec<&str> = lights
                .iter()
                .filter(|d| {
                    per_light
                        .get(&format!("{}/{}", r.id, d.id))
                        .map(|s| s.action == "on")
                        .unwrap_or(false)
                })
                .map(|d| d.name.as_str())
                .collect();
            if !on_names.is_empty() {
                on_rooms.push(on_names.join(", "));
                continue;
            }
            // 등별 상태가 없는 노드는 방 요약으로 판단한다.
            let any_light_state = lights
                .iter()
                .any(|d| per_light.contains_key(&format!("{}/{}", r.id, d.id)));
            if !any_light_state
                && room_states
                    .get(&r.id)
                    .map(|s| s.action == "on" || s.action == "dim")
                    .unwrap_or(false)
            {
                on_rooms.push(r.name.clone());
            }
        }
        if !on_rooms.is_empty() {
            found.push(Situation {
                urgent: false,
                key: format!("night-lights-{}", now.date),
                context: format!(
                    "지금 {}로 늦은 시각인데 {} 조명이 켜져 있다.",
                    now.hm,
                    on_rooms.join(", ")
                ),
                reason: format!("현재 {} · 켜져 있는 조명: {}", now.hm, on_rooms.join(", ")),
                repeat_on_recurrence: false,
            });
        }
    }

    // 상황 3: 인덕션이 켜져 있다 (안전). 조명과 달리 켜둔 채 잊으면 위험한 기기다.
    {
        let st = mqtt_state.induction_state.lock().await;
        let on: Vec<String> = st
            .burners
            .iter()
            .filter(|b| b.action == "on")
            .map(|b| format!("{}구", b.index))
            .collect();
        if !on.is_empty() {
            found.push(Situation {
                // 시각이 아니라 "켜져 있다"는 사실 자체가 열쇠다. 꺼지면 잊고,
                // 다시 켜지면 또 알린다.
                urgent: true,
                key: "induction-on".to_string(),
                context: format!(
                    "부엌 인덕션 {}가 켜졌다. 누군가 요리를 시작한 것으로 보인다. \
불을 쓰는 기기라 켜둔 채 잊으면 위험하다. 지금 집에 있는 기기로 도울 일이 있으면 \
그것을 함께 제안해도 된다(없는 기기를 지어내서는 안 된다).",
                    on.join(", ")
                ),
                reason: format!("인덕션 {} 가동 중", on.join(", ")),
                repeat_on_recurrence: true,
            });
        }
    }

    // 상황 4: 세탁기.
    //
    // 세탁은 걸어 두고 자리를 뜨는 일이라, "끝났다"를 대신 지켜보는 것이
    // 집이 해 줄 수 있는 일 중 가장 쓸모 있는 축이다.
    //
    // 돌기 시작한 것과 끝난 것을 **따로** 올린다. 하나로 묶으면 모델이 둘 중
    // 무엇을 말해야 할지 알 수 없고, 끝났는데 "알려드릴까요"가 나온다.
    // 둘이 동시에 뜨지 않도록 끝난 쪽을 먼저 가린다.
    {
        let st = mqtt_state.washer_state.lock().await;
        let on = st.power == "on" || st.running == Some(true);
        let progress = st.progress.unwrap_or(0);
        if on && progress >= 100 {
            found.push(Situation {
                urgent: true,
                key: "washer-done".to_string(),
                context: "세탁기가 빨래를 마쳤다. 걸어 두고 자리를 뜬 사람은 끝난 줄 모른다. \
기기를 건드릴 일은 없고, 끝났다는 것만 알리면 된다."
                    .to_string(),
                reason: "세탁 완료".to_string(),
                // 다음 빨래가 끝나면 또 알려야 한다. 진행률이 100 밑으로
                // 내려가면 기억에서 지워지고, 다시 100이 되면 또 올라온다.
                repeat_on_recurrence: true,
            });
        } else if on {
            found.push(Situation {
                urgent: true,
                key: "washer-running".to_string(),
                context: format!(
                    "세탁기가 돌기 시작했다(진행 {progress}%). 끝나려면 시간이 걸려 사람이 자리를 뜨기 쉽다. \
HOS 는 세탁이 끝나는 것을 지켜보다가 따로 알릴 수 있으니, 끝나면 알려주겠다고 말해도 된다. \
지금 기기를 건드릴 일은 없다."
                ),
                reason: format!("세탁기 가동 중 · {progress}%"),
                repeat_on_recurrence: true,
            });
        }
    }

    // 상황 5: 메일이 왔다.
    //
    // 안전·일정 규칙보다 **뒤에** 둔다. 능동 루프는 한 차례에 상황 하나만
    // 처리하므로 순서가 곧 우선순위다. 광고 메일 세 통이 인덕션 경고를
    // 밀어내면 안 된다.
    //
    // 여기서 하는 일은 "알릴 만한 메일인가" 판단이 아니다 — 그건 에이전트 몫이다.
    // 규칙은 "메일이 왔다"는 사실만 올린다.
    for m in mail.recent().await {
        found.push(Situation {
            urgent: true,
            key: format!("mail-{}", m.uid),
            context: format!(
                "방금 새 메일이 왔다. 보낸 사람: {} / 제목: {}\n{}",
                m.from, m.subject, MAIL_JUDGEMENT_HINT
            ),
            reason: format!("새 메일: {} — {}", m.from, m.subject),
            repeat_on_recurrence: false,
        });
    }

    found
}

impl ProactiveState {
    /// 이 상황을 이미 다뤘는지(제안했거나 사용자가 물렸는지).
    pub async fn already_handled(&self, key: &str) -> bool {
        self.handled.lock().await.contains(key)
    }

    pub async fn mark_handled(&self, key: &str, repeat_on_recurrence: bool) {
        self.handled.lock().await.insert(key.to_string());
        if repeat_on_recurrence {
            self.repeatable.lock().await.insert(key.to_string());
        }
    }

    /// 재발 시 다시 제안해야 하는 상황인데 지금은 사라진 것들을 기억에서 지운다.
    /// 인덕션을 껐다가 다시 켜면 또 알려주기 위한 것이다.
    pub async fn forget_absent(&self, active: &std::collections::HashSet<SituationKey>) {
        let mut repeatable = self.repeatable.lock().await;
        let gone: Vec<SituationKey> = repeatable.difference(active).cloned().collect();
        if gone.is_empty() {
            return;
        }
        let mut handled = self.handled.lock().await;
        for key in gone {
            handled.remove(&key);
            repeatable.remove(&key);
        }
    }

    /// 제안을 세운다. 문구가 비어 있으면 **저장하지 않는다** —
    /// 패널에 글자 없는 카드가 뜨면 사용자는 뭘 수락하는지 모른다.
    /// 생성 단계(agent::propose)에서도 거르지만, 저장 단계에서 한 번 더 막는다.
    pub async fn set(&self, s: Suggestion) {
        if s.text.trim().is_empty() {
            tracing::warn!("[능동] 문구가 비어 있어 제안을 띄우지 않습니다.");
            return;
        }
        *self.current.lock().await = Some(s);
    }

    pub async fn take(&self) -> Option<Suggestion> {
        self.current.lock().await.take()
    }

    pub async fn get(&self) -> Option<Suggestion> {
        self.current.lock().await.clone()
    }

    /// 아직 **갓 세운** 제안이 서 있는가.
    ///
    /// 능동 감지는 "대기 중인 제안이 있으면 덮어쓰지 않는다"를 지킨다 —
    /// 사용자가 못 본 제안을 날리지 않으려는 것이다. 그런데 아무도 치우지
    /// 않으면 그 한 칸이 **영원히 막힌다**. 실제로 겪었다: 일정 알림 하나가
    /// 20분째 서 있는 동안 새로 온 메일이 통째로 무시됐다. 부스에는 제안을
    /// 눌러 치울 사람이 없으니 전시에서 그대로 재현된다.
    ///
    /// 그래서 시간으로 끊는다. 잠깐은 지켜 주고, 오래 서 있었으면 비켜 준다.
    pub async fn has_fresh_suggestion(&self, stale_after: std::time::Duration) -> bool {
        match &*self.current.lock().await {
            Some(s) => s.made_at.elapsed() < stale_after,
            None => false,
        }
    }
}

pub fn new_suggestion(text: String, reason: String, actions: Vec<SuggestedAction>) -> Suggestion {
    Suggestion {
        // 기기를 움직일 것이 있으면 제안, 없으면 알림.
        kind: if actions.is_empty() { SuggestionKind::Notify } else { SuggestionKind::Suggest },
        id: uuid::Uuid::new_v4().simple().to_string()[..8].to_string(),
        text,
        reason,
        actions,
        created_at: local_now().hm,
        made_at: std::time::Instant::now(),
    }
}

/// LLM에게 넘길 지시문. "제안만 하고 실행하지 말 것"을 명확히 한다.
/// 능동 제안을 요청하는 글.
///
/// 세 갈래를 **모두 도구로** 고르게 한다 — 알리기 / 제안하기 / 가만있기.
/// 가만있는 것을 "아무것도 호출하지 않기"로 두면, 모델이 판단해서 침묵한 것과
/// 형식이 깨져서 아무것도 못 내놓은 것을 구별할 수 없다. 전시에서 보여줘야 하는
/// 것은 "AI 가 보고 판단했다"는 사실인데, 그러려면 침묵도 기록이 남아야 한다.
pub fn build_proposal_prompt(context: &str) -> String {
    format!(
        "다음은 지금 집의 상황이다.\n\n{context}\n\n\
이 상황을 보고 셋 중 하나를 반드시 도구로 고르라.\n\
1. 알려만 주면 될 때: speak_to_user 를 호출한다. 기기는 건드리지 않는다.\n\
2. 기기를 어떻게 할지 권하고 싶을 때: speak_to_user 와 함께 해당 기기 제어 도구를 \
호출한다. 지금 실행되는 것이 아니라 제안이며, 사용자가 수락해야 실행된다.\n\
3. 말을 걸 상황이 아닐 때: stay_silent 를 호출하고 그 까닭을 적는다. \
가만있는 것도 올바른 선택이다. 과하게 참견하면 사용자가 귀찮아한다.\n\
\n\
지킬 것:\n\
- 위에 적힌 상황 설명이 네가 가진 정보의 전부다. 더 알아보겠다거나 확인해보겠다고 \
하지 말고 주어진 정보만으로 판단하라.\n\
- speak_to_user 의 message 는 사용자에게 그대로 보여줄 한국어다. 한 문장, 길어도 두 문장.\n\
- 줄바꿈과 마크다운 기호(**, #, - 등)를 쓰지 마라. 카드에 그대로 찍힌다.\n\
- '제안:' 같은 머리말을 붙이지 말고, 도구나 내부 동작을 언급하지 마라. \
예: '부엌 인덕션이 켜져 있어요. 꺼둘까요?'"
    )
}

/// 모델이 돌려준 제안문을 카드에 그대로 띄울 수 있게 정리한다.
///
/// 프롬프트로 형식을 지시해도 모델은 마크다운 제목이나 "이를 위해 ~ 도구를
/// 준비하겠습니다" 같은 내부 동작 설명을 붙여 보낸다. 사용자에게 보여줄 문장에
/// 그런 게 섞이면 안 되므로 여기서 한 번 걸러낸다.
pub fn tidy_proposal_text(raw: &str) -> String {
    // 마크다운 강조/제목/불릿 제거
    let mut t = raw.replace("**", "").replace("__", "");
    t = t
        .lines()
        .map(|line| {
            let l = line.trim_start();
            let l = l.trim_start_matches('#').trim_start();
            let l = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")).unwrap_or(l);
            l.trim()
        })
        .collect::<Vec<_>>()
        .join(" ");

    // 공백 정리
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");

    // 문장 단위로 쪼개 '도구' 같은 내부 얘기를 빼고 최대 두 문장만 남긴다.
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in t.chars() {
        cur.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }

    let kept: Vec<String> = out
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .filter(|s| !s.contains("도구"))
        .map(|s| s.trim_start_matches("제안:").trim().to_string())
        .filter(|s| !s.is_empty())
        .take(2)
        .collect();

    if kept.is_empty() { t } else { kept.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store() -> Arc<EventStore> {
        EventStore::load(std::env::temp_dir().join(format!("hos-events-{}.json", uuid::Uuid::new_v4())))
    }

    /// 제안 프롬프트는 "더 알아보겠다"는 식의 답을 금지해야 한다.
    /// 이걸 빼먹었을 때 모델이 제안 대신 mcp__notes__list_allowed_directories를
    /// 들고 와서 제안 카드가 무의미해졌다.
    #[test]
    fn proposal_prompt_forbids_investigating_instead_of_proposing() {
        let p = build_proposal_prompt("인덕션 1구가 켜져 있다.");
        assert!(p.contains("확인해보겠다"), "더 알아보겠다는 답을 막아야 한다");
        assert!(p.contains("주어진 정보만으로 판단하라"));
        assert!(p.contains("인덕션 1구가 켜져 있다."), "상황이 그대로 들어가야 한다");
    }

    /// 셋 중 하나를 **반드시 도구로** 고르게 해야 한다.
    ///
    /// 특히 stay_silent 가 빠지면 침묵이 "아무 도구도 안 부름"으로 돌아간다.
    /// 그러면 모델이 판단해서 조용한 것과 형식이 깨져서 아무것도 못 내놓은 것을
    /// 구별할 수 없고, 조용히 고장 나도 알아채지 못한다.
    #[test]
    fn proposal_prompt_offers_all_three_choices() {
        let p = build_proposal_prompt("인덕션이 켜져 있다.");
        assert!(p.contains(SPEAK_TOOL), "말하기를 알려줘야 한다");
        assert!(p.contains(SILENT_TOOL), "가만있기도 고를 수 있어야 한다");
        assert!(p.contains("가만있는 것도 올바른 선택"), "침묵이 실패가 아님을 알려야 한다");
    }

    /// 두 도구의 스키마가 모델이 쓸 수 있는 모양이어야 한다.
    #[test]
    fn decision_tools_have_the_fields_the_code_reads() {
        let schemas = build_decision_tool_schemas();
        let names: Vec<&str> =
            schemas.iter().filter_map(|t| t["function"]["name"].as_str()).collect();
        assert_eq!(names, vec![SPEAK_TOOL, SILENT_TOOL]);
        // propose() 가 꺼내 읽는 칸 이름과 어긋나면 조용히 빈 값이 된다.
        for (schema, field) in schemas.iter().zip(["message", "reason"]) {
            let props = &schema["function"]["parameters"]["properties"];
            assert!(props.get(field).is_some(), "{field} 칸이 있어야 한다");
            assert_eq!(schema["function"]["parameters"]["required"][0], field);
        }
    }

    /// 기기를 건드리지 않는 알림과, 수락해야 실행되는 제안을 갈라야 한다.
    ///
    /// 전에는 이 구분이 없어 actions 가 비면 통째로 버렸고, 그래서 기획서의
    /// 대표 예시인 "내일 어머님 방문 예정입니다"를 만들 수 없었다.
    /// 전시장에서 실제로 겪은 일이다. 치과 예약 알림 하나가 20분째 서 있는
    /// 동안, 새로 도착한 메일이 통째로 무시됐다 — 능동 감지가 "대기 중인
    /// 제안이 있으면 건너뛴다"였기 때문이다. 부스에는 제안을 눌러 치울
    /// 사람이 없으니 그 한 칸이 영영 막힌다.
    #[tokio::test]
    async fn an_old_suggestion_stops_blocking_the_next_one() {
        use std::time::Duration;
        let st = ProactiveState::default();
        st.set(new_suggestion("치과 예약이 있습니다.".into(), "일정".into(), vec![])).await;

        // 방금 세운 것은 지켜 준다.
        assert!(st.has_fresh_suggestion(Duration::from_secs(120)).await, "갓 세운 제안은 지켜야 한다");

        // 오래 서 있었다면(= 기준을 0으로 두면) 비켜 줘야 한다.
        assert!(
            !st.has_fresh_suggestion(Duration::from_millis(0)).await,
            "오래 서 있던 제안이 다음 알림을 막으면 안 된다"
        );
    }

    #[tokio::test]
    async fn an_empty_slot_never_blocks() {
        let st = ProactiveState::default();
        assert!(!st.has_fresh_suggestion(std::time::Duration::from_secs(120)).await);
    }

    #[test]
    fn notification_and_suggestion_are_different_kinds() {
        let notify = new_suggestion("내일 손님이 오세요.".into(), "일정".into(), vec![]);
        assert_eq!(notify.kind, SuggestionKind::Notify);

        let suggest = new_suggestion(
            "인덕션을 꺼둘까요?".into(),
            "인덕션 가동 중".into(),
            vec![SuggestedAction { tool: "control_induction".into(), args: serde_json::json!({}) }],
        );
        assert_eq!(suggest.kind, SuggestionKind::Suggest);
    }

    #[test]
    fn tidy_strips_markdown_and_tool_talk() {
        let raw = "인덕션의 불이 켜져 있는 상황이 안전하지 않으니, 제안을 드립니다.\n\n\
**제안: 부엌 인덕션을 꺼드릴까요?**\n\n이를 위해 인덕션 전원을 끄는 도구를 준비하겠습니다.";
        let out = tidy_proposal_text(raw);
        assert!(!out.contains("**"), "{out}");
        assert!(!out.contains('\n'), "{out}");
        assert!(!out.contains("도구"), "{out}");
        assert!(out.contains("꺼드릴까요"), "{out}");
    }

    #[test]
    fn tidy_keeps_a_clean_single_sentence_as_is() {
        let raw = "부엌 인덕션이 켜져 있어요. 꺼둘까요?";
        assert_eq!(tidy_proposal_text(raw), raw);
    }

    #[test]
    fn tidy_never_returns_empty_for_nonempty_input() {
        // 모든 문장이 걸러져도 빈 카드를 띄우지는 않는다.
        let out = tidy_proposal_text("도구를 호출하겠습니다.");
        assert!(!out.trim().is_empty());
    }

    #[test]
    fn date_and_time_validation() {
        assert!(is_valid_date("2026-10-06"));
        assert!(!is_valid_date("2026-10-6"));
        assert!(!is_valid_date("not-a-date"));
        assert!(is_valid_time("23:05"));
        assert!(!is_valid_time("23:5"));
    }

    #[test]
    fn events_round_trip_through_disk() {
        let path = std::env::temp_dir().join(format!("hos-events-{}.json", uuid::Uuid::new_v4()));
        {
            let s = EventStore::load(path.clone());
            s.add("어머님 방문", "2026-10-07", Some("14:00".into()), None).unwrap();
        }
        let reloaded = EventStore::load(path.clone());
        assert_eq!(reloaded.list().len(), 1, "재시작 후에도 일정이 남아야 함");
        assert_eq!(reloaded.list()[0].title, "어머님 방문");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_bad_input() {
        let s = tmp_store();
        assert!(s.add("", "2026-10-07", None, None).is_err(), "빈 제목 거부");
        assert!(s.add("약속", "10-07", None, None).is_err(), "잘못된 날짜 거부");
        assert!(s.add("약속", "2026-10-07", Some("9:00".into()), None).is_err(), "잘못된 시각 거부");
    }

    #[tokio::test]
    async fn same_situation_is_not_suggested_twice() {
        let st = ProactiveState::default();
        assert!(!st.already_handled("night-lights-2026-10-06").await);
        st.mark_handled("night-lights-2026-10-06", false).await;
        assert!(st.already_handled("night-lights-2026-10-06").await);
    }

    /// 인덕션은 껐다가 다시 켜면 또 알려야 한다. 안 그러면 "오늘은 이미 알렸다"는
    /// 이유로 두 번째로 켜둔 불을 놓친다.
    #[tokio::test]
    async fn repeatable_situation_fires_again_after_it_goes_away() {
        use std::collections::HashSet;
        let st = ProactiveState::default();
        st.mark_handled("induction-on", true).await;
        assert!(st.already_handled("induction-on").await);

        // 인덕션이 켜져 있는 동안에는 다시 제안하지 않는다.
        let still_on: HashSet<String> = ["induction-on".to_string()].into_iter().collect();
        st.forget_absent(&still_on).await;
        assert!(st.already_handled("induction-on").await);

        // 껐다 → 기억을 지운다 → 다시 켜면 또 제안한다.
        st.forget_absent(&HashSet::new()).await;
        assert!(!st.already_handled("induction-on").await);
    }

    /// 하루 한 번짜리 상황은 사라져도 잊지 않는다(밤새 반복해서 깨우면 안 된다).
    #[tokio::test]
    async fn non_repeatable_situation_stays_handled_even_when_absent() {
        use std::collections::HashSet;
        let st = ProactiveState::default();
        st.mark_handled("night-lights-2026-10-06", false).await;
        st.forget_absent(&HashSet::new()).await;
        assert!(st.already_handled("night-lights-2026-10-06").await);
    }

    /// 인덕션 상황의 열쇠에 시각이 섞이면 같은 시간대의 재점화를 놓친다.
    #[tokio::test]
    async fn induction_situation_key_is_not_time_bucketed() {
        let devices = crate::devices::DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let mqtt = crate::mqtt::MqttState::default();
        {
            let mut st = mqtt.induction_state.lock().await;
            st.burners = vec![crate::mqtt::BurnerState { index: 1, action: "on".into(), level: 3 }];
        }
        let mail = crate::mail::MailWatcher::default();
        let sits = detect_situations(&tmp_store(), &devices, &mqtt, &mail).await;
        let ind = sits.iter().find(|s| s.key.starts_with("induction")).expect("인덕션 상황 없음");
        assert_eq!(ind.key, "induction-on");
        assert!(ind.repeat_on_recurrence);
    }

    /// 방금 일어난 일과 계속 참인 배경을 갈라 둔다.
    ///
    /// 이 구분이 없으면 일정 알림 하나가 자리를 잡은 동안 인덕션을 켜도
    /// 2분을 기다려야 한다. 실제로 그렇게 됐다 — 집이 눈치챈 게 아니라
    /// 줄을 서 있던 것이다.
    #[tokio::test]
    async fn things_that_just_happened_do_not_wait_their_turn() {
        let devices = crate::devices::DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let mqtt = crate::mqtt::MqttState::default();
        {
            let mut st = mqtt.induction_state.lock().await;
            st.burners = vec![crate::mqtt::BurnerState { index: 1, action: "on".into(), level: 3 }];
        }
        {
            let mut st = mqtt.washer_state.lock().await;
            st.power = "on".into();
            st.progress = Some(30);
        }
        let mail = crate::mail::MailWatcher::default();
        let sits = detect_situations(&tmp_store(), &devices, &mqtt, &mail).await;

        for key in ["induction-on", "washer-running"] {
            let s = sits.iter().find(|s| s.key == key).unwrap_or_else(|| panic!("{key} 없음"));
            assert!(s.urgent, "{key} 는 방금 일어난 일이다");
        }
        // 일정·밤 조명은 배경이다. 먼저 뜬 알림을 밀어내면 그게 소음이다.
        for s in sits.iter().filter(|s| s.key.starts_with("event-") || s.key.starts_with("night-lights")) {
            assert!(!s.urgent, "{} 은 배경이다", s.key);
        }
    }

    /// 세탁기를 켜면 "끝나면 알려줄까요"를 말할 거리가 올라와야 한다.
    #[tokio::test]
    async fn a_running_washer_becomes_a_situation() {
        let devices = crate::devices::DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let mqtt = crate::mqtt::MqttState::default();
        {
            let mut st = mqtt.washer_state.lock().await;
            st.power = "on".into();
            st.progress = Some(20);
        }
        let mail = crate::mail::MailWatcher::default();
        let sits = detect_situations(&tmp_store(), &devices, &mqtt, &mail).await;
        let w = sits.iter().find(|s| s.key == "washer-running").expect("세탁 중 상황 없음");
        assert!(w.repeat_on_recurrence, "다음 빨래에도 다시 알려야 한다");
        assert!(!sits.iter().any(|s| s.key == "washer-done"), "아직 안 끝났다");
    }

    /// 다 돌면 "끝났다"로 바뀐다. 둘이 같이 뜨면 모델이 끝난 빨래를 두고
    /// "알려드릴까요"라고 말한다.
    #[tokio::test]
    async fn a_finished_washer_replaces_the_running_situation() {
        let devices = crate::devices::DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let mqtt = crate::mqtt::MqttState::default();
        {
            let mut st = mqtt.washer_state.lock().await;
            st.power = "on".into();
            st.progress = Some(100);
        }
        let mail = crate::mail::MailWatcher::default();
        let sits = detect_situations(&tmp_store(), &devices, &mqtt, &mail).await;
        assert!(sits.iter().any(|s| s.key == "washer-done"), "끝난 상황이 없다");
        assert!(!sits.iter().any(|s| s.key == "washer-running"), "둘이 같이 뜨면 안 된다");
    }

    /// 꺼져 있는 세탁기는 아무 말도 만들지 않는다.
    #[tokio::test]
    async fn an_idle_washer_says_nothing() {
        let devices = crate::devices::DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let mqtt = crate::mqtt::MqttState::default();
        let mail = crate::mail::MailWatcher::default();
        let sits = detect_situations(&tmp_store(), &devices, &mqtt, &mail).await;
        let keys: Vec<&str> = sits.iter().map(|s| s.key.as_str()).collect();
        assert!(!keys.iter().any(|k| k.starts_with("washer")), "{keys:?}");
    }

    /// 메일은 상황으로 올라가되, **안전 상황보다 뒤**여야 한다.
    /// 능동 루프는 한 차례에 하나만 처리하므로 순서가 우선순위다.
    #[tokio::test]
    async fn mail_becomes_a_situation_but_never_before_safety() {
        let devices = crate::devices::DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let mqtt = crate::mqtt::MqttState::default();
        {
            let mut st = mqtt.induction_state.lock().await;
            st.burners = vec![crate::mqtt::BurnerState { index: 1, action: "on".into(), level: 3 }];
        }
        let mail = crate::mail::MailWatcher::default();
        mail.push(crate::mail::Mail {
            uid: 77,
            from: "학교".into(),
            subject: "제출 안내".into(),
        })
        .await;

        let sits = detect_situations(&tmp_store(), &devices, &mqtt, &mail).await;
        let mail_at = sits.iter().position(|s| s.key == "mail-77").expect("메일 상황 없음");
        let ind_at = sits.iter().position(|s| s.key == "induction-on").expect("인덕션 상황 없음");
        assert!(ind_at < mail_at, "안전 상황이 먼저여야 한다");

        // 상황 설명에 보낸 사람과 제목이 들어가야 모델이 판단할 수 있다.
        assert!(sits[mail_at].context.contains("학교"));
        assert!(sits[mail_at].context.contains("제출 안내"));
        // 가만있는 선택지를 설명에서 막지 않는다.
        assert!(sits[mail_at].context.contains("가만있는 쪽이 맞다"));
    }

    /// 문구가 비면 패널에 글자 없는 카드가 뜬다. 저장 단계에서도 막아둔다.
    #[tokio::test]
    async fn empty_suggestion_text_is_never_stored() {
        let st = ProactiveState::default();
        st.set(new_suggestion("".into(), "근거".into(), vec![])).await;
        let got = st.get().await;
        assert!(
            got.map(|s| !s.text.trim().is_empty()).unwrap_or(true),
            "빈 문구가 저장되면 안 된다"
        );
    }

    #[tokio::test]
    async fn suggestion_is_stored_and_taken_once() {
        let st = ProactiveState::default();
        st.set(new_suggestion("불을 줄일까요?".into(), "늦은 시각".into(), vec![])).await;
        assert!(st.get().await.is_some());
        assert!(st.take().await.is_some());
        assert!(st.take().await.is_none(), "한 번 가져가면 비어야 함");
    }

    /// 제안은 절대 스스로 실행되지 않는다 — 기획서가 "제안"이라고 한 부분의 핵심.
    ///
    /// 전에는 여기서 '제안 없음'이라는 약속된 문자열도 함께 확인했다. 그 장치는
    /// stay_silent 도구로 바뀌었으므로 더 보지 않는다(위 세 갈래 시험이 맡는다).
    #[test]
    fn proposal_prompt_tells_the_model_not_to_execute() {
        let p = build_proposal_prompt("인덕션이 켜져 있다.");
        assert!(p.contains("사용자가 수락해야 실행"));
        assert!(!p.contains("제안 없음"), "문자열 약속은 도구로 대체됐다");
    }
}
