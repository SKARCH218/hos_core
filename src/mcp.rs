//! MCP(Model Context Protocol) 클라이언트
//!
//! 외부 MCP 서버를 자식 프로세스로 띄우고, 그 서버가 제공하는 도구를 에이전트의
//! 도구 목록에 합류시킨다. 이렇게 하면 조명/에어컨 제어 같은 내장 도구 외에
//! 파일·메모 같은 기능도 LLM이 같은 방식으로 골라 쓸 수 있다.
//!
//! 전송 방식은 stdio다. 공식 스펙(2025-06-18) 기준으로:
//!  - 메시지는 개행으로 구분된 JSON-RPC 2.0이며, 메시지 안에 개행이 있으면 안 된다.
//!  - 서버는 stdout에 MCP 메시지 외의 것을 쓰면 안 되고, 로그는 stderr로 보낸다.
//!  - 순서: initialize 요청 -> 응답 -> notifications/initialized 통지 -> 이후 정상 동작.
//!
//! 서버 목록은 mcp_servers.json에서 읽는다. 웹에서 편집하지 않는 이유는
//! "서버 추가 = 젯슨에서 임의 명령 실행"이라서다. 인증이 붙기 전까지는 파일로만 관리한다.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{oneshot, Mutex};

/// 우리가 지원하는 프로토콜 버전. 서버가 다른 버전을 돌려주면 경고만 남기고 계속 진행한다
/// (도구 호출 형식은 이 범위에서 호환된다).
const PROTOCOL_VERSION: &str = "2025-06-18";
/// 개별 요청 타임아웃. 스펙이 타임아웃을 두라고 권고한다.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// 서버 기동 후 initialize까지 기다리는 시간.
const INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// 집 안의 다른 컴퓨터에 붙을 때 ssh에 반드시 붙이는 옵션들.
///
/// 하나하나가 실제 고장을 막는다:
/// - `-T`      : 가짜 터미널을 만들지 않는다. TTY가 끼면 줄바꿈이 변환되고 입력이
///               echo되어 JSON-RPC 스트림이 깨진다.
/// - `BatchMode=yes`
///             : 절대 묻지 않는다. 키가 준비 안 됐을 때 ssh가 비밀번호를 물으면
///               그 프롬프트가 MCP의 stdin을 먹어버려서, 실패하는 대신 멈춘다.
///               물어볼 사람도 없다(HOS는 서비스로 돈다).
/// - `StrictHostKeyChecking=accept-new`
///             : 처음 보는 호스트는 받아들이되, 키가 **바뀌면** 거부한다.
///               `no`로 두면 중간자 공격을 그냥 통과시킨다.
/// - `ConnectTimeout=10`
///             : 꺼져 있는 컴퓨터를 기다리느라 기동이 늦어지지 않게.
/// - `ServerAliveInterval=15`
///             : 끊긴 연결을 붙잡고 있지 않게.
const SSH_SAFE_OPTIONS: &[&str] = &[
    "-T",
    "-o", "BatchMode=yes",
    "-o", "StrictHostKeyChecking=accept-new",
    "-o", "ConnectTimeout=10",
    "-o", "ServerAliveInterval=15",
];

