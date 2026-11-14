//! 자동화 생성 (기획서 §5.6)
//!
//! "매일 밤 11시에 안방 불 꺼줘" 같은 반복 규칙을 에이전트가 Node-RED 플로우로
//! 만들고, HOS가 검증한 뒤 Admin API로 배포한다. 배포된 뒤로는 HOS가 꺼져 있어도
//! Node-RED가 혼자 돈다.
//!
//! 설계에서 가장 중요한 건 **검증**이다. Node-RED의 `function`·`exec` 노드는
//! 젯슨에서 임의 코드를 실행할 수 있으므로, LLM이 만든 플로우를 그대로 배포하면
//! 그 자체가 원격 코드 실행 통로가 된다. 그래서:
//!
//! 1. 노드 타입을 화이트리스트로 막는다(`ALLOWED_NODE_TYPES`).
//! 2. `mqtt out`이 쏘는 토픽은 실제 등록된 기기의 명령 토픽이어야 한다.
//! 3. 배선(wires)이 존재하지 않는 노드를 가리키면 거부한다.
//!
//! 검증에 실패하면 에이전트에게 이유를 돌려주고 다시 만들게 한다(기획서 §5.7).
//! 그래도 안 되면 `build_template_flow`로 HOS가 직접 만든다 — 시연 중에 멈추지
//! 않기 위한 마지막 안전망이다.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::devices::DeviceStore;

/// 배포를 허용하는 Node-RED 노드 타입.
///
/// `function`, `exec`, `file`, `http request` 등은 **의도적으로 뺐다**. 그것들은
/// 젯슨에서 임의 코드를 돌리거나 파일을 건드릴 수 있어서, LLM이 만든 플로우를
/// 통과시키는 순간 원격 코드 실행이 된다. 자동화에 필요한 건 "때가 되면 명령을
/// 쏜다"가 전부이므로 이 네 가지면 충분하다.
pub const ALLOWED_NODE_TYPES: &[&str] = &["inject", "mqtt out", "delay", "comment"];

/// Node-RED Admin API 주소.
///
/// 루프백에만 바인딩되어 있고, **admin root가 기본값(`/`)이 아니다**.
/// 젯슨의 `~/.node-red/settings.js`가 `httpAdminRoot: '/nodered/'`로 되어 있어서
/// (HOS 리버스 프록시 경로와 맞추려고 그렇게 두었다) Admin API는 `/nodered/flows`에 있다.
/// 기본값만 가정하면 전부 404가 난다 — 실제로 그랬다.
const NODERED_BASE: &str = "http://127.0.0.1:1880/nodered";

/// admin root를 잘못 잡았을 때 대신 시도해 볼 주소.
/// 설정이 바뀌어도 자동화 기능이 통째로 죽지 않게 한다.
const NODERED_FALLBACK_BASE: &str = "http://127.0.0.1:1880";

/// HOS가 만든 자동화 플로우임을 표시하는 접두사.
/// 사용자가 Node-RED에서 직접 만든 플로우를 우리가 건드리지 않기 위한 표식이다.
pub const FLOW_LABEL_PREFIX: &str = "HOS: ";

// ===================== 의도(폴백용) =====================

/// 에이전트가 인식한 자동화 의도. 플로우 생성이 실패했을 때 HOS가 이걸로 직접 만든다.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationIntent {
    /// 사람이 읽을 이름. 예: "매일 밤 11시 안방 소등"
    pub name: String,
    /// 5필드 cron. 예: "0 23 * * *"
    pub cron: String,
    /// 때가 되면 쏠 명령들.
    pub actions: Vec<IntentAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntentAction {
    pub topic: String,
    pub payload: Value,
}

/// 5필드 cron인지 본다(분 시 일 월 요일). Node-RED inject의 crontab 형식이다.
///
/// 엄밀한 cron 파서는 아니다. 목적은 LLM이 "매일 밤 11시" 같은 자연어나
/// "0 23 * * * *"(6필드) 같은 걸 그대로 흘려보내지 못하게 막는 것이다.
pub fn is_valid_cron(expr: &str) -> bool {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    let ranges = [(0i64, 59i64), (0, 23), (1, 31), (1, 12), (0, 7)];
    fields.iter().zip(ranges).all(|(f, (lo, hi))| cron_field_ok(f, lo, hi))
}

fn cron_field_ok(field: &str, lo: i64, hi: i64) -> bool {
    if field.is_empty() {
        return false;
    }
    // "*/5" 같은 간격 표기
    let (base, step) = match field.split_once('/') {
        Some((b, s)) => match s.parse::<i64>() {
            Ok(n) if n >= 1 => (b, Some(n)),
            _ => return false,
        },
        None => (field, None),
    };
    let _ = step;
    if base == "*" {
        return true;
    }
    // 쉼표 목록과 범위 표기를 허용한다: "1,2", "1-5"
    base.split(',').all(|part| {
        if part.is_empty() {
            return false;
        }
        match part.split_once('-') {
            Some((a, b)) => match (a.parse::<i64>(), b.parse::<i64>()) {
                (Ok(a), Ok(b)) => a <= b && (lo..=hi).contains(&a) && (lo..=hi).contains(&b),
                _ => false,
            },
            None => part.parse::<i64>().map(|n| (lo..=hi).contains(&n)).unwrap_or(false),
        }
    })
}

