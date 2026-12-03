//! HOS 설정값 모음 (config.py 대응)

pub struct Config {
    // --- LM Studio (OpenAI 호환 API) 설정 ---
    pub lm_studio_base_url: String,
    pub lm_studio_api_key: String,
    pub lm_studio_model: String,

    // --- MQTT 브로커 설정 ---
    // 젯슨 핫스팟(wlP1p1s0, SSID: SKARCH-Jetson) 게이트웨이 IP.
    // ESP32도 같은 핫스팟에 붙어 이 주소로 접속하므로, 에이전트는 젯슨 위에서 실행해야 한다.
    pub mqtt_broker_host: String,
    pub mqtt_broker_port: u16,

    // true면 실제 브로커에 연결하지 않고 콘솔에 발행 내용만 출력한다 (브로커/ESP32 없이 테스트용)
    pub mqtt_mock_mode: bool,

    // --- 파일 경로 ---
    pub devices_file: String,
    pub whisper_model_path: String,
    pub piper_model_path: String,
    // systemd 등 최소 PATH 환경에서도 확실히 찾도록 절대 경로로 관리한다 (pip로 설치된
    // piper-tts 패키지의 콘솔 스크립트라 PATH에 ~/.local/bin이 없으면 "piper"만으로는 못 찾는다).
    pub piper_binary_path: String,

    // --- 웹 서버 ---
    pub bind_addr: String,
    pub bind_port: u16,
}

impl Config {
    pub fn load() -> Self {
        Config {
            // 맥북 mDNS 호스트명은 맥이 젯슨과 다른 네트워크에 있으면 해석이 안 된다.
            // 지금은 OpenVPN 터널(10.8.2.0/24)로 서로 연결되어 있어 터널 IP를 기본값으로 쓴다.
            // 맥/젯슨이 같은 LAN에 있을 때는 HOS_LM_STUDIO_BASE_URL 환경변수로 덮어쓰면 된다.
            lm_studio_base_url: std::env::var("HOS_LM_STUDIO_BASE_URL")
                .unwrap_or_else(|_| "http://10.8.2.100:1234/v1".to_string()),
            // 키는 코드에 두지 않는다. HOS_LM_STUDIO_API_KEY 환경변수나 웹 패널 설정에서 넣는다.
            // 비어 있으면 인증이 필요 없는 로컬 LM Studio로 보고 그대로 요청하고,
            // 원격 STT/TTS처럼 키가 꼭 필요한 경로는 키가 있을 때만 켜진다.
            lm_studio_api_key: std::env::var("HOS_LM_STUDIO_API_KEY").unwrap_or_default(),
            lm_studio_model: std::env::var("HOS_LM_STUDIO_MODEL")
                .unwrap_or_else(|_| "openai/gpt-oss-20b".to_string()),

            mqtt_broker_host: std::env::var("HOS_MQTT_HOST").unwrap_or_else(|_| "10.0.0.1".to_string()),
            mqtt_broker_port: std::env::var("HOS_MQTT_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1883),
            mqtt_mock_mode: std::env::var("HOS_MQTT_MOCK")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),

            devices_file: std::env::var("HOS_DEVICES_FILE").unwrap_or_else(|_| "devices.json".to_string()),
            whisper_model_path: std::env::var("HOS_WHISPER_MODEL")
                .unwrap_or_else(|_| "models/whisper/ggml-small-q5_1.bin".to_string()),
            piper_model_path: std::env::var("HOS_PIPER_MODEL")
                .unwrap_or_else(|_| "models/piper/ko_KR-kss-medium.onnx".to_string()),
            piper_binary_path: std::env::var("HOS_PIPER_BIN").unwrap_or_else(|_| {
                let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
                format!("{home}/.local/bin/piper")
            }),

            bind_addr: std::env::var("HOS_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0".to_string()),
            bind_port: std::env::var("HOS_BIND_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5443),
        }
    }
}