/// 원격 컴퓨터의 MCP 서버에 붙는 설정을 만든다.
///
/// 전송은 ssh, 인터페이스는 MCP다. ssh는 stdin/stdout을 그대로 날라주므로
/// MCP stdio 전송이 그 위에서 그대로 돈다 — `mcp.rs`는 바뀔 게 없다.
///
/// 중요한 건 **LLM에게 셸을 주지 않는다**는 점이다. 에이전트가 보는 것은 원격
/// MCP 서버가 공개한 도구 목록뿐이고, 임의 명령을 실행할 방법은 없다. 노출 범위는
/// 원격 쪽 MCP 서버 인자(예: 허용 디렉터리)로 정해진다.
pub fn build_ssh_server(
    id: impl Into<String>,
    name: impl Into<String>,
    destination: &str,
    remote_command: &str,
    remote_args: &[String],
) -> Result<McpServerConfig, String> {
    let destination = destination.trim();
    if destination.is_empty() {
        return Err("접속 주소(user@host)를 입력해주세요.".into());
    }
    // 옵션처럼 보이는 주소는 ssh의 플래그로 해석되어 엉뚱하게 동작한다.
    if destination.starts_with('-') {
        return Err("접속 주소는 '-'로 시작할 수 없습니다.".into());
    }
    if destination.split_whitespace().count() != 1 {
        return Err("접속 주소에 공백이 들어갈 수 없습니다. 예: kimtaehun@192.168.8.186".into());
    }
    let remote_command = remote_command.trim();
    if remote_command.is_empty() {
        return Err("원격에서 실행할 MCP 서버 명령을 입력해주세요.".into());
    }

    let mut args: Vec<String> = SSH_SAFE_OPTIONS.iter().map(|s| s.to_string()).collect();
    args.push(destination.to_string());
    args.push(remote_command.to_string());
    args.extend(remote_args.iter().cloned());

    Ok(McpServerConfig {
        id: id.into(),
        name: name.into(),
        command: "ssh".to_string(),
        args,
        enabled: true,
    })
}

fn default_true() -> bool {
    true
}

