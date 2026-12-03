mod activity;
mod agent;
mod automation;
mod api;
mod config;
mod devices;
mod logbuf;
mod auth;
mod mail;
mod mcp;
mod mqtt;
mod nodered;
mod os_control;
mod ical;
mod proactive;
mod settings;
mod stt;
mod system;
mod tools;
mod tts;

use std::sync::Arc;

use api::AppState;
use config::Config;
use devices::DeviceStore;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// HTTPS용 자체 서명 인증서를 준비한다.
///
/// 브라우저의 마이크 접근(getUserMedia)은 보안 컨텍스트(HTTPS 또는 localhost)에서만 허용되므로
/// HTTPS가 필수다. 인증서는 한 번 만들어 디스크에 저장하고 재시작할 때 그대로 다시 쓴다.
///
/// 매번 새로 만들면 재시작할 때마다 인증서가 바뀌어서, 브라우저에 등록해 둔 "이 사이트 신뢰"
/// 예외가 무효가 되고 사용자가 보안 경고를 매번 다시 넘겨야 한다. 그래서 파일로 고정한다.
/// 제조사 도메인으로 발급받은 **진짜 인증서**가 있으면 그걸 쓴다.
///
/// HOS는 집집마다 설치되는 제품이므로, 사용자가 도메인을 사서 등록하는 구조일 수
/// 없다. 대신 제품이 도메인을 하나 갖고 기기마다 하위 도메인과 인증서를 발급한다
/// (Plex의 `*.plex.direct`, Tailscale의 `*.ts.net`과 같은 방식).
/// 발급받은 인증서는 아래 경로에 두면 된다.
///
/// 자체 서명과 달리 브라우저 경고가 없고, 그래야만 **서비스 워커 등록(PWA 설치)과
/// iOS 마이크 접근**이 열린다. 자체 서명에서는 브라우저가 서비스 워커를 막는다
/// (실측: "An SSL certificate error occurred when fetching the script").
fn load_managed_cert(dir: &std::path::Path) -> Option<(Vec<u8>, Vec<u8>)> {
    let cert = dir.join("tls/fullchain.pem");
    let key = dir.join("tls/privkey.pem");
    match (std::fs::read(&cert), std::fs::read(&key)) {
        (Ok(c), Ok(k)) if !c.is_empty() && !k.is_empty() => {
            tracing::info!("[초기화] 발급받은 TLS 인증서를 사용합니다 ({})", cert.display());
            Some((c, k))
        }
        _ => None,
    }
}

