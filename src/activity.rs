//! 에이전트가 **무엇을 듣고, 무슨 도구를 골라, 어떻게 했는지**의 기록.
//!
//! 왜 필요한가:
//!   전시에서 보이는 것은 LED 가 켜지는 결과뿐이었다. 그래서 "리모컨 아니냐"는
//!   말을 들었다. 정작 봐야 하는 것은 **모델이 스스로 도구를 골랐다는 사실**인데,
//!   그 과정이 어디에도 남지 않아 화면에 띄울 수가 없었다.
//!
//!   tracing 로그에도 안 남았고, 남았더라도 사람이 읽을 모양이 아니다.
//!   그래서 화면에 바로 띄울 수 있는 형태로 따로 모은다.
//!
//! 화면에 그대로 나가는 글이므로 비밀이 섞이면 안 된다.
//! 도구 인자는 요약해서 넣고, 명령 출력이나 파일 내용은 넣지 않는다.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::Serialize;

/// 키오스크 화면 한 칸. 오래된 것부터 밀려난다.
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    /// HH:MM:SS
    pub at: String,
    /// heard(들은 말) | tool(고른 도구) | reply(답) | proactive(먼저 제안) | note
    pub kind: &'static str,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 도구 실행이 성공했는가. tool 이 아닌 칸에서는 늘 true.
    pub ok: bool,
}

pub struct ActivityLog {
    ring: Mutex<VecDeque<Entry>>,
    capacity: usize,
    /// 새 항목이 생길 때마다 올라간다. 화면이 바뀐 것만 다시 그리는 데 쓴다.
    seq: Mutex<u64>,
}

impl ActivityLog {
    pub fn new(capacity: usize) -> Self {
        ActivityLog { ring: Mutex::new(VecDeque::with_capacity(capacity)), capacity, seq: Mutex::new(0) }
    }

    fn push(&self, kind: &'static str, title: String, detail: Option<String>, ok: bool) {
        let entry = Entry { at: crate::logbuf::local_hms(), kind, title, detail, ok };
        let mut ring = self.ring.lock().unwrap();
        if ring.len() == self.capacity {
            ring.pop_front();
        }
        ring.push_back(entry);
        *self.seq.lock().unwrap() += 1;
    }

    pub fn heard(&self, text: &str) {
        self.push("heard", crate::logbuf::one_line(text, 120), None, true);
    }

    /// 모델이 고른 도구 하나. 화면의 주인공이다.
    pub fn tool(&self, name: &str, args: &serde_json::Value, ok: bool) {
        self.push("tool", human_tool_name(name).to_string(), summarize_args(name, args), ok);
    }

    /// 모델이 보고 **말하지 않기로** 한 것. 화면에 남기는 이유:
    /// 전시에서 가장 설득력 있는 장면이 "AI 가 보고 판단해서 가만히 있었다"인데,
    /// 아무 기록도 없으면 그냥 아무 일도 안 일어난 것으로 보인다.
    pub fn judged(&self, reason: &str) {
        self.push("judged", "말을 걸지 않기로 함".to_string(),
                  Some(crate::logbuf::one_line(reason, 120)), true);
    }

    pub fn reply(&self, text: &str) {
        self.push("reply", crate::logbuf::one_line(text, 160), None, true);
    }

    pub fn proactive(&self, text: &str, reason: &str) {
        self.push(
            "proactive",
            crate::logbuf::one_line(text, 140),
            Some(crate::logbuf::one_line(reason, 80)),
            true,
        );
    }

    pub fn note(&self, text: &str) {
        self.push("note", crate::logbuf::one_line(text, 140), None, true);
    }

    pub fn seq(&self) -> u64 {
        *self.seq.lock().unwrap()
    }

