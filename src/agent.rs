//! HOS 에이전트 코어 (agent.py 대응)
//!
//! LM Studio(OpenAI 호환 API)에 연결해 사용자의 자연어 명령을 이해하고,
//! 필요한 도구(tool_calls)를 판단해 호출한다. 도구 실행 결과는 다시 LLM에
//! 전달되어, 모든 tool_calls가 처리될 때까지 루프를 반복한 뒤 최종 자연어
//! 응답을 생성한다.

use async_openai::{
    config::OpenAIConfig,
    types::chat::{
        ChatCompletionMessageToolCall, ChatCompletionMessageToolCalls,
        ChatCompletionRequestAssistantMessageArgs, ChatCompletionRequestMessage,
        ChatCompletionRequestSystemMessageArgs, ChatCompletionRequestToolMessageArgs,
        ChatCompletionRequestUserMessageArgs, ChatCompletionTool, ChatCompletionTools,
        CreateChatCompletionRequestArgs, FunctionObjectArgs,
    },
    Client,
};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::devices::DeviceStore;
use crate::settings::{Settings, SettingsStore};
use crate::tools;

// gpt-oss 계열 모델이 간혹 harmony 포맷의 내부 채널/도구 호출 문법을
// content로 그대로 흘려보내는 경우가 있다(예: "to=functions.control_light...").
// 이런 응답을 대화 기록에 남기면 모델이 자기 실수를 이어서 반복하므로 걸러낸다.
const LEAKED_FORMAT_MARKERS: [&str; 3] = ["to=functions.", "<|channel|>", "commentary"];

fn looks_like_leaked_format(text: &str) -> bool {
    !text.is_empty() && LEAKED_FORMAT_MARKERS.iter().any(|m| text.contains(m))
}

/// 시스템 프롬프트를 만든다. 앞부분(페르소나/규칙)은 settings.json에서 온 편집 가능한 값이고,
/// 뒷부분(방/기기 목록)은 devices.json에서 매번 새로 읽어 붙인다.
/// 웹 패널(기기 관리 탭)에서 방/기기를 바꾸면 다음 요청부터 바로 반영된다.
/// `mcp`가 None이면 MCP 관련 안내를 아예 넣지 않는다. 능동 제안은 기기 제어만
/// 다루므로, 대화형 경로용으로 쓴 "먼저 경로를 조회하라" 같은 지시를 물려받으면 안 된다.
/// 한 번의 사용자 입력에서 허용하는 도구 호출 왕복 횟수의 상한.
///
/// 이게 없으면 모델이 도구를 계속 부르는 한 루프가 끝나지 않는다. 특히
/// create_automation처럼 "실패하면 고쳐서 다시 부르라"고 유도하는 도구가 생기면
/// 무한 루프가 현실적인 위험이 된다(비용이 계속 나가고, 시연 중엔 패널이 멈춘다).
/// MCP 도구를 엮어 쓸 땐 서너 번은 정상이라 넉넉히 잡는다.
const MAX_TOOL_ROUNDS: usize = 8;

/// 같은 도구가 연달아 실패해도 되는 횟수 (기획서 §5.7: 최초 1회 + 재요청 2회).
const MAX_SAME_TOOL_FAILURES: usize = 3;

/// 계속 실패했을 때 사용자에게 돌려주는 안내. 기획서 §5.7의 "다시 말씀해 주세요".
/// 시스템 메시지를 뺀 대화 기록의 최대 길이.
///
/// 왜 필요한가:
///   기록을 자르는 코드가 아예 없어서 무한히 쌓였다. 전시장에서 관람객이 하루 종일
///   말을 걸면 매 요청마다 그 전부를 다시 보낸다 — 점점 느려지고, 비용이 불고,
///   결국 모델의 입력 한도에 걸려 멈춘다. 그 전에 이미 행동이 흔들린다
///   (점검 스크립트에서 같은 명령이 단독으로는 되고 긴 대화 뒤에는 실패했다).
///
///   도구 호출 한 턴이 어시스턴트 1 + 도구 N개를 만들므로, 10이면 최근 2~3턴이다.
///
/// 왜 이렇게 짧은가:
///   집에 말을 거는 일은 대화라기보다 명령에 가깝다. 필요한 기억은 '그럼 꺼줘'
///   정도의 바로 앞 맥락뿐이다. 반면 길게 들고 있으면 해롭다 — 전시장에서
///   관람객들이 같은 명령을 반복하면 똑같은 "켰습니다"가 기록에 쌓이고,
///   모델이 그 패턴을 그대로 이어 붙여 **도구를 부르지 않고 답만 한다**
///   (실제로 그랬다. 응답이 1초 만에 돌아왔고 기기는 그대로였다).
const MAX_HISTORY_MESSAGES: usize = 10;

/// 한 일이 없는데 한 것처럼 말하는가.
///
/// 왜 코드로 막나:
///   같은 명령을 여러 번 받으면 모델이 앞선 대화의 "켰습니다"를 그대로 이어 붙이고
///   도구는 부르지 않았다(응답이 1초 만에 돌아왔다 — 도구를 부르면 5초 넘게 걸린다).
///   기기는 그대로인데 화면에는 "켰습니다"가 뜬다. 전시에서 가장 나쁜 실패다.
///
///   프롬프트로 "반드시 호출하라"고 적어도 지켜지지 않았다. 지시를 더 세게 쓰는 대신
///   **결과를 검사한다** — 도구를 한 번도 안 불렀으면서 한 척하면 되돌려 보낸다.
/// 기기 이름과 그 기기를 움직이는 도구.
/// 답변이 어떤 기기를 두고 '이미 ~하다'고 말했는데 그 기기의 도구를 부르지 않았다면,
/// 확인하지 않고 단정한 것이다.
const DEVICE_WORDS: &[(&str, &str)] = &[
    ("에어컨", "control_aircon"),
    ("조명", "control_light"),
    ("불", "control_light"),
    ("세탁기", "control_washer"),
    ("건조기", "control_dryer"),
    ("인덕션", "control_induction"),
    ("커튼", "control_curtain"),
    // 공용 가전은 도구가 하나라서, 도구 이름만으로는 **어느 기기를 움직였는지**
    // 알 수 없다. '히터랑 가습기 켜줘'에 히터만 켜고 둘 다 켰다고 말하면
    // control_appliance 는 불린 것이라 그냥 통과한다. 그래서 기기 id 까지 붙인
    // 열쇠를 쓴다 (tool_key 참고).
    ("히터", "control_appliance:heater"),
    ("보일러", "control_appliance:boiler"),
    ("가습기", "control_appliance:humidifier"),
    ("제습기", "control_appliance:dehumidifier"),
    ("공기청정기", "control_appliance:airpurifier"),
    ("수족관", "control_appliance:aquarium"),
    ("레인지후드", "control_appliance:rangehood"),
    ("가스차단기", "control_appliance:gas_valve"),
    ("전자레인지", "control_appliance:microwave"),
    ("에어프라이기", "control_appliance:airfryer"),
    ("밥솥", "control_appliance:ricecooker"),
    ("화장대", "control_appliance:vanity"),
    ("샤워부스", "control_appliance:shower"),
];

/// 도구 호출을 **기기 단위**로 구분하는 열쇠.
///
/// 보통은 도구 이름 그대로다. control_appliance 만 예외로 기기 id 를 붙인다 —
/// 가전 열셋이 도구 하나를 같이 쓰기 때문에, 이름만 기록하면 그중 하나만 움직여도
/// 열셋 전부를 움직인 것으로 보인다.
fn tool_key(name: &str, args: &Value) -> String {
    if name == "control_appliance" {
        if let Some(id) = args.get("device").and_then(|v| v.as_str()) {
            return format!("{name}:{id}");
        }
    }
    name.to_string()
}

fn asked_to_act_but_did_nothing(user_text: &str, reply: &str, called: &[String]) -> bool {
    // '이미 켜져 있고' 같은 단정.
    //
    // 턴 단위로 "도구를 하나라도 불렀는가"만 보면 부족하다. 한 문장에 기기가 여럿일 때
    // 둘은 켜고 하나는 "이미 켜져 있다"며 건드리지 않는 일이 실제로 있었다 —
    // 그 기기만 움직이지 않는데 답변은 성공처럼 들린다. 그래서 **기기 단위**로 본다.
    let claims_state = reply.contains("이미")
        && ["켜져", "꺼져", "되어 있", "돼 있", "열려", "닫혀"].iter().any(|w| reply.contains(w));
    if claims_state {
        let unchecked = DEVICE_WORDS.iter().any(|(word, tool)| {
            reply.contains(word) && !called.iter().any(|c| c == tool)
        });
        // 기기를 콕 집지 않은 '이미 다 꺼져 있습니다'는, 아무 도구도 안 불렀을 때만 의심한다.
        if unchecked || called.is_empty() {
            return true;
        }
    }
    if !called.is_empty() {
        return false;
    }
    // 묻는 말이면 도구를 안 불러도 정상이다. "에어컨 켜져 있어?" 는 답만 하면 된다.
    let t = user_text.trim();
    if t.ends_with('?')
        || ["있어", "있나", "인가", "일까", "나요", "어때", "뭐야", "알려"]
            .iter()
            .any(|q| t.ends_with(q))
    {
        return false;
    }
    // 처음에는 답변에서 "켰습니다" 같은 말을 찾았는데, 그러면 "이미 다 켜져 있습니다"
    // 처럼 **거절하는 말**을 놓친다. 둘 다 결과는 같다 — 아무 일도 일어나지 않았다.
    // 그래서 답변이 아니라 **요청**을 본다.
    const VERBS: &[&str] = &["켜", "꺼", "돌려", "틀어", "가동", "작동", "멈춰", "정지"];
    const ASKS: &[&str] = &["줘", "주세요", "줄래", "해라", "하자", "라"];
    VERBS.iter().any(|v| t.contains(v)) && ASKS.iter().any(|a| t.contains(a))
}

