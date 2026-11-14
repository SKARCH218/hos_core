//! 방/기기 등록 저장소 (devices.py 대응)
//!
//! config.py에 하드코딩되어 있던 방 목록을 JSON 파일로 옮긴 것을 그대로 이식했다.
//! 웹 패널(기기 관리 탭)에서 방/기기를 추가·삭제하면 이 파일이 갱신되고,
//! 에이전트는 다음 요청부터 바로 새 목록을 반영한다(agent.rs가 매 턴 다시 읽음).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    #[serde(rename = "type")]
    pub device_type: String,
    pub name: String,
    pub protocol: String,
    /// 패널에서 어느 방 아래 묶어 보여줄지. **표시 전용**이다.
    ///
    /// 독립 기기(에어컨·인덕션 등)는 전용 도구로 제어하므로 room 인자를 받지 않는다.
    /// 그래서 제어 경로는 건드리지 않고, Apple Home처럼 방 단위로 묶어 보여주기
    /// 위한 정보만 따로 둔다. 없으면 "기타"로 묶인다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// 이 기기를 실제로 맡은 노드 id (`hos/state/node/{id}/availability` 의 id).
    ///
    /// 조명이 보드 두 대(pico1 · pico2)로 나뉘면서 필요해졌다. 예전에는 화면이
    /// "조명은 home 노드가 맡는다"고 못박아 두었는데, 그러면 pico2 의 전원이
    /// 빠져도 창고 조명이 멀쩡히 조작 가능한 것처럼 보인다.
    /// 없으면 화면이 가용성을 판단하지 않는다(모르는 것을 아는 척하지 않는다).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// 켜고 끄는 것이 **무엇을 뜻하는지** 모델에게 한 줄로 알려주는 쪽지.
    ///
    /// 왜 필요한가: 공용 가전 도구(control_appliance)는 기기 이름만 보고 on/off 를
    /// 보낸다. 그런데 '가스차단기'는 켜는 쪽이 **잠그는** 쪽이고, '보일러'는 집을
    /// 따뜻하게 하는 기기라 '춥다'에 골라야 할 기기다. 이름만으로는 알 수 없고,
    /// 코드에 기기 이름을 박아 두면 다음에 기기를 더 달 때 또 코드를 고쳐야 한다.
    /// 없으면 아무것도 덧붙이지 않는다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Room {
    pub id: String,
    pub name: String,
    pub devices: Vec<Device>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceData {
    pub rooms: Vec<Room>,
    #[serde(default)]
    pub standalone_devices: Vec<Device>,
}

// smartthings는 아직 일반 사용자용 기기 추가 화면(드롭다운)에는 노출하지 않는다(app.js 참고).
// devices.json/API 레벨에서는 유효한 값으로 받아들여서, 하드코딩으로 등록하는 건 가능하게 해둔다.
//
// 자작 노드는 셋이고, HOS 입장에서 하는 일은 **전부 같다**(MQTT 발행).
// 그래도 값을 따로 두는 이유는 이 글자가 **화면과 인쇄물에 그대로 나가기** 때문이다.
// 거실 TV 는 UNO R4 WiFi + TFT 인데 protocol 이 "esp32" 로 적혀 있었고, 그 값을
// 읽은 인쇄물에 "ESP32"가 찍혔다. 쓰이지 않는 딱지가 아니라 주장이 되는 딱지다.
//   esp32   ESP32 (지금은 쓰는 기기가 없다 — Pico 로 전부 옮겼다)
//   pico    Raspberry Pi Pico W (릴레이 보드 2대 + 맨 Pico 2대)
//   uno_r4  Arduino UNO R4 WiFi + ILI9488 TFT — 거실 TV 화면
// 세 값 모두 protocol_gate 를 그대로 통과한다.
pub const VALID_PROTOCOLS: [&str; 5] = ["esp32", "pico", "uno_r4", "matter", "smartthings"];

#[derive(Debug)]
pub struct DeviceError(pub String);

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for DeviceError {}

fn default_devices() -> DeviceData {
    // 방은 "비어 있어도" 둔다 — 천장등을 빔프로젝터로 만들 예정이라 조명이 다시 들어온다.
    // 지금은 실제로 동작하는 기기만 보여준다(되는 것만 보여주자).
    let room = |r: &str| Some(r.to_string());
    let node = |n: &str| Some(n.to_string());
    DeviceData {
        rooms: vec![
            Room { id: "livingroom".into(), name: "거실".into(), devices: vec![] },
            Room { id: "kitchen".into(), name: "주방".into(), devices: vec![] },
            Room { id: "laundry".into(), name: "세탁실".into(), devices: vec![] },
        ],
        standalone_devices: vec![
            Device { id: "aircon".into(), device_type: "aircon".into(), name: "에어컨".into(),
                     protocol: "esp32".into(), room: room("livingroom"), node: node("home"), hint: None },
            Device { id: "induction".into(), device_type: "induction".into(), name: "인덕션".into(),
                     protocol: "esp32".into(), room: room("kitchen"), node: node("home"), hint: None },
            Device { id: "washer".into(), device_type: "washer".into(), name: "세탁기".into(),
                     protocol: "esp32".into(), room: room("laundry"), node: node("home"), hint: None },
            Device { id: "dryer".into(), device_type: "dryer".into(), name: "건조기".into(),
                     protocol: "esp32".into(), room: room("laundry"), node: node("home"), hint: None },
        ],
    }
}

