//! MQTT 발행/구독 (tools.py의 publish_mqtt + voice_server.py의 상태 리스너 대응)
//!
//! 발행은 매번 새 클라이언트로 연결→발행→PubAck 확인→연결 종료하는 단발성 패턴을 쓴다
//! (paho-mqtt의 publish.single()과 동일한 의도: 커넥션을 유지할 필요가 없고, 성공/실패를
//! 정확히 판정해서 에이전트가 사용자에게 안내할 수 있어야 하기 때문이다. rumqttc의 공유
//! 클라이언트로 발행만 하면 "큐에 넣기 성공"과 "브로커에 실제로 전달 성공"을 구분하기 어렵다).
//!
//! 구독(방/에어컨 상태 리스너)은 반대로 상시 연결이 필요하므로, 하나의 클라이언트를 백그라운드
//! 태스크에서 계속 poll하며 재연결한다 (브로커가 프로세스 시작 시점에 아직 안 떠 있어도 괜찮음).

use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// 방 단위 조명 요약. 그 방의 등이 하나라도 켜져 있으면 "on".
///
/// 밝기는 들고 있지 않다 — 줄조명을 릴레이로 켜고 끄기 때문에 중간이 없다.
/// 예전엔 brightness 를 함께 들고 다녔는데, 기기가 100 밖에 보낼 수 없는 값을
/// 화면이 "밝기 100%"로 적으면서 조절되는 것처럼 보였다.
#[derive(Clone, Debug, serde::Serialize)]
pub struct RoomState {
    pub action: String,
}

/// **등 하나**의 상태. 거실에는 거실등과 복도등이 같이 있고 방마다 스탠드가
/// 더 붙을 예정이라, 방 상태와 따로 둔다. 키는 "{room}/{light}".
#[derive(Clone, Debug, serde::Serialize)]
pub struct LightState {
    pub room: String,
    pub light: String,
    pub action: String,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct FanState {
    pub action: String,
}

/// 테스트용 세탁기 상태. 실제 하드웨어가 없으므로 control_washer 도구가 직접 갱신한다
/// (MQTT 상태 리스너를 거치지 않고 낙관적으로 반영 - 실제 세탁기가 붙으면 hos/state/washer로
/// 확인 응답을 받도록 확장할 수 있다).
/// (2026-09 업데이트: 실제 세탁기 노드가 붙어서 hos/state/washer로 진짜 상태가 올라온다.
///  running은 펌웨어가 판단한 "동작 중" 여부다.)
#[derive(Clone, Debug, serde::Serialize)]
pub struct WasherState {
    pub power: String,
    pub course: Option<String>,
    pub door: Option<String>,
    pub progress: Option<i64>,
    /// 실제 기기가 보고한 동작 여부. 기기가 없으면 None.
    pub running: Option<bool>,
}

impl Default for WasherState {
    fn default() -> Self {
        WasherState { power: "unknown".to_string(), course: None, door: None, progress: None, running: None }
    }
}

/// 인덕션 화구 하나.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BurnerState {
    pub index: i64,
    pub action: String,
    pub level: i64,
}

/// 부엌 인덕션(3구). 미니어쳐라 실제로는 LED지만, 화구별로 화력 단계(1~5)를 가진다.
#[derive(Debug, Clone, Default)]
pub struct InductionState {
    /// 하나라도 켜져 있으면 "on" (대시보드 요약용)
    pub action: Option<String>,
    pub burners: Vec<BurnerState>,
}

/// 건조기. 세탁기와 같은 보드(세탁실 노드)에 있지만 독립 기기다.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DryerState {
    pub power: String,
    pub progress: Option<i64>,
}

/// 커튼. 미니어처에서는 창문 뒤 LED 밝기로 "얼마나 열렸는지"를 보여준다.
/// 0 = 닫힘(어두움), 100 = 활짝 열림(환함).
///
/// 실제 커튼 모터를 달아도 HOS 쪽은 한 줄도 바뀌지 않는다 — 여기서 하는 일은
/// 위치를 MQTT 로 보내는 것까지이고, 그걸 천으로 받을지 빛으로 받을지는 기기의 몫이다.
#[derive(Clone, Debug, serde::Serialize)]
pub struct CurtainState {
    pub position: i64,
}