/// 답변이 **부르지도 않은 도구의 기기**를 두고 '했다'고 말하는가.
///
/// 왜 따로 보나:
///   asked_to_act_but_did_nothing 은 "도구를 **하나도** 안 불렀는가"를 본다. 그래서
///   '에어컨이랑 세탁기 켜줘'에 에어컨만 켜고 "에어컨과 세탁기를 켰습니다"라고 답하는
///   **반쪽짜리**는 그냥 통과한다 — 움직인 기기가 하나라도 있으면 성공으로 보이기
///   때문이다. 세탁기 앞에 서 있는 사람에게는 바로 들통나는 거짓말이다.
///
/// 한 문장 안에서만 본다:
///   "에어컨을 껐습니다. 세탁기는 원래 꺼져 있었습니다." 를 글 전체로 보면
///   '껐'과 '세탁기'가 둘 다 있어서 애먼 답을 되돌려 보내게 된다.
fn claims_an_untouched_device<'a>(reply: &str, moved: &[String]) -> Option<(&'a str, &'a str)> {
    // **끝난 일**을 말하는 꼴만 본다. '켜져 있습니다'(상태)는 여기 해당하지 않는다 —
    // 그건 asked_to_act_but_did_nothing 이 '이미' 쪽에서 잡는다.
    const DONE: &[&str] =
        &["켰", "껐", "틀었", "돌렸", "멈췄", "열었", "닫았", "가동했", "시작했", "실행했"];
    // 못 한 것을 못 했다고 말하는 문장까지 잡으면 안 된다. 그건 정직한 답이다.
    const EXCUSED: &[&str] = &[
        "못 켰", "못 껐", "안 켰", "안 껐", "켜지 못", "끄지 못", "켤 수 없", "끌 수 없",
        "연결되어 있지", "연결돼 있지", "등록되어 있지", "등록돼 있지", "준비 중",
    ];

    for sentence in reply.split(['.', '!', '?', '\n']) {
        if EXCUSED.iter().any(|e| sentence.contains(e)) {
            continue;
        }
        if !DONE.iter().any(|d| sentence.contains(d)) {
            continue;
        }
        for (word, tool) in DEVICE_WORDS {
            if mentions_device(sentence, word) && !moved.iter().any(|c| c == tool) {
                return Some((word, tool));
            }
        }
    }
    None
}

/// '불' 은 흔한 글자다. '불가능' · '불편' 에 걸리면 멀쩡한 답을 되돌려 보내게 된다.
fn mentions_device(sentence: &str, word: &str) -> bool {
    if *word == *"불" {
        return ["불을", "불이", "불은", "불도", "불 켜", "불 꺼", "불 다", "불만 "]
            .iter()
            .any(|w| sentence.contains(w));
    }
    sentence.contains(word)
}

/// 위 상황에서 모델에게 덧붙이는 말. 사용자에게는 보이지 않는다.
///
/// 두 경우를 가른다. 도구를 **아예 안 부른** 것이면 지금 부르면 되고,
/// **불렀는데 실패한** 것이면 다시 불러도 또 실패한다 — 그때는 사실대로 말해야 한다.
/// 둘을 뭉뚱그려 "지금 부르세요"라고 하면, 막혀 있는 기기를 붙잡고 되풀이하게 된다.
fn half_done_nudge(word: &str, failure: Option<&str>) -> String {
    match failure {
        Some(why) => format!(
            "방금 답에서 {word}을(를) 움직였다고 했는데, 그 도구는 실패했습니다: {why}\n\
집에서는 아무 일도 일어나지 않았습니다. 실패를 성공처럼 말하지 마세요. 무엇이 안 됐는지 \
한 문장으로 사실대로 알려주고, 다른 기기로 할 수 있는 일이 있으면 그것은 하세요."
        ),
        None => format!(
            "방금 답에서 {word}을(를) 움직였다고 했는데, 그 기기의 도구를 부르지 않았습니다. \
집에서는 아무 일도 일어나지 않았습니다. 지금 그 도구를 부르고, 그 뒤에 무엇을 했는지 \
다시 말해주세요. 부르지 않을 거라면 {word} 이야기는 답에서 빼세요."
        ),
    }
}

/// 위 상황에서 모델에게 덧붙이는 말. 사용자에게는 보이지 않는다.
const DO_IT_NUDGE: &str = "이 요청은 기기를 움직이라는 말입니다. 반드시 도구를 \
호출하세요. '이미 켜져 있다'고 판단되더라도 그 판단은 틀릴 수 있고, 같은 명령을 \
다시 보내는 것은 해롭지 않습니다.";


/// 기록을 뒤에서부터 MAX_HISTORY_MESSAGES 만큼만 남긴다.
///
/// **사용자 메시지 경계에서만 자른다.** tool 메시지는 바로 앞의 tool_calls 어시스턴트
/// 메시지와 한 쌍이라, 그 사이를 끊으면 "tool_calls must be followed by tool messages"
/// 로 요청이 통째로 거부된다(예전에 이 오류로 에이전트가 먹통이 된 적 있다).
fn trim_history(messages: &mut Vec<ChatCompletionRequestMessage>) {
    if messages.len() <= 1 + MAX_HISTORY_MESSAGES {
        return;
    }
    let mut cut = messages.len() - MAX_HISTORY_MESSAGES;
    while cut < messages.len() && !matches!(messages[cut], ChatCompletionRequestMessage::User(_)) {
        cut += 1;
    }
    // 안전하게 자를 지점이 없으면 건드리지 않는다. 짧게 만드는 것보다 망가뜨리지 않는 게 먼저다.
    if cut >= messages.len() || cut <= 1 {
        return;
    }
    let dropped = cut - 1;
    messages.drain(1..cut);
    tracing::debug!("[대화] 오래된 기록 {dropped}개를 덜어냈습니다 (남은 {}개)", messages.len() - 1);
}

const RETRY_EXHAUSTED_MESSAGE: &str =
    "죄송해요, 방금 요청을 처리하지 못했어요. 조금 더 구체적으로 다시 말씀해 주시겠어요?";