/// LLM에게 노출되는 도구 하나. exposed_name은 OpenAI 함수 이름 규칙을 따른다.
#[derive(Debug, Clone)]
pub struct ExposedTool {
    pub exposed_name: String,
    pub server_id: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerStatus {
    pub id: String,
    pub name: String,
    pub command: String,
    pub enabled: bool,
    /// "connected" | "disabled" | "failed"
    pub state: String,
    pub error: Option<String>,
    pub tool_names: Vec<String>,
}

/// 자식 프로세스 하나와의 JSON-RPC 연결.
struct McpConnection {
    stdin: Mutex<Option<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
    child: Mutex<Child>,
    /// 프로세스 그룹 리더의 pid. npx처럼 손자 프로세스를 만드는 서버를 통째로 정리하려면
    /// 직계 자식만 죽여서는 안 되고 그룹 전체에 신호를 보내야 한다.
    pgid: Option<u32>,
}

impl McpConnection {
    /// 요청을 보내고 응답의 result를 기다린다. 서버가 error를 주면 Err.
    async fn request(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        // 메시지에는 개행이 들어가면 안 되므로 한 줄로 직렬화한 뒤 개행 하나를 붙인다.
        let line = format!("{}\n", serde_json::to_string(&msg)?);
        {
            let mut guard = self.stdin.lock().await;
            let stdin = guard.as_mut().ok_or_else(|| anyhow::anyhow!("서버 연결이 종료되었습니다"))?;
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await?;
        }

        let resp = match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&id);
                anyhow::bail!("MCP 서버 연결이 끊겼습니다");
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                anyhow::bail!("MCP 요청이 {}초 안에 응답하지 않았습니다", REQUEST_TIMEOUT.as_secs());
            }
        };

        if let Some(err) = resp.get("error") {
            anyhow::bail!("MCP 오류: {}", err.get("message").and_then(|m| m.as_str()).unwrap_or("알 수 없음"));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    /// 서버를 정리한다. 스펙이 권고하는 순서를 따른다:
    /// stdin을 닫아 정상 종료를 유도하고, 안 죽으면 SIGTERM, 그래도 안 죽으면 SIGKILL.
    /// npx처럼 중간 셸을 거치는 서버는 손자 프로세스가 남으므로 프로세스 그룹 전체에 보낸다.
    async fn shutdown(&self) {
        // 1) stdin 닫기
        {
            let mut guard = self.stdin.lock().await;
            *guard = None;
        }

        let signal_group = |sig: i32| {
            if let Some(pgid) = self.pgid {
                // 음수 pid = 그 프로세스 그룹 전체
                unsafe { libc::kill(-(pgid as i32), sig) };
            }
        };

        // 2) 잠깐 기다렸다가 SIGTERM
        for _ in 0..10 {
            if let Ok(Some(_)) = self.child.lock().await.try_wait() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        signal_group(libc::SIGTERM);

        // 3) 그래도 안 죽으면 SIGKILL
        for _ in 0..20 {
            if let Ok(Some(_)) = self.child.lock().await.try_wait() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        signal_group(libc::SIGKILL);
        let _ = self.child.lock().await.wait().await;
    }

    /// 응답을 기대하지 않는 통지.
    async fn notify(&self, method: &str) -> anyhow::Result<()> {
        let msg = json!({"jsonrpc": "2.0", "method": method});
        let line = format!("{}\n", serde_json::to_string(&msg)?);
        let mut guard = self.stdin.lock().await;
        let stdin = guard.as_mut().ok_or_else(|| anyhow::anyhow!("서버 연결이 종료되었습니다"))?;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }
}

/// 모든 MCP 서버를 관리한다.
pub struct McpManager {
    path: std::path::PathBuf,
    configs: RwLock<Vec<McpServerConfig>>,
    conns: tokio::sync::RwLock<HashMap<String, Arc<McpConnection>>>,
    /// build_tool_schemas가 동기 함수라 스냅샷을 std RwLock으로 들고 있는다.
    tools: RwLock<Vec<ExposedTool>>,
    statuses: RwLock<HashMap<String, ServerStatus>>,
}

impl McpManager {
    /// 설정 파일을 읽어 매니저를 만든다. 파일이 없으면 빈 목록으로 시작한다(서버 0개 = 기능 꺼짐).
    pub fn load(path: std::path::PathBuf) -> Arc<Self> {
        let configs: Vec<McpServerConfig> = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("[MCP] {} 해석 실패, 빈 목록으로 시작합니다: {e}", path.display());
                    Vec::new()
                }
            },
            Err(_) => {
                tracing::info!("[MCP] {} 가 없어 MCP 서버 없이 시작합니다", path.display());
                Vec::new()
            }
        };

        Arc::new(McpManager {
            path,
            configs: RwLock::new(configs),
            conns: tokio::sync::RwLock::new(HashMap::new()),
            tools: RwLock::new(Vec::new()),
            statuses: RwLock::new(HashMap::new()),
        })
    }

    /// 설정된 모든 서버에 연결하고 도구 목록을 받아온다.
    /// 일부 서버가 실패해도 나머지는 계속 쓴다(하나 때문에 전체가 죽으면 안 된다).
    pub async fn connect_all(self: &Arc<Self>) {
        let configs = self.configs.read().unwrap().clone();
        for cfg in configs {
            if !cfg.enabled {
                self.set_status(ServerStatus {
                    id: cfg.id.clone(),
                    name: cfg.name.clone(),
                    command: render_command(&cfg),
                    enabled: false,
                    state: "disabled".into(),
                    error: None,
                    tool_names: Vec::new(),
                });
                continue;
            }
            if let Err(e) = self.connect_one(&cfg).await {
                tracing::warn!("[MCP] '{}' 연결 실패: {e}", cfg.name);
                self.set_status(ServerStatus {
                    id: cfg.id.clone(),
                    name: cfg.name.clone(),
                    command: render_command(&cfg),
                    enabled: true,
                    state: "failed".into(),
                    error: Some(e.to_string()),
                    tool_names: Vec::new(),
                });
            }
        }
        self.rebuild_tool_snapshot().await;
    }

    async fn connect_one(self: &Arc<Self>, cfg: &McpServerConfig) -> anyhow::Result<()> {
        tracing::info!("[MCP] '{}' 기동 중: {}", cfg.name, render_command(cfg));

        let mut child = tokio::process::Command::new(&cfg.command)
            .args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 자식을 새 프로세스 그룹의 리더로 만든다. npx -> sh -> node처럼 손자가 생겨도
            // 그룹 전체에 신호를 보내 한 번에 정리할 수 있다.
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let pgid = child.id();

        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("stdin을 열 수 없습니다"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("stdout을 열 수 없습니다"))?;
        let stderr = child.stderr.take();

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::new(Mutex::new(HashMap::new()));

        // stdout 리더: 한 줄 = 한 메시지. 응답이면 대기 중인 요청에 넘긴다.
        {
            let pending = pending.clone();
            let server_name = cfg.name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let parsed: Value = match serde_json::from_str(&line) {
                        Ok(v) => v,
                        Err(e) => {
                            tracing::warn!("[MCP:{server_name}] JSON이 아닌 stdout 출력 무시: {e}");
                            continue;
                        }
                    };
                    match parsed.get("id").and_then(|i| i.as_u64()) {
                        Some(id) => {
                            if let Some(tx) = pending.lock().await.remove(&id) {
                                let _ = tx.send(parsed);
                            }
                        }
                        // id가 없으면 서버발 통지다. 지금은 기록만 한다.
                        None => {
                            if let Some(method) = parsed.get("method").and_then(|m| m.as_str()) {
                                tracing::debug!("[MCP:{server_name}] 통지 수신: {method}");
                            }
                        }
                    }
                }
                tracing::info!("[MCP:{server_name}] stdout 종료 (서버 프로세스가 끝났습니다)");
            });
        }

        // stderr는 서버의 로그 통로다. 그대로 흘려보내면 시끄러우니 debug로 남긴다.
        if let Some(stderr) = stderr {
            let server_name = cfg.name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!("[MCP:{server_name}] {line}");
                }
            });
        }

        let conn = Arc::new(McpConnection {
            stdin: Mutex::new(Some(stdin)),
            pending,
            next_id: AtomicU64::new(1),
            child: Mutex::new(child),
            pgid,
        });

        // 초기화 핸드셰이크
        let init = tokio::time::timeout(
            INIT_TIMEOUT,
            conn.request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "HOS", "version": env!("CARGO_PKG_VERSION")}
                }),
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("initialize 응답이 없습니다(서버 기동 실패 가능)"))??;

        if let Some(v) = init.get("protocolVersion").and_then(|v| v.as_str()) {
            if v != PROTOCOL_VERSION {
                tracing::info!("[MCP] '{}' 프로토콜 버전 {v} (우리는 {PROTOCOL_VERSION})", cfg.name);
            }
        }
        conn.notify("notifications/initialized").await?;

        // 도구 목록 수집 (페이지네이션 지원)
        let mut tools: Vec<ExposedTool> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let page = conn.request("tools/list", params).await?;
            if let Some(arr) = page.get("tools").and_then(|t| t.as_array()) {
                for t in arr {
                    let name = t.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
                    if name.is_empty() {
                        continue;
                    }
                    tools.push(ExposedTool {
                        exposed_name: expose_name(&cfg.id, &name),
                        server_id: cfg.id.clone(),
                        tool_name: name,
                        description: t.get("description").and_then(|d| d.as_str()).unwrap_or("").to_string(),
                        input_schema: t
                            .get("inputSchema")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    });
                }
            }
            cursor = page.get("nextCursor").and_then(|c| c.as_str()).map(|s| s.to_string());
            if cursor.is_none() {
                break;
            }
        }

        let tool_names: Vec<String> = tools.iter().map(|t| t.tool_name.clone()).collect();
        tracing::info!("[MCP] '{}' 연결됨 · 도구 {}개: {}", cfg.name, tool_names.len(), tool_names.join(", "));

        self.conns.write().await.insert(cfg.id.clone(), conn);
        self.tools.write().unwrap().retain(|t| t.server_id != cfg.id);
        self.tools.write().unwrap().extend(tools);
        self.set_status(ServerStatus {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            command: render_command(cfg),
            enabled: true,
            state: "connected".into(),
            error: None,
            tool_names,
        });
        Ok(())
    }

    /// 노출 이름 충돌을 없애고 최종 스냅샷을 만든다.
    async fn rebuild_tool_snapshot(&self) {
        let mut tools = self.tools.write().unwrap();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for t in tools.iter_mut() {
            let counter = seen.entry(t.exposed_name.clone()).or_insert(0);
            if *counter > 0 {
                // 이름이 겹치면 뒤에 번호를 붙인다(64자 제한을 지키며).
                let suffix = format!("_{counter}");
                let keep = 64usize.saturating_sub(suffix.len());
                t.exposed_name = format!("{}{}", t.exposed_name.chars().take(keep).collect::<String>(), suffix);
            }
            *counter += 1;
        }
    }

    fn set_status(&self, s: ServerStatus) {
        self.statuses.write().unwrap().insert(s.id.clone(), s);
    }

    /// 에이전트에 넘길 도구 스키마들 (OpenAI function 형식).
    pub fn tool_schemas(&self) -> Vec<Value> {
        self.tools
            .read()
            .unwrap()
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.exposed_name,
                        "description": if t.description.is_empty() {
                            format!("MCP 도구 {}", t.tool_name)
                        } else {
                            t.description.clone()
                        },
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect()
    }

    /// 이 이름이 MCP 도구인지 확인한다.
    pub fn is_mcp_tool(&self, exposed_name: &str) -> bool {
        self.tools.read().unwrap().iter().any(|t| t.exposed_name == exposed_name)
    }

    /// MCP 도구를 실제로 호출한다. 결과는 텍스트로 합쳐서 돌려준다.
    pub async fn call_tool(&self, exposed_name: &str, args: &Value) -> Value {
        let found = self
            .tools
            .read()
            .unwrap()
            .iter()
            .find(|t| t.exposed_name == exposed_name)
            .map(|t| (t.server_id.clone(), t.tool_name.clone()));

        let (server_id, tool_name) = match found {
            Some(v) => v,
            None => return json!({"success": false, "error": format!("알 수 없는 MCP 도구입니다: {exposed_name}")}),
        };

        let conn = match self.conns.read().await.get(&server_id).cloned() {
            Some(c) => c,
            None => return json!({"success": false, "error": "MCP 서버에 연결되어 있지 않습니다"}),
        };

        tracing::info!("[MCP 호출] {server_id}::{tool_name} {args}");
        let result = conn
            .request("tools/call", json!({"name": tool_name, "arguments": args}))
            .await;

        match result {
            Ok(v) => {
                // content 배열의 텍스트 조각들을 합친다. 이미지/오디오는 지금 다루지 않는다.
                let text = v
                    .get("content")
                    .and_then(|c| c.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| match item.get("type").and_then(|t| t.as_str()) {
                                Some("text") => item.get("text").and_then(|t| t.as_str()).map(|s| s.to_string()),
                                Some(other) => Some(format!("[{other} 형식 결과는 표시하지 않습니다]")),
                                None => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();

                let is_error = v.get("isError").and_then(|e| e.as_bool()).unwrap_or(false);
                if is_error {
                    json!({"success": false, "error": text})
                } else {
                    json!({"success": true, "result": text})
                }
            }
            Err(e) => json!({"success": false, "error": e.to_string()}),
        }
    }

    /// 웹 패널에 보여줄 서버 상태 목록.
    pub fn statuses(&self) -> Vec<ServerStatus> {
        let configs = self.configs.read().unwrap();
        let statuses = self.statuses.read().unwrap();
        configs
            .iter()
            .map(|c| {
                statuses.get(&c.id).cloned().unwrap_or(ServerStatus {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    command: render_command(c),
                    enabled: c.enabled,
                    state: "failed".into(),
                    error: Some("아직 연결을 시도하지 않았습니다".into()),
                    tool_names: Vec::new(),
                })
            })
            .collect()
    }


    /// 설정 파일에 현재 서버 목록을 저장한다(devices.json과 같은 원자적 교체 방식).
    fn save_configs(&self) -> Result<(), String> {
        let configs = self.configs.read().unwrap().clone();
        let json = serde_json::to_string_pretty(&configs).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("저장 실패: {e}"))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("저장 실패: {e}"))?;
        Ok(())
    }

    /// 서버를 추가하고 즉시 연결을 시도한다.
    /// 연결에 실패해도 설정에는 남겨서, 사용자가 명령을 고쳐 다시 시도할 수 있게 한다.
    pub async fn add_server(self: &Arc<Self>, cfg: McpServerConfig) -> Result<(), String> {
        let id = cfg.id.trim().to_string();
        if id.is_empty() {
            return Err("서버 id를 입력하세요.".into());
        }
        if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err("서버 id는 영문·숫자·_·- 만 쓸 수 있습니다.".into());
        }
        if cfg.command.trim().is_empty() {
            return Err("실행 명령을 입력하세요.".into());
        }
        if self.configs.read().unwrap().iter().any(|c| c.id == id) {
            return Err("이미 있는 서버 id입니다.".into());
        }

        let cfg = McpServerConfig { id: id.clone(), ..cfg };
        // 서버 등록은 젯슨에서 임의의 명령을 실행하는 것과 같다. 누가 언제 무엇을 등록했는지 남긴다.
        tracing::warn!("[MCP] 서버 등록: id={} 명령='{}'", cfg.id, render_command(&cfg));

        self.configs.write().unwrap().push(cfg.clone());
        self.save_configs()?;

        if cfg.enabled {
            if let Err(e) = self.connect_one(&cfg).await {
                tracing::warn!("[MCP] '{}' 연결 실패: {e}", cfg.name);
                self.set_status(ServerStatus {
                    id: cfg.id.clone(),
                    name: cfg.name.clone(),
                    command: render_command(&cfg),
                    enabled: true,
                    state: "failed".into(),
                    error: Some(e.to_string()),
                    tool_names: Vec::new(),
                });
                self.rebuild_tool_snapshot().await;
                return Err(format!("등록은 됐지만 연결에 실패했습니다: {e}"));
            }
        }
        self.rebuild_tool_snapshot().await;
        Ok(())
    }

    /// 서버를 제거한다. 연결을 끊으면 자식 프로세스도 함께 종료된다(kill_on_drop).
    pub async fn remove_server(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let existed = {
            let mut configs = self.configs.write().unwrap();
            let before = configs.len();
            configs.retain(|c| c.id != id);
            configs.len() != before
        };
        if !existed {
            return Err("없는 서버입니다.".into());
        }
        self.save_configs()?;
        // 연결만 버리면 npx가 띄운 손자 프로세스가 남는다. 명시적으로 정리한다.
        if let Some(conn) = self.conns.write().await.remove(id) {
            conn.shutdown().await;
        }
        self.tools.write().unwrap().retain(|t| t.server_id != id);
        self.statuses.write().unwrap().remove(id);
        tracing::warn!("[MCP] 서버 제거: id={id}");
        Ok(())
    }

    /// 이미 등록된 서버에 다시 연결한다(명령을 고쳤거나 서버가 죽었을 때).
    pub async fn reconnect(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let cfg = self
            .configs
            .read()
            .unwrap()
            .iter()
            .find(|c| c.id == id)
            .cloned()
            .ok_or_else(|| "없는 서버입니다.".to_string())?;

        if let Some(conn) = self.conns.write().await.remove(id) {
            conn.shutdown().await;
        }
        self.tools.write().unwrap().retain(|t| t.server_id != id);

        let result = self.connect_one(&cfg).await;
        self.rebuild_tool_snapshot().await;
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                self.set_status(ServerStatus {
                    id: cfg.id.clone(),
                    name: cfg.name.clone(),
                    command: render_command(&cfg),
                    enabled: cfg.enabled,
                    state: "failed".into(),
                    error: Some(e.to_string()),
                    tool_names: Vec::new(),
                });
                Err(e.to_string())
            }
        }
    }

    pub fn config_path(&self) -> String {
        self.path.display().to_string()
    }
}