/// 공용 가전 하나. 히터·가습기·밥솥처럼 **켜고 끄는 것밖에 없는** 기기다.
///
/// 왜 기기마다 구조체를 두지 않는가:
///   가전이 열셋이고 앞으로 더 붙는다. 하나씩 타입을 만들면 기기를 달 때마다
///   mqtt.rs · api.rs · 화면을 모두 고쳐야 한다. 상태가 전원 하나뿐인 기기는
///   id 로 구분해서 한 자리에 모아 둔다. devices.json 에 등록된 것만 화면에
///   나가므로(그 판단은 api.rs 가 한다), 여기 남은 옛 retained 가 없는 기기를
///   있는 것처럼 만들지는 못한다.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ApplianceState {
    pub id: String,
    pub action: String,
}

/// TV. 다른 기기와 달리 **무엇을 띄우고 있는지**가 상태의 일부다.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TvState {
    pub action: String,
    /// home / movie / news / text
    pub content: String,
}

#[derive(Default)]
pub struct MqttState {
    pub room_states: Mutex<HashMap<String, RoomState>>,
    /// 등별 상태. 키는 "{room}/{light}".
    pub light_states: Mutex<HashMap<String, LightState>>,
    pub curtain_states: Mutex<HashMap<String, CurtainState>>,
    pub tv_states: Mutex<HashMap<String, TvState>>,
    /// 공용 가전 상태. 키는 기기 id("heater" 등).
    pub appliance_states: Mutex<HashMap<String, ApplianceState>>,
    pub aircon_states: Mutex<HashMap<String, FanState>>,
    pub washer_state: Mutex<WasherState>,
    pub induction_state: Mutex<InductionState>,
    pub dryer_state: Mutex<DryerState>,
    /// ESP32 노드별 온라인 여부. 각 노드가 LWT로 hos/state/node/{id}/availability에
    /// retained로 남기므로, 전원이 빠진 노드도 정확히 offline으로 보인다.
    pub node_availability: Mutex<std::collections::HashMap<String, bool>>,
}