// ===================== 허용 토픽 =====================

/// 등록된 기기로부터 "자동화가 쏴도 되는 명령 토픽" 목록을 만든다.
///
/// tools.rs가 실제로 발행하는 토픽과 같은 형태여야 한다. 여기서 빠진 토픽으로
/// 쏘는 플로우는 거부되므로, tools.rs에 새 기기를 추가하면 여기도 같이 늘려야 한다.
pub fn allowed_command_topics(devices: &DeviceStore) -> Vec<String> {
    let data = devices.load();
    let mut topics = Vec::new();

    for room in &data.rooms {
        if room.devices.iter().any(|d| d.device_type == "light") {
            topics.push(format!("hos/cmd/{}/light", room.id));
        }
        // 등 하나만 다루는 토픽도 허용한다. 한 방에 등이 여러 개가 되면서
        // "매일 밤 11시에 복도등만 꺼줘" 같은 자동화가 만들어질 수 있는데,
        // 방 단위 토픽만 허용하면 그 자동화가 **거실 전체를 끈다.**
        for d in room.devices.iter().filter(|d| d.device_type == "light") {
            topics.push(format!("hos/cmd/{}/light/{}", room.id, d.id));
        }
        if room.devices.iter().any(|d| d.device_type == "curtain") {
            topics.push(format!("hos/cmd/{}/curtain", room.id));
        }
        if room.devices.iter().any(|d| d.device_type == "tv") {
            topics.push(format!("hos/cmd/{}/tv", room.id));
        }
    }
    for dev in &data.standalone_devices {
        match dev.device_type.as_str() {
            "aircon" => {
                topics.push("hos/cmd/aircon/upper".to_string());
                topics.push("hos/cmd/aircon/lower".to_string());
            }
            "induction" => topics.push("hos/cmd/kitchen/induction".to_string()),
            "washer" => topics.push("hos/cmd/washer".to_string()),
            "dryer" => topics.push("hos/cmd/dryer".to_string()),
            // 전원만 있는 가전. 토픽이 기기 id 로 갈리므로 등록된 것만 넣는다 —
            // 와일드카드를 허용하면 등록되지 않은 id 로도 자동화가 만들어지고,
            // 그 자동화는 때가 되어도 아무 일을 하지 않는다(발행은 성공한다).
            "appliance" => topics.push(format!("hos/cmd/appliance/{}", dev.id)),
            _ => {}
        }
    }
    topics.sort();
    topics.dedup();
    topics
}

// ===================== 검증 =====================

/// 검증을 통과한 플로우. 이 타입으로만 배포할 수 있게 해서, 검증을 건너뛴 플로우가
/// Admin API로 새어 나가지 않도록 한다.
#[derive(Debug, Clone)]
pub struct ValidatedFlow {
    pub label: String,
    pub nodes: Vec<Value>,
}

