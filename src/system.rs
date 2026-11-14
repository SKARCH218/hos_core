//! 젯슨 실제 시스템 상태 조회 (/proc, /sys에서 직접 읽는다).
//!
//! 관제 대시보드의 CPU/RAM/온도/가동시간 카드는 전부 여기서 나온 실제 값으로 그린다.
//! 읽을 수 없는 항목(예: 온도 센서가 없는 환경)은 null로 반환하고, 프론트에서는
//! 그 카드를 아예 숨긴다 - 가짜 숫자를 만들어 보여주지 않는다.

use serde_json::{json, Value};
use std::time::Duration;

/// /proc/stat 첫 줄(cpu 합계)의 누적 지터 값. 두 번 읽어 델타로 사용률을 계산한다.
#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

fn read_cpu_times() -> Option<CpuTimes> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().next()?;
    let mut fields = line.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let values: Vec<u64> = fields.filter_map(|v| v.parse::<u64>().ok()).collect();
    if values.len() < 5 {
        return None;
    }
    // user nice system idle iowait irq softirq steal ...
    let idle = values[3] + values[4]; // idle + iowait
    let total: u64 = values.iter().sum();
    Some(CpuTimes { idle, total })
}

/// 약 200ms 간격으로 /proc/stat을 두 번 읽어 그 사이의 실제 CPU 사용률(%)을 계산한다.
async fn cpu_percent() -> Option<f64> {
    let first = read_cpu_times()?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let second = read_cpu_times()?;

    let total_delta = second.total.saturating_sub(first.total) as f64;
    let idle_delta = second.idle.saturating_sub(first.idle) as f64;
    if total_delta <= 0.0 {
        return None;
    }
    Some((((total_delta - idle_delta) / total_delta) * 100.0).clamp(0.0, 100.0))
}

/// /proc/meminfo에서 MemTotal / MemAvailable을 읽어 (사용중 kB, 전체 kB)를 반환한다.
fn mem_kb() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let (key, rest) = line.split_once(':')?;
        let value = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok());
        match key {
            "MemTotal" => total = value,
            "MemAvailable" => available = value,
            _ => {}
        }
        if total.is_some() && available.is_some() {
            break;
        }
    }
    let total = total?;
    let available = available?;
    Some((total.saturating_sub(available), total))
}

fn uptime_secs() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    text.split_whitespace().next()?.parse::<f64>().ok().map(|v| v as u64)
}

/// thermal_zone0(젯슨에서는 cpu-thermal)의 온도를 °C로 읽는다.
/// 읽히지 않으면 None을 반환하고, 프론트는 온도 카드를 숨긴다.
fn temp_c() -> Option<f64> {
    let raw = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp").ok()?;
    let milli = raw.trim().parse::<f64>().ok()?;
    Some(milli / 1000.0)
}

fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim_end_matches('\0').trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 대시보드 상단 메타(호스트명 · 보드 모델 · 아키텍처)에 쓰는 실제 값.
fn host_info() -> Value {
    json!({
        "hostname": read_trimmed("/etc/hostname"),
        "model": read_trimmed("/proc/device-tree/model"),
        "arch": std::env::consts::ARCH,
    })
}