/// 방/에어컨 상태(hos/state/#) 구독을 시작하는 백그라운드 태스크를 띄운다.
/// mock 모드면 실제 브로커에 연결하지 않는다.
pub fn start_state_listener(host: String, port: u16, mock: bool) -> Arc<MqttState> {
    let state = Arc::new(MqttState::default());

    if mock {
        tracing::info!("[상태 구독] mock 모드라 실제 브로커 구독은 건너뜀");
        return state;
    }

    let mut opts = MqttOptions::new("hos-core-state-listener", host, port);
    opts.set_keep_alive(Duration::from_secs(30));
    let (client, mut eventloop) = AsyncClient::new(opts, 50);

    // 최초 구독 요청 (재연결 시에는 아래 poll 루프에서 ConnAck을 보고 다시 구독한다)
    {
        let client = client.clone();
        tokio::spawn(async move {
            loop {
                match client.subscribe("hos/state/#", QoS::AtMostOnce).await {
                    Ok(_) => break,
                    Err(e) => {
                        tracing::warn!("[상태 구독] 구독 요청 실패, 2초 후 재시도: {e}");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        });
    }

    let poll_state = state.clone();
    let resub_client = client.clone();
    tokio::spawn(async move {
        loop {
            match eventloop.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    // **브로커에 붙을 때마다 들고 있던 상태를 비운다.**
                    //
                    // 왜: 가용성과 기기 상태는 전부 retained 로 올라와 있어서,
                    // 구독하는 순간 브로커가 다시 전부 보내준다. 그러니 비워도
                    // 살아 있는 것은 1초 안에 돌아온다. 반대로 비우지 않으면,
                    // 한 번 읽은 값이 **영원히** 남는다.
                    //
                    // 2026-11-09 에 이걸로 거짓말을 했다: mosquitto 를 재시작해
                    // 브로커에서 오래된 "online" 을 지웠는데도, 이 맵에 남아 있던
                    // home=online 때문에 웹 패널이 접속조차 안 된 ESP32 를
                    // 조작 가능한 것처럼 그렸다.
                    //
                    // 세탁기·건조기·인덕션은 **건드리지 않는다** — 도구가 직접
                    // 갱신하는 값이라 지우면 방금 켠 것이 꺼진 것처럼 보인다.
                    poll_state.node_availability.lock().await.clear();
                    poll_state.room_states.lock().await.clear();
                    poll_state.light_states.lock().await.clear();
                    poll_state.curtain_states.lock().await.clear();
                    poll_state.tv_states.lock().await.clear();
                    poll_state.appliance_states.lock().await.clear();
                    tracing::info!("[상태 구독] 브로커 접속 — 들고 있던 상태를 비우고 retained 로 다시 받는다");

                    // 재연결 후에는 구독이 초기화되므로 다시 구독한다.
                    let c = resub_client.clone();
                    tokio::spawn(async move {
                        let _ = c.subscribe("hos/state/#", QoS::AtMostOnce).await;
                    });
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    // 가용성 토픽은 JSON이 아니라 "online"/"offline" 평문이라 먼저 걸러낸다.
                    // hos/state/node/{id}/availability 형태.
                    if p.topic.starts_with("hos/state/node/") && p.topic.ends_with("/availability") {
                        let node = p
                            .topic
                            .trim_start_matches("hos/state/node/")
                            .trim_end_matches("/availability")
                            .to_string();
                        let text = String::from_utf8_lossy(&p.payload);
                        let online = text.trim() == "online";
                        poll_state.node_availability.lock().await.insert(node.clone(), online);
                        tracing::info!("[노드 가용성] {node} = {}", if online { "online" } else { "offline" });
                        continue;
                    }

                    if let Ok(payload) = serde_json::from_slice::<Value>(&p.payload) {
                        // 커튼도 room 을 달고 오므로 **조명보다 먼저** 걸러야 한다.
                        // 아래 room 분기에 걸리면 커튼 상태가 조명 상태를 덮어쓴다.
                        if payload.get("device").and_then(|v| v.as_str()) == Some("tv") {
                            if let Some(room) = payload.get("room").and_then(|v| v.as_str()) {
                                let action =
                                    payload.get("action").and_then(|v| v.as_str()).unwrap_or("off").to_string();
                                let content =
                                    payload.get("content").and_then(|v| v.as_str()).unwrap_or("home").to_string();
                                poll_state
                                    .tv_states
                                    .lock()
                                    .await
                                    .insert(room.to_string(), TvState { action, content });
                                tracing::info!("[상태 갱신] tv={room}");
                            }
                        } else if payload.get("device").and_then(|v| v.as_str()) == Some("appliance") {
                            // 공용 가전. id 가 없으면 어느 기기인지 알 수 없으니 버린다.
                            if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
                                let action =
                                    payload.get("action").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                                poll_state.appliance_states.lock().await.insert(
                                    id.to_string(),
                                    ApplianceState { id: id.to_string(), action },
                                );
                                tracing::info!("[상태 갱신] appliance={id}");
                            }
                        } else if payload.get("device").and_then(|v| v.as_str()) == Some("curtain") {
                            if let Some(room) = payload.get("room").and_then(|v| v.as_str()) {
                                let position = payload
                                    .get("position")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(0)
                                    .clamp(0, 100);
                                poll_state
                                    .curtain_states
                                    .lock()
                                    .await
                                    .insert(room.to_string(), CurtainState { position });
                                tracing::info!("[상태 갱신] curtain={room} {position}%");
                            }
                        } else if let (Some(room), Some(light)) = (
                            payload.get("room").and_then(|v| v.as_str()),
                            payload.get("light").and_then(|v| v.as_str()),
                        ) {
                            // 등 하나짜리 상태. **방 분기보다 먼저** 걸러야 한다 —
                            // 아래로 흘러가면 복도등 상태가 거실 방 요약을 덮어쓴다.
                            let action =
                                payload.get("action").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                            poll_state.light_states.lock().await.insert(
                                format!("{room}/{light}"),
                                LightState { room: room.to_string(), light: light.to_string(), action },
                            );
                            tracing::info!("[상태 갱신] light={room}/{light}");
                        } else if let Some(room) = payload.get("room").and_then(|v| v.as_str()) {
                            let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                            poll_state.room_states.lock().await.insert(room.to_string(), RoomState { action });
                            tracing::info!("[상태 갱신] room={room}");
                        } else if let Some(fan) = payload.get("fan").and_then(|v| v.as_str()) {
                            let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                            poll_state.aircon_states.lock().await.insert(fan.to_string(), FanState { action });
                            tracing::info!("[상태 갱신] aircon.{fan}");
                        } else if payload.get("device").and_then(|v| v.as_str()) == Some("dryer") {
                            let mut st = poll_state.dryer_state.lock().await;
                            if let Some(p) = payload.get("power").and_then(|v| v.as_str()) {
                                st.power = p.to_string();
                            }
                            st.progress = payload.get("progress").and_then(|v| v.as_i64());
                            tracing::info!("[상태 갱신] dryer");
                        } else if payload.get("device").and_then(|v| v.as_str()) == Some("washer") {
                            // 실제 세탁기 노드가 보고한 상태로 덮어쓴다(낙관적 추정보다 우선).
                            let mut st = poll_state.washer_state.lock().await;
                            if let Some(p) = payload.get("power").and_then(|v| v.as_str()) {
                                st.power = p.to_string();
                            }
                            st.running = payload.get("running").and_then(|v| v.as_bool());
                            if let Some(v) = payload.get("progress").and_then(|v| v.as_i64()) {
                                st.progress = Some(v);
                            }
                            if let Some(v) = payload.get("course").and_then(|v| v.as_str()) {
                                st.course = Some(v.to_string());
                            }
                            if let Some(v) = payload.get("door").and_then(|v| v.as_str()) {
                                st.door = Some(v.to_string());
                            }
                            tracing::info!("[상태 갱신] washer (실기 보고)");
                        } else if payload.get("device").and_then(|v| v.as_str()) == Some("induction") {
                            let mut st = poll_state.induction_state.lock().await;
                            st.action = payload.get("action").and_then(|v| v.as_str()).map(|s| s.to_string());
                            st.burners = payload
                                .get("burners")
                                .and_then(|b| b.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .map(|b| BurnerState {
                                            index: b.get("index").and_then(|v| v.as_i64()).unwrap_or(0),
                                            action: b
                                                .get("action")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("unknown")
                                                .to_string(),
                                            level: b.get("level").and_then(|v| v.as_i64()).unwrap_or(0),
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            tracing::info!("[상태 갱신] kitchen.induction ({}구)", st.burners.len());
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("[상태 구독] eventloop 에러(계속 재연결 시도): {e}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    });

    state
}

/// MQTT 메시지를 단발성으로 발행한다. mock 모드면 실제 브로커 없이 콘솔에만 출력한다.
/// 반환값은 발행 성공 여부이며, 실패하면 도구 실행 결과에 에러로 반영된다.
pub async fn publish(host: &str, port: u16, mock: bool, topic: &str, payload: &Value) -> Result<(), String> {
    let payload_str = payload.to_string();

    if mock {
        println!("[MOCK MQTT] topic={topic} payload={payload_str}");
        return Ok(());
    }

    let client_id = format!("hos-pub-{}", uuid::Uuid::new_v4());
    let mut opts = MqttOptions::new(client_id, host, port);
    opts.set_keep_alive(Duration::from_secs(5));
    let (client, mut eventloop) = AsyncClient::new(opts, 10);

    if let Err(e) = client.publish(topic, QoS::AtLeastOnce, false, payload_str.clone()).await {
        println!("[MQTT 발행 실패] topic={topic} broker={host}:{port} error={e}");
        return Err(e.to_string());
    }

    let wait_result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match eventloop.poll().await {
                Ok(Event::Incoming(Packet::PubAck(_))) => return Ok(()),
                Ok(_) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
    })
    .await;

    let _ = client.disconnect().await;

    match wait_result {
        Ok(Ok(())) => {
            println!("[MQTT 발행 성공] topic={topic} payload={payload_str}");
            Ok(())
        }
        Ok(Err(e)) => {
            println!("[MQTT 발행 실패] topic={topic} broker={host}:{port} error={e}");
            Err(e)
        }
        Err(_) => {
            println!("[MQTT 발행 실패] topic={topic} broker={host}:{port} error=timeout");
            Err("연결 타임아웃".to_string())
        }
    }
}
