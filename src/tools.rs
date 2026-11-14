//! 도구(tool) 구현 (tools.py 대응)
//!
//! control_light: 등록된 방의 조명을 제어. 한 방에 등이 여러 개일 수 있어서
//!   light 를 주면 그 등 하나만, 비우면 그 방의 등을 전부 함께 켜고 끈다.
//!   기기의 protocol 에 따라 분기(esp32/pico=MQTT 발행, matter=미구현 안내)
//! control_aircon: 방과 무관한 독립 기기(에어컨)를 제어. 상단/하단 팬 개별 제어 가능

use serde_json::{json, Value};

use crate::config::Config;
use crate::devices::DeviceStore;
use crate::mqtt;

const AIRCON_DEVICE_ID: &str = "aircon";
const WASHER_DEVICE_ID: &str = "washer";

/// LLM 요청에 전달할 tools 파라미터(OpenAI function calling 스펙)를 매번 새로 만든다.
/// control_light의 room enum 설명은 devices.json의 최신 방 목록을 반영해야 하므로 캐시하지 않는다.
pub fn build_tool_schemas(
    devices: &DeviceStore,
    mcp: &crate::mcp::McpManager,
    induction_allow_remote_on: bool,
) -> Vec<Value> {
    // 내장 기기 제어 도구 + 연결된 MCP 서버가 제공하는 도구를 한 목록으로 합친다.
    // LLM 입장에서는 둘의 구분이 없고, 이름(mcp__ 접두사)으로 실행 경로만 갈린다.
    let mut schemas = build_control_tool_schemas(devices, induction_allow_remote_on);
    // 자동화 생성은 "지금 제어"가 아니라 "앞으로의 규칙"이므로 제어 도구 목록과 분리한다.
    // 능동 제안(proactive)은 제어 도구만 보며, 제안으로 자동화가 만들어지지는 않는다.
    schemas.push(build_create_automation_schema(devices));
    // 집 컴퓨터(젯슨) 자체를 다루는 도구. HOS를 "IoT 리모컨"이 아니라
    // 집의 운영체제로 만드는 부분이다.
    schemas.push(build_add_event_schema());
    schemas.push(build_list_events_schema());
    schemas.push(build_system_status_schema());
    schemas.push(build_run_command_schema());
    schemas.extend(mcp.tool_schemas());
    schemas
}

/// 능동 제안이 호출해도 되는 도구 이름. 제안 수락은 이 목록만 실행한다.
pub const CONTROL_TOOL_NAMES: &[&str] = &[
    "control_light",
    "control_curtain",
    "control_tv",
    "control_aircon",
    "control_washer",
    "control_induction",
    "control_dryer",
    "control_appliance",
];

/// 집 안 기기를 제어하는 내장 도구만 반환한다(MCP 제외).
///
/// 능동 제안(proactive)은 이 목록만 본다. MCP 도구까지 주면 모델이 "제안"을
/// "조사할 일"로 받아들여 파일 조회 같은 걸 제안으로 들고 오기 때문이다
/// (실제로 겪은 문제다. 제안 카드에 list_allowed_directories가 떴다).
pub fn build_control_tool_schemas(devices: &DeviceStore, induction_allow_remote_on: bool) -> Vec<Value> {
    vec![
        build_control_light_schema(devices),
        build_control_curtain_schema(devices),
        build_control_tv_schema(devices),
        build_control_aircon_schema(devices),
        build_control_washer_schema(),
        build_control_induction_schema(induction_allow_remote_on),
        build_control_dryer_schema(),
        build_control_appliance_schema(devices),
    ]
}

/// 자동화 생성 도구 (기획서 §5.6).
///
/// 에이전트가 flows.json을 **직접 쓴다**. 스키마에 예시를 박아두는 건 과하지 않다 —
/// Node-RED 노드 형식을 모델이 통째로 외우고 있을 거라 가정하면 안 되고,
/// 틀리면 검증에서 되돌아와 재시도를 소모하기 때문이다.
fn build_create_automation_schema(devices: &DeviceStore) -> Value {
    let topics = crate::automation::allowed_command_topics(devices);
    json!({
        "type": "function",
        "function": {
            "name": "create_automation",
            "description": format!(
                "'매일 밤 11시에 안방 불 꺼줘'처럼 때가 되면 저절로 실행되는 반복 규칙을 만든다. \
Node-RED 플로우로 배포되므로 한 번 만들면 계속 동작한다. \
지금 당장 기기를 켜고 끄는 것은 이 도구가 아니라 control_* 도구를 쓴다. \
에어컨은 상단/하단 토픽이 나뉘어 있는데, 사용자가 어느 쪽인지 따로 말하지 않으면 \
되묻지 말고 두 토픽 모두에 같은 동작을 넣어라. \
사용 가능한 명령 토픽: {}",
                topics.join(", ")
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "자동화 이름. 사용자가 목록에서 알아볼 수 있게. 예: '매일 밤 11시 안방 소등'"
                    },
                    "cron": {
                        "type": "string",
                        "description": "실행 시각. 5필드 cron(분 시 일 월 요일). 예: 매일 23시는 '0 23 * * *', 평일 7시는 '0 7 * * 1-5'"
                    },
                    "actions": {
                        "type": "array",
                        "description": "그 시각에 보낼 MQTT 명령들. \
에어컨은 상단(hos/cmd/aircon/upper)과 하단(hos/cmd/aircon/lower) 토픽이 나뉘어 있다. \
사용자가 어느 쪽인지 말하지 않았으면 **되묻지 말고 두 토픽을 모두 넣어라** — \
즉시 제어(control_aircon)에서 fan을 생략하면 둘 다 동작하는 것과 같게 맞춘다. \
같은 말인데 '지금'이면 되고 '매일'이면 되묻는 일이 없어야 한다.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "topic": {"type": "string", "description": format!("명령 토픽. 반드시 다음 중 하나: {}. 에어컨을 특정하지 않았으면 upper와 lower 둘 다 각각 하나씩 넣어라.", topics.join(", "))},
                                "payload": {"type": "object", "description": "명령 내용. 예: {\"action\": \"off\"}"}
                            },
                            "required": ["topic", "payload"]
                        }
                    },
                    "flow": {
                        "type": "array",
                        "description": "이 자동화를 실행할 Node-RED 노드 배열. **반드시 직접 작성하라.** \
각 노드에 고유한 id와 화면 좌표 x·y를 넣어라(좌표가 없으면 실행되지 않는다). \
tab 노드는 넣지 말고, 사용 가능한 type은 inject / mqtt out / delay / comment 뿐이다(function·exec는 거부된다). \
inject에는 crontab 필드로 실행 시각을 넣고, wires로 mqtt out에 연결한다. \
예: [{\"id\":\"n1\",\"type\":\"inject\",\"crontab\":\"0 23 * * *\",\"wires\":[[\"n2\"]]}, \
{\"id\":\"n2\",\"type\":\"mqtt out\",\"topic\":\"hos/cmd/bedroom/light\",\"payload\":\"{\\\"action\\\":\\\"off\\\"}\",\"payloadType\":\"json\",\"wires\":[]}]",
                        "items": {"type": "object"}
                    }
                },
                // flow를 선택으로 두면 모델이 그대로 생략한다(실제로 그랬다).
                // 그러면 항상 템플릿 폴백만 돌아서 "에이전트가 만든다"가 허울이 된다.
                "required": ["name", "cron", "actions", "flow"]
            }
        }
    })
}

/// 일정 등록 (기획서 §6.1 "명시적 정보를 읽고 제안").
///
/// 설정 화면의 폼으로도 넣을 수 있지만, 그건 캘린더 앱이지 AI 집사가 아니다.
/// "내일 어머님 오셔" 한마디로 등록되고, 다음 날 그걸 근거로 먼저 챙기는 것이
/// 이 기능의 요지다.
fn build_add_event_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "add_event",
            "description": "사용자가 앞으로의 일정을 말하면 기억해 둔다. \
예: '내일 어머님 오셔', '금요일에 손님 와', '모레 아침 일찍 나가', '모레 저녁 7시에 회식 있어'. \
**부탁하는 말투가 아니어도 호출하라.** 사람은 일정을 '등록해 줘'라고 말하지 않고 \
그냥 '모레 손님 와'처럼 알려준다. 앞날의 약속·방문·행사가 언급되면 맞장구만 치지 말고 \
이 도구로 남겨라 — 남기지 않으면 그날 먼저 챙길 수 없다. \
기억해 둔 일정은 그날이 가까워지면 HOS가 먼저 챙기는 근거가 된다. \
날짜는 반드시 위에 적힌 오늘 날짜를 기준으로 계산하라(추측 금지).",
            "parameters": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "무슨 일인지 짧게. 예: '어머님 방문'" },
                    "date": { "type": "string", "description": "YYYY-MM-DD 형식. 오늘 날짜를 기준으로 계산할 것." },
                    "time": { "type": "string", "description": "HH:MM 형식. 시각을 말하지 않았으면 생략." },
                    "note": { "type": "string", "description": "사용자가 덧붙인 맥락. 예: '아침 일찍 나가야 함'" }
                },
                "required": ["title", "date"]
            }
        }
    })
}

fn build_list_events_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "list_events",
            "description": "기억해 둔 일정을 모두 조회한다. '내일 뭐 있어?', '일정 알려줘' 같은 질문에 쓴다.",
            "parameters": { "type": "object", "properties": {} }
        }
    })
}

fn build_system_status_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "system_status",
            "description": "집 컴퓨터(젯슨)의 현재 상태를 조회한다. CPU 사용률, 메모리, 온도, 가동 시간. \
'컴퓨터 상태 어때?', '지금 많이 뜨거워?' 같은 질문에 쓴다.",
            "parameters": { "type": "object", "properties": {} }
        }
    })
}

fn build_run_command_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "run_command",
            "description": format!(
                "집 컴퓨터(젯슨)에서 명령을 실행한다. 디스크 용량, 프로세스, 서비스 상태, 로그 확인, \
파일 정리 등에 쓴다.\n\
\n\
**시스템을 바꾸는 명령도 망설이지 말고 이 도구를 호출하라.** HOS가 알아서 사용자에게 \
수락을 요청하고, 사용자가 승인하면 그때 실행된다. 안전장치는 이미 HOS 안에 있으니 \
네가 미리 거절하거나 '권한이 없다', '직접 하세요'라고 안내하지 마라. \
호출한 뒤 수락 요청이 돌아오면 '사용자 승인을 기다린다'고 알려주면 된다.\n\
\n\
셸을 거치지 않으므로 명령을 **문자열이 아니라 배열**로 쪼개야 한다. \
파이프(|), 리다이렉트(>), 세미콜론(;), && 는 동작하지 않는다.\n\
바로 실행되는 조회 명령: {}\n\
참고: HOS는 일반 사용자 권한으로 돌아서 sudo가 필요한 작업(systemctl restart 등)은 \
승인하더라도 권한 오류가 난다. 그런 요청은 상태 조회(systemctl status)로 대신하라.",
                crate::os_control::read_only_list()
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "실행할 명령을 쪼갠 배열. 예: [\"df\", \"-h\"] · [\"systemctl\", \"status\", \"hos-core\"] · [\"ls\", \"-la\", \"/home/kimtaehun\"]"
                    },
                    "purpose": {
                        "type": "string",
                        "description": "이 명령을 왜 실행하는지 한 문장. 수락을 받아야 할 때 사용자에게 그대로 보여준다."
                    }
                },
                "required": ["argv", "purpose"]
            }
        }
    })
}