fn load_or_create_cert(dir: &std::path::Path) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    // 1순위: 제조사 도메인으로 발급받은 인증서.
    if let Some(pair) = load_managed_cert(dir) {
        return Ok(pair);
    }

    // 2순위: 예전에 만들어 둔 자체 서명 인증서.
    let cert_path = dir.join("tls-cert.pem");
    let key_path = dir.join("tls-key.pem");

    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        if !cert.is_empty() && !key.is_empty() {
            tracing::info!("[초기화] 기존 TLS 인증서를 재사용합니다 ({})", cert_path.display());
            return Ok((cert, key));
        }
    }

    // 접속에 실제로 쓰는 이름/주소를 모두 넣어야 이름 불일치 경고가 겹치지 않는다.
    // (자체 서명이라 "신뢰할 수 없음" 경고 자체는 남지만, 한 번 예외 처리하면 계속 유지된다)
    //
    // 젯슨이 붙는 네트워크가 자주 바뀌어서(핫스팟/VPN/행사장 WiFi) IP를 하드코딩하면
    // 옮길 때마다 인증서를 다시 만들어야 한다. 그래서 현재 이 기기의 IP를 전부 긁어 넣는다.
    let mut subject_alt_names = vec![
        "localhost".to_string(),
        "hos.local".to_string(),
        "127.0.0.1".to_string(),
    ];
    // 이 기기의 mDNS 이름(<호스트명>.local)도 넣는다. 특정 이름을 코드에 박아두지 않는다.
    if let Ok(out) = std::process::Command::new("hostname").output() {
        let host = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let mdns = format!("{host}.local");
        if !host.is_empty() && !subject_alt_names.iter().any(|s| s == &mdns) {
            subject_alt_names.push(mdns);
        }
    }
    match std::process::Command::new("hostname").arg("-I").output() {
        Ok(out) => {
            let ips = String::from_utf8_lossy(&out.stdout);
            for ip in ips.split_whitespace() {
                // IPv4만. IPv6는 지금 쓰지 않는다.
                if ip.contains(':') || subject_alt_names.iter().any(|s| s == ip) {
                    continue;
                }
                subject_alt_names.push(ip.to_string());
            }
        }
        Err(e) => tracing::warn!("[초기화] 로컬 IP 조회 실패, 기본 이름만 인증서에 넣습니다: {e}"),
    }
    tracing::warn!(
        "[초기화] 발급 인증서가 없어 자체 서명으로 기동합니다. \
브라우저 경고가 뜨고 PWA 설치·iOS 마이크가 막힙니다 (tls/fullchain.pem, tls/privkey.pem 배치 시 자동 전환)."
    );
    tracing::info!("[초기화] 인증서 대상 주소: {}", subject_alt_names.join(", "));
    let certified_key = rcgen::generate_simple_self_signed(subject_alt_names)?;
    let cert_pem = certified_key.cert.pem().into_bytes();
    let key_pem = certified_key.key_pair.serialize_pem().into_bytes();

    if let Err(e) = std::fs::write(&cert_path, &cert_pem) {
        tracing::warn!("[초기화] 인증서 저장 실패(이번 실행에서만 유효): {e}");
    } else {
        let _ = std::fs::write(&key_path, &key_pem);
        // 개인키는 소유자만 읽을 수 있게 한다.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
        tracing::info!("[초기화] 새 TLS 인증서를 만들어 저장했습니다 ({})", cert_path.display());
    }

    Ok((cert_pem, key_pem))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // 콘솔 출력(기존 동작)은 그대로 두고, 같은 이벤트를 메모리 링 버퍼에도 흘려보낸다.
    // 대시보드의 "실시간 로그" 패널이 GET /api/logs로 이 버퍼를 읽어 그린다.
    let logs = logbuf::LogBuffer::new(logbuf::LOG_CAPACITY);
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::LevelFilter::INFO)
        .with(tracing_subscriber::fmt::layer())
        .with(logbuf::LogLayer::new(logs.clone()))
        .init();

    let cfg = Config::load();
    tracing::info!("[초기화] HOS 코어 시작");

    let devices = DeviceStore::new(cfg.devices_file.clone());

    // settings.json은 devices.json 옆에 둔다. 파일이 없으면 지금 Config 값(환경변수/기본값)으로
    // 시드해서 만들고, 있으면 그 파일이 우선한다.
    let settings_path = std::path::PathBuf::from(&cfg.devices_file).with_file_name("settings.json");
    let settings = std::sync::Arc::new(settings::SettingsStore::bootstrap(
        settings_path,
        settings::Settings::from_config(&cfg),
    ));

    tracing::info!("[초기화] MQTT 상태 구독 시작");
    let mqtt_state = mqtt::start_state_listener(cfg.mqtt_broker_host.clone(), cfg.mqtt_broker_port, cfg.mqtt_mock_mode);

    tracing::info!("[초기화] Whisper STT 모델 로딩 중 ({})...", cfg.whisper_model_path);
    let whisper_model_path = cfg.whisper_model_path.clone();
    let stt = tokio::task::spawn_blocking(move || stt::Stt::load(&whisper_model_path)).await??;
    tracing::info!("[초기화] Whisper 모델 로딩 완료");

    // MCP 서버들을 띄우고 도구 목록을 받아온다. 서버가 없거나 실패해도 나머지 기능은 정상 동작한다.
    let mcp_path = std::path::PathBuf::from(&cfg.devices_file).with_file_name("mcp_servers.json");
    let mcp = mcp::McpManager::load(mcp_path);
    mcp.connect_all().await;

    // 계정 저장소. users.json이 없으면 최초 설정(마스터 계정 만들기) 상태로 시작한다.
    let users_path = std::path::PathBuf::from(&cfg.devices_file).with_file_name("users.json");
    let auth_store = std::sync::Arc::new(auth::AuthStore::load(users_path));
    if auth_store.needs_setup() {
        tracing::warn!("[인증] 계정이 없습니다. 웹 패널에서 마스터 계정을 먼저 만들어 주세요.");
    }

    // 능동 제어용 일정 저장소. 사용자가 직접 등록한 "명시적 정보"만 근거로 쓴다.
    let events_path = std::path::PathBuf::from(&cfg.devices_file).with_file_name("events.json");
    let events = proactive::EventStore::load(events_path);
    let proactive_state = std::sync::Arc::new(proactive::ProactiveState::default());

    let agent = agent::HosAgent::new(&settings.get());

    let pending_cmd = Arc::new(os_control::PendingCommands::default());

    // 화면 한 쪽에 흐르는 기록이라 길 필요가 없다. 최근 40칸이면 한 화면을 넘긴다.
    let activity = Arc::new(activity::ActivityLog::new(40));

    // 받은 편지함 감시. 재부팅하면 기억이 비워지고, 첫 조회는 알리지 않는다.
    let mail_watcher = Arc::new(mail::MailWatcher::default());

    let state = Arc::new(AppState {
        cfg, devices, settings, agent, mqtt_state, stt, logs, mcp,
        auth: auth_store, events, proactive: proactive_state, pending_cmd, activity,
        mail: mail_watcher,
    });

    // 능동 제어 루프: 주기적으로 상황을 살피고, 말을 걸 만하면 제안을 만들어 둔다.
    // 절대 스스로 기기를 건드리지 않는다 — 수락은 /api/suggestion/accept에서만 일어난다.
    {
        // 상황을 다시 살피는 주기.
        //
        // 부스 시연 기준으로 잡았다. 관람객이 인덕션을 켜고 제안이 뜰 때까지
        // 서서 기다리는 시간이므로, 3분은 "아무 일도 안 일어난다"로 느껴진다.
        // 실제 집에서는 더 길어도 되지만 짧다고 성가시지는 않다 —
        // 같은 상황은 한 번만 제안하고(ProactiveState::already_handled),
        // 상황이 사라져야 다시 제안하기 때문이다.
        const DETECT_INTERVAL_SECS: u64 = 30;
        // 대기 중인 제안이 이만큼 서 있었으면 새 상황에 자리를 내준다.
        // 부스에는 제안을 눌러 치울 사람이 없어서, 이게 없으면 먼저 뜬 제안
        // 하나가 그 뒤의 모든 알림을 막는다(메일 시연이 통째로 죽는다).
        // 2분은 관람객이 읽기에 넉넉하고, 다음 시연을 기다리기엔 짧다.
        const SUGGESTION_STALE: std::time::Duration = std::time::Duration::from_secs(120);
        // 기동 직후엔 MQTT 상태가 아직 안 모였을 수 있어 한 번만 더 기다린다.
        const STARTUP_GRACE_SECS: u64 = 45;

        let st = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(STARTUP_GRACE_SECS)).await;
            loop {
                // 상황을 먼저 찾는다. 찾는 것 자체는 기기 상태를 읽는 일이라 싸다 —
                // 돈이 드는 것은 그 뒤의 모델 호출이고, 그건 한 건만 한다.
                //
                // 전에는 '제안이 서 있으면' 찾지도 않고 건너뛰었다. 그래서 일정
                // 알림 하나가 자리를 잡으면, 인덕션을 켜도 2분 동안 아무 말이
                // 없었다. 집이 눈치챈 게 아니라 줄을 서 있던 것이다.
                let situations =
                    proactive::detect_situations(&st.events, &st.devices, &st.mqtt_state, &st.mail)
                        .await;
                // 사라진 상황(예: 인덕션을 껐다)은 기억에서 지운다. 다시 켜면 또 알린다.
                let active: std::collections::HashSet<String> =
                    situations.iter().map(|s| s.key.clone()).collect();
                st.proactive.forget_absent(&active).await;

                let fresh = st.proactive.has_fresh_suggestion(SUGGESTION_STALE).await;
                {
                    for sit in situations {
                        if st.proactive.already_handled(&sit.key).await {
                            continue;
                        }
                        // 갓 세운 제안은 지켜 준다 — 사용자가 못 본 것을 날리지 않는다.
                        // 다만 **방금 일어난 일**은 기다리지 않는다.
                        if fresh && !sit.urgent {
                            continue;
                        }
                        tracing::info!("[능동] 상황 감지: {}", sit.context);
                        match st
                            .agent
                            .propose(&sit.context, &st.devices, &st.settings, &st.mqtt_state, &st.events)
                            .await
                        {
                            agent::Proposal::Speak { text, actions } => {
                                tracing::info!(
                                    "[능동] {}: {text}",
                                    if actions.is_empty() { "알림" } else { "제안" }
                                );
                                if let Some(old) = st.proactive.get().await {
                                    // 조용히 지우지 않는다. 사라진 제안을 찾을 수 있어야 한다.
                                    tracing::info!("[능동] 오래 서 있던 제안을 비켰습니다: {}", old.text);
                                }
                                st.activity.proactive(&text, &sit.reason);
                                st.proactive.set(proactive::new_suggestion(text, sit.reason, actions)).await;
                            }
                            agent::Proposal::Silent { reason } => {
                                // 말을 안 걸기로 한 것도 판단이다. 화면에 남긴다.
                                tracing::info!("[능동] 말하지 않기로 함: {reason}");
                                st.activity.judged(&reason);
                            }
                            agent::Proposal::Nothing => {}
                        }
                        // 말을 걸었든 아니든 같은 상황으로 반복해서 깨우지 않는다.
                        st.proactive.mark_handled(&sit.key, sit.repeat_on_recurrence).await;
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(DETECT_INTERVAL_SECS)).await;
            }
        });
    }

    // ── 구글 캘린더 동기화 ────────────────────────────────────────────
    // 기획서는 "에이전트가 일정을 읽고 먼저 제안한다"고 했는데, 지금까지 일정은
    // 사람이 말로 넣은 것뿐이었다. 사용자가 이미 쓰고 있는 캘린더를 읽어야
    // "집이 내 사정을 안다"가 성립한다.
    {
        // 캘린더는 자주 안 바뀐다. 10분이면 충분하고, 남의 서버를 두드리는 일이라
        // 더 자주 할 이유가 없다.
        const CALENDAR_INTERVAL_SECS: u64 = 600;
        // 계속 실패하면 주기를 늘린다(최대 1시간).
        //
        // 캘린더를 공개로 바꾸기 전에는 매번 404 가 나는데, 10분마다 같은 경고가
        // 쌓이면 화면의 로그 칸에서 **진짜 일어난 일이 밀려난다**. 안 되는 것을
        // 같은 목소리로 반복해 말하는 건 알림이 아니라 소음이다.
        const CALENDAR_MAX_BACKOFF_SECS: u64 = 3600;
        let st = state.clone();
        tokio::spawn(async move {
            let mut wait = CALENDAR_INTERVAL_SECS;
            let mut fails: u32 = 0;
            loop {
                let url = st.settings.get().calendar_ics_url;
                if !url.trim().is_empty() {
                    match ical::sync_once(&url, &st.events).await {
                        Ok(n) => {
                            tracing::info!("[캘린더] 일정 {n}건을 들여왔습니다");
                            fails = 0;
                            wait = CALENDAR_INTERVAL_SECS;
                        }
                        // 캘린더가 안 되는 건 집이 멈출 일이 아니다. 계속 돈다.
                        Err(e) => {
                            fails += 1;
                            // 처음 세 번만 또렷하게 알리고, 그 뒤로는 조용히 물러난다.
                            if fails <= 3 {
                                tracing::warn!("[캘린더] 동기화 실패({fails}회): {e}");
                                if fails == 3 {
                                    tracing::warn!(
                                        "[캘린더] 같은 실패가 이어져 확인 주기를 늘립니다. \
구글 캘린더 설정에서 '공개 사용 설정'을 켜거나 비공개 주소(iCal)를 넣어 주세요."
                                    );
                                }
                            }
                            wait = (wait * 2).min(CALENDAR_MAX_BACKOFF_SECS);
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            }
        });
    }

    // ── 메일 감시 ─────────────────────────────────────────────────
    // 메일이 오면 에이전트를 깨운다. **말을 걸지 말지는 에이전트가 정한다** —
    // 규칙은 "왔다"만 알리고, 판단은 proactive.rs 의 speak_to_user / stay_silent 다.
    {
        // 1분. 메일에서 중요한 건 "방금 왔다"라서 캘린더(10분)만큼 느긋할 수 없고,
        // 이보다 자주 두드리는 건 남의 메일 서버에 실례다.
        const MAIL_INTERVAL_SECS: u64 = 60;
        // 계속 실패하면 주기를 늘린다. 틀린 비밀번호로 1분마다 로그인을 시도하면
        // 로그가 경고로 뒤덮여 **진짜 일어난 일이 밀려난다**(캘린더에서 겪었다).
        const MAIL_MAX_BACKOFF_SECS: u64 = 1800;
        let st = state.clone();
        tokio::spawn(async move {
            let mut wait = MAIL_INTERVAL_SECS;
            let mut fails: u32 = 0;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                let Some(acct) = mail::Account::from_settings(&st.settings.get()) else {
                    // 꺼져 있거나 설정이 덜 됐다. 조용히 기다린다 —
                    // 설정을 켜면 다음 차례에 저절로 집힌다.
                    wait = MAIL_INTERVAL_SECS;
                    continue;
                };
                match mail::poll_once(&acct, &st.mail).await {
                    Ok(n) => {
                        if n > 0 {
                            tracing::info!("[메일] 새 메일 {n}건을 에이전트에게 넘겼습니다");
                        }
                        fails = 0;
                        wait = MAIL_INTERVAL_SECS;
                    }
                    // 메일이 안 되는 건 집이 멈출 일이 아니다. 계속 돈다.
                    Err(e) => {
                        fails += 1;
                        if fails <= 3 {
                            tracing::warn!("[메일] 확인 실패({fails}회): {e}");
                            if fails == 3 {
                                tracing::warn!("[메일] 같은 실패가 이어져 확인 주기를 늘립니다. 설정 화면의 '메일 연결 확인'으로 계정을 점검해 주세요.");
                            }
                        }
                        wait = (wait * 2).min(MAIL_MAX_BACKOFF_SECS);
                    }
                }
            }
        });
    }

    // 늘 같은 대답("네, 말씀하세요.")을 미리 만들어 둔다.
    // 안 해두면 전시장에서 처음 부른 사람만 2.3초를 기다린다.
    {
        let st = state.clone();
        tokio::spawn(async move { api::warm_fixed_speech(&st).await; });
    }

    let bind_addr = state.cfg.bind_addr.clone();
    let bind_port = state.cfg.bind_port;
    // devices.json / settings.json과 같은 디렉터리에 인증서를 둔다.
    let state_dir = std::path::PathBuf::from(&state.cfg.devices_file)
        .parent()
        .map(|p| p.to_path_buf())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let app = api::build_router(state);

    let (cert_pem, key_pem) = load_or_create_cert(&state_dir)?;
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem(cert_pem, key_pem).await?;

    let addr: std::net::SocketAddr = format!("{bind_addr}:{bind_port}").parse()?;

    // 제조사 도메인 방식에서 이 기기가 받는 하위 도메인.
    // HOS_DOMAIN이 설정돼 있으면 그 아래, 없으면 IP로 안내한다.
    let device = system::device_id();
    let panel_url = match std::env::var("HOS_DOMAIN") {
        Ok(d) if !d.trim().is_empty() => format!("https://{device}.{}:{bind_port}", d.trim()),
        _ => format!("https://<젯슨 IP>:{bind_port}"),
    };

    println!("{}", "=".repeat(58));
    println!("  HOS 코어 (Rust)");
    println!("  기기 주소: {panel_url}");
    println!("  동반 앱  : {panel_url}/app.html");
    println!("{}", "=".repeat(58));
    tracing::info!("[초기화] 기기 id = {device}");

    // TV(UNO R4)가 화면 그림을 받아갈 평문 HTTP 리스너.
    //
    // 본 서버와 분리한 이유: 이 포트에는 **그림을 내주는 길 하나만** 있다.
    // 같은 라우터를 평문으로 한 번 더 열면 API 까지 평문으로 열리게 된다.
    {
        const TV_PORT: u16 = 8080;
        let tv_addr: std::net::SocketAddr = format!("{bind_addr}:{TV_PORT}").parse()?;
        tokio::spawn(async move {
            match tokio::net::TcpListener::bind(tv_addr).await {
                Ok(l) => {
                    tracing::info!("[TV] 화면 그림 제공: http://{tv_addr}/tv/<이름>");
                    if let Err(e) = axum::serve(l, api::build_tv_router()).await {
                        tracing::error!("[TV] 그림 제공이 멈췄습니다: {e}");
                    }
                }
                // 이 포트가 막혀도 집은 그대로 돌아가야 한다. TV 화면만 비어 있을 뿐이다.
                Err(e) => tracing::warn!("[TV] {TV_PORT} 포트를 열지 못했습니다: {e}"),
            }
        });
    }

    // 접속 IP를 핸들러까지 전달해야 "집 안(핫스팟)에서 온 요청인가"를 판별할 수 있다.
    // into_make_service()만 쓰면 ConnectInfo가 비어서 모든 요청이 외부로 취급된다.
    axum_server::bind_rustls(addr, tls_config)
        .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .await?;

    Ok(())
}
