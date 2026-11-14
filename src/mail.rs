//! 메일이 오면 에이전트를 깨운다 (IMAP)
//!
//! 기획서 §4.2 ③ 능동 제어의 재료는 지금까지 "등록된 일정 + 기기 상태"뿐이었다.
//! 그런데 사람이 집에서 실제로 놓치는 것은 대개 **방금 온 소식**이다.
//! 그래서 받은 편지함을 지켜보다가 새 메일이 오면 상황으로 올리고,
//! 말을 걸지 말지는 proactive.rs 의 기존 판단 경로(speak_to_user / stay_silent)가 정한다.
//!
//! 이 모듈이 지키는 것:
//!
//!  1. **메일을 읽음으로 바꾸지 않는다.** 편지함을 `EXAMINE`(읽기 전용)으로 열고
//!     본문은 `BODY.PEEK`으로만 가져온다. 둘 중 하나만 틀려도 HOS 가 사용자의
//!     안 읽은 메일을 조용히 읽음 처리한다 — 되돌릴 수 없고, 사용자가 편지를
//!     놓치게 되는 쪽의 사고다. 그래서 두 겹으로 막는다.
//!  2. **제목과 보낸 사람만 가져온다.** 본문은 받지도 않는다. 알림에 필요한
//!     정보가 아니고, 가져오지 않은 것은 샐 수도 없다.
//!  3. **기동 직후에 쌓여 있던 안 읽은 메일은 알리지 않는다.** 안 읽은 메일이
//!     40통인 사람의 집이 재부팅할 때마다 40번 말을 걸면 기능이 아니라 사고다.
//!     첫 조회는 "지금까지 있던 것"으로 기억만 하고 지나간다.
//!
//! TLS 는 이미 들어 있는 rustls 를 그대로 쓴다(웹 서버가 쓰는 것과 같은 것).
//! IMAP 클라이언트 크레이트를 새로 들이지 않은 이유는, 그 크레이트들이 openssl
//! 빌드를 끌고 와 젯슨에서 컴파일이 깨지기 때문이다. 우리가 쓰는 명령은
//! LOGIN · EXAMINE · UID SEARCH · UID FETCH · LOGOUT 다섯 개뿐이다.

use std::collections::HashSet;
use std::sync::Arc;

use base64::Engine as _;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

pub const DEFAULT_HOST: &str = "imap.gmail.com";
pub const DEFAULT_PORT: u16 = 993;