/// LLM이 만든 노드 배열을 검증한다. 실패 이유는 **에이전트에게 그대로 돌려줄** 문장이다.
pub fn validate_flow(label: &str, nodes: &Value, allowed_topics: &[String]) -> Result<ValidatedFlow, Vec<String>> {
    let mut errors = Vec::new();

    let Some(arr) = nodes.as_array() else {
        return Err(vec!["flow는 노드 객체들의 JSON 배열이어야 합니다.".to_string()]);
    };
    if arr.is_empty() {
        return Err(vec!["flow가 비어 있습니다. 최소한 inject 노드 1개와 mqtt out 노드 1개가 필요합니다.".to_string()]);
    }

    let mut ids: Vec<String> = Vec::new();
    for (i, node) in arr.iter().enumerate() {
        let Some(obj) = node.as_object() else {
            errors.push(format!("{i}번째 노드가 객체가 아닙니다."));
            continue;
        };
        match obj.get("id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => {
                if ids.iter().any(|x| x == id) {
                    errors.push(format!("노드 id '{id}'가 중복됩니다."));
                }
                ids.push(id.to_string());
            }
            _ => errors.push(format!("{i}번째 노드에 문자열 id가 없습니다.")),
        }
    }

    for node in arr {
        let Some(obj) = node.as_object() else { continue };
        let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("?");
        let node_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");

        if node_type.is_empty() {
            errors.push(format!("노드 '{id}'에 type이 없습니다."));
            continue;
        }
        // 'tab'은 플로우 자체를 뜻하므로 노드 목록에 들어오면 안 된다(Admin API가 따로 만든다).
        if node_type == "tab" {
            errors.push("노드 목록에 tab 노드를 넣지 마세요. 플로우 이름은 따로 지정합니다.".to_string());
            continue;
        }
        if !ALLOWED_NODE_TYPES.contains(&node_type) {
            errors.push(format!(
                "노드 '{id}'의 type '{node_type}'은(는) 허용되지 않습니다. 사용 가능: {}",
                ALLOWED_NODE_TYPES.join(", ")
            ));
            continue;
        }

        if node_type == "inject" {
            let has_schedule = obj
                .get("crontab")
                .and_then(|v| v.as_str())
                .map(|c| !c.trim().is_empty())
                .unwrap_or(false)
                || obj.get("repeat").and_then(|v| v.as_str()).map(|r| !r.trim().is_empty()).unwrap_or(false);
            if !has_schedule {
                errors.push(format!(
                    "inject 노드 '{id}'에 실행 시각이 없습니다. crontab 필드에 5필드 cron(예: \"0 23 * * *\")을 넣으세요."
                ));
            } else if let Some(c) = obj.get("crontab").and_then(|v| v.as_str()) {
                if !c.trim().is_empty() && !is_valid_cron(c) {
                    errors.push(format!(
                        "inject 노드 '{id}'의 crontab '{c}'이(가) 5필드 cron 형식이 아닙니다. 예: \"0 23 * * *\""
                    ));
                }
            }
        }

        if node_type == "mqtt out" {
            match obj.get("topic").and_then(|v| v.as_str()) {
                Some(t) if allowed_topics.iter().any(|a| a == t) => {}
                Some(t) => errors.push(format!(
                    "mqtt out 노드 '{id}'의 토픽 '{t}'은(는) 등록된 기기의 명령 토픽이 아닙니다. 사용 가능: {}",
                    allowed_topics.join(", ")
                )),
                None => errors.push(format!("mqtt out 노드 '{id}'에 topic이 없습니다.")),
            }
        }

        // 배선이 실재하는 노드를 가리키는지. 없는 id를 가리키면 Node-RED가 조용히 끊긴 채 배포된다.
        if let Some(wires) = obj.get("wires").and_then(|v| v.as_array()) {
            for port in wires {
                let Some(targets) = port.as_array() else {
                    errors.push(format!("노드 '{id}'의 wires 형식이 잘못됐습니다. [[\"대상id\"]] 형태여야 합니다."));
                    continue;
                };
                for t in targets {
                    match t.as_str() {
                        Some(tid) if ids.iter().any(|x| x == tid) => {}
                        Some(tid) => errors.push(format!("노드 '{id}'가 존재하지 않는 노드 '{tid}'로 연결됩니다.")),
                        None => errors.push(format!("노드 '{id}'의 연결 대상이 문자열이 아닙니다.")),
                    }
                }
            }
        }
    }

    let types: Vec<&str> = arr.iter().filter_map(|n| n.get("type").and_then(|v| v.as_str())).collect();
    if !types.contains(&"inject") {
        errors.push("자동화를 시작할 inject 노드가 없습니다.".to_string());
    }
    if !types.contains(&"mqtt out") {
        errors.push("기기에 명령을 보낼 mqtt out 노드가 없습니다.".to_string());
    }

    if errors.is_empty() {
        Ok(ValidatedFlow { label: label.to_string(), nodes: arr.clone() })
    } else {
        Err(errors)
    }
}

// ===================== 템플릿 폴백 =====================

fn short_id(tag: &str, i: usize) -> String {
    format!("hos{}{}{}", tag, i, uuid::Uuid::new_v4().simple().to_string()[..8].to_string())
}

/// 의도만으로 HOS가 직접 플로우를 만든다.
///
/// 에이전트가 두 번 시도해도 유효한 플로우를 못 만들었을 때 쓰는 안전망이다.
/// 구조는 단순하다: inject(cron) 하나가 여러 mqtt out으로 갈라진다.
pub fn build_template_flow(intent: &AutomationIntent) -> Vec<Value> {
    let inject_id = short_id("inj", 0);
    let mut nodes = Vec::new();
    let mut wire_targets = Vec::new();

    for (i, action) in intent.actions.iter().enumerate() {
        let id = short_id("out", i);
        wire_targets.push(Value::String(id.clone()));
        nodes.push(json!({
            "id": id,
            "type": "mqtt out",
            "name": action.topic,
            "topic": action.topic,
            "qos": "1",
            "retain": "false",
            "broker": "",
            "x": 480,
            "y": 100 + (i as i64) * 60,
            "wires": []
        }));
    }

    let mut inject = json!({
        "id": inject_id,
        "type": "inject",
        "name": intent.name,
        "props": [{ "p": "payload" }],
        "repeat": "",
        "crontab": intent.cron,
        "once": false,
        "topic": "",
        "x": 200,
        "y": 100,
        "wires": [wire_targets]
    });

    // 각 mqtt out이 서로 다른 페이로드를 받아야 하므로, 액션이 하나일 때만 inject가
    // 페이로드를 싣는다. 여럿이면 각 mqtt out 노드에 payload를 직접 박는다.
    if intent.actions.len() == 1 {
        inject["payloadType"] = json!("json");
        inject["payload"] = json!(intent.actions[0].payload.to_string());
    } else {
        for (i, action) in intent.actions.iter().enumerate() {
            nodes[i]["payload"] = json!(action.payload.to_string());
            nodes[i]["payloadType"] = json!("json");
        }
        inject["payloadType"] = json!("date");
        inject["payload"] = json!("");
    }

    let mut out = vec![inject];
    out.extend(nodes);
    out
}

