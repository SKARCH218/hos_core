//! 최근 로그를 메모리에 담아두는 링 버퍼 + 그것을 채우는 tracing Layer.
//!
//! 관제 대시보드의 "실시간 로그" 패널은 여기에 쌓인 실제 tracing 이벤트만 보여준다
//! (샘플 텍스트가 아니다). 파일/디스크에 남기지 않고 프로세스 메모리에만 최근 N줄을
//! 유지하는, 화면 표시 전용의 가벼운 버퍼다.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing::Subscriber;
use tracing_subscriber::layer::{Context, Layer};

pub const LOG_CAPACITY: usize = 200;

pub struct LogBuffer {
    capacity: usize,
    lines: Mutex<VecDeque<String>>,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(LogBuffer { capacity, lines: Mutex::new(VecDeque::with_capacity(capacity)) })
    }

    fn push(&self, line: String) {
        // 로그를 기록하다 패닉이 나면 서비스 전체가 죽으므로, lock 실패는 조용히 무시한다.
        if let Ok(mut lines) = self.lines.lock() {
            if lines.len() == self.capacity {
                lines.pop_front();
            }
            lines.push_back(line);
        }
    }

    /// 오래된 줄이 앞, 최신 줄이 뒤에 오도록 현재 버퍼 내용을 복사해 반환한다.
    pub fn snapshot(&self) -> Vec<String> {
        self.lines.lock().map(|l| l.iter().cloned().collect()).unwrap_or_default()
    }
}

/// tracing 이벤트의 필드에서 사람이 읽을 메시지를 뽑아내는 방문자.
/// message 필드가 본문이고, 나머지 필드는 `key=value` 형태로 뒤에 덧붙인다.
#[derive(Default)]
struct MessageVisitor {
    message: String,
    extras: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.extras.push_str(&format!(" {}={:?}", field.name(), value));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.extras.push_str(&format!(" {}={}", field.name(), value));
        }
    }
}

/// 시스템 로컬 시간(젯슨은 KST)으로 HH:MM:SS 문자열을 만든다.
/// 여러 줄 텍스트를 로그 한 줄로 줄인다. 너무 길면 뒤를 자른다.
pub fn one_line(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let head: String = flat.chars().take(max_chars).collect();
    format!("{head}… ({}자)", flat.chars().count())
}

#[cfg(test)]
mod one_line_tests {
    use super::one_line;

    #[test]
    fn collapses_newlines_and_truncates() {
        let s = one_line("첫 줄\n\n둘째 줄   셋째", 100);
        assert_eq!(s, "첫 줄 둘째 줄 셋째");
        let long = "가".repeat(300);
        let out = one_line(&long, 50);
        assert!(out.chars().count() < 80, "{out}");
        assert!(out.contains("300자"), "{out}");
    }
}

pub fn local_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // localtime_r은 스레드 안전하며, /etc/localtime 기준의 로컬 시간으로 변환한다.
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if ok {
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    } else {
        "--:--:--".to_string()
    }
}

pub struct LogLayer {
    buffer: Arc<LogBuffer>,
}

impl LogLayer {
    pub fn new(buffer: Arc<LogBuffer>) -> Self {
        LogLayer { buffer }
    }
}

impl<S: Subscriber> Layer<S> for LogLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);

        let meta = event.metadata();
        self.buffer.push(format!(
            "{} {:<5} {} {}{}",
            local_hms(),
            meta.level().as_str(),
            meta.target(),
            visitor.message,
            visitor.extras
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_drops_oldest_beyond_capacity() {
        let buf = LogBuffer::new(3);
        for i in 0..5 {
            buf.push(format!("line{i}"));
        }
        assert_eq!(buf.snapshot(), vec!["line2", "line3", "line4"]);
    }

    #[test]
    fn local_hms_has_expected_shape() {
        let s = local_hms();
        assert_eq!(s.len(), 8, "HH:MM:SS 형식이어야 함: {s}");
        assert_eq!(s.as_bytes()[2], b':');
        assert_eq!(s.as_bytes()[5], b':');
    }
}