/// 방/기기 id 규칙: 영문 소문자로 시작, 이후 영문 소문자/숫자/밑줄만 허용
/// (room id는 ESP32 펌웨어의 ROOM 값과 문자 그대로 일치해야 실제로 동작한다)
fn valid_id(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn validate_id(value: &str, label: &str) -> Result<String, DeviceError> {
    let value = value.trim();
    if !valid_id(value) {
        return Err(DeviceError(format!(
            "{label} id는 영문 소문자로 시작하는 영문 소문자/숫자/밑줄만 사용할 수 있습니다: '{value}'"
        )));
    }
    Ok(value.to_string())
}

fn validate_name(value: &str, label: &str) -> Result<String, DeviceError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(DeviceError(format!("{label} 이름을 입력해주세요.")));
    }
    Ok(value.to_string())
}

pub struct DeviceStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DeviceStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        DeviceStore { path: path.into(), lock: Mutex::new(()) }
    }

    fn write_atomic(&self, data: &DeviceData) -> std::io::Result<()> {
        // 쓰다가 죽어도 파일이 깨지지 않도록 임시 파일에 쓰고 원자적으로 교체한다.
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(data).expect("serialize devices"))?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn ensure_file(&self) {
        if !self.path.exists() {
            let _ = self.write_atomic(&default_devices());
        }
    }

    fn read_unlocked(&self) -> DeviceData {
        self.ensure_file();
        fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(default_devices)
    }

    /// devices.json을 읽어 반환한다. 파일이 없으면 기본 3개 방으로 새로 만든다.
    pub fn load(&self) -> DeviceData {
        let _g = self.lock.lock().unwrap();
        self.read_unlocked()
    }

    /// 등록된 방 id 목록. 지금은 테스트에서만 쓴다 — control_light 스키마는
    /// 조명이 **있는** 방만 적어야 해서 방 목록만으로는 모자라게 됐다.
    #[cfg(test)]
    pub fn get_room_ids(&self) -> Vec<String> {
        self.load().rooms.into_iter().map(|r| r.id).collect()
    }

    pub fn find_room<'a>(data: &'a DeviceData, room_id: &str) -> Option<&'a Room> {
        data.rooms.iter().find(|r| r.id == room_id)
    }

    pub fn find_standalone_device<'a>(data: &'a DeviceData, device_id: &str) -> Option<&'a Device> {
        data.standalone_devices.iter().find(|d| d.id == device_id)
    }

    pub fn add_room(&self, room_id: &str, name: &str) -> Result<DeviceData, DeviceError> {
        let room_id = validate_id(room_id, "방")?;
        let name = validate_name(name, "방")?;

        let _g = self.lock.lock().unwrap();
        let mut data = self.read_unlocked();
        if data.rooms.iter().any(|r| r.id == room_id) {
            return Err(DeviceError(format!("이미 존재하는 방 id입니다: {room_id}")));
        }
        data.rooms.push(Room { id: room_id, name, devices: vec![] });
        self.write_atomic(&data).map_err(|e| DeviceError(e.to_string()))?;
        Ok(data)
    }

    pub fn remove_room(&self, room_id: &str) -> Result<DeviceData, DeviceError> {
        let _g = self.lock.lock().unwrap();
        let mut data = self.read_unlocked();
        if !data.rooms.iter().any(|r| r.id == room_id) {
            return Err(DeviceError(format!("존재하지 않는 방입니다: {room_id}")));
        }
        data.rooms.retain(|r| r.id != room_id);
        self.write_atomic(&data).map_err(|e| DeviceError(e.to_string()))?;
        Ok(data)
    }

    pub fn add_device(
        &self,
        room_id: &str,
        device_id: &str,
        device_type: &str,
        name: &str,
        protocol: &str,
    ) -> Result<DeviceData, DeviceError> {
        let device_id = validate_id(device_id, "기기")?;
        let name = validate_name(name, "기기")?;
        let device_type = if device_type.trim().is_empty() { "light".to_string() } else { device_type.trim().to_string() };
        if !VALID_PROTOCOLS.contains(&protocol) {
            return Err(DeviceError(format!(
                "연결 방식(protocol)은 {} 중 하나여야 합니다: '{protocol}'",
                VALID_PROTOCOLS.join("/")
            )));
        }

        let _g = self.lock.lock().unwrap();
        let mut data = self.read_unlocked();
        let room = data
            .rooms
            .iter_mut()
            .find(|r| r.id == room_id)
            .ok_or_else(|| DeviceError(format!("존재하지 않는 방입니다: {room_id}")))?;
        if room.devices.iter().any(|d| d.id == device_id) {
            return Err(DeviceError(format!("이미 존재하는 기기 id입니다: {device_id}")));
        }
        room.devices.push(Device { id: device_id, device_type, name, protocol: protocol.to_string(),
                                   room: Some(room_id.to_string()), node: None, hint: None });
        self.write_atomic(&data).map_err(|e| DeviceError(e.to_string()))?;
        Ok(data)
    }

    pub fn remove_device(&self, room_id: &str, device_id: &str) -> Result<DeviceData, DeviceError> {
        let _g = self.lock.lock().unwrap();
        let mut data = self.read_unlocked();
        let room = data
            .rooms
            .iter_mut()
            .find(|r| r.id == room_id)
            .ok_or_else(|| DeviceError(format!("존재하지 않는 방입니다: {room_id}")))?;
        let before = room.devices.len();
        room.devices.retain(|d| d.id != device_id);
        if room.devices.len() == before {
            return Err(DeviceError(format!("존재하지 않는 기기입니다: {device_id}")));
        }
        self.write_atomic(&data).map_err(|e| DeviceError(e.to_string()))?;
        Ok(data)
    }

    pub fn add_standalone_device(
        &self,
        device_id: &str,
        device_type: &str,
        name: &str,
        protocol: &str,
    ) -> Result<DeviceData, DeviceError> {
        let device_id = validate_id(device_id, "기기")?;
        let name = validate_name(name, "기기")?;
        let device_type = device_type.trim();
        if device_type.is_empty() {
            return Err(DeviceError("기기 type을 입력해주세요.".into()));
        }
        if !VALID_PROTOCOLS.contains(&protocol) {
            return Err(DeviceError(format!(
                "연결 방식(protocol)은 {} 중 하나여야 합니다: '{protocol}'",
                VALID_PROTOCOLS.join("/")
            )));
        }

        let _g = self.lock.lock().unwrap();
        let mut data = self.read_unlocked();
        if data.standalone_devices.iter().any(|d| d.id == device_id) {
            return Err(DeviceError(format!("이미 존재하는 기기 id입니다: {device_id}")));
        }
        data.standalone_devices.push(Device {
            id: device_id,
            device_type: device_type.to_string(),
            name,
            protocol: protocol.to_string(),
            room: None,
            node: None,
            hint: None,
        });
        self.write_atomic(&data).map_err(|e| DeviceError(e.to_string()))?;
        Ok(data)
    }

    pub fn remove_standalone_device(&self, device_id: &str) -> Result<DeviceData, DeviceError> {
        let _g = self.lock.lock().unwrap();
        let mut data = self.read_unlocked();
        let before = data.standalone_devices.len();
        data.standalone_devices.retain(|d| d.id != device_id);
        if data.standalone_devices.len() == before {
            return Err(DeviceError(format!("존재하지 않는 기기입니다: {device_id}")));
        }
        self.write_atomic(&data).map_err(|e| DeviceError(e.to_string()))?;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> DeviceStore {
        let path = std::env::temp_dir().join(format!("hos_test_devices_{}.json", uuid::Uuid::new_v4()));
        DeviceStore::new(path)
    }

    #[test]
    fn default_devices_has_three_rooms_and_aircon_washer() {
        let store = temp_store();
        let data = store.load();
        assert_eq!(data.rooms.len(), 3);
        assert!(data.standalone_devices.iter().any(|d| d.id == "aircon"));
        assert!(data.standalone_devices.iter().any(|d| d.id == "washer"));
    }

    #[test]
    fn add_and_remove_room() {
        let store = temp_store();
        store.add_room("study", "서재").expect("add_room 성공해야 함");
        assert!(store.get_room_ids().contains(&"study".to_string()));

        let err = store.add_room("study", "서재2").unwrap_err();
        assert!(err.to_string().contains("이미 존재"));

        store.remove_room("study").expect("remove_room 성공해야 함");
        assert!(!store.get_room_ids().contains(&"study".to_string()));
    }

    #[test]
    fn add_device_rejects_invalid_protocol() {
        let store = temp_store();
        let err = store.add_device("livingroom", "light2", "light", "거실 조명2", "zigbee").unwrap_err();
        assert!(err.to_string().contains("protocol"));
    }

    #[test]
    fn smartthings_is_a_valid_protocol_value() {
        assert!(VALID_PROTOCOLS.contains(&"smartthings"));
        let store = temp_store();
        store
            .add_standalone_device("st_test", "light", "스마트싱스 테스트", "smartthings")
            .expect("smartthings protocol도 유효해야 함");
    }
}