fn render_command(cfg: &McpServerConfig) -> String {
    if cfg.args.is_empty() {
        cfg.command.clone()
    } else {
        format!("{} {}", cfg.command, cfg.args.join(" "))
    }
}

/// LLM에 노출할 도구 이름을 만든다.
/// OpenAI 함수 이름 규칙이 [a-zA-Z0-9_-]{1,64}라서, 규칙 밖 문자는 _로 바꾸고 64자로 자른다.
fn expose_name(server_id: &str, tool_name: &str) -> String {
    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect()
    };
    let full = format!("mcp__{}__{}", sanitize(server_id), sanitize(tool_name));
    full.chars().take(64).collect()
}

#[cfg(test)]
mod ssh_transport_tests {
    use super::*;

    fn cfg() -> McpServerConfig {
        build_ssh_server(
            "macbook",
            "거실 맥북",
            "kimtaehun@192.168.8.186",
            "npx",
            &["-y".into(), "@modelcontextprotocol/server-filesystem".into(), "/Users/kimtaehun/Documents".into()],
        )
        .expect("유효한 설정")
    }

    /// BatchMode가 빠지면 ssh가 비밀번호를 물어 MCP stdin을 먹고, 실패 대신 멈춘다.
    /// 시연 중 가장 겪고 싶지 않은 고장이라 테스트로 고정한다.
    #[test]
    fn always_carries_the_safety_options() {
        let c = cfg();
        let joined = c.args.join(" ");
        assert_eq!(c.command, "ssh");
        assert!(joined.contains("BatchMode=yes"), "{joined}");
        assert!(joined.contains("StrictHostKeyChecking=accept-new"), "{joined}");
        assert!(joined.contains("ConnectTimeout=10"), "{joined}");
        assert!(c.args.iter().any(|a| a == "-T"), "{joined}");
    }