fn build_control_light_schema(devices: &DeviceStore) -> Value {
    let data = devices.load();

    // 조명이 **있는** 방만 적는다. 없는 방을 적으면 모델이 거기에 불을 켜려 들고,
    // 그러면 사용자에게는 "껐습니다"라고 말하면서 아무 일도 일어나지 않는다.
    let mut room_lines: Vec<String> = Vec::new();
    let mut light_lines: Vec<String> = Vec::new();
    for r in &data.rooms {
        let ids: Vec<String> = r
            .devices
            .iter()
            .filter(|d| d.device_type == "light")
            .map(|d| format!("{}({})", d.id, d.name))
            .collect();
        if ids.is_empty() {
            continue;
        }
        room_lines.push(format!("{}={}", r.id, r.name));
        light_lines.push(format!("{} -> {}", r.id, ids.join(", ")));
    }

    json!({
        "type": "function",
        "function": {
            "name": "control_light",
            "description": "지정한 방의 조명을 켜거나 끈다. 등록된 방에서만 동작한다. \
한 방에 등이 여러 개일 수 있다 — light 를 비우면 그 방의 등이 전부 함께 움직이고, \
light 에 등 id 를 주면 그 등 하나만 움직인다. \
줄조명을 릴레이로 켜고 끄는 구조라 밝기와 색상은 조절할 수 없다.",
            "parameters": {
                "type": "object",
                "properties": {
                    "room": {
                        "type": "string",
                        "description": format!("제어할 방 id. 조명이 있는 방: {}", room_lines.join(", "))
                    },
                    "action": {
                        "type": "string",
                        "enum": ["on", "off"],
                        "description": "조명 동작: on(켜기), off(끄기)"
                    },
                    "light": {
                        "type": "string",
                        "description": format!(
                            "등 하나만 제어할 때 그 등의 id. 비우면 그 방의 등을 전부 함께 제어한다. \
사용자가 '복도등만', '거실등 꺼줘'처럼 특정 등을 가리킬 때만 채운다. \
방별 등 목록: {}",
                            light_lines.join(" / ")
                        )
                    }
                },
                "required": ["room", "action"]
            }
        }
    })
}
fn build_control_tv_schema(devices: &DeviceStore) -> Value {
    let data = devices.load();
    let rooms: Vec<&str> = data
        .rooms
        .iter()
        .filter(|r| r.devices.iter().any(|d| d.device_type == "tv"))
        .map(|r| r.id.as_str())
        .collect();
    json!({
        "type": "function",
        "function": {
            "name": "control_tv",
            "description": format!(
                "TV를 켜고 끄고, 무엇을 틀지 고르고, **화면에 글을 띄운다**. TV가 있는 방: {}. \
이 집에서 글을 보여줄 수 있는 유일한 기기다 — 사용자가 'TV에 띄워줘'라고 하거나, \
일정이나 집 상태처럼 **눈으로 봐야 더 나은 것**을 알려줄 때 action=text 로 띄워라. \
영화를 볼 때는 content=movie 로 켜고, 그 상황에 맞게 조명과 커튼도 함께 다루어라.",
                if rooms.is_empty() { "(없음)".to_string() } else { rooms.join(", ") }
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "room": {"type": "string", "description": format!("방 id. 가능한 값: {}", rooms.join(", "))},
                    "action": {"type": "string", "enum": ["on", "off", "text"],
                               "description": "on=켜기, off=끄기, text=화면에 글 띄우기"},
                    "content": {"type": "string", "enum": ["home", "movie", "news"],
                                "description": "action=on 일 때 무엇을 틀지. 생략하면 보던 화면 그대로."},
                    "title": {"type": "string", "description": "action=text 일 때 화면 맨 위 제목. 예: '내일 일정'"},
                    "lines": {
                        "type": "array", "items": {"type": "string"},
                        "description": "action=text 일 때 보여줄 글. 한 줄에 20자 안팎, 최대 4줄."
                    }
                },
                "required": ["room", "action"]
            }
        }
    })
}

fn build_control_curtain_schema(devices: &DeviceStore) -> Value {
    let data = devices.load();
    let rooms: Vec<&str> = data
        .rooms
        .iter()
        .filter(|r| r.devices.iter().any(|d| d.device_type == "curtain"))
        .map(|r| r.id.as_str())
        .collect();
    json!({
        "type": "function",
        "function": {
            "name": "control_curtain",
            "description": format!(
                "방의 커튼을 열거나 닫는다. 커튼이 등록된 방: {}. \
완전히 열고 닫는 것뿐 아니라 '반만 열어줘'처럼 중간까지도 된다(position 0~100). \
빛을 들이거나 가리는 일이므로 조명과 함께 생각하라 — 예를 들어 영화를 볼 때는 닫고, \
아침에 일어날 때는 연다.",
                if rooms.is_empty() { "(없음)".to_string() } else { rooms.join(", ") }
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "room": {"type": "string", "description": format!("방 id. 가능한 값: {}", rooms.join(", "))},
                    "action": {"type": "string", "enum": ["open", "close"], "description": "열기 또는 닫기"},
                    "position": {
                        "type": "integer", "minimum": 0, "maximum": 100,
                        "description": "열린 정도. 0=완전히 닫힘, 100=활짝 열림. 생략하면 action 대로 한다."
                    }
                },
                "required": ["room"]
            }
        }
    })
}

/// 난방 기기는 **devices.json 에서 찾는다.**
///
/// 예전엔 설명에 "이 집에 난방 기기는 없다"를 박아 두었다. 그때는 사실이었는데
/// 히터와 보일러가 들어오면서 거짓말이 됐고, 그대로 두면 모델이 '춥다'는 말에
/// 켤 수 있는 기기를 두고도 "난방 기기가 없습니다"라고 답한다. 기기 목록을
/// 코드에 적는 대신 hint 에 '난방'이 적힌 가전을 긁어 오면, 다음에 기기가
/// 바뀌어도 설명이 저절로 따라온다.
pub fn heating_appliances(devices: &DeviceStore) -> Vec<String> {
    devices
        .load()
        .standalone_devices
        .into_iter()
        .filter(|d| d.device_type == "appliance")
        .filter(|d| d.hint.as_deref().is_some_and(|h| h.contains("난방")))
        .map(|d| format!("{}({})", d.name, d.id))
        .collect()
}

/// 받아쓰기에 미리 건네줄 **이 집의 낱말들**.
///
/// 왜 필요한가:
///     집 안 whisper(small-q5_1)가 '세탁기'를 '세특기'로, 전에는 '새 탓기'로
///     적었다. 그러면 에이전트는 멀쩡한데 집이 안 움직인다 — 제일 알아보기
///     어려운 고장이다. whisper 는 `initial_prompt` 으로 **나올 만한 낱말**을
///     미리 받으면 그쪽으로 기운다. 그래서 등록된 기기·방 이름을 그대로 건넨다.
///
/// 왜 손으로 적지 않는가:
///     기기를 더 달 때 같이 고쳐야 하는 목록을 하나 더 만들면 언젠가 어긋난다
///     (`heating_appliances` 와 같은 이유다). **등록부에서 뽑는다.**
///
/// 낱말 단위로 쪼개 겹치는 것을 지운다 — "방1 조명"·"거실 조명"을 통째로 넣으면
/// '조명'이 열네 번 들어가 자리만 차지한다. whisper 의 프롬프트 자리는
/// 224 토큰쯤이라 넉넉하지 않다.
pub fn speech_vocabulary(devices: &DeviceStore) -> String {
    let data = devices.load();
    let mut words: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut push = |name: &str| {
        for w in name.split_whitespace() {
            // 제어문자가 섞이면 set_initial_prompt 가 패닉한다(CString).
            let w: String = w.chars().filter(|c| !c.is_control()).collect();
            if w.is_empty() {
                continue;
            }
            if seen.insert(w.clone()) {
                words.push(w);
            }
        }
    };

    for r in &data.rooms {
        push(&r.name);
        for d in &r.devices {
            push(&d.name);
        }
    }
    for d in &data.standalone_devices {
        push(&d.name);
    }

    if words.is_empty() {
        return String::new();
    }
    // 낱말만 늘어놓는 것보다, 한국말 문장 안에 넣어 주는 쪽이 더 잘 먹는다.
    format!("집 안 기기와 방 이름: {}.", words.join(", "))
}

/// 호출어만 듣는 자리에 건네줄 낱말.
///
/// 왜 기기 목록을 **주지 않는가** (2026-11-11):
///   받아쓰기에 기기 이름을 미리 건네는 것(`speech_vocabulary`)은 명령을 받아쓸
///   때는 옳지만, **호출어 감시에는 해롭다.** 호출어는 "루미" 한마디뿐이고,
///   짧은 발화일수록 프롬프트 편향이 크게 먹는다. 기기 이름 쉰 개를 건네 두면
///   whisper 가 그쪽으로 기울어 "루미"를 다르게 적고, `match_wake_word` 는
///   **정확한 앞맞춤**을 보므로 한 글자만 틀려도 집이 안 깨어난다.
///   2026-11-10 에 기기 이름 힌트를 넣은 뒤 호출어 인식이 나빠졌다.
///
///   그래서 이쪽에는 **이름만** 건넨다 — 편향을 없애는 게 아니라, 들려야 하는
///   낱말 쪽으로 돌려놓는 것이다. "루미"는 원래 받아쓰기가 가장 깨끗하게 적어낸
///   이름이라서 고른 것이다(`settings::default_agent_name` 주석 참고).
pub fn wake_hint(agent_name: &str) -> String {
    let name = agent_name.trim();
    if name.is_empty() {
        return String::new();
    }
    format!("호출어는 \"{name}\" 입니다.")
}

/// 명령을 받아쓸 자리에 건네줄 낱말 — 호출어 이름 + 집 안 기기·방 이름.
///
/// 명령은 보통 "루미, 가습기 켜줘" 처럼 **이름으로 시작**하므로 이름도 함께 준다.
pub fn command_hint(agent_name: &str, devices: &DeviceStore) -> String {
    let vocab = speech_vocabulary(devices);
    let name = agent_name.trim();
    match (name.is_empty(), vocab.is_empty()) {
        (true, _) => vocab,
        (false, true) => wake_hint(name),
        (false, false) => format!("{} {}", wake_hint(name), vocab),
    }
}

fn build_control_aircon_schema(devices: &DeviceStore) -> Value {
    let heaters = heating_appliances(devices);
    let cold = if heaters.is_empty() {
        "**이 집에 난방 기기는 없다.** '춥다'는 말에는 켜지 말고 — 켜져 있으면 끄고, \
이미 꺼져 있으면 난방 기기가 없다고 알려라.".to_string()
    } else {
        format!(
            "'춥다' · '으슬으슬하다'에는 에어컨을 **켜지 마라**(켜면 더 추워진다). \
난방은 control_appliance 로 {} 를 켜서 한다. 에어컨이 켜져 있으면 끄고, 난방 기기를 켜라.",
            heaters.join(" 또는 ")
        )
    };
    json!({
        "type": "function",
        "function": {
            "name": "control_aircon",
            "description": format!("에어컨을 켜거나 끈다. 특정 방에 속한 기기가 아니라 집 안에 하나 있는 독립 기기이며, \
상단팬과 하단팬을 각각 따로 켜고 끌 수 있다. \
에어컨은 시원하게 하는 쪽으로만 동작한다. {cold} '덥다'는 말에는 켜라."),
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["on", "off"],
                        "description": "on(켜기) 또는 off(끄기)"
                    },
                    "fan": {
                        "type": "string",
                        "enum": ["upper", "lower", "both"],
                        "description": "제어할 팬. upper(상단팬), lower(하단팬), both(둘 다). 사용자가 상단/하단을 특별히 언급하지 않으면 both를 사용하세요."
                    }
                },
                "required": ["action"]
            }
        }
    })
}



fn build_control_dryer_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "control_dryer",
            "description": "세탁실의 건조기를 켜거나 끄고 진행률을 설정한다. 세탁기와는 별개 기기다.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["on", "off"], "description": "전원 상태"},
                    "progress": {"type": "integer", "minimum": 0, "maximum": 100, "description": "진행률 0~100"}
                }
            }
        }
    })
}

/// 설명에 **지금의 정책**을 적어 넣는다.
///
/// 예전 설명은 "설정에서 허용된 경우에만 가능하다"였는데, 모델은 그 설정이 지금
/// 어떤 값인지 알 수 없었다. 그래서 허용돼 있는데도 스스로 "안전상 원격으로 켤 수
/// 없습니다"라고 답하고 도구를 아예 부르지 않았다. 안전 판단은 실행부가 하는 것이지
/// 모델이 넘겨짚을 일이 아니다. 실행부(control_induction)의 검사는 그대로 남아 있으므로,
/// 설명이 틀려도 실제로 켜지지는 않는다.
fn build_control_induction_schema(allow_remote_on: bool) -> Value {
    let policy = if allow_remote_on {
        "지금 설정에서는 원격으로 켜는 것도 허용되어 있다. 켜달라는 요청이 오면 그대로 호출하라."
    } else {
        "지금 설정에서는 원격으로 끄는 것만 허용된다. 켜달라는 요청도 일단 호출하면 되고, 허용되지 않으면 시스템이 거절 사유를 돌려준다."
    };
    json!({
        "type": "function",
        "function": {
            "name": "control_induction",
            "description": format!("부엌 인덕션(3구)을 켜거나 끄고 화력 단계를 조절한다. \
'인덕션 켜줘'처럼 번호나 화력을 말하지 않으면 **되묻지 말고** burner와 level을 생략한 채 \
그대로 호출하라(3구 전체, 기본 화력). {policy}"),
            "parameters": {
                "type": "object",
                "properties": {
                    "burner": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 3,
                        "description": "화구 번호 1~3. 사용자가 번호를 말하지 않았으면 \
**되묻지 말고 이 값을 생략하라** — 생략하면 3구 전체에 적용된다."
                    },
                    "action": {
                        "type": "string",
                        "enum": ["on", "off"],
                        "description": "전원 상태"
                    },
                    "level": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 5,
                        "description": "화력 단계 1~5"
                    }
                }
            }
        }
    })
}

fn build_control_washer_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "control_washer",
            "description": "테스트용 세탁기를 제어한다. 방과 무관한 독립 기기이며, 실제 하드웨어가 없는 테스트 기기라 전원/코스/진행률/도어 상태를 각각 개별적으로 설정해서 화면에서 확인해볼 수 있다. action/course/door/progress 중 언급된 것만 넘기면 된다.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["on", "off"],
                        "description": "전원 on(켜기)/off(끄기). 코스·도어·진행률만 바꾸는 명령이면 생략해도 된다."
                    },
                    "course": {
                        "type": "string",
                        "enum": ["standard", "bedding", "power"],
                        "description": "세탁 코스. standard(표준), bedding(이불), power(강력)."
                    },
                    "door": {
                        "type": "string",
                        "enum": ["open", "closed"],
                        "description": "도어 상태(테스트용 시뮬레이션 값). open(열림), closed(닫힘)."
                    },
                    "progress": {
                        "type": "integer",
                        "description": "진행률(0~100, 테스트용 시뮬레이션 값)."
                    }
                }
            }
        }
    })
}