    /// `since` 이후에 쌓인 것 중 **고른 도구만**. 앱이 답 밑에 칩으로 띄운다.
    ///
    /// 앱에서 따로 이름을 짓지 않고 이걸 쓰는 이유: 키오스크와 같은 글이어야 한다.
    /// 화면마다 "에어컨 제어"와 "control_aircon" 이 섞이면 같은 일이 달라 보인다.
    ///
    /// seq 를 먼저 읽고 바로 풀어 준다(snapshot 과 같은 모양) — ring 을 쥔 채로
    /// seq 를 기다리면 push 와 서로 막을 수 있다.
    pub fn tools_since(&self, since: u64) -> Vec<Entry> {
        let seq = *self.seq.lock().unwrap();
        let added = seq.saturating_sub(since) as usize;
        let ring = self.ring.lock().unwrap();
        let start = ring.len().saturating_sub(added.min(ring.len()));
        ring.iter().skip(start).filter(|e| e.kind == "tool").cloned().collect()
    }

    pub fn snapshot(&self) -> (u64, Vec<Entry>) {
        let seq = *self.seq.lock().unwrap();
        (seq, self.ring.lock().unwrap().iter().cloned().collect())
    }
}

/// 도구 이름을 사람 말로. 심사위원이 3m 밖에서 읽는 글이다.
/// `control_aircon` 은 아무 의미도 전달하지 못한다.
pub fn human_tool_name(name: &str) -> &str {
    match name {
        "control_aircon" => "에어컨 제어",
        "control_light" => "조명 제어",
        "control_curtain" => "커튼 제어",
        "control_tv" => "TV 제어",
        "control_washer" => "세탁기 제어",
        "control_dryer" => "건조기 제어",
        "control_induction" => "인덕션 제어",
        "create_automation" => "자동화 규칙 생성",
        "add_event" => "일정 등록",
        "list_events" => "일정 조회",
        "system_status" => "컴퓨터 상태 조회",
        "run_command" => "컴퓨터 명령 실행",
        n if n.starts_with("mcp__") => "컴퓨터 파일 다루기",
        _ => "도구 실행",
    }
}