    /// 호스트 키가 바뀌었는데도 붙으면 중간자 공격을 그냥 통과시킨다.
    #[test]
    fn never_disables_host_key_checking() {
        let joined = cfg().args.join(" ");
        assert!(!joined.contains("StrictHostKeyChecking=no"), "{joined}");
    }

    /// 옵션은 반드시 주소보다 앞에 와야 한다. 뒤에 오면 ssh가 원격 명령의
    /// 일부로 넘겨버려서 조용히 무시된다.
    #[test]
    fn options_come_before_the_destination() {
        let c = cfg();
        let dest = c.args.iter().position(|a| a == "kimtaehun@192.168.8.186").expect("주소 없음");
        let batch = c.args.iter().position(|a| a == "BatchMode=yes").expect("BatchMode 없음");
        assert!(batch < dest, "옵션이 주소 뒤에 있음: {:?}", c.args);
        // 원격 명령은 주소 뒤에.
        let cmd = c.args.iter().position(|a| a == "npx").expect("원격 명령 없음");
        assert!(dest < cmd, "{:?}", c.args);
    }

    #[test]
    fn remote_arguments_are_preserved_in_order() {
        let c = cfg();
        let tail: Vec<&str> = c.args.iter().skip_while(|a| *a != "npx").map(|s| s.as_str()).collect();
        assert_eq!(
            tail,
            vec!["npx", "-y", "@modelcontextprotocol/server-filesystem", "/Users/kimtaehun/Documents"]
        );
    }