/// 켜고 끄는 것밖에 없는 가전들을 **한 도구로** 묶는다.
///
/// 왜 묶었나:
///   에어컨·인덕션·세탁기·건조기는 각각 전용 도구를 가진다. 전원 말고도 다룰 것이
///   있어서다(팬, 화력, 코스, 진행률). 그런데 히터·가습기·밥솥·수족관처럼 전원
///   하나뿐인 기기가 열셋이고 앞으로 더 붙는다. 기기마다 도구를 만들면 모델에게
///   보내는 도구 목록이 스무 개를 넘어가고, 그러면 **엉뚱한 도구를 고르는 일이
///   늘어난다**(실제로 겪은 문제다 — 도구가 많아질수록 고르기를 틀린다).
///   그래서 "전원만 있는 기기"는 한 도구에 모으고, 무엇을 움직일지는 device 로 받는다.
///
/// 기기 목록을 **설명 안에 적어 넣는** 이유: enum 으로 두면 모델이 한글 이름과 id 를
/// 잇지 못한다. '히터 켜줘'를 받아 heater 를 찾아야 하므로 둘을 나란히 적는다.
fn build_control_appliance_schema(devices: &DeviceStore) -> Value {
    let data = devices.load();
    let items: Vec<&crate::devices::Device> =
        data.standalone_devices.iter().filter(|d| d.device_type == "appliance").collect();

    // 방 이름을 붙여 준다. '안방 화장대'처럼 사용자가 방을 같이 말하기 때문이다.
    let room_name = |id: &Option<String>| -> String {
        id.as_deref()
            .and_then(|rid| data.rooms.iter().find(|r| r.id == rid))
            .map(|r| r.name.clone())
            .unwrap_or_default()
    };

    let lines: Vec<String> = items
        .iter()
        .map(|d| {
            let room = room_name(&d.room);
            let where_ = if room.is_empty() { String::new() } else { format!("[{room}] ") };
            match &d.hint {
                Some(h) => format!("{}{} = {} — {}", where_, d.id, d.name, h),
                None => format!("{}{} = {}", where_, d.id, d.name),
            }
        })
        .collect();
    let ids: Vec<&str> = items.iter().map(|d| d.id.as_str()).collect();

    json!({
        "type": "function",
        "function": {
            "name": "control_appliance",
            "description": format!(
                "전원만 켜고 끄는 집 안 가전을 제어한다. 기기 하나당 한 번 호출하고, \
여러 개를 움직여야 하면 **여러 번 호출하라**(한 번에 하나다). \
미니어처라 실제 동작 대신 그 기기 자리의 불이 들어온다.\n\
제어할 수 있는 기기:\n{}",
                if lines.is_empty() { "(없음)".to_string() } else { lines.join("\n") }
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "device": {
                        "type": "string",
                        "enum": ids,
                        "description": "움직일 기기의 id. 위 목록에 있는 것만 된다."
                    },
                    "action": {
                        "type": "string",
                        "enum": ["on", "off"],
                        "description": "on(켜기) 또는 off(끄기)"
                    }
                },
                "required": ["device", "action"]
            }
        }
    })
}

/// 그 기기를 맡은 보드가 **지금 붙어 있는가.**
///
/// 왜 필요한가:
///   MQTT 발행은 **듣는 사람이 없어도 성공한다.** 보드가 꺼져 있어도 브로커가
///   받아주므로 도구는 "켰습니다"를 돌려주고, 에이전트는 그대로 사용자에게 말한다.
///   2026-11-09 에 ESP32 가 빠진 채로 "요리할 거야"에 "인덕션을 켜고 에어컨도
///   켰습니다"라고 답했다 — 둘 다 그대로였다. 화면(웹 패널)은 이미 '기기 오프라인'
///   으로 막고 있었는데, 말로 들어오는 길만 뚫려 있었다.
///
/// 판단 기준은 devices.json 의 `node` 와 LWT 가용성이다. node 를 모르는 기기는
/// 막지 않는다 — 모르는 것을 아는 척하지 않는다.
pub async fn offline_node_error(
    name: &str,
    args: &Value,
    devices: &DeviceStore,
    mqtt_state: &mqtt::MqttState,
) -> Option<Value> {
    let data = devices.load();

    // (기기 이름, 노드 id) 목록. 비어 있으면 막지 않는다.
    let targets: Vec<(String, String)> = match name {
        "control_light" | "control_curtain" | "control_tv" => {
            let kind = match name {
                "control_light" => "light",
                "control_curtain" => "curtain",
                _ => "tv",
            };
            let room_id = args.get("room").and_then(|v| v.as_str())?;
            let room = DeviceStore::find_room(&data, room_id)?;
            let one = args.get("light").and_then(|v| v.as_str());
            room.devices
                .iter()
                .filter(|d| d.device_type == kind)
                .filter(|d| one.is_none_or(|id| d.id == id))
                .filter_map(|d| d.node.clone().map(|n| (d.name.clone(), n)))
                .collect()
        }
        "control_aircon" | "control_washer" | "control_dryer" | "control_induction" => {
            let id = match name {
                "control_aircon" => "aircon",
                "control_washer" => "washer",
                "control_dryer" => "dryer",
                _ => "induction",
            };
            DeviceStore::find_standalone_device(&data, id)
                .and_then(|d| d.node.clone().map(|n| (d.name.clone(), n)))
                .into_iter()
                .collect()
        }
        "control_appliance" => {
            let id = args.get("device").and_then(|v| v.as_str())?;
            DeviceStore::find_standalone_device(&data, id)
                .filter(|d| d.device_type == "appliance")
                .and_then(|d| d.node.clone().map(|n| (d.name.clone(), n)))
                .into_iter()
                .collect()
        }
        _ => return None,
    };
    if targets.is_empty() {
        return None;
    }

    let availability = mqtt_state.node_availability.lock().await;
    // 노드 소식을 **하나도** 못 받은 상태라면 막지 않는다.
    // 프로그램이 막 켜져 retained 가 아직 도착하지 않은 짧은 순간이 있는데,
    // 그때 전부 거절하면 멀쩡한 집이 고장 난 것처럼 보인다.
    if availability.is_empty() {
        return None;
    }

    let dead: Vec<&str> = targets
        .iter()
        .filter(|(_, node)| availability.get(node) != Some(&true))
        .map(|(dev_name, _)| dev_name.as_str())
        .collect();
    if dead.is_empty() {
        return None;
    }

    Some(json!({
        "success": false,
        "error": format!(
            "{} 의 보드가 지금 연결되어 있지 않습니다. 명령을 보내도 실제로 움직이지 않으니, \
연결되어 있지 않다고 사용자에게 알려주세요.",
            dead.join(", ")
        ),
        "offline": dead,
    }))
}

/// 도구 이름과 인자(JSON)를 받아 실행하고 결과 JSON을 반환한다.
pub async fn execute_tool(
    name: &str,
    args: &Value,
    cfg: &Config,
    devices: &DeviceStore,
    mqtt_state: &mqtt::MqttState,
    mcp: &crate::mcp::McpManager,
    // None이면 제한 없음. Some이면 그 목록의 방만 제어할 수 있다(일반 계정 ACL).
    allowed_rooms: Option<&[String]>,
    // settings.json의 안전 설정. 인덕션을 원격으로 켤 수 있는지.
    induction_allow_remote_on: bool,
    // 집 컴퓨터에서 명령을 실행해도 되는 신원인지(마스터만 true).
    // 부스의 핫스팟으로 들어온 관람객이 젯슨에 명령을 내릴 수 있으면 안 된다.
    can_run_commands: bool,
    // 수락 대기 명령 보관소.
    pending_cmd: &crate::os_control::PendingCommands,
    settings: &crate::settings::SettingsStore,
    events: &crate::proactive::EventStore,
) -> Value {
    // 보드가 안 붙어 있으면 **발행하지 않는다.** 발행은 듣는 사람이 없어도
    // 성공하므로, 그대로 두면 "켰습니다"가 거짓말이 된다.
    if let Some(err) = offline_node_error(name, args, devices, mqtt_state).await {
        return err;
    }

    match name {
        "control_light" => {
            // 에이전트를 통한 제어도 직접 제어와 똑같은 권한 규칙을 받아야 한다.
            if let (Some(allowed), Some(room)) = (allowed_rooms, args.get("room").and_then(|r| r.as_str())) {
                if !allowed.iter().any(|r| r == room) {
                    return json!({
                        "success": false,
                        "error": format!("'{room}' 방을 제어할 권한이 없습니다.")
                    });
                }
            }
            control_light(args, cfg, devices).await
        }
        "control_aircon" => control_aircon(args, cfg, devices).await,
        "control_washer" => control_washer(args, cfg, devices, mqtt_state).await,
        "control_curtain" => control_curtain(args, cfg, devices).await,
        "control_tv" => control_tv(args, cfg, devices).await,
        "control_induction" => control_induction(args, cfg, devices, mqtt_state, induction_allow_remote_on).await,
        "control_dryer" => control_dryer(args, cfg, devices, mqtt_state).await,
        "control_appliance" => control_appliance(args, cfg, devices).await,
        "create_automation" => create_automation(args, cfg, devices).await,
        "add_event" => add_event(args, events),
        "list_events" => list_events(events),
        "system_status" => system_status(cfg, settings).await,
        "run_command" => run_command(args, can_run_commands, pending_cmd).await,
        // 내장 도구가 아니면 MCP 서버 도구인지 확인하고 넘긴다.
        other if mcp.is_mcp_tool(other) => mcp.call_tool(other, args).await,
        _ => json!({"success": false, "error": format!("알 수 없는 도구입니다: {name}")}),
    }
}

/// 자동화를 만들어 Node-RED에 배포한다 (기획서 §5.6).
///
/// 에이전트가 `flow`를 직접 써 보내면 그걸 쓰고, 검증에 걸리면 **이유를 그대로 돌려준다**.
/// 그 메시지는 에이전트의 다음 턴 입력이 되므로 고쳐서 다시 부를 수 있다(§5.7 재시도).
/// `flow`를 아예 안 보냈거나 계속 틀리면 name/cron/actions만으로 HOS가 만든다 —
/// 시연 도중에 "자동화를 못 만들겠습니다"로 끝나지 않게 하는 안전망이다.
pub async fn create_automation(args: &Value, cfg: &Config, devices: &DeviceStore) -> Value {
    use crate::automation::{self, AutomationIntent, IntentAction};

    let name = match args.get("name").and_then(|v| v.as_str()) {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => return json!({"success": false, "error": "자동화 이름(name)이 필요합니다."}),
    };
    let cron = match args.get("cron").and_then(|v| v.as_str()) {
        Some(c) if automation::is_valid_cron(c) => c.trim().to_string(),
        Some(c) => {
            return json!({
                "success": false,
                "error": format!("cron '{c}'이(가) 5필드 형식이 아닙니다. 예: 매일 23시는 '0 23 * * *'")
            })
        }
        None => return json!({"success": false, "error": "실행 시각(cron)이 필요합니다."}),
    };

    let allowed = automation::allowed_command_topics(devices);

    // actions는 폴백의 재료이자, 에이전트가 의도를 분명히 밝혔는지 확인하는 수단이다.
    let mut actions = Vec::new();
    for a in args.get("actions").and_then(|v| v.as_array()).map(|v| v.as_slice()).unwrap_or(&[]) {
        let Some(topic) = a.get("topic").and_then(|v| v.as_str()) else {
            return json!({"success": false, "error": "actions의 각 항목에는 topic이 필요합니다."});
        };
        if !allowed.iter().any(|t| t == topic) {
            return json!({
                "success": false,
                "error": format!("'{topic}'은(는) 등록된 기기의 명령 토픽이 아닙니다. 사용 가능: {}", allowed.join(", "))
            });
        }
        actions.push(IntentAction {
            topic: topic.to_string(),
            payload: a.get("payload").cloned().unwrap_or_else(|| json!({})),
        });
    }
    if actions.is_empty() {
        return json!({"success": false, "error": "자동화가 할 일(actions)이 비어 있습니다."});
    }

    let intent = AutomationIntent { name: name.clone(), cron, actions };

    // 1순위: 에이전트가 쓴 플로우.
    let mut used_fallback = false;
    let validated = match args.get("flow") {
        Some(flow) if !flow.is_null() => match automation::validate_flow(&name, flow, &allowed) {
            Ok(v) => v,
            Err(errors) => {
                // 고칠 수 있게 이유를 돌려준다. 에이전트가 다시 부르면 여기로 다시 온다.
                return json!({
                    "success": false,
                    "error": format!("만들어 주신 플로우가 검증을 통과하지 못했습니다:\n- {}", errors.join("\n- ")),
                    "hint": "위 문제를 고쳐서 create_automation을 다시 호출하세요. 계속 어려우면 flow를 빼고 name/cron/actions만 보내면 HOS가 대신 만듭니다."
                });
            }
        },
        // 2순위: HOS가 의도만으로 만든다.
        _ => {
            used_fallback = true;
            let nodes = Value::Array(automation::build_template_flow(&intent));
            match automation::validate_flow(&name, &nodes, &allowed) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("[자동화] 템플릿 폴백이 자체 검증에 실패했습니다: {e:?}");
                    return json!({"success": false, "error": "자동화를 만들지 못했습니다."});
                }
            }
        }
    };

    let client = automation::NodeRedClient::default();
    match client.deploy(&validated, &cfg.mqtt_broker_host, cfg.mqtt_broker_port).await {
        Ok(id) => {
            tracing::info!("[자동화] 배포됨: {name} (id={id}, 폴백={used_fallback})");
            json!({
                "success": true,
                "id": id,
                "name": name,
                "generated_by": if used_fallback { "hos" } else { "agent" },
                "message": format!("'{name}' 자동화를 만들어 두었습니다. 이제부터 저절로 실행됩니다.")
            })
        }
        Err(e) => {
            tracing::warn!("[자동화] 배포 실패: {e}");
            json!({"success": false, "error": format!("자동화를 배포하지 못했습니다: {e}")})
        }
    }
}