/// 한 번에 알릴 새 메일 수 상한.
///
/// 광고가 한꺼번에 다섯 통 들어오는 일이 흔하다. 그걸 다 상황으로 올리면
/// 능동 루프가 한동안 메일만 붙들고 있어서 인덕션 같은 안전 상황이 밀린다.
const MAX_NEW_PER_POLL: usize = 3;
/// 들고 있을 최근 메일 수. 제안으로 올라가고 나면 쓸모가 없어 길 필요가 없다.
const KEEP_RECENT: usize = 5;
/// 한 번의 읽기/쓰기에 기다릴 시간. 메일 서버가 묵묵부답이어도 집은 돌아야 한다.
const IO_TIMEOUT_SECS: u64 = 20;
/// 리터럴 한 덩이의 상한. 머리말 두 줄에 64KiB 를 넘길 일은 없다.
const MAX_LITERAL: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Mail {
    pub uid: u32,
    /// 보낸 사람. 이름이 있으면 이름, 없으면 주소.
    pub from: String,
    pub subject: String,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

impl Account {
    /// 설정값에서 계정을 만든다. 쓸 수 있는 상태가 아니면 None —
    /// 부르는 쪽이 "메일 기능이 꺼져 있다"와 "설정이 덜 됐다"를 구별하지 않아도 되게 한다.
    pub fn from_settings(s: &crate::settings::Settings) -> Option<Self> {
        if !s.mail_enabled {
            return None;
        }
        if s.mail_user.trim().is_empty() || s.mail_app_password.is_empty() {
            return None;
        }
        Some(Account {
            host: if s.mail_host.trim().is_empty() {
                DEFAULT_HOST.to_string()
            } else {
                s.mail_host.trim().to_string()
            },
            port: if s.mail_port == 0 { DEFAULT_PORT } else { s.mail_port },
            user: s.mail_user.trim().to_string(),
            password: s.mail_app_password.clone(),
        })
    }
}

/// 받은 편지함을 지켜보는 쪽의 기억.
///
/// 재부팅하면 비워진다. proactive.rs 의 `handled` 와 같은 결정이다 —
/// 그 정도면 충분하고, 디스크에 남기면 사용자의 메일 목록이 젯슨에 쌓인다.
/// 시연용으로 넣는 메일의 UID 는 여기서부터 센다.
///
/// 실제 메일함의 UID 와 겹치면 "이미 다룬 상황"으로 묻혀서 아무 일도 안 일어난다.
/// 구글의 UID 는 메일함마다 1부터 올라가므로 40억대까지 갈 일이 없다.
const DEMO_UID_BASE: u32 = 4_000_000_000;

pub struct MailWatcher {
    /// 이미 본 UID.
    seen: Mutex<HashSet<u32>>,
    /// 첫 조회를 마쳤는가. 첫 조회는 기억만 하고 알리지 않는다.
    primed: Mutex<bool>,
    /// 아직 상황으로 올라가지 않았거나, 올라간 지 얼마 안 된 메일.
    recent: Mutex<Vec<Mail>>,
    /// 시연용 메일에 붙일 다음 번호.
    demo_uid: std::sync::atomic::AtomicU32,
}

impl Default for MailWatcher {
    fn default() -> Self {
        MailWatcher {
            seen: Mutex::new(HashSet::new()),
            primed: Mutex::new(false),
            recent: Mutex::new(Vec::new()),
            demo_uid: std::sync::atomic::AtomicU32::new(DEMO_UID_BASE),
        }
    }
}

impl MailWatcher {
    /// 아직 한 번도 성공적으로 들여다보지 못했는가.
    pub async fn is_cold(&self) -> bool {
        !*self.primed.lock().await
    }

    /// 시연용으로 메일 한 통을 집어넣는다.
    ///
    /// 전시에서 "메일이 오면 AI 가 판단한다"를 보여주려면 그 자리에서 메일이
    /// 와야 하는데, 남이 보내 주기를 기다릴 수는 없다. 들어간 뒤로는 진짜
    /// 메일과 **똑같은 길**을 간다 — 상황으로 올라가고, 에이전트가 말할지
    /// 말지 고른다. 그래서 시연이 되는 동시에 경로 점검이기도 하다.
    pub async fn inject(&self, from: &str, subject: &str) -> Mail {
        let uid = self.demo_uid.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let m = Mail { uid, from: from.to_string(), subject: subject.to_string() };
        self.push(m.clone()).await;
        m
    }

    /// 안 읽은 메일 목록을 받아, 이번에 **새로 온 것**의 UID 만 돌려준다.
    ///
    /// 첫 호출은 빈 목록을 돌려준다(기동 직후의 묵은 메일을 알리지 않기 위해).
    pub async fn absorb(&self, uids: &[u32]) -> Vec<u32> {
        let mut seen = self.seen.lock().await;
        let mut primed = self.primed.lock().await;
        if !*primed {
            seen.extend(uids.iter().copied());
            *primed = true;
            return Vec::new();
        }
        let mut fresh: Vec<u32> = uids.iter().copied().filter(|u| !seen.contains(u)).collect();
        // 오래된 것부터 알린다. 사람이 받은 순서다.
        fresh.sort_unstable();
        for u in &fresh {
            seen.insert(*u);
        }
        fresh.truncate(MAX_NEW_PER_POLL);
        fresh
    }

    pub async fn push(&self, m: Mail) {
        let mut recent = self.recent.lock().await;
        recent.push(m);
        let overflow = recent.len().saturating_sub(KEEP_RECENT);
        recent.drain(..overflow);
    }

    pub async fn recent(&self) -> Vec<Mail> {
        self.recent.lock().await.clone()
    }
}

// ===================== IMAP =====================

fn timeout_dur() -> std::time::Duration {
    std::time::Duration::from_secs(IO_TIMEOUT_SECS)
}

type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

struct Session {
    stream: BufReader<Tls>,
    tag: u32,
}

/// 시스템에 설치된 루트 인증서. 젯슨의 ca-certificates 를 그대로 쓴다.
fn root_store() -> anyhow::Result<tokio_rustls::rustls::RootCertStore> {
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    for cert in loaded.certs {
        // 못 읽는 인증서 하나가 전체를 막지 않게 한다.
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        anyhow::bail!("시스템 루트 인증서를 읽지 못했습니다(ca-certificates 설치 확인).");
    }
    Ok(roots)
}

impl Session {
    async fn connect(acct: &Account) -> anyhow::Result<Self> {
        let cfg = tokio_rustls::rustls::ClientConfig::builder()
            .with_root_certificates(root_store()?)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
        let server = tokio_rustls::rustls::pki_types::ServerName::try_from(acct.host.clone())
            .map_err(|_| anyhow::anyhow!("메일 서버 주소가 올바르지 않습니다: {}", acct.host))?;

        let tcp = tokio::time::timeout(
            timeout_dur(),
            tokio::net::TcpStream::connect((acct.host.as_str(), acct.port)),
        )
        .await
        .map_err(|_| anyhow::anyhow!("메일 서버에 접속하지 못했습니다(시간 초과)."))??;
        let tls = tokio::time::timeout(timeout_dur(), connector.connect(server, tcp))
            .await
            .map_err(|_| anyhow::anyhow!("메일 서버와 보안 연결을 맺지 못했습니다(시간 초과)."))??;

        let mut s = Session { stream: BufReader::new(tls), tag: 0 };
        // 서버 인사(`* OK ...`)를 먼저 걷어내지 않으면 첫 명령의 응답과 섞인다.
        let greeting = s.read_line_with_literals().await?;
        if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
            anyhow::bail!("메일 서버가 거절했습니다: {greeting}");
        }
        Ok(s)
    }

    /// 명령을 보내고 태그가 붙은 응답까지 읽는다.
    ///
    /// `label` 은 오류 문구에만 쓴다 — 명령 원문을 그대로 쓰면 LOGIN 실패 로그에
    /// **앱 비밀번호가 찍힌다**.
    async fn cmd(&mut self, command: &str, label: &str) -> anyhow::Result<Vec<String>> {
        self.tag += 1;
        let tag = format!("a{}", self.tag);
        let line = format!("{tag} {command}\r\n");
        tokio::time::timeout(timeout_dur(), self.stream.get_mut().write_all(line.as_bytes()))
            .await
            .map_err(|_| anyhow::anyhow!("메일 서버에 {label} 명령을 보내지 못했습니다(시간 초과)."))??;

        let mut untagged = Vec::new();
        let head = format!("{tag} ");
        loop {
            let line = self.read_line_with_literals().await?;
            if let Some(rest) = line.strip_prefix(&head) {
                let rest = rest.trim();
                if rest.starts_with("OK") {
                    return Ok(untagged);
                }
                anyhow::bail!("{label} 실패: {rest}");
            }
            untagged.push(line);
        }
    }

    /// 한 응답 덩이를 읽는다. IMAP 은 `{123}` 으로 길이를 알려주고 그 뒤에 날바이트를
    /// 붙여 보내므로, 줄 단위로만 읽으면 머리말 내용이 응답 구조와 섞여 깨진다.
    async fn read_line_with_literals(&mut self) -> anyhow::Result<String> {
        let mut acc = String::new();
        loop {
            let mut raw = Vec::new();
            let n = tokio::time::timeout(timeout_dur(), self.stream.read_until(b'\n', &mut raw))
                .await
                .map_err(|_| anyhow::anyhow!("메일 서버의 응답을 기다리다 시간이 지났습니다."))??;
            if n == 0 {
                anyhow::bail!("메일 서버가 연결을 끊었습니다.");
            }
            let text = String::from_utf8_lossy(&raw);
            let trimmed = text.trim_end_matches(['\r', '\n']);
            if !acc.is_empty() {
                acc.push('\n');
            }
            acc.push_str(trimmed);

            match trailing_literal(trimmed) {
                Some(len) => {
                    if len > MAX_LITERAL {
                        anyhow::bail!("메일 머리말이 너무 큽니다({len}바이트).");
                    }
                    let mut buf = vec![0u8; len];
                    tokio::time::timeout(timeout_dur(), self.stream.read_exact(&mut buf))
                        .await
                        .map_err(|_| anyhow::anyhow!("메일 머리말을 받다가 시간이 지났습니다."))??;
                    acc.push('\n');
                    acc.push_str(&String::from_utf8_lossy(&buf));
                    // 리터럴 뒤에 남은 줄(보통 `)`)을 이어서 읽는다.
                }
                None => return Ok(acc),
            }
        }
    }
}