    /// '-'로 시작하는 주소는 ssh가 플래그로 읽는다.
    #[test]
    fn rejects_destinations_that_look_like_flags() {
        assert!(build_ssh_server("x", "x", "-oProxyCommand=touch /tmp/pwned", "npx", &[]).is_err());
    }

    #[test]
    fn rejects_empty_or_spaced_input() {
        assert!(build_ssh_server("x", "x", "", "npx", &[]).is_err());
        assert!(build_ssh_server("x", "x", "user@host extra", "npx", &[]).is_err());
        assert!(build_ssh_server("x", "x", "user@host", "  ", &[]).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expose_name_follows_openai_function_name_rules() {
        let n = expose_name("file-system", "read_text_file");
        assert_eq!(n, "mcp__file-system__read_text_file");
        assert!(n.len() <= 64);
        assert!(n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    }

    #[test]
    fn expose_name_replaces_illegal_chars_and_truncates() {
        let n = expose_name("서버@1", "tool.with spaces");
        assert!(n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "got {n}");
        let long = expose_name(&"a".repeat(40), &"b".repeat(40));
        assert_eq!(long.len(), 64);
    }

    #[test]
    fn missing_config_file_yields_empty_manager() {
        let m = McpManager::load(std::path::PathBuf::from("/tmp/does-not-exist-hos-mcp.json"));
        assert!(m.statuses().is_empty());
        assert!(m.tool_schemas().is_empty());
    }
}