/// 집 컴퓨터의 현재 상태. 에이전트가 "컴퓨터 상태 어때?"에 답할 수 있게 한다.
pub async fn system_status(cfg: &Config, settings: &crate::settings::SettingsStore) -> Value {
    let snap = crate::system::snapshot(cfg, &settings.get()).await;

    // 단위 변환은 여기서 한다. kB와 초를 그대로 넘기면 모델이 GB/시간을 직접
    // 계산하다 틀린다(그리고 틀려도 자신 있게 말한다).
    let gb = |key: &str| {
        snap.get(key)
            .and_then(|v| v.as_f64())
            .map(|kb| (kb / 1024.0 / 1024.0 * 10.0).round() / 10.0)
    };
    let uptime = snap.get("uptime_secs").and_then(|v| v.as_u64()).map(|secs| {
        let (d, h, m) = (secs / 86400, (secs % 86400) / 3600, (secs % 3600) / 60);
        if d > 0 { format!("{d}일 {h}시간 {m}분") } else if h > 0 { format!("{h}시간 {m}분") } else { format!("{m}분") }
    });

    json!({
        "success": true,
        "cpu_percent": snap.get("cpu_percent").and_then(|v| v.as_f64()).map(|p| (p * 10.0).round() / 10.0),
        "mem_used_gb": gb("mem_used_kb"),
        "mem_total_gb": gb("mem_total_kb"),
        "mem_percent": snap.get("mem_percent").and_then(|v| v.as_f64()).map(|p| p.round()),
        "cpu_temp_c": snap.get("temp_c"),
        "uptime": uptime,
        "host": snap.get("host"),
    })
}

/// 집 컴퓨터에서 명령을 실행한다 (os_control).
///
/// 조회 명령은 바로 돌리고, 상태를 바꾸는 명령은 **실행하지 않고** 수락 대기열에 넣는다.
/// 능동 제안과 같은 구조다 — 에이전트는 제안하고, 실행은 사용자가 누른다.
pub async fn run_command(
    args: &Value,
    can_run_commands: bool,
    pending: &crate::os_control::PendingCommands,
) -> Value {
    use crate::os_control::{self, Classification};

    if !can_run_commands {
        return json!({
            "success": false,
            "error": "집 컴퓨터에서 명령을 실행하려면 마스터 계정으로 로그인해야 합니다."
        });
    }

    let argv: Vec<String> = match args.get("argv").and_then(|v| v.as_array()) {
        Some(a) => a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect(),
        None => return json!({"success": false, "error": "argv(명령을 쪼갠 배열)가 필요합니다."}),
    };
    if argv.is_empty() {
        return json!({"success": false, "error": "argv가 비어 있습니다."});
    }
    let purpose = args.get("purpose").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();

    match os_control::classify(&argv) {
        Classification::Denied(reason) => {
            tracing::warn!("[OS] 거부: {} ({reason})", os_control::render(&argv));
            json!({"success": false, "error": reason})
        }
        Classification::ReadOnly => {
            tracing::info!("[OS] 조회 실행: {}", os_control::render(&argv));
            match os_control::execute(&argv).await {
                Ok(out) => os_control::outcome_to_value(&out),
                Err(e) => json!({"success": false, "error": e}),
            }
        }
        Classification::NeedsApproval(reason) => {
            // 여기서 실행하지 않는다. 사용자가 패널에서 수락해야 돈다.
            let rendered = os_control::render(&argv);
            tracing::info!("[OS] 수락 대기: {rendered} ({reason})");
            pending
                .set(os_control::new_pending(argv, reason.clone(), purpose.clone()))
                .await;
            json!({
                "success": false,
                "needs_approval": true,
                "command": rendered,
                "reason": reason,
                "message": "이 명령은 시스템을 변경할 수 있어 바로 실행하지 않았습니다. 패널에서 사용자가 수락하면 실행됩니다."
            })
        }
    }
}

/// 사용자가 말한 일정을 기억한다.
pub fn add_event(args: &Value, events: &crate::proactive::EventStore) -> Value {
    let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
    if title.is_empty() {
        return json!({"success": false, "error": "무슨 일정인지 알려주세요."});
    }
    let date = args.get("date").and_then(|v| v.as_str()).unwrap_or("").trim();
    if !crate::proactive::is_valid_date(date) {
        // 모델이 '내일' 같은 말을 그대로 넣는 일이 있어 형식을 분명히 되돌려준다.
        return json!({
            "success": false,
            "error": format!("날짜 '{date}'의 형식이 잘못됐습니다. YYYY-MM-DD로, 오늘 날짜를 기준으로 계산해서 다시 넣어주세요.")
        });
    }
    let time = args.get("time").and_then(|v| v.as_str()).map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    if let Some(t) = &time {
        if !crate::proactive::is_valid_time(t) {
            return json!({"success": false, "error": format!("시각 '{t}'의 형식이 잘못됐습니다. HH:MM으로 넣어주세요.")});
        }
    }
    let note = args.get("note").and_then(|v| v.as_str()).map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());

    match events.add(title, date, time, note) {
        Ok(ev) => {
            tracing::info!("[일정] 등록: {} ({}{})", ev.title, ev.date,
                ev.time.as_deref().map(|t| format!(" {t}")).unwrap_or_default());
            json!({"success": true, "event": ev, "message": format!("'{}' 일정을 기억해 두었습니다.", ev.title)})
        }
        Err(e) => json!({"success": false, "error": e}),
    }
}

pub fn list_events(events: &crate::proactive::EventStore) -> Value {
    let list = events.list();
    json!({
        "success": true,
        "count": list.len(),
        "events": list,
        "today": crate::proactive::local_now().date,
    })
}

/// 기기의 연결 방식(protocol)에 따라 실제 제어를 진행할지 막을지 판단한다.
/// esp32면 None(계속 진행), matter/smartthings/미지원 값이면 안내 에러를 반환한다.
/// TODO: Matter/SmartThings 실제 연동을 구현하면 이 게이트 대신 각 컨트롤러를 호출하도록 확장할 것.
fn protocol_gate(device_name: &str, protocol: &str) -> Option<Value> {
    match protocol {
        // 자작 노드 셋. HOS 입장에서 하는 일은 모두 같다(MQTT 발행) — 딱지만 다르다.
        // uno_r4 는 거실 TV(UNO R4 WiFi + TFT)다.
        "esp32" | "pico" | "uno_r4" => None,
        "matter" | "smartthings" => Some(json!({
            "success": false,
            "error": format!("'{device_name}'은(는) {protocol} 방식으로 등록된 기기입니다. {protocol} 연동은 아직 지원 준비 중입니다.")
        })),
        other => Some(json!({"success": false, "error": format!("'{device_name}'의 연결 방식({other})을 알 수 없습니다.")})),
    }
}

/// 한글 단어 뒤에 붙일 조사를 받침 유무로 판단한다 (없으면 '를', 있으면 '을').
fn eul_reul(word: &str) -> &'static str {
    if let Some(ch) = word.chars().last() {
        let code = ch as u32;
        if (0xAC00..=0xD7A3).contains(&code) {
            let final_consonant = (code - 0xAC00) % 28;
            return if final_consonant == 0 { "를" } else { "을" };
        }
    }
    "를"
}

/// 커튼 제어. 미니어처에서는 창문 뒤 LED 밝기가 "얼마나 열렸는지"를 보여준다.
///
/// 열림 정도를 0~100 으로 다루는 이유:
///   커튼은 조명과 달리 **중간 상태가 뜻을 가진다**. '반만 열어줘'가 자연스러운 말이고,
///   '영화 볼까'에는 완전히 닫아야 한다. on/off 로 두면 그 말을 받을 수가 없다.
/// TV 제어. **다른 기기와 다른 점은 화면에 글을 쓸 수 있다는 것이다.**
///
/// 왜 글쓰기를 넣었나:
///   나머지 기기는 전부 켜짐/꺼짐이라 에이전트가 할 수 있는 일이 토글뿐이다.
///   TV 는 출력 장치라서, 집이 알고 있는 것(일정·기기 상태)을 사람에게 **보여줄** 수 있다.
///   가전을 조작하는 것과 출력 장치에 쓰는 것은 다른 일이고, 그 차이가
///   이 물건이 리모컨이 아니라는 가장 분명한 증거가 된다.
pub async fn control_tv(args: &Value, cfg: &Config, devices: &DeviceStore) -> Value {
    let room = match args.get("room").and_then(|v| v.as_str()) {
        Some(r) => r.to_string(),
        None => return json!({"success": false, "error": "room 파라미터가 필요합니다."}),
    };
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("").to_string();

    let data = devices.load();
    let room_obj = match DeviceStore::find_room(&data, &room) {
        Some(r) => r.clone(),
        None => {
            let ids: Vec<&str> = data.rooms.iter().map(|r| r.id.as_str()).collect();
            return json!({"success": false,
                "error": format!("'{room}'은(는) 등록되지 않은 방입니다. 등록된 방: {}", ids.join(", "))});
        }
    };
    let device = match room_obj.devices.iter().find(|d| d.device_type == "tv") {
        Some(d) => d.clone(),
        None => return json!({"success": false, "error": format!("'{}'에는 등록된 TV가 없습니다.", room_obj.name)}),
    };
    if let Some(err) = protocol_gate(&device.name, &device.protocol) {
        return err;
    }

    let topic = format!("hos/cmd/{room}/tv");
    let (payload, message) = match action.as_str() {
        "off" => (json!({"action": "off"}), format!("{} TV를 껐습니다.", room_obj.name)),
        "text" => {
            // 화면은 네 줄까지만 읽힌다. 더 보내면 기기가 잘라내므로 여기서 미리 줄인다.
            let lines: Vec<String> = args
                .get("lines")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).take(4).map(|s| s.to_string()).collect())
                .unwrap_or_default();
            if lines.is_empty() {
                return json!({"success": false, "error": "lines 에 보여줄 글을 한 줄 이상 넣어주세요."});
            }
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
            (
                json!({"action": "text", "title": title, "lines": lines}),
                format!("{} TV에 띄웠습니다.", room_obj.name),
            )
        }
        "on" => {
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            const ALLOWED: &[&str] = &["home", "movie", "news"];
            if !content.is_empty() && !ALLOWED.contains(&content) {
                return json!({"success": false,
                    "error": format!("'{content}'은(는) 띄울 수 없습니다. 가능한 값: {}", ALLOWED.join(", "))});
            }
            let msg = match content {
                "movie" => format!("{} TV에 영화를 틀었습니다.", room_obj.name),
                "news" => format!("{} TV에 뉴스를 틀었습니다.", room_obj.name),
                _ => format!("{} TV를 켰습니다.", room_obj.name),
            };
            let mut p = json!({"action": "on"});
            if !content.is_empty() {
                p["content"] = json!(content);
            }
            (p, msg)
        }
        _ => return json!({"success": false, "error": "action 은 on, off, text 중 하나여야 합니다."}),
    };

    if mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, &topic, &payload)
        .await
        .is_err()
    {
        return json!({"success": false, "error": "TV 명령을 보내지 못했습니다."});
    }
    json!({"success": true, "room": room, "message": message})
}