// ===================== Node-RED Admin API =====================

/// `GET /flows`의 응답에서 노드 배열을 꺼낸다.
///
/// Node-RED는 API 버전에 따라 형태가 다르다: v1은 노드 배열을 그대로 주고,
/// v2는 `{"flows": [...], "rev": "..."}`로 감싸서 준다. 한쪽만 가정하면
/// 다른 쪽에서 "노드가 하나도 없다"고 조용히 오판한다(실제로 그랬다).
fn node_list_of(body: &Value) -> Vec<Value> {
    if let Some(arr) = body.as_array() {
        return arr.clone();
    }
    body.get("flows").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}

pub struct NodeRedClient {
    /// 실행 중에 바뀔 수 있다(resolve_base).
    base: tokio::sync::Mutex<String>,
    http: reqwest::Client,
}

impl Default for NodeRedClient {
    fn default() -> Self {
        NodeRedClient {
            base: tokio::sync::Mutex::new(NODERED_BASE.to_string()),
            http: reqwest::Client::new(),
        }
    }
}

impl NodeRedClient {
    pub fn with_base(base: impl Into<String>) -> Self {
        NodeRedClient { base: tokio::sync::Mutex::new(base.into()), http: reqwest::Client::new() }
    }

    /// 지금 쓰는 base가 404를 내면 다른 admin root로 한 번 더 시도하고,
    /// 통하면 그쪽으로 갈아탄다. settings.js의 httpAdminRoot 설정에 따라
    /// Admin API 경로가 달라지기 때문이다.
    async fn resolve_base(&self) -> String {
        let current = self.base.lock().await.clone();
        let probe = |b: String| {
            let http = self.http.clone();
            async move {
                http.get(format!("{b}/flows"))
                    .header("Node-RED-API-Version", "v2")
                    .send()
                    .await
                    .map(|r| r.status().is_success())
                    .unwrap_or(false)
            }
        };
        if probe(current.clone()).await {
            return current;
        }
        let other = if current == NODERED_BASE { NODERED_FALLBACK_BASE } else { NODERED_BASE };
        if probe(other.to_string()).await {
            tracing::info!("[자동화] Node-RED Admin API 주소를 {other}로 바꿉니다.");
            *self.base.lock().await = other.to_string();
            return other.to_string();
        }
        current
    }