/// GET /api/system 응답 본문. 값을 못 읽은 항목은 null로 남긴다.
pub async fn snapshot(cfg: &crate::config::Config, settings: &crate::settings::Settings) -> Value {
    let cpu = cpu_percent().await;
    let mem = mem_kb();
    let (mem_used_kb, mem_total_kb) = match mem {
        Some((used, total)) => (Some(used), Some(total)),
        None => (None, None),
    };
    let mem_percent = match mem {
        Some((used, total)) if total > 0 => Some((used as f64 / total as f64) * 100.0),
        _ => None,
    };

    json!({
        "cpu_percent": cpu,
        "mem_used_kb": mem_used_kb,
        "mem_total_kb": mem_total_kb,
        "mem_percent": mem_percent,
        "uptime_secs": uptime_secs(),
        "temp_c": temp_c(),
        "host": host_info(),
        // 프론트의 "AI 에이전트 코어" 카드에 표시하는 실제 설정값 (실행 상태가 아니라 신원 정보다).
        // 웹 패널에서 바꿀 수 있는 값이므로 config가 아니라 settings.json 쪽을 읽는다.
        "agent": {
            "model": settings.lm_studio_model,
            "base_url": settings.lm_studio_base_url,
        },
        "mqtt": {
            "host": cfg.mqtt_broker_host,
            "port": cfg.mqtt_broker_port,
            "mock": cfg.mqtt_mock_mode,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_and_uptime_are_readable_on_linux() {
        // 리눅스(젯슨)에서만 /proc이 있으므로 그 외 플랫폼에서는 검사를 건너뛴다.
        if !std::path::Path::new("/proc/meminfo").exists() {
            return;
        }
        let (used, total) = mem_kb().expect("/proc/meminfo를 읽을 수 있어야 함");
        assert!(total > 0);
        assert!(used <= total);
        assert!(uptime_secs().expect("/proc/uptime을 읽을 수 있어야 함") > 0);
    }

    #[tokio::test]
    async fn cpu_percent_is_within_range_on_linux() {
        if !std::path::Path::new("/proc/stat").exists() {
            return;
        }
        let pct = cpu_percent().await.expect("/proc/stat 델타로 사용률을 계산할 수 있어야 함");
        assert!((0.0..=100.0).contains(&pct));
    }
}

// ===================== 기기 식별 =====================

/// 이 젯슨의 **안정적인 고유 ID**.
///
/// HOS는 집집마다 설치되는 제품이고, 제조사 도메인 아래에서 기기마다 하위 도메인을
/// 받는다(`<id>.hos.…`). 그러려면 재부팅·네트워크 변경과 무관하게 같은 값이
/// 나와야 한다. 그래서 `/etc/machine-id`를 쓴다 — 설치할 때 한 번 정해지고 바뀌지 않는다.
///
/// machine-id를 그대로 노출하지 않고 해시해서 쓴다. 그 값은 시스템 식별자라
/// 도메인처럼 공개되는 곳에 원본을 박으면 안 된다.
pub fn device_id() -> String {
    let raw = std::fs::read_to_string("/etc/machine-id")
        .or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id"))
        .unwrap_or_default();
    let raw = raw.trim();

    if raw.is_empty() {
        // machine-id가 없는 환경(컨테이너 등)에서는 호스트명으로 떨어진다.
        // 고유성은 약해지지만 "매번 바뀌는 것"보다는 낫다.
        let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
        return short_hash(host.trim());
    }
    short_hash(raw)
}

/// 도메인 라벨로 쓸 수 있는 짧은 해시(영소문자+숫자 12자).
fn short_hash(input: &str) -> String {
    // 외부 크레이트 없이 쓰는 FNV-1a 64비트. 암호학적 용도가 아니라
    // "같은 기기면 같은 값"만 보장하면 된다.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // 36진수로 줄이고 12자로 맞춘다. 도메인 라벨은 숫자로 시작해도 되지만
    // 읽기 좋게 'h'를 붙인다.
    let mut v = h;
    let mut out = String::new();
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    while v > 0 && out.len() < 11 {
        out.push(ALPHABET[(v % 36) as usize] as char);
        v /= 36;
    }
    while out.len() < 11 {
        out.push('0');
    }
    format!("h{out}")
}

#[cfg(test)]
mod device_id_tests {
    use super::{device_id, short_hash};

    /// 같은 기기면 항상 같은 ID여야 한다. 재부팅할 때마다 바뀌면
    /// 하위 도메인과 인증서가 매번 달라진다.
    #[test]
    fn is_stable_for_the_same_input() {
        assert_eq!(short_hash("abc"), short_hash("abc"));
        assert_ne!(short_hash("abc"), short_hash("abd"));
    }

    /// 도메인 라벨로 쓸 수 있어야 한다(영소문자·숫자만, 하이픈 없음).
    #[test]
    fn is_a_valid_dns_label() {
        for input in ["", "abc", "9f2c1e4a8b7d4f3c9e1a2b3c4d5e6f70", "젯슨"] {
            let id = short_hash(input);
            assert_eq!(id.len(), 12, "{id}");
            assert!(id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{id}");
            assert!(id.chars().next().unwrap().is_ascii_lowercase(), "{id}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_device_has_an_id() {
        let id = device_id();
        assert_eq!(id.len(), 12);
        assert_eq!(id, device_id(), "두 번 불러도 같아야 한다");
    }
}