/// `* 1 FETCH (BODY[...] {123}` 처럼 줄 끝에 붙은 리터럴 길이.
pub fn trailing_literal(line: &str) -> Option<usize> {
    let inner = line.strip_suffix('}')?;
    let open = inner.rfind('{')?;
    let digits = inner[open + 1..].trim_end_matches('+');
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// IMAP 문자열 리터럴로 감싼다. 따옴표와 역슬래시를 escape 하지 않으면
/// 비밀번호에 그 글자가 있을 때 명령이 깨져 "왜 로그인이 안 되지"가 된다.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// `* SEARCH 12 13 14` 에서 UID 를 긁는다.
pub fn parse_search(lines: &[String]) -> Vec<u32> {
    let mut out = Vec::new();
    for line in lines {
        let Some(rest) = line.strip_prefix("* SEARCH") else { continue };
        out.extend(rest.split_whitespace().filter_map(|t| t.parse::<u32>().ok()));
    }
    out
}

/// 받은 편지함을 한 번 훑는다. 새 메일이 있으면 watcher 에 쌓고 그 수를 돌려준다.
pub async fn poll_once(acct: &Account, watcher: &MailWatcher) -> anyhow::Result<usize> {
    // 첫 성공은 한 줄 남긴다. 평소에는 아무 말도 하지 않는 기능이라,
    // 이 줄이 없으면 "지켜보는 중"과 "조용히 고장남"이 화면에서 똑같아 보인다.
    let first = watcher.is_cold().await;
    let mut s = Session::connect(acct).await?;

    // 명령 원문에 비밀번호가 들어가므로, 실패 문구에는 label 만 나간다.
    s.cmd(&format!("LOGIN {} {}", quote(&acct.user), quote(&acct.password)), "로그인")
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "{e} — 구글 계정이면 일반 비밀번호가 아니라 '앱 비밀번호'가 필요합니다."
            )
        })?;

    // EXAMINE 은 SELECT 의 읽기 전용 판이다. 이걸로 열면 서버가 플래그 변경을
    // 아예 받지 않으므로, 코드가 실수해도 메일이 읽음으로 바뀌지 않는다.
    s.cmd("EXAMINE INBOX", "편지함 열기").await?;

    let found = s.cmd("UID SEARCH UNSEEN", "안 읽은 메일 찾기").await?;
    let uids = parse_search(&found);
    if first {
        tracing::info!(
            "[메일] {} 받은 편지함을 지켜봅니다 (안 읽은 메일 {}통은 지나간 것으로 둡니다)",
            acct.user,
            uids.len()
        );
    }
    let fresh = watcher.absorb(&uids).await;

    let mut added = 0;
    for uid in fresh {
        // BODY.PEEK 이라야 읽음 표시가 붙지 않는다. BODY 로 쓰면 조용히 읽음 처리된다.
        let resp = s
            .cmd(
                &format!("UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)])"),
                "메일 머리말 읽기",
            )
            .await?;
        let (from, subject) = parse_headers(&resp.join("\n"));
        watcher
            .push(Mail {
                uid,
                from: if from.is_empty() { "보낸 사람 모름".to_string() } else { from },
                subject: if subject.is_empty() { "(제목 없음)".to_string() } else { subject },
            })
            .await;
        added += 1;
    }

    // 실패해도 상관없다. 서버가 알아서 끊는다.
    let _ = s.cmd("LOGOUT", "연결 닫기").await;
    Ok(added)
}