pub async fn control_curtain(args: &Value, cfg: &Config, devices: &DeviceStore) -> Value {
    let room = match args.get("room").and_then(|v| v.as_str()) {
        Some(r) => r.to_string(),
        None => return json!({"success": false, "error": "room 파라미터가 필요합니다."}),
    };
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("").to_string();

    let data = devices.load();
    let room_obj = match DeviceStore::find_room(&data, &room) {
        Some(r) => r.clone(),
        None => {
            let ids: Vec<&str> = data.rooms.iter().map(|r| r.id.as_str()).collect();
            return json!({
                "success": false,
                "error": format!("'{room}'은(는) 등록되지 않은 방입니다. 등록된 방: {}", ids.join(", "))
            });
        }
    };
    let device = match room_obj.devices.iter().find(|d| d.device_type == "curtain") {
        Some(d) => d.clone(),
        None => {
            return json!({"success": false,
                "error": format!("'{}'에는 등록된 커튼이 없습니다.", room_obj.name)})
        }
    };

    // position 이 오면 그 값이 우선이고, 없으면 action 으로 정한다.
    // 둘 다 없으면 무엇을 하라는 건지 알 수 없다.
    let position = match args.get("position").and_then(|v| v.as_i64()) {
        Some(p) => {
            if !(0..=100).contains(&p) {
                return json!({"success": false, "error": "position 은 0~100 사이여야 합니다."});
            }
            p
        }
        None => match action.as_str() {
            "open" => 100,
            "close" => 0,
            _ => {
                return json!({"success": false,
                    "error": "action 은 open 또는 close 여야 하고, 아니면 position 을 주세요."})
            }
        },
    };

    if let Some(err) = protocol_gate(&device.name, &device.protocol) {
        return err;
    }

    let topic = format!("hos/cmd/{room}/curtain");
    let payload = json!({"action": if position > 0 { "open" } else { "close" }, "position": position});
    if mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, &topic, &payload)
        .await
        .is_err()
    {
        return json!({"success": false, "error": "커튼 명령을 보내지 못했습니다."});
    }

    json!({
        "success": true,
        "room": room,
        "position": position,
        "message": match position {
            0 => format!("{} 커튼을 닫았습니다.", room_obj.name),
            100 => format!("{} 커튼을 활짝 열었습니다.", room_obj.name),
            p => format!("{} 커튼을 {p}%만큼 열었습니다.", room_obj.name),
        }
    })
}

/// 공용 가전 제어. 토픽은 `hos/cmd/appliance/{id}` 하나로 통일한다.
///
/// 왜 기기마다 토픽을 따로 두지 않는가:
///   보드 입장에서 하는 일이 전부 같다 — id 로 핀을 찾아 켜거나 끈다. 토픽을
///   기기마다 만들면 펌웨어가 기기를 더 달 때마다 구독 목록을 늘려야 하고,
///   그 목록이 devices.json 과 어긋나면 **멀쩡한 기기가 말을 안 듣는다.**
///   한 토픽에 id 를 담아 보내면 펌웨어는 자기가 아는 id 만 처리하고 나머지는
///   조용히 흘려보낸다. 보드 두 대가 같은 토픽을 들어도 서로 부딪히지 않는다.
pub async fn control_appliance(args: &Value, cfg: &Config, devices: &DeviceStore) -> Value {
    let device_id = match args.get("device").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(d) => d.to_string(),
        None => return json!({"success": false, "error": "device 파라미터(기기 id)가 필요합니다."}),
    };
    let action = match args.get("action").and_then(|v| v.as_str()) {
        Some(a @ ("on" | "off")) => a.to_string(),
        _ => return json!({"success": false, "error": "action 은 on 또는 off 여야 합니다."}),
    };

    let data = devices.load();
    let device = match DeviceStore::find_standalone_device(&data, &device_id)
        .filter(|d| d.device_type == "appliance")
    {
        Some(d) => d.clone(),
        None => {
            // 없는 기기를 조용히 성공시키면 "켰습니다"가 거짓말이 된다.
            let ids: Vec<String> = data
                .standalone_devices
                .iter()
                .filter(|d| d.device_type == "appliance")
                .map(|d| format!("{}({})", d.id, d.name))
                .collect();
            return json!({
                "success": false,
                "error": format!(
                    "'{device_id}'은(는) 등록된 가전이 아닙니다. 등록된 가전: {}",
                    if ids.is_empty() { "(없음)".to_string() } else { ids.join(", ") }
                )
            });
        }
    };
    if let Some(err) = protocol_gate(&device.name, &device.protocol) {
        return err;
    }

    let topic = format!("hos/cmd/appliance/{}", device.id);
    let payload = json!({"id": device.id, "action": action});
    if mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, &topic, &payload)
        .await
        .is_err()
    {
        return json!({"success": false, "error": format!("{} 명령을 보내지 못했습니다.", device.name)});
    }

    json!({
        "success": true,
        "device": device.id,
        "action": action,
        "topic": topic,
        "message": format!(
            "{}{} {}",
            device.name,
            eul_reul(&device.name),
            if action == "on" { "켰습니다." } else { "껐습니다." }
        )
    })
}

/// 조명 제어. 토픽이 두 갈래다.
///
///   hos/cmd/{room}/light           그 방의 등 **전부**
///   hos/cmd/{room}/light/{light}   그 방의 등 **하나**
///
/// 방 단위 토픽을 남겨 둔 이유: "거실 불 꺼줘"처럼 방을 통째로 다루는 말이
/// 훨씬 흔하고, 기존 ESP32 노드도 그 토픽을 쓴다.
///
/// 밝기(brightness)와 색상(color)은 받지 않는다. 줄조명을 릴레이로 켜고 끄는
/// 구조라 중간이 없다 — 예전엔 둘 다 받아서 그대로 성공이라고 답했는데,
/// 사용자에게는 "밝기 30%로 했습니다"라고 말하면서 실제로는 그냥 켜졌다.
pub async fn control_light(args: &Value, cfg: &Config, devices: &DeviceStore) -> Value {
    let room = match args.get("room").and_then(|v| v.as_str()) {
        Some(r) => r.to_string(),
        None => return json!({"success": false, "error": "room 파라미터가 필요합니다."}),
    };
    let action = match args.get("action").and_then(|v| v.as_str()) {
        Some(a) => a.to_string(),
        None => return json!({"success": false, "error": "action 파라미터가 필요합니다."}),
    };
    // 빈 문자열은 "지정 안 함"으로 본다. 모델이 light: "" 를 보내는 일이 있다.
    let light = args
        .get("light")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    // 1. 등록된 방인지 검증 (devices.json 기준)
    let data = devices.load();
    let room_obj = match DeviceStore::find_room(&data, &room) {
        Some(r) => r.clone(),
        None => {
            let room_ids: Vec<&str> = data.rooms.iter().map(|r| r.id.as_str()).collect();
            return json!({
                "success": false,
                "error": format!("'{room}'은(는) 등록되지 않은 방입니다. 등록된 방: {}", room_ids.join(", "))
            });
        }
    };

    // 2. 그 방에 조명이 등록되어 있는지 확인
    let lights: Vec<_> = room_obj.devices.iter().filter(|d| d.device_type == "light").cloned().collect();
    if lights.is_empty() {
        return json!({"success": false, "error": format!("'{}'에는 등록된 조명 기기가 없습니다.", room_obj.name)});
    }

    // 3. action 값 검증.
    //
    // dim 은 **조용히 on 으로 바꾸지 않는다.** 바꿔 버리면 에이전트가
    // "밝기를 줄였습니다"라고 말해 버린다. 안 되는 건 안 된다고 돌려줘야
    // 사용자에게 사실대로 전해진다.
    if action == "dim" || args.get("brightness").is_some() {
        return json!({
            "success": false,
            "error": format!(
                "{} 조명은 릴레이로 켜고 끄기만 됩니다(줄조명). 밝기 조절은 되지 않으니 on/off 로만 다뤄주세요.",
                room_obj.name
            )
        });
    }
    if args.get("color").is_some() {
        return json!({
            "success": false,
            "error": format!("{} 조명은 색을 바꿀 수 없는 단색 줄조명입니다. on/off 로만 다뤄주세요.", room_obj.name)
        });
    }
    let valid_actions = ["on", "off"];
    if !valid_actions.contains(&action.as_str()) {
        return json!({
            "success": false,
            "error": format!("'{action}'은(는) 잘못된 동작입니다. 가능한 동작: {}", valid_actions.join(", "))
        });
    }

    // 4. 어떤 등을 움직일지. light 를 주면 그 등 하나, 비우면 그 방 전부.
    let targets: Vec<_> = match &light {
        Some(id) => match lights.iter().find(|d| &d.id == id) {
            Some(d) => vec![d.clone()],
            None => {
                let ids: Vec<&str> = lights.iter().map(|d| d.id.as_str()).collect();
                return json!({
                    "success": false,
                    "error": format!(
                        "'{}'에는 '{}'(이)라는 등이 없습니다. 이 방의 등: {}",
                        room_obj.name, id, ids.join(", ")
                    )
                });
            }
        },
        None => lights.clone(),
    };

    // 5. 연결 방식(protocol)에 따라 실제 제어를 분기한다.
    //    방 전체를 켤 때는 **하나라도** 지원 안 되는 게 있으면 멈춘다 —
    //    일부만 켜 놓고 "거실 불 켰습니다"라고 하면 화면과 집이 어긋난다.
    for d in &targets {
        if let Some(err) = protocol_gate(&d.name, &d.protocol) {
            return err;
        }
    }

    let topic = match &light {
        Some(id) => format!("hos/cmd/{room}/light/{id}"),
        None => format!("hos/cmd/{room}/light"),
    };
    let payload = json!({"action": action});

    if mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, &topic, &payload)
        .await
        .is_err()
    {
        return json!({
            "success": false,
            "error": format!(
                "MQTT 발행에 실패했습니다 (브로커: {}:{}). 브로커 연결 상태를 확인해주세요.",
                cfg.mqtt_broker_host, cfg.mqtt_broker_port
            )
        });
    }

    let verb = if action == "on" { "켰습니다" } else { "껐습니다" };
    let message = if let Some(d) = targets.first().filter(|_| light.is_some()) {
        format!("{}의 {}{} {}.", room_obj.name, d.name, eul_reul(&d.name), verb)
    } else if targets.len() == 1 {
        format!("{}{} {}.", targets[0].name, eul_reul(&targets[0].name), verb)
    } else {
        let names: Vec<&str> = targets.iter().map(|d| d.name.as_str()).collect();
        format!("{}의 조명 {}개({})를 모두 {}.", room_obj.name, targets.len(), names.join(", "), verb)
    };

    json!({
        "success": true,
        "room": room,
        "action": action,
        "lights": targets.iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
        "topic": topic,
        "message": message,
    })
}
pub async fn control_aircon(args: &Value, cfg: &Config, devices: &DeviceStore) -> Value {
    let action = match args.get("action").and_then(|v| v.as_str()) {
        Some(a) => a.to_string(),
        None => return json!({"success": false, "error": "action 파라미터가 필요합니다."}),
    };
    let fan = args.get("fan").and_then(|v| v.as_str()).unwrap_or("both").to_string();

    let valid_actions = ["on", "off"];
    if !valid_actions.contains(&action.as_str()) {
        return json!({
            "success": false,
            "error": format!("'{action}'은(는) 잘못된 동작입니다. 가능한 동작: {}", valid_actions.join(", "))
        });
    }
    let valid_fans = ["upper", "lower", "both"];
    if !valid_fans.contains(&fan.as_str()) {
        return json!({"success": false, "error": format!("'{fan}'은(는) 잘못된 팬입니다. 가능한 값: {}", valid_fans.join(", "))});
    }

    let data = devices.load();
    let aircon = match DeviceStore::find_standalone_device(&data, AIRCON_DEVICE_ID) {
        Some(d) => d.clone(),
        None => return json!({"success": false, "error": "에어컨 기기가 등록되어 있지 않습니다."}),
    };

    if let Some(err) = protocol_gate(&aircon.name, &aircon.protocol) {
        return err;
    }

    let fans_to_control: Vec<&str> = if fan == "both" { vec!["upper", "lower"] } else { vec![fan.as_str()] };
    for f in &fans_to_control {
        let topic = format!("hos/cmd/aircon/{f}");
        let payload = json!({"action": action});
        if mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, &topic, &payload)
            .await
            .is_err()
        {
            return json!({
                "success": false,
                "error": format!(
                    "MQTT 발행에 실패했습니다 (브로커: {}:{}). 브로커 연결 상태를 확인해주세요.",
                    cfg.mqtt_broker_host, cfg.mqtt_broker_port
                )
            });
        }
    }

    let action_desc = if action == "on" { "켰습니다" } else { "껐습니다" };
    let fan_desc = match fan.as_str() {
        "upper" => "상단팬",
        "lower" => "하단팬",
        _ => "전체",
    };
    let particle = eul_reul(fan_desc);
    json!({
        "success": true,
        "fan": fan,
        "action": action,
        "message": format!("{} {}{} {}", aircon.name, fan_desc, particle, action_desc),
    })
}


/// 부엌 인덕션 제어. 미니어쳐라 실제로는 LED지만, 화력 단계를 가진다.
///
/// 안전 정책: 기본적으로 원격/음성으로는 "끄기"만 허용한다.
/// 실제 인덕션이라면 사람이 없을 때 켜지는 것이 화재로 이어질 수 있어서다.
/// settings.json의 induction_allow_remote_on을 true로 두면 켜기도 허용된다.