    async fn get_flows(&self) -> Result<Vec<Value>, String> {
        let base = self.resolve_base().await;
        let url = format!("{base}/flows");
        let resp = self
            .http
            .get(&url)
            .header("Node-RED-API-Version", "v2")
            .send()
            .await
            .map_err(|e| format!("Node-RED에 연결하지 못했습니다: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Node-RED가 {}를 돌려줬습니다 ({url}).", resp.status()));
        }
        let body: Value = resp
            .json::<Value>()
            .await
            .map_err(|e| format!("Node-RED 응답을 읽지 못했습니다: {e}"))?;
        Ok(node_list_of(&body))
    }

    /// 검증된 플로우를 배포한다. 반환값은 새로 만들어진 플로우(tab)의 id.
    ///
    /// `POST /flow`를 쓴다. `POST /flows`는 전체를 갈아끼우기 때문에 사용자가
    /// 직접 만든 플로우를 날릴 수 있어 쓰지 않는다.
    pub async fn deploy(
        &self,
        flow: &ValidatedFlow,
        broker_host: &str,
        broker_port: u16,
    ) -> Result<String, String> {
        let mut nodes = flow.nodes.clone();

        // 브로커 설정은 **자동화마다 따로** 만든다.
        //
        // 기존 설정을 재사용하면 깔끔해 보이지만, Node-RED의 설정 노드는 자신이
        // 속한 플로우에 묶여 있다. 그 플로우를 지우면 설정도 같이 사라지고,
        // 그걸 참조하던 다른 자동화들이 'missing broker configuration'으로
        // 조용히 멈춘다(실제로 재현했다). 연결이 몇 개 더 열리는 비용보다
        // 자동화끼리 서로를 망가뜨리지 않는 쪽이 훨씬 중요하다.
        let broker_id = short_id("brk", 0);
        let configs: Vec<Value> = vec![json!({
            "id": broker_id,
            "type": "mqtt-broker",
            "name": "HOS MQTT",
            "broker": broker_host,
            "port": broker_port.to_string(),
            "clientid": "",
            "autoConnect": true,
            "usetls": false,
            "protocolVersion": "4",
            "keepalive": "60",
            "cleansession": true
        })];

        // mqtt out 노드가 가리킬 브로커를 채운다. LLM이 만든 플로우는 broker id를
        // 알 수 없으므로(존재하지 않는 id를 지어낸다) 여기서 전부 덮어쓴다.
        //
        // 좌표(x/y)도 여기서 보장한다. Node-RED는 좌표가 없는 노드를 **설정 노드**로
        // 분류하는데, 그러면 배포는 200으로 성공하면서 플로우는 절대 실행되지 않는다.
        // LLM이 좌표를 빼먹는 건 흔한 일이라 신뢰하지 않고 채운다.
        for (i, node) in nodes.iter_mut().enumerate() {
            if node.get("type").and_then(|v| v.as_str()) == Some("mqtt out") {
                node["broker"] = json!(broker_id);
            }
            if !node.get("x").map(|v| v.is_number()).unwrap_or(false) {
                node["x"] = json!(200 + (i as i64 % 3) * 180);
            }
            if !node.get("y").map(|v| v.is_number()).unwrap_or(false) {
                node["y"] = json!(80 + (i as i64) * 60);
            }
        }

        let label = if flow.label.starts_with(FLOW_LABEL_PREFIX) {
            flow.label.clone()
        } else {
            format!("{FLOW_LABEL_PREFIX}{}", flow.label)
        };

        let body = json!({ "label": label, "nodes": nodes, "configs": configs });
        let url = format!("{}/flow", self.resolve_base().await);
        let resp = self
            .http
            .post(&url)
            .header("Node-RED-API-Version", "v2")
            .header("Node-RED-Deployment-Type", "nodes")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Node-RED에 배포 요청을 보내지 못했습니다: {e}"))?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("Node-RED가 배포를 거부했습니다 ({status}): {}", text.chars().take(300).collect::<String>()));
        }
        let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
        Ok(parsed.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string())
    }

    /// HOS가 만든 자동화 목록. 사용자가 Node-RED에서 직접 만든 플로우는 빼고 보여준다.
    pub async fn list_automations(&self) -> Result<Vec<Value>, String> {
        let arr = self.get_flows().await?;
        Ok(arr
            .iter()
            .filter(|n| n.get("type").and_then(|v| v.as_str()) == Some("tab"))
            .filter(|n| {
                n.get("label")
                    .and_then(|v| v.as_str())
                    .map(|l| l.starts_with(FLOW_LABEL_PREFIX))
                    .unwrap_or(false)
            })
            .map(|n| {
                json!({
                    "id": n.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                    "label": n.get("label").and_then(|v| v.as_str()).unwrap_or_default(),
                    "disabled": n.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false),
                })
            })
            .collect())
    }

    /// HOS가 만든 자동화만 지운다. 사용자가 직접 만든 플로우는 건드리지 않는다.
    pub async fn delete_automation(&self, id: &str) -> Result<(), String> {
        let mine = self.list_automations().await?;
        if !mine.iter().any(|f| f.get("id").and_then(|v| v.as_str()) == Some(id)) {
            return Err("HOS가 만든 자동화가 아니어서 지우지 않았습니다.".to_string());
        }
        let url = format!("{}/flow/{id}", self.resolve_base().await);
        let resp = self
            .http
            .delete(&url)
            .header("Node-RED-API-Version", "v2")
            .send()
            .await
            .map_err(|e| format!("Node-RED에 삭제 요청을 보내지 못했습니다: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Node-RED가 삭제를 거부했습니다 ({}).", resp.status()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topics() -> Vec<String> {
        vec![
            "hos/cmd/bedroom/light".to_string(),
            "hos/cmd/livingroom/light".to_string(),
            "hos/cmd/washer".to_string(),
        ]
    }

    fn good_flow() -> Value {
        json!([
            {"id":"a1","type":"inject","crontab":"0 23 * * *","wires":[["b1"]]},
            {"id":"b1","type":"mqtt out","topic":"hos/cmd/bedroom/light","wires":[]}
        ])
    }

    #[test]
    fn accepts_a_well_formed_flow() {
        let v = validate_flow("안방 소등", &good_flow(), &topics());
        assert!(v.is_ok(), "{:?}", v.err());
    }

    /// 이게 이 모듈의 존재 이유다. function 노드는 젯슨에서 임의 자바스크립트를
    /// 실행하므로, LLM이 만든 플로우에 섞여 들어오면 원격 코드 실행이 된다.
    #[test]
    fn rejects_code_executing_nodes() {
        for bad in ["function", "exec", "file", "http request", "template"] {
            let flow = json!([
                {"id":"a1","type":"inject","crontab":"0 23 * * *","wires":[["b1"]]},
                {"id":"b1","type":bad,"func":"require('child_process').exec('rm -rf /')","wires":[["c1"]]},
                {"id":"c1","type":"mqtt out","topic":"hos/cmd/bedroom/light","wires":[]}
            ]);
            let err = validate_flow("x", &flow, &topics()).unwrap_err();
            assert!(
                err.iter().any(|e| e.contains(bad)),
                "'{bad}' 노드가 통과했습니다: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_topics_outside_registered_devices() {
        let flow = json!([
            {"id":"a1","type":"inject","crontab":"0 23 * * *","wires":[["b1"]]},
            {"id":"b1","type":"mqtt out","topic":"hos/cmd/garage/door","wires":[]}
        ]);
        let err = validate_flow("x", &flow, &topics()).unwrap_err();
        assert!(err.iter().any(|e| e.contains("garage")), "{err:?}");
    }

    /// 아무 토픽이나 쏠 수 있으면 화이트리스트가 의미가 없다. 시스템 토픽도 막혀야 한다.
    #[test]
    fn rejects_non_command_topics() {
        for t in ["hos/state/bedroom/light", "#", "$SYS/broker/load"] {
            let flow = json!([
                {"id":"a1","type":"inject","crontab":"0 23 * * *","wires":[["b1"]]},
                {"id":"b1","type":"mqtt out","topic":t,"wires":[]}
            ]);
            assert!(validate_flow("x", &flow, &topics()).is_err(), "'{t}'가 통과했습니다");
        }
    }

    #[test]
    fn rejects_dangling_wires() {
        let flow = json!([
            {"id":"a1","type":"inject","crontab":"0 23 * * *","wires":[["nope"]]},
            {"id":"b1","type":"mqtt out","topic":"hos/cmd/washer","wires":[]}
        ]);
        let err = validate_flow("x", &flow, &topics()).unwrap_err();
        assert!(err.iter().any(|e| e.contains("nope")), "{err:?}");
    }

    #[test]
    fn rejects_duplicate_ids() {
        let flow = json!([
            {"id":"same","type":"inject","crontab":"0 23 * * *","wires":[]},
            {"id":"same","type":"mqtt out","topic":"hos/cmd/washer","wires":[]}
        ]);
        let err = validate_flow("x", &flow, &topics()).unwrap_err();
        assert!(err.iter().any(|e| e.contains("중복")), "{err:?}");
    }

    #[test]
    fn rejects_flow_without_a_trigger_or_an_action() {
        let only_inject = json!([{"id":"a","type":"inject","crontab":"0 23 * * *","wires":[]}]);
        assert!(validate_flow("x", &only_inject, &topics()).is_err());

        let only_out = json!([{"id":"b","type":"mqtt out","topic":"hos/cmd/washer","wires":[]}]);
        assert!(validate_flow("x", &only_out, &topics()).is_err());
    }

    #[test]
    fn rejects_a_tab_node_in_the_node_list() {
        let flow = json!([
            {"id":"t","type":"tab","label":"x"},
            {"id":"a1","type":"inject","crontab":"0 23 * * *","wires":[["b1"]]},
            {"id":"b1","type":"mqtt out","topic":"hos/cmd/washer","wires":[]}
        ]);
        assert!(validate_flow("x", &flow, &topics()).is_err());
    }

    #[test]
    fn rejects_inject_without_a_schedule() {
        let flow = json!([
            {"id":"a1","type":"inject","wires":[["b1"]]},
            {"id":"b1","type":"mqtt out","topic":"hos/cmd/washer","wires":[]}
        ]);
        let err = validate_flow("x", &flow, &topics()).unwrap_err();
        assert!(err.iter().any(|e| e.contains("실행 시각")), "{err:?}");
    }

    /// 실제 모델(claude-haiku)이 우리 스키마를 보고 만들어낸 플로우를 그대로 박아둔다.
    /// 스키마나 검증 규칙을 고쳤을 때 현실의 출력이 깨지는지 바로 알 수 있다.
    #[test]
    fn accepts_a_real_model_generated_flow() {
        let flow = json!([
            {"id":"n1","type":"inject","crontab":"0 23 * * *","x":200,"y":100,"wires":[["n2"]]},
            {"id":"n2","type":"mqtt out","topic":"hos/cmd/bedroom/light",
             "payload":"{\"action\": \"off\"}","payloadType":"json","x":480,"y":100,"wires":[[]]}
        ]);
        let v = validate_flow("매일 밤 11시 안방 소등", &flow, &topics());
        assert!(v.is_ok(), "{:?}", v.err());
    }

    #[test]
    fn cron_validation() {
        assert!(is_valid_cron("0 23 * * *"));
        assert!(is_valid_cron("*/5 * * * *"));
        assert!(is_valid_cron("0 7 * * 1-5"));
        assert!(is_valid_cron("30 6,18 * * *"));
        // 6필드(초 포함)는 Node-RED inject의 crontab 형식이 아니다.
        assert!(!is_valid_cron("0 0 23 * * *"));
        assert!(!is_valid_cron("매일 밤 11시"));
        assert!(!is_valid_cron("0 25 * * *"));
        assert!(!is_valid_cron(""));
    }

    #[test]
    fn inject_crontab_must_be_five_field() {
        let flow = json!([
            {"id":"a1","type":"inject","crontab":"0 0 23 * * *","wires":[["b1"]]},
            {"id":"b1","type":"mqtt out","topic":"hos/cmd/washer","wires":[]}
        ]);
        let err = validate_flow("x", &flow, &topics()).unwrap_err();
        assert!(err.iter().any(|e| e.contains("5필드")), "{err:?}");
    }

    /// 폴백으로 만든 플로우는 반드시 검증을 통과해야 한다. 그러지 않으면
    /// 안전망이 안전망이 아니다.
    #[test]
    fn template_fallback_passes_its_own_validation() {
        let intent = AutomationIntent {
            name: "매일 밤 11시 안방 소등".to_string(),
            cron: "0 23 * * *".to_string(),
            actions: vec![IntentAction {
                topic: "hos/cmd/bedroom/light".to_string(),
                payload: json!({"action": "off"}),
            }],
        };
        let nodes = Value::Array(build_template_flow(&intent));
        let v = validate_flow(&intent.name, &nodes, &topics());
        assert!(v.is_ok(), "{:?}", v.err());
    }

    #[test]
    fn template_fallback_handles_multiple_actions() {
        let intent = AutomationIntent {
            name: "외출 모드".to_string(),
            cron: "0 9 * * 1-5".to_string(),
            actions: vec![
                IntentAction { topic: "hos/cmd/bedroom/light".into(), payload: json!({"action":"off"}) },
                IntentAction { topic: "hos/cmd/livingroom/light".into(), payload: json!({"action":"off"}) },
                IntentAction { topic: "hos/cmd/washer".into(), payload: json!({"action":"off"}) },
            ],
        };
        let nodes = Value::Array(build_template_flow(&intent));
        let v = validate_flow(&intent.name, &nodes, &topics());
        assert!(v.is_ok(), "{:?}", v.err());

        // inject 하나가 세 개의 mqtt out을 모두 깨워야 한다.
        let arr = nodes.as_array().unwrap();
        let inject = arr.iter().find(|n| n["type"] == "inject").unwrap();
        let wires = inject["wires"][0].as_array().unwrap();
        assert_eq!(wires.len(), 3);
    }

    // ===================== 실제 Node-RED 통합 검증 =====================
    //
    // 단위 테스트로는 Admin API의 실제 계약을 못 잡는다. 실제로 이 테스트를 쓰면서
    // 세 가지 버그가 나왔다: (1) v2 응답이 배열이 아니라 {flows, rev} 객체라는 것,
    // (2) 좌표 없는 노드가 설정 노드로 분류돼 플로우가 안 돈다는 것,
    // (3) 브로커 설정을 공유하면 한 자동화를 지울 때 나머지가 멈춘다는 것.
    //
    // Node-RED가 떠 있어야만 의미가 있으므로 기본값은 건너뛴다. 돌리려면:
    //   HOS_NODERED_TEST=http://127.0.0.1:1880 cargo test -- --nocapture nodered
    fn nodered_base() -> Option<String> {
        std::env::var("HOS_NODERED_TEST").ok().filter(|s| !s.is_empty())
    }

    #[tokio::test]
    async fn nodered_deploy_list_and_delete_round_trip() {
        let Some(base) = nodered_base() else {
            eprintln!("HOS_NODERED_TEST 미설정 — 건너뜀");
            return;
        };
        let client = NodeRedClient::with_base(&base);

        let intent = AutomationIntent {
            name: format!("통합테스트 {}", &uuid::Uuid::new_v4().simple().to_string()[..6]),
            cron: "0 23 * * *".to_string(),
            actions: vec![IntentAction {
                topic: "hos/cmd/bedroom/light".into(),
                payload: json!({"action": "off"}),
            }],
        };
        let nodes = Value::Array(build_template_flow(&intent));
        let flow = validate_flow(&intent.name, &nodes, &topics()).expect("템플릿이 검증을 통과해야 함");

        let id = client.deploy(&flow, "127.0.0.1", 1883).await.expect("배포 실패");
        assert!(!id.is_empty(), "배포가 플로우 id를 돌려줘야 함");

        let listed = client.list_automations().await.expect("목록 조회 실패");
        let mine = listed
            .iter()
            .find(|f| f["id"] == json!(id))
            .unwrap_or_else(|| panic!("방금 배포한 자동화가 목록에 없음: {listed:?}"));
        assert!(
            mine["label"].as_str().unwrap_or_default().starts_with(FLOW_LABEL_PREFIX),
            "HOS 접두사가 붙어야 함: {mine:?}"
        );

        client.delete_automation(&id).await.expect("삭제 실패");
        let after = client.list_automations().await.expect("삭제 후 목록 조회 실패");
        assert!(!after.iter().any(|f| f["id"] == json!(id)), "삭제 후에도 남아 있음");
    }

    /// 배포된 노드가 Node-RED에서 **실행 노드**로 잡히는지 본다.
    /// 좌표가 없으면 설정 노드로 분류돼 배포는 성공하는데 영원히 안 돈다.
    #[tokio::test]
    async fn nodered_deployed_nodes_are_runtime_nodes_not_configs() {
        let Some(base) = nodered_base() else { return };
        let client = NodeRedClient::with_base(&base);

        // 좌표를 일부러 뺀, LLM이 흔히 내놓는 형태.
        let nodes = json!([
            {"id":"zz1","type":"inject","crontab":"0 23 * * *","wires":[["zz2"]]},
            {"id":"zz2","type":"mqtt out","topic":"hos/cmd/bedroom/light","wires":[]}
        ]);
        let flow = validate_flow("좌표없음 검증", &nodes, &topics()).expect("검증 통과해야 함");
        let id = client.deploy(&flow, "127.0.0.1", 1883).await.expect("배포 실패");

        let all = client.get_flows().await.expect("조회 실패");
        let in_this_flow: Vec<&Value> = all.iter().filter(|n| n.get("z") == Some(&json!(id))).collect();
        let inject = in_this_flow
            .iter()
            .find(|n| n["type"] == json!("inject"))
            .expect("inject 노드가 플로우 안에 없음");
        assert!(
            inject.get("x").map(|v| v.is_number()).unwrap_or(false),
            "deploy가 좌표를 채워야 함 — 없으면 설정 노드로 분류돼 실행되지 않는다: {inject:?}"
        );

        client.delete_automation(&id).await.ok();
    }

    /// 자동화 하나를 지워도 다른 자동화가 멀쩡해야 한다.
    /// 브로커 설정을 공유하면 여기서 'missing broker configuration'이 난다.
    #[tokio::test]
    async fn nodered_deleting_one_automation_does_not_break_another() {
        let Some(base) = nodered_base() else { return };
        let client = NodeRedClient::with_base(&base);

        let mk = |name: &str, topic: &str| {
            let intent = AutomationIntent {
                name: name.to_string(),
                cron: "0 23 * * *".to_string(),
                actions: vec![IntentAction { topic: topic.into(), payload: json!({"action":"off"}) }],
            };
            Value::Array(build_template_flow(&intent))
        };

        let a = validate_flow("형제A", &mk("형제A", "hos/cmd/bedroom/light"), &topics()).unwrap();
        let b = validate_flow("형제B", &mk("형제B", "hos/cmd/washer"), &topics()).unwrap();
        let id_a = client.deploy(&a, "127.0.0.1", 1883).await.expect("A 배포 실패");
        let id_b = client.deploy(&b, "127.0.0.1", 1883).await.expect("B 배포 실패");

        client.delete_automation(&id_a).await.expect("A 삭제 실패");

        let all = client.get_flows().await.expect("조회 실패");
        let brokers: Vec<&str> = all
            .iter()
            .filter(|n| n["type"] == json!("mqtt-broker"))
            .filter_map(|n| n["id"].as_str())
            .collect();
        let b_outs: Vec<&Value> = all
            .iter()
            .filter(|n| n.get("z") == Some(&json!(id_b)) && n["type"] == json!("mqtt out"))
            .collect();
        assert!(!b_outs.is_empty(), "B의 mqtt out이 사라졌음");
        for out in &b_outs {
            let broker = out["broker"].as_str().unwrap_or_default();
            assert!(
                brokers.contains(&broker),
                "A를 지웠더니 B의 브로커 설정({broker})이 끊어졌다 — 자동화가 조용히 멈춘다"
            );
        }

        client.delete_automation(&id_b).await.ok();
    }

    #[test]
    fn allowed_topics_follow_registered_devices() {
        let store = DeviceStore::new(
            std::env::temp_dir().join(format!("hos-auto-{}.json", uuid::Uuid::new_v4())),
        );
        let topics = allowed_command_topics(&store);
        // 기본 기기 구성에 있는 것만 나와야 하고, 전부 명령 토픽이어야 한다.
        assert!(!topics.is_empty());
        assert!(topics.iter().all(|t| t.starts_with("hos/cmd/")), "{topics:?}");
    }
}