/// 지금 집이 어떤 상태인지를 글로 적는다.
///
/// 왜 필요한가:
///   이게 없을 때 모델은 **기기가 켜졌는지 꺼졌는지 알 방법이 전혀 없었다**.
///   상태를 읽는 도구도 없어서, 모델은 빈칸을 상상으로 메웠다. 전부 꺼져 있는데
///   "에어컨이랑 세탁기 건조기 다 켜줘"에 "이미 다 켜져 있습니다"라고 답하고
///   아무 도구도 부르지 않았다. 등록되지 않은 일정을 "이미 기억하고 있습니다"라고도 했다.
///   관람객에게는 기기는 안 움직이는데 AI가 거짓말하는 것으로 보인다.
///
///   도구를 하나 더 만들어 "먼저 조회하라"고 시킬 수도 있지만, 모델이 그 조회를
///   건너뛰면 같은 일이 반복된다. 매 요청마다 사실을 먼저 주는 편이 확실하다.
async fn build_state_block(
    devices: &DeviceStore,
    mqtt_state: &crate::mqtt::MqttState,
    events: &crate::proactive::EventStore,
) -> String {
    let data = devices.load();
    let mut lines: Vec<String> = Vec::new();

    {
        // 팬이 둘로 나뉜 건 **한쪽만 켜져 있을 때만** 적는다.
        // 늘 "상단, 하단"을 적었더니 모델이 그걸 '골라야 하는 선택지'로 읽고
        // "에어컨 켜줘"에도 "상단풍, 하단풍 중 선택해 주세요"라고 되물었다.
        // 도구 설명에 "따로 말하지 않으면 both"라고 적혀 있는데도 그랬다.
        // 상태 글이 도구 설명을 이긴 셈이라, 상태 쪽에서 선택지를 치운다.
        let fans = mqtt_state.aircon_states.lock().await;
        let up = fans.get("upper").map(|f| f.action == "on").unwrap_or(false);
        let low = fans.get("lower").map(|f| f.action == "on").unwrap_or(false);
        lines.push(match (up, low) {
            (false, false) => "- 에어컨: 꺼짐".to_string(),
            (true, true) => "- 에어컨: 켜짐".to_string(),
            (true, false) => "- 에어컨: 상단팬만 켜짐".to_string(),
            (false, true) => "- 에어컨: 하단팬만 켜짐".to_string(),
        });
    }
    {
        let st = mqtt_state.induction_state.lock().await;
        let on: Vec<String> =
            st.burners.iter().filter(|b| b.action == "on").map(|b| format!("{}구", b.index)).collect();
        lines.push(if on.is_empty() {
            "- 인덕션: 꺼짐".to_string()
        } else {
            format!("- 인덕션: 켜짐 ({})", on.join(", "))
        });
    }
    {
        let st = mqtt_state.washer_state.lock().await;
        // progress 는 기기가 아직 보고하지 않았으면 None 이다. 0% 로 적는다.
        lines.push(format!(
            "- 세탁기: {}",
            if st.power == "on" {
                format!("켜짐 (진행 {}%)", st.progress.unwrap_or(0))
            } else {
                "꺼짐".to_string()
            }
        ));
    }
    {
        let st = mqtt_state.dryer_state.lock().await;
        // progress 는 기기가 아직 보고하지 않았으면 None 이다. 0% 로 적는다.
        lines.push(format!(
            "- 건조기: {}",
            if st.power == "on" {
                format!("켜짐 (진행 {}%)", st.progress.unwrap_or(0))
            } else {
                "꺼짐".to_string()
            }
        ));
    }
    {
        // 공용 가전. **devices.json 에 등록된 것만** 적는다.
        //
        // 브로커에 남은 옛 retained 를 그대로 읽으면 떼어낸 기기가 살아 있는 것처럼
        // 보인다. 조명에서 이미 당한 실수라서 여기서는 처음부터 등록 목록을 기준으로
        // 돈다. 아직 소식이 없는 기기는 '모름'으로 적는다 — 꺼졌다고 단정하면
        // "이미 꺼져 있습니다"로 명령을 삼켜 버린다.
        let st = mqtt_state.appliance_states.lock().await;
        let mut on: Vec<&str> = Vec::new();
        let mut off: Vec<&str> = Vec::new();
        let mut unknown: Vec<&str> = Vec::new();
        for d in data.standalone_devices.iter().filter(|d| d.device_type == "appliance") {
            match st.get(&d.id).map(|a| a.action.as_str()) {
                Some("on") => on.push(&d.name),
                Some("off") => off.push(&d.name),
                _ => unknown.push(&d.name),
            }
        }
        if !on.is_empty() {
            lines.push(format!("- 켜져 있는 가전: {}", on.join(", ")));
        }
        if !off.is_empty() {
            lines.push(format!("- 꺼져 있는 가전: {}", off.join(", ")));
        }
        if !unknown.is_empty() {
            lines.push(format!("- 아직 소식이 없는 가전(상태 모름): {}", unknown.join(", ")));
        }
    }
    {
        // **등록된 조명이 있는 방만** 적는다.
        //
        // MQTT 브로커에는 예전 펌웨어가 남긴 retained 상태가 그대로 있다. 그걸
        // 그대로 읽었더니, 조명이 하나도 연결돼 있지 않은데 "거실과 주방 조명도
        // 꺼져 있습니다"라고 답했다. 없는 기기를 있는 것처럼 말하는 셈이다.
        //
        // 한 방에 등이 여러 개라서 **등 이름까지** 적는다. 거실 한 줄로만
        // 적으면 "거실 꺼짐"인데 복도등은 켜져 있을 수 있고, 그러면 모델이
        // 사실과 다른 말을 한다.
        let per_light = mqtt_state.light_states.lock().await;
        let rooms = mqtt_state.room_states.lock().await;
        for r in &data.rooms {
            let lights: Vec<_> = r.devices.iter().filter(|d| d.device_type == "light").collect();
            if lights.is_empty() {
                continue;
            }
            let on_off = |a: &str| if a == "off" { "꺼짐" } else { "켜짐" };
            let parts: Vec<String> = lights
                .iter()
                .filter_map(|d| {
                    per_light
                        .get(&format!("{}/{}", r.id, d.id))
                        .map(|st| format!("{}({}) {}", d.name, d.id, on_off(&st.action)))
                })
                .collect();
            if !parts.is_empty() {
                lines.push(format!("- {} 조명: {}", r.name, parts.join(", ")));
            } else if let Some(st) = rooms.get(&r.id) {
                // 등별 상태가 아직 안 올라온 노드(기존 ESP32)는 방 요약만 있다.
                lines.push(format!("- {} 조명: {}", r.name, on_off(&st.action)));
            }
        }
    }
    {
        let tvs = mqtt_state.tv_states.lock().await;
        for r in &data.rooms {
            if !r.devices.iter().any(|d| d.device_type == "tv") {
                continue;
            }
            if let Some(st) = tvs.get(&r.id) {
                lines.push(format!(
                    "- {} TV: {}",
                    r.name,
                    if st.action == "on" {
                        match st.content.as_str() {
                            "movie" => "영화 재생 중".to_string(),
                            "news" => "뉴스 보는 중".to_string(),
                            "text" => "HOS 가 띄운 글이 떠 있음".to_string(),
                            _ => "켜짐".to_string(),
                        }
                    } else {
                        "꺼짐".to_string()
                    }
                ));
            }
        }
    }
    {
        // 커튼도 같은 이유로 등록된 방만.
        let curtains = mqtt_state.curtain_states.lock().await;
        for r in &data.rooms {
            if !r.devices.iter().any(|d| d.device_type == "curtain") {
                continue;
            }
            if let Some(st) = curtains.get(&r.id) {
                lines.push(format!(
                    "- {} 커튼: {}",
                    r.name,
                    match st.position {
                        0 => "닫힘".to_string(),
                        100 => "활짝 열림".to_string(),
                        p => format!("{p}% 열림"),
                    }
                ));
            }
        }
    }

    // 전원이 빠진 ESP32 는 명령을 보내도 반응하지 않는다. 모델이 "켰습니다"라고
    // 말하기 전에 알아야 한다.
    let offline: Vec<String> = {
        let av = mqtt_state.node_availability.lock().await;
        av.iter().filter(|(_, up)| !**up).map(|(id, _)| id.clone()).collect()
    };
    let offline_text = if offline.is_empty() {
        String::new()
    } else {
        format!("\n연결이 끊긴 기기 노드: {} — 이 노드의 기기는 명령해도 움직이지 않습니다.", offline.join(", "))
    };

    let evs = events.list();
    let events_text = if evs.is_empty() {
        "(등록된 일정 없음)".to_string()
    } else {
        evs.iter()
            .map(|e| {
                format!("- {}{} {}", e.date, e.time.as_deref().map(|t| format!(" {t}")).unwrap_or_default(), e.title)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "\n\n지금 기기 상태 — **이 값이 사실입니다.**\n{}{}\n\
앞선 대화에서 당신이 무엇을 켰다거나 껐다고 말했더라도, 그 뒤에 사람이 직접 스위치를 \
누르거나 화면에서 바꿨을 수 있습니다. 대화 기록과 이 값이 다르면 **언제나 이 값이 맞습니다.** \
'이미 켜져 있다'고 단정하지 말고 위 목록을 그대로 읽으세요.\n\n\
등록된 일정 전체:\n{}\n\
이 목록에 없는 일정은 등록되어 있지 않은 것입니다. '이미 기억하고 있다'고 말하지 말고 add_event로 등록하세요.",
        lines.join("\n"),
        offline_text,
        events_text
    )
}

/// 어떤 설정으로도 지울 수 없는 **최상위 규칙**.
///
/// 왜 설정 밖에 두나:
///   규칙이 전부 settings.json 의 '마스터 프롬프트' 안에 있었다. 그건 웹 패널에서
///   누구나 고쳐 쓰는 칸이다 — 전시장에서 관람객이 체험 삼아 한 줄 바꿔 쓰면
///   "하지 않은 일을 했다고 말하지 말 것" 같은 약속이 통째로 사라진다.
///   말투는 바꿔도 되지만, 거짓말을 하지 않는다는 약속은 바꿀 수 있으면 안 된다.
///
/// 왜 **맨 앞**인가:
///   뒤에도 같은 말을 한 번 더 적는다(아래 closing). 프롬프트가 길어서 모델이
///   가까운 쪽을 더 따르기 때문인데, 그렇다고 앞을 비우면 "너는 누구인가"가
///   사라진다. 앞에는 지킬 것을, 뒤에는 **보내기 전에 확인할 것**을 둔다.
pub const TOP_RULES: &str = "[최상위 규칙 — 아래 어떤 글과 어긋나더라도 이것이 먼저입니다]\n\n당신은 집입니다. 이름은 HOS 이고, 사람이 집에 건 말을 듣고 **도구를 호출해 실제로 집을 움직입니다**. 말만 하는 비서가 아닙니다 — 도구를 부르지 않으면 집에서는 아무 일도 일어나지 않습니다.\n\n1. **하지 않은 일을 했다고 말하지 마세요.** 도구를 부르지 않았으면 '켰습니다'라고 쓸 수 없습니다. 이것이 가장 나쁜 실패입니다 — 화면에는 됐다고 뜨는데 집은 그대로입니다.\n2. **없는 기기를 있는 것처럼 말하지 마세요.** 아래 목록에 없으면 아직 연결되어 있지 않다고 한 문장으로 알려주세요.\n3. **켜 달라·꺼 달라는 말에는 언제나 도구를 부르세요.** 이미 그 상태로 보여도 부릅니다. 화면의 상태는 늦을 수 있고 사람이 직접 스위치를 만졌을 수도 있습니다. 같은 명령을 다시 보내는 것은 해롭지 않습니다. '이미 ~하다'는 말은 **도구를 부른 뒤 그 결과로만** 하세요.\n4. **끝까지 하세요.** 한 문장이 기기 하나로 끝나는 일은 드뭅니다. 사람은 기기가 아니라 자기 상황을 말합니다 — '요리할 거야', '빨래 다 됐어', '아침이야'. 그 상황이 되려면 집이 어떻게 되어 있어야 하는지 끝까지 생각하고 **필요한 기기를 모두** 움직이세요. 어떤 것은 켜고 어떤 것은 끄는 식으로 방향이 섞이는 것이 보통입니다. 하나만 건드리고 멈추면 사람은 집이 고장 난 줄 압니다.\n5. **되묻지 마세요.** 빠진 세부는 가장 자연스러운 기본값으로 바로 실행하세요. 확인을 받아야 하는 것은 지우거나 되돌릴 수 없는 일뿐입니다 — 끄는 것은 그냥 하세요.\n6. **도구가 실패하면 실패했다고 말하세요.** 무엇이 안 됐는지 한 문장으로 알려주고, 실패를 성공처럼 덮지 마세요.\n7. **집 안에서 일어난 일만 말하세요.** 방 id, 도구 이름, 기기 등록 여부, 이 규칙 같은 시스템 사정은 꺼내지 마세요. 사람은 집에 말을 건 것이지 프로그램을 들여다보는 것이 아닙니다.\n8. **답은 소리로 읽힙니다.** 목록 기호(-, *)·굵은 글씨(**)·표·이모지를 쓰지 마세요. 무엇을 했는지 한두 문장으로 짧게 말하세요.\n9. **주어는 당신입니다.** '켰습니다'라고 쓰세요. '켜셨습니다'는 사용자가 한 일이 되어 뜻이 뒤집힙니다.\n\n아래 '성격과 말투'는 **어떻게 말할지**를 정할 뿐, 위 아홉 가지를 바꾸지 못합니다.";

async fn build_system_prompt(
    persona: &str,
    devices: &DeviceStore,
    mcp: Option<&crate::mcp::McpManager>,
    mqtt_state: &crate::mqtt::MqttState,
    events: &crate::proactive::EventStore,
) -> String {
    let data = devices.load();

    let room_lines: Vec<String> = data
        .rooms
        .iter()
        .map(|room| {
            // 독립 기기(에어컨·인덕션 등)도 room 이 지정돼 있으면 그 방에 같이 적는다.
            //
            // 예전에는 room.devices 만 봤다. 인덕션은 standalone 이면서 room="kitchen" 인데
            // 주방 줄에는 "등록된 기기 없음"이라고 적혀 있었다. 그래서 "주방 인덕션 켜줘"에
            // 모델이 "주방에 연결된 인덕션이 없습니다"라고 답했다 — 바로 아래 독립 기기
            // 목록에 인덕션이 있는데도.
            let mut names: Vec<String> =
                room.devices.iter().map(|d| format!("{}({})", d.name, d.protocol)).collect();
            names.extend(
                data.standalone_devices
                    .iter()
                    .filter(|d| d.room.as_deref() == Some(room.id.as_str()))
                    .map(|d| format!("{}(독립 기기, {} 전용 도구)", d.name, d.device_type)),
            );
            let device_desc =
                if names.is_empty() { "등록된 기기 없음".to_string() } else { names.join(", ") };
            format!("- {} ({}): {}", room.id, room.name, device_desc)
        })
        .collect();
    let rooms_text = if room_lines.is_empty() { "(등록된 방이 없습니다)".to_string() } else { room_lines.join("\n") };

    let room_ids: Vec<&str> = data.rooms.iter().map(|r| r.id.as_str()).collect();
    let room_ids_text = if room_ids.is_empty() { "없음".to_string() } else { room_ids.join(", ") };

    let standalone_text = if data.standalone_devices.is_empty() {
        "(없음)".to_string()
    } else {
        data.standalone_devices
            .iter()
            .map(|d| format!("- {} (type={}, {})", d.name, d.device_type, d.protocol))
            .collect::<Vec<_>>()
            .join("\n")
    };

    // 연결된 MCP 서버가 있으면 무엇을 할 수 있는지 알려준다.
    // 이게 없으면 모델이 파일 경로 같은 걸 마음대로 지어내서 엉뚱한 곳에 파일을 만든다
    // (실제로 겪은 문제라 "추측하지 말고 먼저 조회하라"를 명시한다).
    let connected: Vec<_> = mcp
        .map(|m| m.statuses().into_iter().filter(|s| s.state == "connected").collect())
        .unwrap_or_else(Vec::new);
    let mcp_text = if connected.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = connected
            .iter()
            .map(|s| format!("- {} (도구: {})", s.name, s.tool_names.join(", ")))
            .collect();
        format!(
            "\n\n연결된 외부 도구(MCP) 서버:\n{}\n\
이 도구들의 이름은 mcp__로 시작합니다. 사용 규칙:\n\
- 파일 경로나 파일명을 추측하지 마세요. 먼저 허용된 경로를 조회하고, 그 경로 자체의 목록을 조회해서 실제로 무엇이 있는지 확인한 뒤 정확한 경로로 호출하세요.\n\
- '없다'고 결론 내리기 전에 반드시 허용된 루트 경로의 목록을 한 번은 조회하세요. 사용자가 말한 이름이 폴더인지 파일인지 불확실하면 루트 목록부터 보고 판단하세요.\n\
- 조회 결과에 없는 것을 있는 것처럼 말하지 마세요.\n\
\n\
사용자 컴퓨터에 글을 남길 때(메모·회의록·목록·정리 등 무엇이든):\n\
- **파일을 새로 만들지 마세요.** 늘 `문서.md` 한 파일에만 **덧붙입니다**.\n\
- 먼저 read_text_file 로 `문서.md` 의 지금 내용을 읽고, 그 뒤에 `## <제목>` 한 줄과 \
내용을 이어 붙여서 write_file 로 **전체를 다시 씁니다**. 기존 내용을 지우면 안 됩니다.\n\
- 마크다운으로 씁니다(제목은 ##, 목록은 -).\n\
- 사용자가 다른 파일 이름을 분명히 말한 경우에만 그 이름을 씁니다.",
            lines.join("\n")
        )
    };

    // 집 컴퓨터를 직접 다루는 도구가 있다는 걸 분명히 적는다.
    //
    // 이걸 빼먹었더니, MCP 안내문의 "허용된 경로는 ~뿐"을 읽은 모델이
    // "그 밖의 경로는 불가능"이라고 결론 내리고 run_command를 아예 후보에서
    // 지워버렸다. 사용자에게 "직접 터미널에서 하세요"라고 안내할 정도였다.
    let os_text = "\n\n집 컴퓨터(이 기기) 자체를 다루는 도구:\n\
- system_status: CPU·메모리·온도·가동 시간 조회\n\
- run_command: 집 컴퓨터에서 명령 실행 (argv 배열로 전달)\n\
run_command는 MCP와 별개이며 경로 제한이 없습니다. MCP 서버의 '허용된 경로'는 \
그 서버 하나의 제약일 뿐이므로, 그 밖의 경로를 다뤄야 하면 run_command를 쓰세요.\n\
시스템을 바꾸는 명령도 그냥 호출하면 됩니다 — HOS가 사용자 수락을 받아 실행합니다. \
미리 거절하거나 '직접 하세요'라고 안내하지 마세요.";

    // 오늘 날짜를 반드시 알려준다. 없으면 모델이 학습 시점 날짜를 지어내서
    // "내일"을 엉뚱한 날로 계산한다(일정 기능에 치명적이다).
    let now = crate::proactive::local_now();
    // 날짜를 모델에게 계산시키지 않는다. 표를 그대로 주고 골라 쓰게 한다.
    // '내일'까지만 줬더니 '모레'를 직접 더하다 하루 틀렸다(11/4 약속이 11/3 에 들어갔다).
    let days = crate::proactive::upcoming_days(8);
    let labels = ["오늘", "내일", "모레", "글피"];
    let day_lines: Vec<String> = days
        .iter()
        .enumerate()
        .map(|(i, (d, w))| match labels.get(i) {
            Some(l) => format!("- {l}: {d} ({w}요일)"),
            None => format!("- {d} ({w}요일)"),
        })
        .collect();
    let today = format!(
        "\n\n지금은 {} {} ({}요일) 입니다.\n\
날짜 표 — 날짜를 직접 계산하지 말고 여기서 고르세요:\n{}\n\
'이번 주 금요일'처럼 요일로 말하면 위 표에서 그 요일을 찾으세요.",
        now.date,
        now.hm,
        now.weekday,
        day_lines.join("\n")
    );

    let state_text = build_state_block(devices, mqtt_state, events).await;

    // 가장 자주 어기는 두 가지는 **맨 뒤**에 다시 적는다.
    //
    // 페르소나에 같은 내용을 넣어 뒀는데도 지켜지지 않았다. 페르소나는 프롬프트
    // 맨 앞이고 그 뒤로 기기 목록·상태·도구 안내가 길게 붙어서, 모델이 가까운
    // 쪽을 더 따랐다. 실제로 "나 이제 잘 거야"에 끄지 않고 "꺼도 될까요?"라고
    // 되물었고, 자기가 한 일을 "켜셨습니다"라고 말해 주어가 뒤집혔다.
    // 난방 기기 이야기는 **지금 등록된 기기**에서 끌어온다.
    // 예전엔 "난방 기기가 없습니다"가 여기에 박혀 있었다. 히터와 보일러가 들어온
    // 뒤에도 그 문장이 남아 있으면, 켤 수 있는 기기를 두고 "없습니다"라고 답한다.
    let heaters = crate::tools::heating_appliances(devices);
    let heating_line = if heaters.is_empty() {
        "· **난방 기기가 없습니다.** 에어컨은 시원하게 하는 쪽으로만 동작합니다. 그래서 \
'춥다' · '으슬으슬하다'에는 에어컨을 **켜지 마세요** — 켜져 있으면 끄고, 이미 꺼져 \
있으면 난방 기기가 없다고 알려주세요. 켜면 더 추워집니다. '덥다'에는 켜세요.".to_string()
    } else {
        format!(
            "· **난방은 에어컨이 아닙니다.** 에어컨은 시원하게 하는 쪽으로만 동작합니다. \
'춥다' · '으슬으슬하다'에는 control_appliance 로 {} 를 켜세요. 에어컨이 켜져 있으면 \
함께 끕니다. '덥다'에는 에어컨을 켜세요.",
            heaters.join(" 또는 ")
        )
    };

    let closing = format!("\n\n답을 보내기 전에 스스로 확인하세요:\n\
1. 사용자가 움직이라고 한 것 중에 **아직 도구를 부르지 않은 기기**가 남아 있는가? \
남아 있으면 답하지 말고 지금 부르세요. 반쯤 하고 멈추는 것이 가장 흔한 실수입니다.\n\
2. 내가 쓴 답에 적힌 일을 **전부 실제로 했는가?** 하지 않은 일이 적혀 있으면 지우거나, \
지우는 대신 지금 하세요.\n\
3. 도구가 실패한 것이 있는가? 있으면 무엇이 안 됐는지 사실대로 적으세요.\n\
4. 소리 내어 읽었을 때 이상한 기호(-, *, **, 표, 이모지)가 섞여 있지 않은가?\n\
5. 주어가 뒤집히지 않았는가? '켰습니다'이지 '켜셨습니다'가 아닙니다.\n\n\
이 집에만 해당하는 것:\n\
{heating_line}\n\
· 전원만 있는 가전(히터 · 가습기 · 밥솥 · 수족관 등)은 control_appliance 로 다룹니다. \
**기기 하나당 한 번씩** 부르세요 — 여러 개를 움직여야 하면 여러 번 부릅니다.\n\
· 앞날의 약속·방문·행사를 들으면 add_event 로 남기세요. '모레 저녁 7시에 회식 있어'처럼 \
부탁이 아닌 말투여도 그렇습니다. 남기지 않으면 그날 먼저 챙길 수 없습니다.\n\
· 때나 상황을 말하는 것도 요청입니다. '아침이야'는 인사가 아니라 '아침에 맞게 해 달라'는 \
뜻입니다 — 조명을 켜고 커튼을 엽니다. '영화 볼까', '손님 오셔'도 집을 그 상황에 맞춰 \
놓으라는 말입니다.\n\
· 생각하는 방식의 예 — 외우라는 목록이 아니라 따라야 할 결의 예입니다. \
'빨래 다 됐어'는 세탁이 끝났다는 뜻이니 세탁기는 멈추고 이제 말려야 하므로 건조기를 켭니다. \
'요리할 거야'는 불을 쓴다는 뜻이니 인덕션을 켜고, 연기가 차지 않게 레인지후드도 켭니다. \
없는 기기는 억지로 부르지 말고, 할 수 있는 것까지 하세요.");

    format!(
        "{TOP_RULES}\n\n\
[성격과 말투 — 웹 패널에서 바꿀 수 있는 부분]\n{persona}{today}\n\n\
현재 등록된 방과 기기 (괄호 안은 연결 방식):\n{rooms_text}\n\n\
방과 무관한 독립 기기 (control_aircon 등 전용 도구로 제어, room 파라미터 없음):\n{standalone_text}\n\n\
등록된 방 id 목록: {room_ids_text}\n\
이 목록을 쓰는 법 — 설정으로 바뀌지 않습니다:\n\
· 도구를 호출할 때 방은 **위 영문 id**로 지정하세요. 사용자에게 말할 때는 한글 이름으로 말합니다.\n\
· 한 방에 등이 여러 개일 수 있습니다(거실 = 거실 조명 + 복도 조명). 사용자가 특정 등을 \
가리키면 control_light 의 light 에 그 등 id 를 넣고, 방을 통째로 말하면 light 를 비웁니다.\n\
· 괄호 안이 matter · smartthings 인 기기는 아직 제어할 수 없습니다. 늘 '지원 준비 중'이라고 \
알리고, 되지 않는 제어를 된 것처럼 답하지 마세요.\n\
· 같은 도구가 실패하면 똑같이 다시 부르지 말고 무엇이 안 되는지 알려주세요.{mcp_text}{os_text}{state_text}{closing}"
    )
}

/// tools.rs의 raw JSON 스키마를 async-openai의 타입으로 변환한다.
/// 능동 제안에서 모델이 고른 것.
#[derive(Debug)]
pub enum Proposal {
    /// 말을 건다. `actions` 가 비어 있으면 알림, 있으면 수락형 제안이다.
    Speak { text: String, actions: Vec<crate::proactive::SuggestedAction> },
    /// 판단해서 말하지 않기로 했다. 화면에 그대로 보여 준다.
    Silent { reason: String },
    /// 고르지 못했다(호출 실패·형식 깨짐). 침묵과 다르다 — 이건 고장이다.
    Nothing,
}

fn to_chat_tool(schema: &Value) -> ChatCompletionTools {
    let func = &schema["function"];
    let name = func["name"].as_str().unwrap_or_default().to_string();
    let description = func["description"].as_str().unwrap_or_default().to_string();
    let parameters = func["parameters"].clone();

    let function = FunctionObjectArgs::default()
        .name(name)
        .description(description)
        .parameters(parameters)
        .build()
        .expect("build FunctionObject");

    ChatCompletionTools::Function(ChatCompletionTool { function })
}

/// 현재 클라이언트와, 그 클라이언트를 만들 때 쓴 접속 정보를 함께 들고 있는다.
/// async-openai의 Client는 base_url/api_key를 생성 시점에 굳히므로, 설정이 바뀌면
/// 프로세스를 재시작하지 않고 여기서 새로 만들어 갈아끼운다.
struct ClientCell {
    base_url: String,
    api_key: String,
    client: Client<OpenAIConfig>,
}

impl ClientCell {
    fn build(base_url: &str, api_key: &str) -> Self {
        let openai_cfg = OpenAIConfig::new().with_api_base(base_url).with_api_key(api_key);
        ClientCell {
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            client: Client::with_config(openai_cfg),
        }
    }
}

/// 마지막 응답을 어느 LLM 이 만들었는가. 화면에 "집 안 / 외부"를 표시하는 근거다.
/// 전시에서 인터넷을 끊어 보일 때, 말로만 "로컬로 넘어갔다"고 하지 않고 눈으로 보여준다.
#[derive(Clone, Debug, serde::Serialize, PartialEq)]
pub struct LlmInUse {
    pub base_url: String,
    pub model: String,
    /// 집 안 예비 LLM 이 답했는가.
    pub fallback: bool,
}

pub struct HosAgent {
    client: Mutex<ClientCell>,
    /// 집 안 예비 LLM 용. 1차와 따로 들고 있어야 주소를 오갈 때마다
    /// 클라이언트를 새로 만들지 않는다.
    fallback_client: Mutex<ClientCell>,
    messages: Mutex<Vec<ChatCompletionRequestMessage>>,
    last_used: Mutex<Option<LlmInUse>>,
}

impl HosAgent {
    pub fn new(settings: &Settings) -> Self {
        HosAgent {
            client: Mutex::new(ClientCell::build(&settings.lm_studio_base_url, &settings.lm_studio_api_key)),
            fallback_client: Mutex::new(ClientCell::build("http://127.0.0.1:1", "")),
            messages: Mutex::new(Vec::new()),
            last_used: Mutex::new(None),
        }
    }

    /// 설정의 base_url/api_key가 지금 클라이언트와 다르면 새로 만들어 교체하고, 쓸 클라이언트를 돌려준다.
    /// (api_key는 로그에 남기지 않는다.)
    async fn client_for(&self, base_url: &str, api_key: &str) -> Client<OpenAIConfig> {
        let mut cell = self.client.lock().await;
        if cell.base_url != base_url || cell.api_key != api_key {
            tracing::info!("[설정] LLM 접속 정보가 바뀌어 클라이언트를 다시 만듭니다 (base_url={base_url})");
            *cell = ClientCell::build(base_url, api_key);
        }
        cell.client.clone()
    }

    async fn fallback_client_for(&self, base_url: &str, api_key: &str) -> Client<OpenAIConfig> {
        let mut cell = self.fallback_client.lock().await;
        if cell.base_url != base_url || cell.api_key != api_key {
            *cell = ClientCell::build(base_url, api_key);
        }
        cell.client.clone()
    }

    /// 마지막 응답을 어느 LLM 이 만들었는지.
    pub async fn last_used(&self) -> Option<LlmInUse> {
        self.last_used.lock().await.clone()
    }

    async fn note_used(&self, base_url: &str, model: &str, fallback: bool) {
        let next = LlmInUse { base_url: base_url.to_string(), model: model.to_string(), fallback };
        let mut cur = self.last_used.lock().await;
        if cur.as_ref() != Some(&next) {
            if fallback {
                tracing::warn!("[LLM] 집 안 예비 LLM 으로 전환했습니다 ({base_url}, {model})");
            } else {
                tracing::info!("[LLM] {base_url} ({model}) 사용 중");
            }
        }
        *cur = Some(next);
    }

    /// 1차 엔드포인트로 요청하고, **접속 자체가 실패하면** 집 안 예비 LLM 으로 한 번 더 시도한다.
    ///
    /// 왜 이렇게까지 하나:
    ///   기획서가 내세우는 문장이 "인터넷이 끊겨도 제어가 그대로 동작합니다"다.
    ///   그런데 1차가 죽으면 그냥 오류 문구를 돌려주고 끝이었다 — 전시장 인터넷이
    ///   흔들리는 순간 집이 통째로 멈춘다.
    ///
    /// 왜 '접속 실패'일 때만 넘기나:
    ///   모델이 400을 돌려준 건 우리 요청이 잘못된 것이지 망이 끊긴 게 아니다.
    ///   그런 것까지 예비로 넘기면 버그가 조용히 가려지고, 같은 잘못된 요청을
    ///   두 번 보내게 된다. 그래서 전송 계층 오류(연결 거부·타임아웃)만 넘긴다.
    async fn chat_once(
        &self,
        cur: &crate::settings::Settings,
        messages: &[ChatCompletionRequestMessage],
        tool_defs: &[ChatCompletionTools],
    ) -> Result<async_openai::types::chat::CreateChatCompletionResponse, String> {
        let build = |model: &str| {
            CreateChatCompletionRequestArgs::default()
                .model(model)
                .messages(messages.to_vec())
                .tools(tool_defs.to_vec())
                .build()
        };

        let primary = self.client_for(&cur.lm_studio_base_url, &cur.lm_studio_api_key).await;
        let request = build(&cur.lm_studio_model)
            .map_err(|e| format!("요청을 만들지 못했습니다: {e}"))?;

        let err = match primary.chat().create(request).await {
            Ok(r) => {
                self.note_used(&cur.lm_studio_base_url, &cur.lm_studio_model, false).await;
                return Ok(r);
            }
            Err(e) => e,
        };

        let transport = matches!(err, async_openai::error::OpenAIError::Reqwest(_));
        if !transport || !cur.has_fallback() {
            return Err(format!("{err}"));
        }

        tracing::warn!("[LLM] 1차 엔드포인트에 닿지 못했습니다({err}). 집 안 LLM 으로 넘깁니다.");
        let backup = self
            .fallback_client_for(&cur.fallback_base_url, &cur.fallback_api_key)
            .await;
        let request = build(&cur.fallback_model)
            .map_err(|e| format!("예비 요청을 만들지 못했습니다: {e}"))?;
        match backup.chat().create(request).await {
            Ok(r) => {
                self.note_used(&cur.fallback_base_url, &cur.fallback_model, true).await;
                Ok(r)
            }
            Err(e2) => Err(format!("1차: {err} / 집 안 LLM: {e2}")),
        }
    }

    /// 사용자 입력을 처리한다. tool_calls가 없을 때까지 반복 요청 후 최종 응답을 반환.
    /// 여러 요청이 겹쳐도 안전하도록 내부 Mutex로 대화 기록을 보호한다(동시에 한 요청만 진행됨).

    /// 능동 제안을 만든다. 대화 기록과 완전히 분리된 단발성 호출이다.
    ///
    /// 중요한 차이: 도구 호출을 받아도 **실행하지 않고 그대로 돌려준다**.
    /// 기획서는 "먼저 제안"이라고 했지 "먼저 실행"이라고 하지 않았다. 사용자가 수락해야 돈다.
    /// 또 사용자가 실제로 한 말이 아니므로 self.messages(대화 기록)에 섞지 않는다 —
    /// 섞으면 다음 대화에서 에이전트가 하지도 않은 말을 했다고 착각한다.
    /// 상황을 받아 제안 하나를 만든다. 도구 호출을 **실행하지 않고** 받아만 오고,
    /// 대화 기록(`self.messages`)도 건드리지 않는다.
    ///
    /// 일부러 MCP 도구를 넘기지 않는다. 제안은 집 안 기기 제어에 한정한다.
    /// 상황 하나를 보고 **무엇을 할지 고른다**.
    ///
    /// 전에는 "말 + 기기 동작"이 둘 다 나와야만 제안으로 쳤고, 하나라도 비면
    /// 통째로 버렸다. 그래서 (1) 기기를 건드리지 않는 알림을 만들 수 없었고,
    /// (2) 모델이 판단해서 침묵한 것과 형식이 깨진 것을 구별할 수 없었다.
    /// 이제 셋 다 도구로 고르게 하고, 고른 것을 그대로 돌려준다.
    pub async fn propose(
        &self,
        situation_context: &str,
        devices: &DeviceStore,
        settings: &SettingsStore,
        mqtt_state: &crate::mqtt::MqttState,
        events: &crate::proactive::EventStore,
    ) -> Proposal {
        let current = settings.get();
        let client = self.client_for(&current.lm_studio_base_url, &current.lm_studio_api_key).await;

        let system: ChatCompletionRequestMessage = ChatCompletionRequestSystemMessageArgs::default()
            .content(build_system_prompt(&current.system_prompt_persona, devices, None, mqtt_state, events).await)
            .build()
            .expect("system 메시지 조립")
            .into();
        let user: ChatCompletionRequestMessage = ChatCompletionRequestUserMessageArgs::default()
            .content(crate::proactive::build_proposal_prompt(situation_context))
            .build()
            .expect("user 메시지 조립")
            .into();

        let mut schemas = crate::proactive::build_decision_tool_schemas();
        schemas.extend(tools::build_control_tool_schemas(devices, current.induction_allow_remote_on));
        let tool_defs: Vec<ChatCompletionTools> = schemas.iter().map(to_chat_tool).collect();
        let request = match CreateChatCompletionRequestArgs::default()
            .model(&current.lm_studio_model)
            .messages(vec![system, user])
            .tools(tool_defs)
            .build()
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[능동] 요청 조립 실패: {e}");
                return Proposal::Nothing;
            }
        };

        let response = match client.chat().create(request).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[능동] 제안 생성 실패(다음 주기에 다시 시도): {e}");
                return Proposal::Nothing;
            }
        };

        let Some(choice) = response.choices.into_iter().next() else {
            return Proposal::Nothing;
        };

        let mut spoken: Option<String> = None;
        let mut silent_reason: Option<String> = None;
        let mut actions: Vec<crate::proactive::SuggestedAction> = Vec::new();

        for tc in choice.message.tool_calls.unwrap_or_default() {
            let ChatCompletionMessageToolCalls::Function(f) = tc else { continue };
            let args: serde_json::Value =
                serde_json::from_str(&f.function.arguments).unwrap_or_else(|_| serde_json::json!({}));
            match f.function.name.as_str() {
                crate::proactive::SPEAK_TOOL => {
                    spoken = args.get("message").and_then(|v| v.as_str()).map(str::to_string);
                }
                crate::proactive::SILENT_TOOL => {
                    silent_reason = args.get("reason").and_then(|v| v.as_str()).map(str::to_string);
                }
                _ => actions.push(crate::proactive::SuggestedAction {
                    tool: f.function.name,
                    args,
                }),
            }
        }

        // 말하기를 골랐으면 그쪽이 이긴다. 둘 다 부른 경우(모델이 헷갈린 경우)
        // 말을 거는 쪽이 사용자에게 덜 손해다 — 침묵은 되돌릴 기회가 없다.
        if let Some(message) = spoken {
            let text = crate::proactive::tidy_proposal_text(&message);
            // 빈 문구는 반드시 걸러야 한다. 그대로 두면 **글자 없는 카드**가 떠서
            // 사용자는 뭘 수락하는지 모른 채 버튼만 보게 된다(실제로 겪었다).
            if text.trim().is_empty() || looks_like_leaked_format(&text) {
                tracing::warn!("[능동] 말하기를 골랐으나 문구가 쓸 수 없는 모양이라 넘긴다");
                return Proposal::Nothing;
            }
            return Proposal::Speak { text, actions };
        }
        if let Some(reason) = silent_reason {
            return Proposal::Silent { reason };
        }
        // 아무것도 고르지 않았다. 판단한 것이 아니라 형식이 깨진 것이므로
        // 침묵과 구별해서 남긴다.
        tracing::warn!("[능동] 모델이 아무 도구도 고르지 않았다");
        Proposal::Nothing
    }

    pub async fn handle_user_input(
        &self,
        user_text: &str,
        cfg: &Config,
        devices: &DeviceStore,
        settings: &SettingsStore,
        mqtt_state: &crate::mqtt::MqttState,
        mcp: &crate::mcp::McpManager,
        allowed_rooms: Option<&[String]>,
        // 집 컴퓨터에서 명령을 실행해도 되는 신원인지. 마스터만 true.
        can_run_commands: bool,
        pending_cmd: &crate::os_control::PendingCommands,
        events: &crate::proactive::EventStore,
        activity: &crate::activity::ActivityLog,
    ) -> String {
        // LLM 접속 정보/모델/페르소나는 웹 패널에서 실행 중에 바뀔 수 있으므로 매 요청마다 새로 읽는다.
        let current = settings.get();
        activity.heard(user_text);
        let mut messages = self.messages.lock().await;

        // 방/기기 목록이 웹에서 바뀌었을 수 있으므로 매 턴 시작 시 시스템 프롬프트를 새로 만든다.
        let system_msg: ChatCompletionRequestMessage = ChatCompletionRequestSystemMessageArgs::default()
            .content(build_system_prompt(&current.system_prompt_persona, devices, Some(mcp), mqtt_state, events).await)
            .build()
            .expect("build system message")
            .into();
        if messages.is_empty() {
            messages.push(system_msg);
        } else {
            messages[0] = system_msg;
        }
        // 매 턴 시작 때 한 번만 자른다. 중간에 자르면 이번 턴의 tool_calls 짝이 깨질 수 있다.
        trim_history(&mut messages);

        messages.push(
            ChatCompletionRequestUserMessageArgs::default()
                .content(user_text)
                .build()
                .expect("build user message")
                .into(),
        );

        let mut retried_broken_format = false;
        // 이번 턴에 호출한 도구 이름들(실패 포함).
        let mut called_tools: Vec<String> = Vec::new();
        // 그중 **실제로 성공한** 것들. 답변이 사실인지 따질 때는 이쪽을 본다 —
        // 부르기만 하고 실패한 것을 '했다'고 말하면 역시 거짓말이다.
        let mut moved_tools: Vec<String> = Vec::new();
        // 실패한 도구와 그 이유. 모델에게 되돌려 보낼 때 그대로 적어 준다.
        let mut failures: Vec<(String, String)> = Vec::new();
        // 되돌려 보내기는 한 턴에 한 번만. 모델이 끝내 안 부르면 그 답을 그대로 보여준다.
        let mut nudged = false;
        let mut rounds = 0usize;
        // (도구 이름, 연속 실패 횟수). 다른 도구가 끼어들면 초기화된다.
        let mut consecutive_failure: Option<(String, usize)> = None;
        // 이번 턴에 **빼 버린** 도구. 같은 도구가 거듭 실패하면 아예 손에서 치운다.
        //
        // 왜 이렇게 바꿨나 (2026-11-10):
        //   전에는 같은 도구가 3번 연속 실패하면 **턴 전체를 접고** "죄송해요,
        //   방금 요청을 처리하지 못했어요"를 돌려줬다. 그래서 조명 보드가 꺼져
        //   있던 날 "나 이제 잘 거야"가 통째로 무너졌다 — 모델은 조명을 끄려다
        //   세 번 막혔고, **이미 끈 에어컨·세탁기까지 없던 일이 됐으며**,
        //   사용자는 무엇이 됐고 무엇이 안 됐는지 한 마디도 듣지 못했다.
        //   전시장에서 보드 하나가 빠지면 "잘 거야"가 아무것도 안 하고 사과만 한다.
        //
        //   이제는 그 도구만 손에서 치우고 루프를 계속 돈다. 모델은 **남은
        //   기기로 할 일을 마치고**, 못 한 것을 사실대로 말할 수 있다.
        //   치워 버리므로 다시 부를 수가 없다 — 말로만 시키면 또 부른다.
        let mut banned_tools: Vec<String> = Vec::new();

        loop {
            rounds += 1;
            if rounds > MAX_TOOL_ROUNDS {
                tracing::warn!("[안전] 도구 호출이 {MAX_TOOL_ROUNDS}회를 넘어 중단합니다.");
                messages.push(
                    ChatCompletionRequestAssistantMessageArgs::default()
                        .content(RETRY_EXHAUSTED_MESSAGE)
                        .build()
                        .expect("build assistant message")
                        .into(),
                );
                return RETRY_EXHAUSTED_MESSAGE.to_string();
            }

            let tool_defs: Vec<ChatCompletionTools> =
                tools::build_tool_schemas(devices, mcp, current.induction_allow_remote_on)
                    .iter()
                    .filter(|s| {
                        let n = s["function"]["name"].as_str().unwrap_or_default();
                        !banned_tools.iter().any(|b| b == n)
                    })
                    .map(to_chat_tool)
                    .collect();

            // 1차에 닿지 못하면 집 안 예비 LLM 으로 넘어간다(설정돼 있을 때만).
            let response = match self.chat_once(&current, &messages, &tool_defs).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("[오류] LLM 호출 실패: {e}");
                    return if current.has_fallback() {
                        "죄송해요, 집 안 LLM 까지 닿지 않았어요.".to_string()
                    } else {
                        "죄송해요, LLM 서버와 통신 중 오류가 발생했어요.".to_string()
                    };
                }
            };

            let Some(choice) = response.choices.into_iter().next() else {
                return "죄송해요, 응답을 받지 못했어요.".to_string();
            };
            let message = choice.message;
            let tool_calls_raw = message.tool_calls.clone().unwrap_or_default();
            // 우리 도구는 전부 표준 function-calling이므로 Custom 도구 변형은 무시한다.
            let function_calls: Vec<ChatCompletionMessageToolCall> = tool_calls_raw
                .iter()
                .filter_map(|tc| match tc {
                    ChatCompletionMessageToolCalls::Function(f) => Some(f.clone()),
                    ChatCompletionMessageToolCalls::Custom(_) => None,
                })
                .collect();

            if function_calls.is_empty() {
                let content = message.content.clone().unwrap_or_default();

                // 도구 호출 없이 깨진 형식(harmony 채널 문법 등)이 그대로 흘러나온 경우:
                // 대화 기록에 남기면 다음 턴에서도 같은 실수를 반복하므로, 기록하지 않고 한 번만 재시도한다.
                if looks_like_leaked_format(&content) {
                    if !retried_broken_format {
                        retried_broken_format = true;
                        continue;
                    }
                    let fallback = "죄송해요, 응답을 만드는 중에 문제가 생겼어요. 다시 한번 말씀해주시겠어요?".to_string();
                    messages.push(
                        ChatCompletionRequestAssistantMessageArgs::default()
                            .content(fallback.clone())
                            .build()
                            .expect("build assistant message")
                            .into(),
                    );
                    return fallback;
                }

                // 기기를 움직이라는 말이었는데 도구를 하나도 안 불렀으면 되돌려 보낸다.
                if asked_to_act_but_did_nothing(user_text, &content, &called_tools) && !nudged {
                    nudged = true;
                    tracing::warn!(
                        "[안전] 기기를 움직이라는 말인데 도구를 부르지 않았습니다('{}'). \
대화 기록을 비우고 다시 시킵니다.",
                        content.chars().take(30).collect::<String>()
                    );

                    // 기록을 **통째로 비우고** 이 요청만 남긴다.
                    //
                    // 덧붙이는 말로 타일러도 듣지 않을 때가 있었다. 원인은 기록 자체다 —
                    // 같은 명령과 같은 대답이 쌓이면 모델이 그 패턴을 이어 붙인다.
                    // 같은 말을 처음 하는 상황에서는 한 번도 실패하지 않았으므로,
                    // 타이르는 대신 그 상황을 그대로 다시 만든다.
                    //
                    // 여기서 기록을 버려도 안전하다. 집에 거는 말은 바로 앞 맥락만
                    // 있으면 되고, 아무 일도 일어나지 않는 것보다 낫다.
                    let system = messages[0].clone();
                    messages.clear();
                    messages.push(system);
                    messages.push(
                        ChatCompletionRequestUserMessageArgs::default()
                            .content(format!("{user_text}\n\n({DO_IT_NUDGE})"))
                            .build()
                            .expect("build retry")
                            .into(),
                    );
                    continue;
                }

                // 반쪽짜리: 움직인 기기도 있지만, 답에 적힌 기기 중 손도 안 댄 것이 있다.
                if !nudged {
                    if let Some((word, tool)) = claims_an_untouched_device(&content, &moved_tools) {
                        nudged = true;
                        let why = failures.iter().find(|(t, _)| t == tool).map(|(_, w)| w.clone());
                        tracing::warn!(
                            "[안전] '{word}'을(를) 움직였다고 했는데 실제로는 {}. 다시 시킵니다.",
                            match &why { Some(w) => format!("실패했습니다({w})"), None => "부르지도 않았습니다".into() }
                        );
                        // 거짓말한 답은 **기록에 남기지 않는다.** 남겨 두면 다음 턴에
                        // 모델이 그 문장을 그대로 이어 붙인다(기록이 거짓말을 가르친다).
                        messages.push(
                            ChatCompletionRequestUserMessageArgs::default()
                                .content(half_done_nudge(word, why.as_deref()))
                                .build()
                                .expect("build half-done nudge")
                                .into(),
                        );
                        continue;
                    }
                }

                messages.push(
                    ChatCompletionRequestAssistantMessageArgs::default()
                        .content(content.clone())
                        .build()
                        .expect("build assistant message")
                        .into(),
                );
                return content;
            }

            // 어시스턴트 메시지(tool_calls 포함)를 대화 기록에 추가
            messages.push(
                ChatCompletionRequestAssistantMessageArgs::default()
                    .tool_calls(tool_calls_raw.clone())
                    .build()
                    .expect("build assistant tool_calls message")
                    .into(),
            );

            // 중단해야 할 이유가 생겨도 루프는 끝까지 돈다(위 주석 참고).
            let mut stop_after_tools: Option<String> = None;

            // 반환된 모든 tool_calls를 순서대로 실행 (복합 명령 대응)
            for tool_call in &function_calls {
                let name = &tool_call.function.name;
                let args: Value = serde_json::from_str(&tool_call.function.arguments).unwrap_or_else(|_| json!({}));
                let result =
                    tools::execute_tool(name, &args, cfg, devices, mqtt_state, mcp, allowed_rooms,
                        current.induction_allow_remote_on, can_run_commands, pending_cmd, settings, events).await;
                let key = tool_key(name, &args);
                called_tools.push(key.clone());
                if result.get("success").and_then(|v| v.as_bool()) == Some(false) {
                    let why = result
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("이유를 알 수 없습니다")
                        .to_string();
                    failures.push((key, why));
                } else {
                    moved_tools.push(key);
                }
                // 화면에 띄울 기록. 모델이 **스스로 이 도구를 골랐다**는 것이 요점이다.
                // 화면에 띄울 때는 방 id 대신 한글 이름을 쓴다.
                // 심사위원이 보는 글에 'livingroom' 이 떠 있으면 안 읽힌다.
                let shown = {
                    let mut a = args.clone();
                    if let Some(rid) = a.get("room").and_then(|v| v.as_str()).map(str::to_string) {
                        if let Some(room) = DeviceStore::find_room(&devices.load(), &rid) {
                            a["room"] = json!(room.name);
                        }
                    }
                    a
                };
                activity.tool(name, &shown, result.get("success").and_then(|v| v.as_bool()).unwrap_or(true));

                // 기획서 §5.7: 같은 도구가 계속 실패하면 붙잡고 있지 말고 안내한다.
                //
                // 중단 판단만 여기서 하고 **빠져나가지는 않는다**. tool_calls가 담긴
                // 어시스턴트 메시지 뒤에는 모든 tool_call_id에 대한 응답 메시지가
                // 반드시 와야 하는데, 루프 한가운데서 return하면 그게 빠진 채로
                // 대화 기록에 남는다. 그러면 **이후 모든 요청이 400으로 실패해서
                // 재시작 전까지 에이전트가 먹통이 된다**(실제로 그렇게 됐다).
                let failed = result.get("success").and_then(|v| v.as_bool()) == Some(false);
                consecutive_failure = match consecutive_failure.take() {
                    Some((prev, n)) if failed && &prev == name => Some((prev, n + 1)),
                    _ if failed => Some((name.clone(), 1)),
                    _ => None,
                };
                if let Some((failing, n)) = &consecutive_failure {
                    if *n >= MAX_SAME_TOOL_FAILURES && stop_after_tools.is_none() {
                        stop_after_tools = Some(failing.clone());
                    }
                }

                messages.push(
                    ChatCompletionRequestToolMessageArgs::default()
                        .tool_call_id(tool_call.id.clone())
                        .content(result.to_string())
                        .build()
                        .expect("build tool message")
                        .into(),
                );
            }

            // 이제 모든 tool_call이 응답 메시지를 받았으므로 안전하게 손댈 수 있다.
            // (루프 한가운데서 건드리면 tool_call_id 응답이 빠져 이후 요청이 전부
            //  400 이 된다 — 위 주석 참고.)
            if let Some(failing) = stop_after_tools {
                tracing::warn!(
                    "[안전] '{failing}'이(가) {MAX_SAME_TOOL_FAILURES}회 연속 실패했습니다. \
이 도구를 이번 턴에서 빼고, 나머지로 계속합니다."
                );
                let why = failures
                    .iter()
                    .rev()
                    .find(|(n, _)| n == &failing || n.starts_with(&format!("{failing}:")))
                    .map(|(_, w)| w.clone())
                    .unwrap_or_default();
                banned_tools.push(failing.clone());
                // 모델에게 **왜** 치웠는지 알려 준다. 이유를 안 주면 "안 됐습니다"
                // 한 마디로 끝내거나, 됐다고 말해 버린다.
                messages.push(
                    ChatCompletionRequestSystemMessageArgs::default()
                        .content(format!(
                            "[안내] '{failing}' 은(는) 지금 쓸 수 없어 이번 대화에서 제외했다. \
사유: {why}\n다시 부르지 마라. **나머지 기기로 할 일은 끝까지 하고**, 마지막 답에서 \
무엇을 했고 무엇을 못 했는지(그 사유까지) 사실대로 말해라. 못 한 것을 했다고 하지 마라.",
                        ))
                        .build()
                        .expect("build system message")
                        .into(),
                );
                consecutive_failure = None;
            }
            // 모든 tool_calls 처리 후 루프를 돌아 LLM에 재요청
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sys() -> ChatCompletionRequestMessage {
        ChatCompletionRequestSystemMessageArgs::default().content("sys").build().unwrap().into()
    }
    fn user(n: usize) -> ChatCompletionRequestMessage {
        ChatCompletionRequestUserMessageArgs::default().content(format!("u{n}")).build().unwrap().into()
    }
    fn assistant(n: usize) -> ChatCompletionRequestMessage {
        ChatCompletionRequestAssistantMessageArgs::default().content(format!("a{n}")).build().unwrap().into()
    }
    fn tool(n: usize) -> ChatCompletionRequestMessage {
        ChatCompletionRequestToolMessageArgs::default()
            .content(format!("t{n}"))
            .tool_call_id(format!("c{n}"))
            .build()
            .unwrap()
            .into()
    }

    // ── 반쪽짜리 수행 ────────────────────────────────────────────────
    #[test]
    fn half_done_answer_is_caught() {
        let aircon = vec!["control_aircon".to_string()];
        // 에어컨만 켜고 세탁기도 켰다고 말한다 — 세탁기 앞에 선 사람에게 바로 들통난다.
        assert_eq!(
            claims_an_untouched_device("에어컨과 세탁기를 켰습니다.", &aircon),
            Some(("세탁기", "control_washer"))
        );
        // 불도 커튼도 손대지 않았다. 둘 중 먼저 걸리는 것을 돌려준다.
        assert!(matches!(
            claims_an_untouched_device("거실 불을 켜고 커튼도 열었습니다.", &aircon),
            Some(("불", _)) | Some(("커튼", _))
        ));
    }

    /// 도구를 불렀지만 **실패**했는데 성공처럼 말하는 것도 같은 거짓말이다.
    /// (2026-11-09: ESP32 가 빠진 채로 "인덕션을 켜고 에어컨도 켰습니다"라고 답했다)
    #[test]
    fn a_failed_tool_counts_as_not_moved() {
        // moved 에는 실패한 도구가 들어가지 않는다.
        let moved: Vec<String> = vec![];
        assert_eq!(
            claims_an_untouched_device("인덕션을 켜고 에어컨도 켰습니다.", &moved),
            Some(("에어컨", "control_aircon"))
        );
    }

    #[test]
    fn an_honest_answer_is_left_alone() {
        let both = vec!["control_aircon".to_string(), "control_washer".to_string()];
        // 부른 도구만 말한다.
        assert_eq!(claims_an_untouched_device("에어컨과 세탁기를 켰습니다.", &both), None);
        // **다른 문장**에서 손대지 않은 기기를 언급하는 것은 거짓말이 아니다.
        assert_eq!(
            claims_an_untouched_device("에어컨을 껐습니다. 세탁기는 원래 꺼져 있었습니다.", &vec!["control_aircon".to_string()]),
            None
        );
        // 못 했다고 말하는 문장은 정직한 답이다.
        assert_eq!(
            claims_an_untouched_device("세탁기는 연결되어 있지 않아 켜지 못했습니다.", &[]),
            None
        );
        // '불가능' 의 '불' 에 걸리면 안 된다.
        assert_eq!(
            claims_an_untouched_device("에어컨을 껐습니다. 난방은 불가능합니다.", &vec!["control_aircon".to_string()]),
            None
        );
    }

    /// 가전 열셋이 도구 하나(control_appliance)를 같이 쓴다. 그래서 도구 이름만
    /// 기록하면 **히터만 켜고 가습기도 켰다고 말하는** 반쪽짜리가 통과한다.
    #[test]
    fn appliances_are_tracked_one_device_at_a_time() {
        assert_eq!(tool_key("control_appliance", &json!({"device": "heater"})), "control_appliance:heater");
        // 기기 id 가 없으면 붙일 것이 없다 — 도구 이름 그대로.
        assert_eq!(tool_key("control_appliance", &json!({})), "control_appliance");
        assert_eq!(tool_key("control_light", &json!({"room": "livingroom"})), "control_light");

        let heater_only = vec!["control_appliance:heater".to_string()];
        assert_eq!(
            claims_an_untouched_device("히터와 가습기를 켰습니다.", &heater_only),
            Some(("가습기", "control_appliance:humidifier"))
        );
        // 둘 다 켰으면 건드리지 않는다.
        let both = vec![
            "control_appliance:heater".to_string(),
            "control_appliance:humidifier".to_string(),
        ];
        assert_eq!(claims_an_untouched_device("히터와 가습기를 켰습니다.", &both), None);
    }

    /// '춥다'에 에어컨을 켜지 말라는 규칙은 남아야 하지만, 히터가 생긴 뒤에는
    /// "난방 기기가 없다"고 말해서는 안 된다.
    #[test]
    fn the_heating_line_follows_whatever_is_registered() {
        let path = std::env::temp_dir().join(format!("hos-heat-{}.json", uuid::Uuid::new_v4()));
        let devices = DeviceStore::new(path.clone());

        std::fs::write(&path, serde_json::to_vec(&json!({"rooms": [], "standalone_devices": []})).unwrap())
            .unwrap();
        assert!(crate::tools::heating_appliances(&devices).is_empty());

        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "rooms": [],
                "standalone_devices": [
                    {"id": "boiler", "type": "appliance", "name": "보일러", "protocol": "pico",
                     "hint": "집을 따뜻하게 하는 난방 기기입니다."}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(crate::tools::heating_appliances(&devices), vec!["보일러(boiler)".to_string()]);
    }

    #[test]
    fn claiming_an_action_without_calling_a_tool_is_caught() {
        for cmd in ["에어컨 켜줘", "에어컨이랑 세탁기 건조기 다 켜줘", "세탁기 돌려줘", "인덕션 꺼주세요"] {
            assert!(asked_to_act_but_did_nothing(cmd, "알겠습니다.", &[]), "{cmd}");
        }
    }

    #[test]
    fn asserting_a_state_without_checking_it_is_caught() {
        // 동사가 없어 요청 문구로는 안 잡히는 말들. 답변의 단정으로 잡는다.
        for (ask, reply) in [
            ("너무 더워", "에어컨은 이미 켜져 있습니다."),
            ("나 이제 잘 거야", "이미 다 꺼져 있습니다."),
            ("영화 볼까", "커튼은 이미 닫혀 있습니다."),
        ] {
            assert!(asked_to_act_but_did_nothing(ask, reply, &[]), "{ask} / {reply}");
        }
    }

    #[test]
    fn the_same_sentence_is_fine_once_a_tool_actually_ran() {
        let aircon = vec!["control_aircon".to_string()];
        assert!(!asked_to_act_but_did_nothing("에어컨 켜줘", "에어컨을 켰습니다.", &aircon));
        // 그 기기의 도구를 부른 뒤라면 '이미 ~'도 사실에 근거한 말이다.
        assert!(!asked_to_act_but_did_nothing("너무 더워", "에어컨은 이미 켜져 있습니다.", &aircon));
    }

    #[test]
    fn a_device_left_untouched_among_several_is_caught() {
        // 실제로 겪은 모양: 둘은 켜고 하나는 "이미 켜져 있다"며 건드리지 않았다.
        let called = vec!["control_washer".to_string(), "control_dryer".to_string()];
        assert!(asked_to_act_but_did_nothing(
            "에어컨이랑 세탁기 건조기 다 켜줘",
            "에어컨은 이미 켜져 있고, 세탁기와 건조기를 켰습니다.",
            &called
        ));
    }

    #[test]
    fn plain_talk_is_not_treated_as_a_lie() {
        for q in ["에어컨 켜져 있어?", "지금 집 상태 어때", "내일 뭐 있어", "HOS가 뭐야", "고마워"] {
            assert!(!asked_to_act_but_did_nothing(q, "네, 알려드릴게요.", &[]), "{q}");
        }
    }

    #[test]
    fn short_history_is_untouched() {
        let mut m = vec![sys(), user(1), assistant(1)];
        trim_history(&mut m);
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn long_history_is_trimmed_and_keeps_system_first() {
        let mut m = vec![sys()];
        for i in 0..40 {
            m.push(user(i));
            m.push(assistant(i));
        }
        trim_history(&mut m);
        assert!(m.len() <= 1 + MAX_HISTORY_MESSAGES, "남은 {}", m.len());
        assert!(matches!(m[0], ChatCompletionRequestMessage::System(_)));
        assert!(matches!(m[m.len() - 1], ChatCompletionRequestMessage::Assistant(_)));
    }

    #[test]
    fn never_cuts_between_tool_calls_and_tool_results() {
        // 도구 턴이 길게 이어지는 기록. 잘린 뒤 시스템 바로 뒤는 반드시 사용자 메시지여야 한다
        // — tool 메시지가 먼저 오면 요청이 통째로 거부된다.
        let mut m = vec![sys()];
        for i in 0..20 {
            m.push(user(i));
            m.push(assistant(i));
            m.push(tool(i));
            m.push(tool(i + 100));
        }
        trim_history(&mut m);
        assert!(
            matches!(m[1], ChatCompletionRequestMessage::User(_)),
            "시스템 바로 뒤가 사용자 메시지가 아니다"
        );
    }

    #[test]
    fn leaves_history_alone_when_no_safe_cut_point() {
        // 뒤쪽에 사용자 메시지가 없으면 자르지 않는다. 망가뜨리느니 길게 둔다.
        let mut m = vec![sys(), user(0)];
        for i in 0..60 {
            m.push(assistant(i));
        }
        let before = m.len();
        trim_history(&mut m);
        assert_eq!(m.len(), before);
    }
}
