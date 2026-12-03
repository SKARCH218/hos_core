<p align="center">
  <img src="docs/brand/HOS-로고-전체.svg" alt="HOS" height="96">
</p>

# HOS — 집의 운영체제

> 리모컨이 아니라 **집을 이해하고 먼저 제안하는 온디바이스 AI 홈 에이전트.**
> 로컬 LLM이 사람의 말을 듣고, 스스로 도구를 골라 집 안의 기기를 제어합니다.

2026 영마이스터 학술제(전국마이스터고등학교 교장협의회) **IT·SW·로봇 부문 전국 4위(동상)** 출품작.

---

## 무엇인가

HOS는 Jetson 위에서 돌아가는 홈 에이전트 코어(`hos_core`)입니다. 조명·커튼·TV·에어컨·인덕션·세탁기·건조기 같은 기기를
자연어와 음성으로 제어하고, 시키기 전에 먼저 제안하며, 집 컴퓨터 자체까지 다룹니다.
클라우드 없이 집 안(로컬 네트워크)에서 모든 추론과 제어가 끝나도록 설계했습니다.

### 핵심 기능

| 기능 | 설명 |
|---|---|
| **LLM 에이전트** | LM Studio(OpenAI 호환 API)의 로컬 모델이 명령을 이해하고 `tool_calls`로 도구를 골라 실행. 모든 호출이 끝날 때까지 루프 후 자연어로 답변 |
| **음성 호출** | 브라우저/폰에서 호출어 감지 → 말의 시작·끝 검출 → Whisper(whisper.cpp) STT → 에이전트 → Piper TTS 응답 |
| **기기 제어** | MQTT로 ESP32 · Raspberry Pi Pico W 보드에 명령 발행. 발행마다 브로커 PubAck를 확인해 성공/실패를 사용자에게 정확히 안내 |
| **능동 제어** | 사용자가 등록한 일정·현재 시각·기기 상태만 근거로 상황을 감지하고, LLM이 제안 문구와 실행 도구를 구성. **사용자가 수락해야만 실행** |
| **자동화 생성** | "매일 밤 11시에 안방 불 꺼줘" → 에이전트가 Node-RED 플로우를 만들고 HOS가 검증 후 배포. 이후엔 HOS가 꺼져도 동작 |
| **집 컴퓨터 제어** | 디스크·서비스 상태 조회, 파일 정리 등. 셸 없이 `argv`로만 실행하고 읽기 전용만 즉시 허용, 나머지는 사용자 승인 |
| **MCP 클라이언트** | 외부 MCP 서버의 도구를 에이전트 도구 목록에 합류 |
| **일정 · 메일 연동** | 구글 캘린더(공개 iCal 주소), IMAP 새 메일이 "상황"으로 올라와 능동 제안의 재료가 됨 |
| **관제 · 투명성** | 웹 관제 콘솔(CPU·RAM·온도 등 실측값), 에이전트가 *무엇을 듣고 어떤 도구를 골랐는지* 활동 기록으로 시각화 |
| **다중 클라이언트** | 웹 패널 · 모바일 PWA · 키오스크(Jetson 모니터) · TV 화면 |

## 아키텍처

```
 ┌─────────────┐   음성/텍스트    ┌──────────────────────────── Jetson ─────────────────────────────┐
 │ 웹 · 폰 PWA │ ───────────────▶ │  hos_core (Rust · axum · HTTPS)                                   │
 │ 키오스크    │ ◀─────────────── │   ├─ stt.rs   Whisper (whisper-rs)                                │
 └─────────────┘   응답/제안      │   ├─ agent.rs LLM 에이전트 루프 ──▶ LM Studio (gpt-oss 계열 등)   │
                                  │   ├─ tools.rs 기기·일정·시스템 도구                                │
                                  │   ├─ proactive.rs 능동 제안 (상황 감지 → LLM → 사용자 수락)       │
                                  │   ├─ automation.rs → Node-RED Admin API                           │
                                  │   ├─ mcp.rs   외부 MCP 서버 도구                                   │
                                  │   ├─ tts.rs   Piper (ko_KR-kss)                                   │
                                  │   └─ mqtt.rs  ───────────────┐                                    │
                                  └──────────────────────────────┼────────────────────────────────────┘
                                                                 ▼ MQTT
                                          ESP32 · Raspberry Pi Pico W 보드 (조명 · 커튼 · TV · 에어컨 · 인덕션 · 세탁기 · 건조기 …)
```

## 설계 원칙

- **몰래 학습하지 않는다.** 생활 패턴을 추론하지 않고, 사용자가 직접 등록한 *명시적 정보*만 근거로 삼습니다.
- **먼저 제안하되, 스스로 실행하지 않는다.** 능동 제어는 제안까지만 만들고, 실행은 항상 사용자 수락 뒤입니다.
- **규칙은 감지, LLM은 판단·작문.** 규칙이 상황을 감지하고 LLM이 문구와 도구를 정합니다. 매 분 LLM을 깨우지 않으면서 "에이전트가 판단한다"는 전제를 지킵니다.
- **LLM에게 셸을 줄 때는 가드레일 세 겹.**
  1. `sh -c` 없이 `argv` 배열로 직접 실행 → `;` `&&` `|` `$(...)` 체이닝이 문법적으로 불가능
  2. 읽기 전용 명령만 즉시 실행, 나머지는 사용자 승인
  3. 설정·계정·세션·개인키 파일은 읽기 명령이라도 거부(내용이 LLM 컨텍스트와 화면에 노출되는 것을 차단)