/// 건조기 제어. 세탁기와 같은 보드에 있지만 독립 기기다.
pub async fn control_dryer(args: &Value, cfg: &Config, devices: &DeviceStore, mqtt_state: &mqtt::MqttState) -> Value {
    let data = devices.load();
    let device = match DeviceStore::find_standalone_device(&data, "dryer") {
        Some(d) => d.clone(),
        None => return json!({"success": false, "error": "건조기가 등록되어 있지 않습니다."}),
    };
    if let Some(err) = protocol_gate(&device.name, &device.protocol) {
        return err;
    }

    let action = args.get("action").and_then(|v| v.as_str()).map(|s| s.to_string());
    let progress = args.get("progress").and_then(|v| v.as_i64());

    if action.is_none() && progress.is_none() {
        return json!({"success": false, "error": "action 또는 progress 중 최소 하나는 지정해야 합니다."});
    }
    if let Some(a) = &action {
        if !["on", "off"].contains(&a.as_str()) {
            return json!({"success": false, "error": format!("'{a}'은(는) 잘못된 동작입니다. 가능한 동작: on, off")});
        }
    }
    if let Some(p) = progress {
        if !(0..=100).contains(&p) {
            return json!({"success": false, "error": format!("진행률은 0~100 사이여야 합니다 (받은 값: {p})")});
        }
    }

    let mut payload = json!({});
    if let Some(a) = &action {
        payload["action"] = json!(a);
    }
    if let Some(p) = progress {
        payload["progress"] = json!(p);
    }

    if let Err(e) =
        mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, "hos/cmd/dryer", &payload).await
    {
        return json!({"success": false, "error": format!("MQTT 발행 실패: {e}")});
    }

    // 낙관적 반영. 곧 hos/state/dryer가 올라와 실제 값으로 덮어쓴다.
    {
        let mut st = mqtt_state.dryer_state.lock().await;
        if let Some(a) = &action {
            st.power = a.clone();
        }
        if let Some(p) = progress {
            st.progress = Some(p);
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(a) = &action {
        parts.push(format!("전원={a}"));
    }
    if let Some(p) = progress {
        parts.push(format!("진행률={p}%"));
    }
    json!({
        "success": true,
        "message": format!("{}의 상태를 갱신했습니다 ({}).", device.name, parts.join(", ")),
        "action": action,
        "progress": progress
    })
}

pub async fn control_induction(
    args: &Value,
    cfg: &Config,
    devices: &DeviceStore,
    mqtt_state: &mqtt::MqttState,
    allow_remote_on: bool,
) -> Value {
    let data = devices.load();
    let device = match DeviceStore::find_standalone_device(&data, "induction") {
        Some(d) => d.clone(),
        None => {
            return json!({"success": false, "error": "인덕션이 등록되어 있지 않습니다."});
        }
    };
    if let Some(err) = protocol_gate(&device.name, &device.protocol) {
        return err;
    }

    let action = args.get("action").and_then(|v| v.as_str()).map(|s| s.to_string());
    let level = args.get("level").and_then(|v| v.as_i64());
    let burner = args.get("burner").and_then(|v| v.as_i64());

    if let Some(b) = burner {
        if !(1..=3).contains(&b) {
            return json!({"success": false, "error": format!("화구 번호는 1~3 사이여야 합니다 (받은 값: {b})")});
        }
    }
    if action.is_none() && level.is_none() {
        return json!({"success": false, "error": "action 또는 level 중 최소 하나는 지정해야 합니다."});
    }
    if let Some(a) = &action {
        if !["on", "off"].contains(&a.as_str()) {
            return json!({"success": false, "error": format!("'{a}'은(는) 잘못된 동작입니다. 가능한 동작: on, off")});
        }
        if a == "on" && !allow_remote_on {
            return json!({
                "success": false,
                "error": "안전을 위해 인덕션은 원격으로 켤 수 없습니다. 끄는 것은 가능합니다."
            });
        }
    }
    if let Some(l) = level {
        if !(1..=5).contains(&l) {
            return json!({"success": false, "error": format!("화력 단계는 1~5 사이여야 합니다 (받은 값: {l})")});
        }
        // 화력만 올리는 것도 결국 불을 키우는 조작이라 켜기와 같은 제한을 건다.
        if !allow_remote_on {
            // 대상 화구(생략 시 아무 화구나)가 이미 켜져 있어야 화력 조절을 허용한다.
            let st = mqtt_state.induction_state.lock().await;
            let currently_on = match burner {
                Some(b) => st.burners.iter().any(|x| x.index == b && x.action == "on"),
                None => st.burners.iter().any(|x| x.action == "on"),
            };
            drop(st);
            if !currently_on {
                return json!({
                    "success": false,
                    "error": "인덕션이 꺼져 있어 화력을 조절할 수 없습니다. 안전을 위해 원격으로 켤 수 없습니다."
                });
            }
        }
    }

    let mut payload = json!({});
    if let Some(b) = burner {
        payload["burner"] = json!(b);
    }
    if let Some(a) = &action {
        payload["action"] = json!(a);
    }
    if let Some(l) = level {
        payload["level"] = json!(l);
    }

    let topic = "hos/cmd/kitchen/induction";
    if let Err(e) = mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, topic, &payload).await {
        return json!({"success": false, "error": format!("MQTT 발행 실패: {e}")});
    }

    let target = match burner {
        Some(b) => format!("{}구", b),
        None => "전체".to_string(),
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(a) = &action {
        parts.push(format!("{}", if a == "on" { "켰습니다" } else { "껐습니다" }));
    }
    if let Some(l) = level {
        parts.push(format!("화력을 {l}단계로 맞췄습니다"));
    }
    json!({
        "success": true,
        "message": format!("{} {} {}", device.name, target, parts.join(", ")),
        "burner": burner,
        "action": action,
        "level": level
    })
}

pub async fn control_washer(args: &Value, cfg: &Config, devices: &DeviceStore, mqtt_state: &mqtt::MqttState) -> Value {
    let action = args.get("action").and_then(|v| v.as_str()).map(|s| s.to_string());
    let course = args.get("course").and_then(|v| v.as_str()).map(|s| s.to_string());
    let door = args.get("door").and_then(|v| v.as_str()).map(|s| s.to_string());
    let progress = args.get("progress").and_then(|v| v.as_i64());

    if action.is_none() && course.is_none() && door.is_none() && progress.is_none() {
        return json!({"success": false, "error": "action/course/door/progress 중 최소 하나는 지정해야 합니다."});
    }
    if let Some(a) = &action {
        if !["on", "off"].contains(&a.as_str()) {
            return json!({"success": false, "error": format!("'{a}'은(는) 잘못된 동작입니다. 가능한 동작: on, off")});
        }
    }
    let valid_courses = ["standard", "bedding", "power"];
    if let Some(c) = &course {
        if !valid_courses.contains(&c.as_str()) {
            return json!({"success": false, "error": format!("'{c}'은(는) 지원하지 않는 코스입니다. 지원 코스: {}", valid_courses.join(", "))});
        }
    }
    if let Some(d) = &door {
        if !["open", "closed"].contains(&d.as_str()) {
            return json!({"success": false, "error": format!("'{d}'은(는) 잘못된 도어 상태입니다. 가능한 값: open, closed")});
        }
    }
    if let Some(p) = progress {
        if !(0..=100).contains(&p) {
            return json!({"success": false, "error": "progress는 0~100 사이의 정수여야 합니다."});
        }
    }

    let data = devices.load();
    let washer = match DeviceStore::find_standalone_device(&data, WASHER_DEVICE_ID) {
        Some(d) => d.clone(),
        None => return json!({"success": false, "error": "세탁기 기기가 등록되어 있지 않습니다."}),
    };

    if let Some(err) = protocol_gate(&washer.name, &washer.protocol) {
        return err;
    }

    // 명령을 먼저 낙관적으로 반영해 UI 반응을 빠르게 한다.
    // 실제 세탁기 노드가 붙어 있으면 곧이어 hos/state/washer가 올라와 진짜 값으로 덮어쓴다.
    // 화면에서 바로 확인할 수 있게 한다. (실제 세탁기가 붙으면 hos/state/washer 로
    // 받은 값이 이 상태를 덮어쓰도록 확장하면 된다 - 지금은 그 리스너가 없다.)
    {
        let mut state = mqtt_state.washer_state.lock().await;
        if let Some(a) = &action {
            state.power = a.clone();
        }
        if let Some(c) = &course {
            state.course = Some(c.clone());
        }
        if let Some(d) = &door {
            state.door = Some(d.clone());
        }
        if let Some(p) = progress {
            state.progress = Some(p);
        }
    }

    // 실제 기기가 붙었을 때를 대비해 MQTT로도 발행한다 (실패해도 위 상태 갱신 자체는 이미 반영됨).
    let mut payload = json!({});
    if let Some(a) = &action {
        payload["action"] = json!(a);
    }
    if let Some(c) = &course {
        payload["course"] = json!(c);
    }
    if let Some(d) = &door {
        payload["door"] = json!(d);
    }
    if let Some(p) = progress {
        payload["progress"] = json!(p);
    }
    let _ = mqtt::publish(&cfg.mqtt_broker_host, cfg.mqtt_broker_port, cfg.mqtt_mock_mode, "hos/cmd/washer", &payload).await;

    let state = mqtt_state.washer_state.lock().await.clone();
    let course_desc = state.course.clone().unwrap_or_else(|| "미설정".to_string());
    let door_desc = state.door.clone().unwrap_or_else(|| "미설정".to_string());
    let progress_desc = state.progress.map(|p| format!("{p}%")).unwrap_or_else(|| "미설정".to_string());

    json!({
        "success": true,
        "power": state.power,
        "course": state.course,
        "door": state.door,
        "progress": state.progress,
        "message": format!(
            "{}의 상태를 갱신했습니다 (전원={}, 코스={}, 도어={}, 진행률={}).",
            washer.name, state.power, course_desc, door_desc, progress_desc
        ),
    })
}

#[cfg(test)]
mod proactive_tool_guard_tests {
    use super::*;

    /// 능동 제안에 넘기는 도구 목록에 MCP가 섞이면, 모델이 제안 대신
    /// 파일 조회 같은 걸 들고 온다. 제어 도구만이어야 한다.
    #[test]
    fn control_schemas_contain_no_mcp_tools() {
        let devices = DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        let names: Vec<String> = build_control_tool_schemas(&devices, true)
            .iter()
            .map(|s| s["function"]["name"].as_str().unwrap_or_default().to_string())
            .collect();
        assert!(!names.is_empty());
        assert!(names.iter().all(|n| !n.starts_with("mcp__")), "got {names:?}");
    }

    /// 화이트리스트와 실제 스키마 목록이 갈라지면 수락이 조용히 거부된다.
    #[test]
    fn whitelist_matches_control_schemas() {
        let devices = DeviceStore::new(
            std::env::temp_dir().join(format!("hos-dev-{}.json", uuid::Uuid::new_v4())),
        );
        for s in build_control_tool_schemas(&devices, true) {
            let name = s["function"]["name"].as_str().unwrap_or_default().to_string();
            assert!(CONTROL_TOOL_NAMES.contains(&name.as_str()), "{name} not whitelisted");
        }
        assert_eq!(CONTROL_TOOL_NAMES.len(), build_control_tool_schemas(&devices, true).len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::DeviceStore;
    use crate::mqtt::MqttState;

    fn mock_config() -> Config {
        Config {
            lm_studio_base_url: "http://localhost:1234/v1".into(),
            lm_studio_api_key: "test".into(),
            lm_studio_model: "test-model".into(),
            mqtt_broker_host: "127.0.0.1".into(),
            mqtt_broker_port: 1883,
            mqtt_mock_mode: true,
            devices_file: std::env::temp_dir()
                .join(format!("hos_test_tools_devices_{}.json", uuid::Uuid::new_v4()))
                .to_string_lossy()
                .to_string(),
            whisper_model_path: String::new(),
            piper_model_path: String::new(),
            piper_binary_path: String::new(),
            bind_addr: "127.0.0.1".into(),
            bind_port: 0,
        }
    }

    /// 조명은 기본 기기 구성에서 빠져 있다(천장등을 빔프로젝터로 만들 예정이라
    /// 실제 LED가 없다). 그래도 control_light 자체는 살아 있어야 하므로,
    /// 기본 구성에 기대지 않고 조명을 직접 등록해서 확인한다.
    // ===== 집 컴퓨터 명령 (os_control) =====

    // ===== 일정 =====

    fn tmp_events() -> std::sync::Arc<crate::proactive::EventStore> {
        crate::proactive::EventStore::load(
            std::env::temp_dir().join(format!("hos-ev-{}.json", uuid::Uuid::new_v4())),
        )
    }

    #[test]
    fn add_event_remembers_what_the_user_said() {
        let ev = tmp_events();
        let r = add_event(
            &json!({"title": "어머님 방문", "date": "2026-11-12", "time": "14:00", "note": "청소 필요"}),
            &ev,
        );
        assert_eq!(r["success"], true, "{r}");
        let list = ev.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "어머님 방문");
        assert_eq!(list[0].time.as_deref(), Some("14:00"));
    }

    /// 모델이 '내일' 같은 말을 날짜 칸에 그대로 넣는 일이 실제로 있다.
    /// 그대로 저장하면 상황 감지가 영영 매칭되지 않으므로 거부하고, 왜 틀렸는지 돌려준다.
    #[test]
    fn add_event_rejects_relative_dates() {
        let ev = tmp_events();
        for bad in ["내일", "tomorrow", "2026-11-5", "11/12", ""] {
            let r = add_event(&json!({"title": "x", "date": bad}), &ev);
            assert_eq!(r["success"], false, "'{bad}' 가 통과함: {r}");
            assert!(r["error"].as_str().unwrap_or_default().contains("YYYY-MM-DD"), "{r}");
        }
        assert!(ev.list().is_empty(), "거부된 일정이 저장되면 안 된다");
    }

    #[test]
    fn add_event_rejects_bad_time_and_empty_title() {
        let ev = tmp_events();
        let r = add_event(&json!({"title": "x", "date": "2026-11-12", "time": "9시"}), &ev);
        assert_eq!(r["success"], false, "{r}");
        let r = add_event(&json!({"title": "  ", "date": "2026-11-12"}), &ev);
        assert_eq!(r["success"], false, "{r}");
        assert!(ev.list().is_empty());
    }

    /// 시각은 선택이다. "내일 어머님 오셔"처럼 시각을 말하지 않는 경우가 더 흔하다.
    #[test]
    fn add_event_accepts_a_date_without_a_time() {
        let ev = tmp_events();
        let r = add_event(&json!({"title": "어머님 방문", "date": "2026-11-12"}), &ev);
        assert_eq!(r["success"], true, "{r}");
        assert!(ev.list()[0].time.is_none());
    }

    #[test]
    fn list_events_reports_today_so_the_model_can_compare() {
        let ev = tmp_events();
        add_event(&json!({"title": "a", "date": "2026-11-12"}), &ev);
        let r = list_events(&ev);
        assert_eq!(r["count"], 1);
        // 오늘 날짜가 같이 가야 모델이 "내일인지" 판단할 수 있다.
        assert!(crate::proactive::is_valid_date(r["today"].as_str().unwrap_or_default()), "{r}");
    }

    /// system.rs의 키 이름이 바뀌면 이 도구는 조용히 null만 돌려주고,
    /// 모델은 "정보 없음"이라고 답한다(실제로 그랬다). 키가 맞는지 고정한다.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn system_status_reports_real_numbers() {
        let cfg = mock_config();
        let settings = crate::settings::SettingsStore::bootstrap(
            std::env::temp_dir().join(format!("hos-set-{}.json", uuid::Uuid::new_v4())),
            crate::settings::Settings::from_config(&cfg),
        );
        let r = system_status(&cfg, &settings).await;
        assert_eq!(r["success"], true);
        for key in ["cpu_percent", "mem_used_gb", "mem_total_gb", "uptime"] {
            assert!(!r[key].is_null(), "{key}가 비어 있다 — system.rs 키 이름이 어긋났다: {r}");
        }
    }

    /// 부스의 핫스팟으로 들어온 관람객이 젯슨에 명령을 내릴 수 있으면 안 된다.
    /// 조회 명령조차 허용하지 않는다.
    #[tokio::test]
    async fn run_command_is_refused_without_master() {
        let pending = crate::os_control::PendingCommands::default();
        let r = run_command(
            &json!({"argv": ["df", "-h"], "purpose": "디스크 확인"}),
            false,
            &pending,
        )
        .await;
        assert_eq!(r["success"], false);
        assert!(r["error"].as_str().unwrap_or_default().contains("마스터"), "{r}");
    }

    /// 조회 명령은 수락 없이 바로 돈다.
    #[tokio::test]
    async fn read_only_command_runs_immediately() {
        let pending = crate::os_control::PendingCommands::default();
        // echo는 허용 목록에 없다(조회 도구가 아니다). 실제 조회 명령으로 확인한다.
        let r = run_command(&json!({"argv": ["uptime"], "purpose": "가동 시간 확인"}), true, &pending).await;
        assert_eq!(r["success"], true, "{r}");
        assert!(!r["stdout"].as_str().unwrap_or_default().is_empty(), "{r}");
        assert!(pending.get().await.is_none(), "조회는 수락 대기에 쌓이면 안 된다");
    }

    /// 변경 명령은 **실행되지 않고** 수락 대기열에 들어가야 한다.
    /// 이게 깨지면 에이전트가 사용자 몰래 시스템을 바꾼다.
    #[tokio::test]
    async fn mutating_command_is_queued_not_executed() {
        let pending = crate::os_control::PendingCommands::default();
        let marker = std::env::temp_dir().join(format!("hos-should-not-exist-{}", uuid::Uuid::new_v4()));
        let r = run_command(
            &json!({"argv": ["touch", marker.to_string_lossy()], "purpose": "테스트"}),
            true,
            &pending,
        )
        .await;
        assert_eq!(r["success"], false, "{r}");
        assert_eq!(r["needs_approval"], true, "{r}");
        assert!(!marker.exists(), "수락 전에 실행되었다");
        assert!(pending.get().await.is_some(), "수락 대기열에 들어가야 한다");
    }

    /// 비밀 파일은 마스터라도 못 읽는다(읽는 순간 LLM 컨텍스트로 들어간다).
    #[tokio::test]
    async fn secrets_are_refused_even_for_master() {
        let pending = crate::os_control::PendingCommands::default();
        let r = run_command(
            &json!({"argv": ["cat", "/home/kimtaehun/hos_core/settings.json"], "purpose": "설정 확인"}),
            true,
            &pending,
        )
        .await;
        assert_eq!(r["success"], false, "{r}");
        assert!(r.get("needs_approval").is_none(), "거부는 수락으로 넘기면 안 된다: {r}");
        assert!(pending.get().await.is_none());
    }

    #[tokio::test]
    async fn control_light_on_esp32_room_succeeds() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices
            .add_device("livingroom", "light", "light", "거실 조명", "esp32")
            .expect("조명 등록");
        let result = control_light(&json!({"room": "livingroom", "action": "on"}), &cfg, &devices).await;
        assert_eq!(result["success"], true, "{result}");
    }

    /// 조명 기기가 없는 방에 조명 명령이 오면 조용히 성공하면 안 된다.
    #[tokio::test]
    async fn control_light_in_a_room_without_a_light_fails() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let result = control_light(&json!({"room": "livingroom", "action": "on"}), &cfg, &devices).await;
        assert_eq!(result["success"], false, "{result}");
    }

    #[tokio::test]
    async fn control_light_unknown_room_fails() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let result = control_light(&json!({"room": "nope", "action": "on"}), &cfg, &devices).await;
        assert_eq!(result["success"], false);
    }

    /// 거실에는 거실등과 복도등이 같이 있다. light 를 비우면 둘 다 움직여야 한다.
    #[tokio::test]
    async fn control_light_without_light_arg_moves_every_light_in_the_room() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_device("livingroom", "livingroom_light", "light", "거실 조명", "pico").expect("거실등");
        devices.add_device("livingroom", "corridor_light", "light", "복도 조명", "pico").expect("복도등");

        let r = control_light(&json!({"room": "livingroom", "action": "on"}), &cfg, &devices).await;
        assert_eq!(r["success"], true, "{r}");
        assert_eq!(r["topic"], "hos/cmd/livingroom/light", "방 전체는 방 토픽으로 나가야 한다: {r}");
        let ids = r["lights"].as_array().expect("lights 배열").len();
        assert_eq!(ids, 2, "거실의 등 두 개가 다 들어가야 한다: {r}");
    }

    /// 복도등만 꺼달라고 하면 거실등은 건드리지 않는다.
    #[tokio::test]
    async fn control_light_with_light_arg_moves_only_that_light() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_device("livingroom", "livingroom_light", "light", "거실 조명", "pico").expect("거실등");
        devices.add_device("livingroom", "corridor_light", "light", "복도 조명", "pico").expect("복도등");

        let r = control_light(
            &json!({"room": "livingroom", "light": "corridor_light", "action": "off"}),
            &cfg,
            &devices,
        )
        .await;
        assert_eq!(r["success"], true, "{r}");
        assert_eq!(r["topic"], "hos/cmd/livingroom/light/corridor_light", "{r}");
        assert_eq!(r["lights"][0], "corridor_light", "{r}");
    }

    /// 없는 등 id 를 조용히 방 전체로 바꾸면, 엉뚱한 등이 켜지는데 말은 맞게 들린다.
    #[tokio::test]
    async fn control_light_with_unknown_light_id_fails() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_device("livingroom", "livingroom_light", "light", "거실 조명", "pico").expect("거실등");

        let r = control_light(
            &json!({"room": "livingroom", "light": "nope_light", "action": "on"}),
            &cfg,
            &devices,
        )
        .await;
        assert_eq!(r["success"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("livingroom_light"), "있는 등을 알려줘야 한다: {r}");
    }

    /// 릴레이 조명은 밝기가 없다. 성공으로 받아 주면 "밝기 30%로 했습니다"가 된다.
    #[tokio::test]
    async fn control_light_rejects_brightness_and_dim() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_device("livingroom", "livingroom_light", "light", "거실 조명", "pico").expect("거실등");

        let dim = control_light(&json!({"room": "livingroom", "action": "dim"}), &cfg, &devices).await;
        assert_eq!(dim["success"], false, "{dim}");

        let b = control_light(
            &json!({"room": "livingroom", "action": "on", "brightness": 30}),
            &cfg,
            &devices,
        )
        .await;
        assert_eq!(b["success"], false, "{b}");

        let c = control_light(
            &json!({"room": "livingroom", "action": "on", "color": "red"}),
            &cfg,
            &devices,
        )
        .await;
        assert_eq!(c["success"], false, "{c}");
    }

    /// pico 로 등록한 조명도 esp32 처럼 그냥 동작해야 한다(둘 다 MQTT 다).
    #[tokio::test]
    async fn control_light_on_pico_protocol_succeeds() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_device("kitchen", "kitchen_light", "light", "부엌 조명", "pico").expect("부엌등");
        let r = control_light(&json!({"room": "kitchen", "action": "on"}), &cfg, &devices).await;
        assert_eq!(r["success"], true, "{r}");
    }

    #[tokio::test]
    async fn control_aircon_both_fans_and_single_fan() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());

        let both = control_aircon(&json!({"action": "on"}), &cfg, &devices).await;
        assert_eq!(both["success"], true);
        assert_eq!(both["fan"], "both");

        let upper_only = control_aircon(&json!({"action": "off", "fan": "upper"}), &cfg, &devices).await;
        assert_eq!(upper_only["success"], true);
        assert_eq!(upper_only["fan"], "upper");
    }

    #[tokio::test]
    async fn control_washer_updates_each_state_independently() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();

        let r1 = control_washer(&json!({"action": "on"}), &cfg, &devices, &mqtt_state).await;
        assert_eq!(r1["success"], true);
        assert_eq!(r1["power"], "on");

        let r2 = control_washer(&json!({"course": "bedding"}), &cfg, &devices, &mqtt_state).await;
        assert_eq!(r2["success"], true);
        assert_eq!(r2["course"], "bedding");
        assert_eq!(r2["power"], "on", "코스만 바꿔도 이전 전원 상태는 유지되어야 함");

        let r3 = control_washer(&json!({"door": "open"}), &cfg, &devices, &mqtt_state).await;
        assert_eq!(r3["door"], "open");

        let r4 = control_washer(&json!({"progress": 42}), &cfg, &devices, &mqtt_state).await;
        assert_eq!(r4["progress"], 42);
        assert_eq!(r4["course"], "bedding", "진행률만 바꿔도 이전 코스는 유지되어야 함");
    }

    #[tokio::test]
    async fn control_washer_rejects_invalid_progress() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();
        let result = control_washer(&json!({"progress": 150}), &cfg, &devices, &mqtt_state).await;
        assert_eq!(result["success"], false);
    }

    #[tokio::test]
    async fn matter_and_smartthings_devices_return_not_supported_yet() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.remove_standalone_device("aircon").ok();
        devices
            .add_standalone_device("aircon", "aircon", "거실 스탠드 에어컨", "smartthings")
            .expect("smartthings로 재등록 가능해야 함");

        let result = control_aircon(&json!({"action": "on"}), &cfg, &devices).await;
        assert_eq!(result["success"], false);
        assert!(result["error"].as_str().unwrap().contains("smartthings"));
    }

    /// 거실 TV 는 UNO R4 WiFi + TFT 다. protocol 이 "esp32" 로 적혀 있던 동안
    /// 그 값을 읽은 인쇄물에 "ESP32"가 찍혔다 — 쓰이지 않는 딱지가 아니라
    /// 주장이 되는 딱지다. 이름을 바꿔도 **제어는 그대로 되어야** 한다.
    #[tokio::test]
    async fn uno_r4_is_a_real_protocol_that_still_controls() {
        assert!(crate::devices::VALID_PROTOCOLS.contains(&"uno_r4"));
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        std::fs::write(
            &cfg.devices_file,
            serde_json::to_vec_pretty(&json!({
                "rooms": [{"id": "livingroom", "name": "거실", "devices": [
                    {"id": "livingroom_tv", "type": "tv", "name": "거실 TV",
                     "protocol": "uno_r4", "room": "livingroom", "node": "tv"}
                ]}],
                "standalone_devices": []
            }))
            .unwrap(),
        )
        .unwrap();

        let r = control_tv(&json!({"room": "livingroom", "action": "on"}), &cfg, &devices).await;
        assert_eq!(r["success"], true, "{r}");
        // 지원 준비 중으로 막히면 안 된다.
        let r = control_tv(
            &json!({"room": "livingroom", "action": "text", "title": "내일", "lines": ["09:00 발표"]}),
            &cfg,
            &devices,
        )
        .await;
        assert_eq!(r["success"], true, "{r}");
    }

    // ===== 공용 가전 (control_appliance) =====

    #[tokio::test]
    async fn control_appliance_turns_a_registered_appliance_on() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_standalone_device("heater", "appliance", "히터", "pico").expect("히터 등록");

        let r = control_appliance(&json!({"device": "heater", "action": "on"}), &cfg, &devices).await;
        assert_eq!(r["success"], true, "{r}");
        assert_eq!(r["topic"], "hos/cmd/appliance/heater", "{r}");
        assert_eq!(r["message"], "히터를 켰습니다.", "{r}");
    }

    /// 없는 기기를 조용히 성공시키면 "켰습니다"가 거짓말이 된다.
    #[tokio::test]
    async fn control_appliance_rejects_an_unknown_device() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_standalone_device("heater", "appliance", "히터", "pico").expect("히터 등록");

        let r = control_appliance(&json!({"device": "jacuzzi", "action": "on"}), &cfg, &devices).await;
        assert_eq!(r["success"], false, "{r}");
        // 무엇을 쓸 수 있는지 함께 돌려줘야 모델이 다음 턴에 고쳐 부른다.
        assert!(r["error"].as_str().unwrap().contains("heater"), "{r}");
    }

    /// 에어컨·인덕션은 전용 도구가 있다. 공용 도구로 집으면 전용 도구의 검사
    /// (인덕션 원격 켜기 차단 등)를 건너뛰게 되므로 막아야 한다.
    #[tokio::test]
    async fn control_appliance_refuses_devices_that_have_their_own_tool() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        for id in ["aircon", "induction", "washer", "dryer"] {
            let r = control_appliance(&json!({"device": id, "action": "on"}), &cfg, &devices).await;
            assert_eq!(r["success"], false, "{id} 가 공용 도구로 통과함: {r}");
        }
    }

    #[tokio::test]
    async fn control_appliance_rejects_a_bad_action() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        devices.add_standalone_device("heater", "appliance", "히터", "pico").expect("히터 등록");

        for bad in [json!({"device": "heater"}), json!({"device": "heater", "action": "dim"})] {
            let r = control_appliance(&bad, &cfg, &devices).await;
            assert_eq!(r["success"], false, "{bad} 가 통과함: {r}");
        }
    }

    /// 보드가 빠져 있으면 **발행하지 않는다.** MQTT 발행은 듣는 사람이 없어도
    /// 성공하므로, 막지 않으면 도구가 "켰습니다"를 돌려준다.
    #[tokio::test]
    async fn offline_board_blocks_an_appliance() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        std::fs::write(
            &cfg.devices_file,
            serde_json::to_vec_pretty(&json!({
                "rooms": [],
                "standalone_devices": [
                    {"id": "heater", "type": "appliance", "name": "히터",
                     "protocol": "pico", "room": "livingroom", "node": "picoB"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let mqtt_state = MqttState::default();
        // 소식을 하나도 못 받은 상태에서는 막지 않는다(프로그램이 막 켜진 순간).
        assert!(
            offline_node_error("control_appliance", &json!({"device": "heater"}), &devices, &mqtt_state)
                .await
                .is_none()
        );

        mqtt_state.node_availability.lock().await.insert("picoB".into(), false);
        let err = offline_node_error("control_appliance", &json!({"device": "heater"}), &devices, &mqtt_state)
            .await
            .expect("보드가 죽었으면 막아야 함");
        assert_eq!(err["success"], false, "{err}");
        assert!(err["error"].as_str().unwrap().contains("히터"), "{err}");

        mqtt_state.node_availability.lock().await.insert("picoB".into(), true);
        assert!(
            offline_node_error("control_appliance", &json!({"device": "heater"}), &devices, &mqtt_state)
                .await
                .is_none()
        );
    }

    /// 난방 기기가 등록되어 있으면 에어컨 설명이 **그 기기를 가리켜야** 한다.
    /// 예전 설명("이 집에 난방 기기는 없다")이 남아 있으면, 켤 수 있는 히터를
    /// 두고도 "난방 기기가 없습니다"라고 답한다.
    #[test]
    fn aircon_schema_points_at_the_heater_once_one_is_registered() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());

        // 난방 기기가 없을 때.
        std::fs::write(
            &cfg.devices_file,
            serde_json::to_vec_pretty(&json!({"rooms": [], "standalone_devices": []})).unwrap(),
        )
        .unwrap();
        let text = build_control_aircon_schema(&devices).to_string();
        assert!(text.contains("난방 기기는 없다"), "{text}");

        // 히터를 등록하면 설명이 바뀐다.
        std::fs::write(
            &cfg.devices_file,
            serde_json::to_vec_pretty(&json!({
                "rooms": [],
                "standalone_devices": [
                    {"id": "heater", "type": "appliance", "name": "히터", "protocol": "pico",
                     "hint": "집을 따뜻하게 하는 난방 기기입니다."}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let text = build_control_aircon_schema(&devices).to_string();
        assert!(!text.contains("난방 기기는 없다"), "{text}");
        assert!(text.contains("히터"), "{text}");
        assert_eq!(heating_appliances(&devices), vec!["히터(heater)".to_string()]);
    }

    /// 가전 목록이 도구 설명에 **한글 이름과 id 로 나란히** 들어가야 한다.
    /// 둘 중 하나만 있으면 모델이 '히터 켜줘'를 heater 로 잇지 못한다.
    #[test]
    fn appliance_schema_lists_names_ids_and_hints() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        std::fs::write(
            &cfg.devices_file,
            serde_json::to_vec_pretty(&json!({
                "rooms": [{"id": "kitchen", "name": "부엌", "devices": []}],
                "standalone_devices": [
                    {"id": "gas_valve", "type": "appliance", "name": "가스차단기", "protocol": "pico",
                     "room": "kitchen", "hint": "on 이 잠그는 쪽입니다."}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let text = build_control_appliance_schema(&devices).to_string();
        assert!(text.contains("gas_valve"), "{text}");
        assert!(text.contains("가스차단기"), "{text}");
        assert!(text.contains("부엌"), "{text}");
        assert!(text.contains("잠그는"), "{text}");
    }

    /// 안전 정책의 핵심: 원격으로 켜는 것은 기본적으로 막혀야 한다.
    #[tokio::test]
    async fn induction_cannot_be_turned_on_remotely_by_default() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();

        let r = control_induction(&json!({"action": "on"}), &cfg, &devices, &mqtt_state, false).await;
        assert_eq!(r["success"], false, "기본 설정에서는 원격으로 켜지면 안 된다");
        assert!(r["error"].as_str().unwrap().contains("켤 수 없습니다"));
    }

    /// 끄는 것은 언제나 가능해야 한다 (가스 끄는 걸 깜빡했을 때가 진짜 쓸모다).
    #[tokio::test]
    async fn induction_can_always_be_turned_off() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();

        let r = control_induction(&json!({"action": "off"}), &cfg, &devices, &mqtt_state, false).await;
        assert_eq!(r["success"], true, "끄기는 항상 허용되어야 한다");
    }

    /// 설정을 켜면 원격으로 켜는 것도 허용된다.
    #[tokio::test]
    async fn induction_can_be_turned_on_when_setting_allows_it() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();

        let r = control_induction(&json!({"action": "on", "level": 3}), &cfg, &devices, &mqtt_state, true).await;
        assert_eq!(r["success"], true);
        assert_eq!(r["level"], 3);
    }

    /// 꺼져 있는 상태에서 화력만 올리는 것도 "켜는 것"과 같으므로 막혀야 한다.
    #[tokio::test]
    async fn induction_level_change_is_blocked_while_off() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();

        let r = control_induction(&json!({"level": 5}), &cfg, &devices, &mqtt_state, false).await;
        assert_eq!(r["success"], false, "꺼진 상태에서 화력 조절로 우회할 수 없어야 한다");
    }

    #[tokio::test]
    async fn induction_rejects_out_of_range_level() {
        let cfg = mock_config();
        let devices = DeviceStore::new(cfg.devices_file.clone());
        let mqtt_state = MqttState::default();

        let r = control_induction(&json!({"action": "on", "level": 9}), &cfg, &devices, &mqtt_state, true).await;
        assert_eq!(r["success"], false);
        assert!(r["error"].as_str().unwrap().contains("1~5"));
    }
}

#[cfg(test)]
mod speech_vocabulary_tests {
    use super::*;

    fn store(json: &str) -> DeviceStore {
        let path = std::env::temp_dir().join(format!("hos-vocab-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, json).unwrap();
        DeviceStore::new(path)
    }

    /// 제일 자주 틀리는 낱말이 들어 있어야 한다. 이게 빠지면 '세특기'가 돌아온다.
    #[test]
    fn hard_words_are_handed_to_whisper() {
        let d = store(r#"{
          "rooms": [{"id":"laundry","name":"세탁실","devices":[
            {"id":"laundry_light","type":"light","name":"세탁실 조명","protocol":"pico","room":"laundry"}]}],
          "standalone_devices": [
            {"id":"washer","type":"washer","name":"세탁기","protocol":"pico","room":"laundry"},
            {"id":"dryer","type":"dryer","name":"건조기","protocol":"pico","room":"laundry"},
            {"id":"rangehood","type":"appliance","name":"레인지후드","protocol":"pico","room":"kitchen"}]
        }"#);
        let v = speech_vocabulary(&d);
        for w in ["세탁기", "건조기", "레인지후드", "세탁실", "조명"] {
            assert!(v.contains(w), "'{w}' 가 빠졌다: {v}");
        }
    }

    /// 같은 낱말이 되풀이되면 프롬프트 자리를 낭비한다. '조명'은 한 번만.
    #[test]
    fn repeated_words_appear_once() {
        let d = store(r#"{
          "rooms": [
            {"id":"a","name":"방1","devices":[{"id":"a1","type":"light","name":"방1 조명","protocol":"pico","room":"a"}]},
            {"id":"b","name":"방2","devices":[{"id":"b1","type":"light","name":"방2 조명","protocol":"pico","room":"b"}]}],
          "standalone_devices": []
        }"#);
        let v = speech_vocabulary(&d);
        assert_eq!(v.matches("조명").count(), 1, "{v}");
    }

    /// 등록부가 비어 있으면 빈 글자를 돌려준다 — 그때는 프롬프트를 걸지 않는다.
    ///
    /// 파일이 **없는** 경우로는 이걸 확인할 수 없다. `DeviceStore::load()` 는
    /// 파일이 없으면 기본 방 3개를 만들어 돌려주기 때문이다. 비어 있는 등록부를
    /// 보려면 빈 등록부를 실제로 써 둬야 한다.
    #[test]
    fn empty_registry_gives_no_hint() {
        let d = store(r#"{"rooms": [], "standalone_devices": []}"#);
        assert!(speech_vocabulary(&d).is_empty());
    }

    /// 파일이 없을 때는 기본 방 이름이라도 건넨다 — 빈 프롬프트보다 낫다.
    #[test]
    fn missing_file_still_gives_the_default_rooms() {
        let d = DeviceStore::new(
            std::env::temp_dir().join(format!("hos-vocab-none-{}.json", uuid::Uuid::new_v4())),
        );
        assert!(!speech_vocabulary(&d).is_empty());
    }
}

#[cfg(test)]
mod stt_hint_tests {
    use super::*;

    fn store(json: &str) -> DeviceStore {
        let path = std::env::temp_dir().join(format!("hos-hint-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, json).unwrap();
        DeviceStore::new(path)
    }

    const ONE: &str = r#"{"rooms":[],"standalone_devices":[
        {"id":"humidifier","type":"appliance","name":"가습기","protocol":"pico","room":"kitchen"}]}"#;

    /// 호출어 자리에는 **기기 이름이 섞이면 안 된다.** 그게 호출어를 밀어낸다.
    #[test]
    fn wake_hint_has_only_the_name() {
        let h = wake_hint("루미");
        assert!(h.contains("루미"), "{h}");
        assert!(!h.contains("가습기"), "{h}");
    }

    /// 명령 자리에는 둘 다 있어야 한다 — "루미, 가습기 켜줘" 가 한 문장이다.
    #[test]
    fn command_hint_has_the_name_and_the_devices() {
        let h = command_hint("루미", &store(ONE));
        assert!(h.contains("루미"), "{h}");
        assert!(h.contains("가습기"), "{h}");
    }

    /// 이름이 비어 있으면 호출어 힌트는 빈 글자다 — 빈 프롬프트를 걸지 않게.
    #[test]
    fn no_name_gives_no_wake_hint() {
        assert!(wake_hint("").is_empty());
        assert!(wake_hint("   ").is_empty());
    }

    /// 이름이 비어도 명령 쪽은 기기 이름만으로 돌아간다.
    #[test]
    fn command_hint_survives_a_missing_name() {
        let h = command_hint("", &store(ONE));
        assert!(h.contains("가습기"), "{h}");
    }
}