/// 인자를 한 줄로. **비밀이 섞이지 않게** 필요한 값만 골라 쓴다.
/// 통째로 직렬화하면 언젠가 경로나 명령 내용이 화면에 뜬다.
fn summarize_args(name: &str, args: &serde_json::Value) -> Option<String> {
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
    let n = |k: &str| args.get(k).and_then(|v| v.as_i64()).map(|v| v.to_string());

    let text = match name {
        "control_aircon" => {
            let fan = s("fan").unwrap_or_else(|| "both".into());
            let ko = match fan.as_str() {
                "upper" => "상단팬",
                "lower" => "하단팬",
                _ => "상단·하단",
            };
            format!("{ko} {}", on_off(&s("action")))
        }
        "control_light" => format!("{} {}", s("room").unwrap_or_default(), on_off(&s("action"))),
        "control_tv" => {
            let room = s("room").unwrap_or_default();
            match s("action").as_deref() {
                Some("off") => format!("{room} 끄기"),
                // 글을 띄운 건 '무엇을' 띄웠는지가 중요하다. 제목까지 보여준다.
                Some("text") => format!("{room} 화면에 글쓰기 — {}", s("title").unwrap_or_default()),
                _ => format!("{room} {}", match s("content").as_deref() {
                    Some("movie") => "영화 틀기",
                    Some("news") => "뉴스 틀기",
                    _ => "켜기",
                }),
            }
        }
        "control_curtain" => {
            let room = s("room").unwrap_or_default();
            match args.get("position").and_then(|v| v.as_i64()) {
                Some(0) => format!("{room} 닫기"),
                Some(100) => format!("{room} 활짝 열기"),
                Some(p) => format!("{room} {p}% 열기"),
                None => format!("{room} {}", if s("action").as_deref() == Some("close") { "닫기" } else { "열기" }),
            }
        }
        "control_washer" | "control_dryer" => on_off(&s("action")).to_string(),
        "control_induction" => {
            let b = n("burner").map(|b| format!("{b}구")).unwrap_or_else(|| "전체".into());
            format!("{b} {}", on_off(&s("action")))
        }
        "create_automation" => s("name")?,
        "add_event" => {
            let when = [s("date"), s("time")].into_iter().flatten().collect::<Vec<_>>().join(" ");
            format!("{} · {when}", s("title").unwrap_or_default())
        }
        // 실행할 명령의 **첫 낱말만** 보여준다. 인자에 경로나 값이 들어 있다.
        "run_command" => args
            .get("argv")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .map(|p| format!("{p} …"))?,
        n if n.starts_with("mcp__") => n.rsplit("__").next()?.to_string(),
        _ => return None,
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn on_off(action: &Option<String>) -> &'static str {
    match action.as_deref() {
        Some("on") => "켜기",
        Some("off") => "끄기",
        _ => "조절",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oldest_entries_fall_off() {
        let log = ActivityLog::new(3);
        for i in 0..5 {
            log.heard(&format!("말 {i}"));
        }
        let (seq, items) = log.snapshot();
        assert_eq!(items.len(), 3);
        assert_eq!(seq, 5);
        assert!(items[0].title.contains("말 2"), "{items:?}");
    }

    #[test]
    fn tool_names_are_shown_in_plain_korean() {
        assert_eq!(human_tool_name("control_aircon"), "에어컨 제어");
        assert_eq!(human_tool_name("run_command"), "컴퓨터 명령 실행");
        assert_eq!(human_tool_name("mcp__notes__write_file"), "컴퓨터 파일 다루기");
        assert_eq!(human_tool_name("무슨도구"), "도구 실행");
    }

    #[test]
    fn aircon_args_read_as_a_sentence() {
        let log = ActivityLog::new(4);
        log.tool("control_aircon", &json!({"action": "on"}), true);
        let (_, items) = log.snapshot();
        assert_eq!(items[0].title, "에어컨 제어");
        assert_eq!(items[0].detail.as_deref(), Some("상단·하단 켜기"));
    }

    #[test]
    fn run_command_shows_only_the_program_name() {
        // 화면에 나가는 글이라 인자가 그대로 보이면 안 된다.
        let log = ActivityLog::new(4);
        log.tool("run_command", &json!({"argv": ["cat", "/home/me/.ssh/id_rsa"]}), true);
        let (_, items) = log.snapshot();
        let d = items[0].detail.clone().unwrap();
        assert_eq!(d, "cat …");
        assert!(!d.contains("id_rsa"), "인자가 화면에 샜다: {d}");
    }

    #[test]
    fn curtain_position_reads_as_a_sentence() {
        let log = ActivityLog::new(4);
        log.tool("control_curtain", &json!({"room": "livingroom", "position": 50}), true);
        let (_, items) = log.snapshot();
        assert_eq!(items[0].title, "커튼 제어");
        assert_eq!(items[0].detail.as_deref(), Some("livingroom 50% 열기"));
    }

    #[test]
    fn writing_text_to_the_tv_shows_what_was_written() {
        let log = ActivityLog::new(4);
        log.tool("control_tv", &json!({"room": "livingroom", "action": "text", "title": "내일 일정"}), true);
        let (_, items) = log.snapshot();
        assert_eq!(items[0].title, "TV 제어");
        assert_eq!(items[0].detail.as_deref(), Some("livingroom 화면에 글쓰기 — 내일 일정"));
    }

    #[test]
    fn failed_tools_are_marked() {
        let log = ActivityLog::new(4);
        log.tool("control_washer", &json!({"action": "on"}), false);
        let (_, items) = log.snapshot();
        assert!(!items[0].ok);
    }

    #[test]
    fn unknown_tools_have_no_detail_rather_than_dumping_args() {
        let log = ActivityLog::new(4);
        log.tool("무슨도구", &json!({"secret": "값"}), true);
        let (_, items) = log.snapshot();
        assert!(items[0].detail.is_none(), "{items:?}");
    }
}