- **가짜 숫자를 보여주지 않는다.** 읽을 수 없는 센서 값은 `null`로 두고 화면에서 카드를 숨깁니다.
- **집 안 = 신뢰.** 집 네트워크(핫스팟)·루프백에서 온 요청은 로그인 없이 조회·제어, 그 밖(VPN·외부)은 로그인 필요. 비밀번호는 argon2로 해싱.
- **제품으로 설치되는 구조.** 사용자가 도메인을 사지 않아도 되도록 기기별 하위 도메인 인증서 구조를 전제(자체 서명 인증서로 폴백). HTTPS는 브라우저 마이크 접근과 PWA 서비스 워커에 필수입니다.

## 기술 스택

- **코어** Rust 2021 · tokio · axum 0.8(HTTPS/WebSocket) · rumqttc(MQTT) · whisper-rs · rust-embed(정적 파일 내장)
- **AI** LM Studio(OpenAI 호환) · async-openai · Whisper(ggml) · Piper TTS
- **자동화** Node-RED(+ 커스텀 노드 `nodered-nodes/`: 조명 · 에어컨 · 세탁기)
- **프런트** 바닐라 JS 웹 패널 · 모바일 PWA · 키오스크 · TV 렌더링
- **하드웨어** NVIDIA Jetson, ESP32, Raspberry Pi Pico W 릴레이 보드

## 디렉터리

```
src/            Rust 코어 (agent · tools · proactive · automation · mcp · mqtt · stt · tts · auth · api …)
static/         웹 패널 · 모바일 PWA · 키오스크 · 호출어 게이트(wake-gate.js)
nodered-nodes/  HOS용 Node-RED 커스텀 노드
scripts/        점검·시연 스크립트 (demo-check · relay/pico-sweep · kiosk · 인증서 발급 · 로컬 DNS)
docs/           기기 데이터시트(csv)와 사용법, 브랜드 에셋, 방/기기 등록 예시
tests/voice/    음성 명령 샘플 wav
```

기기를 늘릴 때는 `docs/기기-데이터시트.csv`를 채우면 등록·배선·점검표까지 반영됩니다. 자세한 칸 설명은
[`docs/기기-데이터시트-쓰는법.md`](docs/기기-데이터시트-쓰는법.md) 참고.

## 실행

필요한 것: Rust 툴체인, LM Studio(또는 OpenAI 호환 서버), Whisper ggml 모델, Piper 바이너리·모델,
MQTT 브로커, (자동화 사용 시) Node-RED.

```bash
# 하드웨어·브로커 없이 동작 확인 (MQTT 발행을 콘솔에만 출력)
HOS_MQTT_MOCK=1 cargo run --release
```

서버는 기본적으로 `https://<호스트>:5443` 에서 열립니다.

| 환경변수 | 기본값 | 설명 |
|---|---|---|
| `HOS_LM_STUDIO_BASE_URL` | (코드 참고) | LLM 서버 주소 |
| `HOS_LM_STUDIO_API_KEY` | (비어 있음) | LLM 서버 키. 코드에 기본값이 없으며, 환경변수나 웹 패널 설정에서 넣는다. 비어 있으면 인증 없는 로컬 LM Studio로 간주하고, 키가 필요한 원격 STT/TTS는 꺼져 있다 |
| `HOS_LM_STUDIO_MODEL` | `openai/gpt-oss-20b` | 사용 모델 |
| `HOS_MQTT_HOST` / `HOS_MQTT_PORT` | `10.0.0.1` / `1883` | MQTT 브로커 |
| `HOS_MQTT_MOCK` | `false` | `1`이면 실제 발행 없이 콘솔 출력 |
| `HOS_DEVICES_FILE` | `devices.json` | 방/기기 등록 파일 |
| `HOS_WHISPER_MODEL` | `models/whisper/ggml-small-q5_1.bin` | STT 모델 |
| `HOS_PIPER_MODEL` / `HOS_PIPER_BIN` | `models/piper/ko_KR-kss-medium.onnx` / `~/.local/bin/piper` | TTS |
| `HOS_BIND_ADDR` / `HOS_BIND_PORT` | `0.0.0.0` / `5443` | 바인드 주소 |

시연 전 점검은 `scripts/demo-check.py`로 한 번에 돌릴 수 있습니다. 말로 명령했을 때 기기가 실제로 반응하는지(IoT·TV·가전), 없는 기기를 켰다고 거짓말하지 않는지, 막아야 할 경로가 막혀 있는지(안전) 등 end-to-end 시나리오를 확인합니다.

## 수상

| 대회 | 결과 | 일자 |
|---|---|---|
| 영마이스터 학술제 (전국마이스터고등학교 교장협의회) — IT·SW·로봇 부문 | **전국 4위 (동상)** | 2026.11.11 |

---

> 프로젝트 소개와 발표 자료는 포트폴리오에서 볼 수 있습니다: <https://skarch.dev/#p/hos>