/// 로그인만 해 본다. 설정 화면에서 "지금 확인" 용도.
pub async fn check_login(acct: &Account) -> anyhow::Result<usize> {
    let mut s = Session::connect(acct).await?;
    s.cmd(&format!("LOGIN {} {}", quote(&acct.user), quote(&acct.password)), "로그인")
        .await
        .map_err(|e| {
            anyhow::anyhow!("{e} — 구글 계정이면 '앱 비밀번호'를 넣어야 합니다.")
        })?;
    s.cmd("EXAMINE INBOX", "편지함 열기").await?;
    let found = s.cmd("UID SEARCH UNSEEN", "안 읽은 메일 찾기").await?;
    let n = parse_search(&found).len();
    let _ = s.cmd("LOGOUT", "연결 닫기").await;
    Ok(n)
}

// ===================== 머리말 해석 =====================

/// 접힌 머리말을 편다. `Subject:` 가 길면 다음 줄이 공백으로 시작하며 이어지는데,
/// 펴지 않으면 제목이 중간에서 잘린다(ical.rs 의 unfold 와 같은 이유).
fn unfold_headers(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let last = out.last_mut().unwrap();
            // 접힌 자리는 한 칸으로 잇는다. =?...?= 가 둘로 쪼개진 경우도 있어
            // 공백을 그대로 두면 decode 후 한글 사이에 빈칸이 생긴다 — decode 쪽에서 처리한다.
            last.push(' ');
            last.push_str(line.trim_start());
        } else {
            out.push(line.to_string());
        }
    }
    out
}

/// FETCH 응답에서 보낸 사람과 제목을 뽑는다.
pub fn parse_headers(raw: &str) -> (String, String) {
    let mut from = String::new();
    let mut subject = String::new();
    for line in unfold_headers(raw) {
        let lower = line.to_ascii_lowercase();
        if from.is_empty() && lower.starts_with("from:") {
            from = pretty_from(line[5..].trim());
        } else if subject.is_empty() && lower.starts_with("subject:") {
            subject = decode_mime_words(line[8..].trim());
        }
    }
    (from, subject)
}

/// `"김태훈" <a@b.com>` → `김태훈`, `<a@b.com>` → `a@b.com`
pub fn pretty_from(raw: &str) -> String {
    let decoded = decode_mime_words(raw);
    let decoded = decoded.trim();
    if let Some(open) = decoded.rfind('<') {
        let name = decoded[..open].trim().trim_matches('"').trim();
        if !name.is_empty() {
            return name.to_string();
        }
        let addr = decoded[open + 1..].trim_end_matches('>').trim();
        return addr.to_string();
    }
    decoded.to_string()
}

/// RFC 2047 머리말 인코딩(`=?UTF-8?B?...?=`)을 푼다.
///
/// 이게 없으면 한글 제목이 전부 `=?UTF-8?B?7ZWc...` 로 모델에 들어가고,
/// 모델은 그걸 제목이라고 믿고 그대로 읽어 준다. 한국어 메일에서는 사실상
/// 모든 제목이 이 형식이라 선택 사항이 아니다.
pub fn decode_mime_words(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    // 인코딩된 낱말이 연달아 나오면 사이의 공백은 버린다(RFC 2047 §6.2).
    // 긴 한글 제목은 거의 항상 두 낱말 이상으로 쪼개져 오므로, 이걸 빼먹으면
    // 글자 사이에 빈칸이 끼어 "안 녕 하 세 요" 가 된다.
    let mut last_was_encoded = false;

    while let Some(start) = rest.find("=?") {
        let gap = &rest[..start];
        let after = &rest[start + 2..];

        // `?=` 를 그냥 찾아서 끝으로 삼으면 안 된다.
        //
        // Q 인코딩 본문은 `=EA=B8=89` 처럼 `=` 로 시작할 수 있다. 그러면
        // 인코딩 구분자 `?` 와 붙어 `?=` 가 되어, 낱말이 시작하자마자 끝난
        // 것으로 읽힌다. 실제로 겪었다 — 제목 "…학술제 부스 위치 변경"이
        // 화면에 `=?UTF-8?Q?=EA=B8=89_-_11=EC=9B=94…` 로 그대로 떴다.
        // 그래서 글자셋·인코딩 구분자를 **먼저 지나간 뒤에** 끝을 찾는다.
        let parsed = (|| {
            let c_end = after.find('?')?;
            let charset = &after[..c_end];
            let rest1 = &after[c_end + 1..];
            let e_end = rest1.find('?')?;
            let enc = &rest1[..e_end];
            if enc.is_empty() {
                return None;
            }
            let rest2 = &rest1[e_end + 1..];
            // RFC 2047 은 본문 안의 `?` 를 금지하므로 여기서부터는 안전하다.
            let t_end = rest2.find("?=")?;
            Some((decode_word(charset, enc, &rest2[..t_end]), &rest2[t_end + 2..]))
        })();

        match parsed {
            Some((word, tail)) => {
                if !(last_was_encoded && gap.trim().is_empty()) {
                    out.push_str(gap);
                }
                out.push_str(&word);
                last_was_encoded = true;
                rest = tail;
            }
            // 모양이 아니면 건드리지 않고 그대로 둔다.
            None => {
                out.push_str(gap);
                out.push_str("=?");
                last_was_encoded = false;
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_word(charset: &str, enc: &str, text: &str) -> String {
    let bytes = match enc.to_ascii_uppercase().as_str() {
        "B" => {
            let std = base64::engine::general_purpose::STANDARD;
            let no_pad = base64::engine::general_purpose::STANDARD_NO_PAD;
            // 패딩을 빼먹고 보내는 메일 서버가 실제로 있다.
            match std.decode(text).or_else(|_| no_pad.decode(text)) {
                Ok(b) => b,
                Err(_) => return text.to_string(),
            }
        }
        "Q" => decode_q(text),
        // 모르는 인코딩은 그대로 보여 주는 쪽이 낫다. 지어내지 않는다.
        _ => return text.to_string(),
    };
    // UTF-8 이 아닌 글자셋(euc-kr 등)은 변환표가 없으므로 깨진 글자를 숨기지 않고
    // 그대로 보여 준다. 지금 상대하는 Gmail 은 전부 UTF-8 이다.
    let _ = charset;
    String::from_utf8_lossy(&bytes).to_string()
}

/// Quoted-Printable 의 머리말 판. `_` 는 공백이고 `=XX` 는 16진수 한 바이트다.
fn decode_q(text: &str) -> Vec<u8> {
    let raw = text.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < raw.len() => {
                let hex = std::str::from_utf8(&raw[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(raw[i]);
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 한글 제목은 거의 항상 base64 머리말로 온다. 이걸 못 풀면 모델이
    /// `=?UTF-8?B?...` 를 제목으로 읽어 준다.
    #[test]
    fn decodes_korean_base64_subject() {
        let encoded = {
            let std = base64::engine::general_purpose::STANDARD;
            format!("=?UTF-8?B?{}?=", std.encode("내일 회의 일정 변경"))
        };
        assert_eq!(decode_mime_words(&encoded), "내일 회의 일정 변경");
    }

    /// 긴 제목은 여러 낱말로 쪼개져 오고, 사이의 공백은 버려야 한다.
    /// 안 버리면 한 글자씩 띄어진 제목이 된다.
    #[test]
    fn joins_adjacent_encoded_words_without_inserting_spaces() {
        let std = base64::engine::general_purpose::STANDARD;
        let a = std.encode("아산스마트팩토리");
        let b = std.encode("마이스터고 학술제");
        let raw = format!("=?UTF-8?B?{a}?= =?UTF-8?B?{b}?=");
        assert_eq!(decode_mime_words(&raw), "아산스마트팩토리마이스터고 학술제");
    }

    #[test]
    fn decodes_quoted_printable_words() {
        assert_eq!(decode_mime_words("=?utf-8?Q?Hello=20World?="), "Hello World");
        assert_eq!(decode_mime_words("=?utf-8?Q?a_b?="), "a b");
    }

    /// 2026-11-04 에 실제로 받은 Gmail 머리말이다. Q 인코딩 낱말이 `=EA` 처럼
    /// **`=` 로 시작하면** 그 앞 `?` 와 붙어 `?=` 로 보여서, 둘째 낱말부터
    /// 통째로 안 풀렸다. 화면에 `=?UTF-8?Q?=EA=B8=89…` 가 그대로 떴다.
    #[test]
    fn q_words_that_start_with_an_escaped_byte_are_decoded() {
        let raw = "=?UTF-8?Q?[HOS_=EC=8B=9C=ED=97=98_3]_=EA=B8=B4?=\r\n \
=?UTF-8?Q?=EA=B8=89_-_11=EC=9B=94_11=EC=9D=BC_=ED=95=99?=\r\n \
=?UTF-8?Q?=EC=88=A0=EC=A0=9C_=EB=B6=80=EC=8A=A4_?=\r\n \
=?UTF-8?Q?=EC=9C=84=EC=B9=98_=EB=B3=80=EA=B2=BD_?=\r\n \
=?UTF-8?Q?(B-12_=E2=86=92_A-03)?=";
        assert_eq!(
            decode_mime_words(&unfold_headers(&format!("Subject: {raw}"))[0][9..]),
            "[HOS 시험 3] 긴급 - 11월 11일 학술제 부스 위치 변경 (B-12 → A-03)"
        );
    }

    /// 인코딩이 아닌 제목은 손대지 않는다.
    #[test]
    fn leaves_plain_text_alone() {
        assert_eq!(decode_mime_words("Your receipt #1821"), "Your receipt #1821");
        // 모양이 깨진 것도 지우지 말고 그대로 보여 준다.
        assert_eq!(decode_mime_words("=?broken"), "=?broken");
    }

    #[test]
    fn from_prefers_the_display_name() {
        assert_eq!(pretty_from("\"김태훈\" <kim@example.com>"), "김태훈");
        assert_eq!(pretty_from("<noreply@example.com>"), "noreply@example.com");
        assert_eq!(pretty_from("plain@example.com"), "plain@example.com");
    }

    /// 접힌 제목을 펴지 않으면 제목이 중간에서 잘린다.
    #[test]
    fn parses_folded_headers() {
        let std = base64::engine::general_purpose::STANDARD;
        let raw = format!(
            "* 1 FETCH (BODY[HEADER.FIELDS (FROM SUBJECT)] {{90}}\nFrom: \"학교\" <school@example.com>\r\nSubject: =?UTF-8?B?{}?=\r\n =?UTF-8?B?{}?=\r\n\n)",
            std.encode("제출 안내"),
            std.encode(" 11월 7일까지")
        );
        let (from, subject) = parse_headers(&raw);
        assert_eq!(from, "학교");
        assert_eq!(subject, "제출 안내 11월 7일까지");
    }

    #[test]
    fn reads_literal_length_from_the_end_of_a_line() {
        assert_eq!(trailing_literal("* 1 FETCH (BODY[HEADER] {123}"), Some(123));
        assert_eq!(trailing_literal("* 1 FETCH (BODY[HEADER] {12+}"), Some(12));
        assert_eq!(trailing_literal("a1 OK done"), None);
        assert_eq!(trailing_literal("* SEARCH {abc}"), None);
    }

    /// 비밀번호에 따옴표가 있으면 escape 해야 명령이 깨지지 않는다.
    #[test]
    fn quotes_escape_the_characters_that_would_break_the_command() {
        assert_eq!(quote("plain"), "\"plain\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn parses_search_results() {
        let lines = vec!["* SEARCH 12 13 40".to_string(), "* 3 EXISTS".to_string()];
        assert_eq!(parse_search(&lines), vec![12, 13, 40]);
        // 안 읽은 메일이 없으면 숫자 없이 온다.
        assert!(parse_search(&["* SEARCH".to_string()]).is_empty());
    }

    /// 기동 직후에 쌓여 있던 안 읽은 메일은 알리지 않는다.
    /// 이걸 빼면 안 읽은 메일이 많은 사람의 집이 재부팅마다 그만큼 말을 건다.
    #[tokio::test]
    async fn first_look_only_remembers() {
        let w = MailWatcher::default();
        assert!(w.absorb(&[1, 2, 3]).await.is_empty(), "첫 조회는 알리지 않는다");
        assert_eq!(w.absorb(&[1, 2, 3, 4]).await, vec![4], "그 뒤에 온 것만 알린다");
        assert!(w.absorb(&[1, 2, 3, 4]).await.is_empty(), "같은 메일을 두 번 알리지 않는다");
    }

    /// 시연으로 넣은 메일은 진짜 메일과 같은 길을 가야 하고, UID 가 겹치면 안 된다.
    #[tokio::test]
    async fn injected_mail_lands_in_recent_with_a_uid_that_cannot_collide() {
        let w = MailWatcher::default();
        let a = w.inject("담임 선생님", "현장실습 서류 제출").await;
        let b = w.inject("쿠팡", "오늘의 특가").await;
        assert!(a.uid >= DEMO_UID_BASE && b.uid == a.uid + 1);

        let recent = w.recent().await;
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].subject, "현장실습 서류 제출");
    }

    /// 첫 조회 전인지 알 수 있어야 "지켜보기 시작" 줄을 한 번만 남긴다.
    #[tokio::test]
    async fn is_cold_until_the_first_look() {
        let w = MailWatcher::default();
        assert!(w.is_cold().await);
        w.absorb(&[1]).await;
        assert!(!w.is_cold().await);
    }

    /// 광고가 한꺼번에 몰려와도 능동 루프를 메일로 다 채우지 않는다.
    #[tokio::test]
    async fn caps_how_many_it_announces_at_once() {
        let w = MailWatcher::default();
        w.absorb(&[]).await;
        let fresh = w.absorb(&[10, 11, 12, 13, 14]).await;
        assert_eq!(fresh.len(), MAX_NEW_PER_POLL);
        assert_eq!(fresh, vec![10, 11, 12], "오래된 것부터");
    }

    #[tokio::test]
    async fn recent_keeps_only_the_last_few() {
        let w = MailWatcher::default();
        for uid in 1..=8u32 {
            w.push(Mail { uid, from: "a".into(), subject: "b".into() }).await;
        }
        let recent = w.recent().await;
        assert_eq!(recent.len(), KEEP_RECENT);
        assert_eq!(recent[0].uid, 4, "오래된 것이 밀려난다");
    }

    /// 설정이 덜 됐으면 계정을 만들지 않는다 — 켜 두고 비밀번호만 비운 상태에서
    /// 1분마다 로그인 실패 로그가 쌓이는 것을 막는다.
    #[test]
    fn account_needs_both_the_switch_and_the_credentials() {
        // 빈 JSON 에서 만든 설정 = 모든 기본값. 기본값이 '꺼짐'인지도 같이 확인한다.
        let mut s: crate::settings::Settings = serde_json::from_str("{}").unwrap();
        assert!(Account::from_settings(&s).is_none(), "기본값은 꺼져 있다");

        s.mail_enabled = true;
        s.mail_user = "me@gmail.com".into();
        assert!(Account::from_settings(&s).is_none(), "비밀번호가 없으면 안 된다");

        s.mail_app_password = "abcdefghijklmnop".into();
        let acct = Account::from_settings(&s).expect("이제 쓸 수 있다");
        assert_eq!(acct.host, DEFAULT_HOST);
        assert_eq!(acct.port, DEFAULT_PORT);
    }
}
