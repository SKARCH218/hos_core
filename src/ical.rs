//! 구글 캘린더(공개 iCal 주소)를 읽어 집 일정으로 들여온다.
//!
//! 왜 OAuth 가 아니라 iCal 인가:
//!   기획서의 사용자는 "집에 사는 사람"이지 개발자가 아니다. OAuth 를 쓰려면
//!   구글 클라우드 콘솔에서 앱을 만들고 동의 화면을 통과해야 하는데, 집집마다
//!   설치되는 제품에서 그걸 요구할 수는 없다. 캘린더 설정에서 주소 하나를
//!   복사해 붙이는 쪽이 제품에 맞는다.
//!
//! 들여온 일정은 **읽기 전용 사본**이다.
//!   사용자가 말로 넣은 일정(source 없음)과 섞이면 동기화할 때마다 지워지거나
//!   두 배로 늘어난다. 그래서 캘린더에서 온 것만 source="calendar" 로 표시하고,
//!   동기화할 때 그것만 통째로 갈아끼운다.

use crate::proactive::{Event, EventStore};

/// 비공개 iCal 주소에서 **캘린더 id 만** 뽑는다.
///
/// `https://calendar.google.com/calendar/ical/<id>/private-<토큰>/basic.ics`
/// 에서 `<id>`(보통 사용자의 구글 계정 주소를 퍼센트 인코딩한 것)를 돌려준다.
/// 화면에 캘린더를 끼워 넣으려면 이 id 가 필요한데, 주소 전체를 화면에 넘기면
/// **토큰까지 같이 나간다** — 그 토큰 한 줄이면 누구나 이 사람의 일정을
/// 전부 읽을 수 있다. 그래서 id 만 떼어 준다.
pub fn embed_id(ics_url: &str) -> Option<String> {
    let rest = ics_url.split("/calendar/ical/").nth(1)?;
    let id = rest.split('/').next()?;
    // 토큰이 섞여 들어오는 모양이면 아무것도 주지 않는다. 의심스러우면 안 주는 쪽.
    if id.is_empty() || id.contains("private-") || id.contains("basic.ics") {
        return None;
    }
    Some(id.to_string())
}

/// 앞으로 며칠치까지 들여올지. 능동 제안이 보는 건 사실상 '내일'까지라
/// 넉넉히 2주면 충분하고, 그 이상은 목록만 지저분해진다.
const LOOKAHEAD_DAYS: i64 = 14;
/// 캘린더가 통째로 이상해도 일정 목록을 뒤덮지 않도록 상한을 둔다.
const MAX_EVENTS: usize = 200;
const SOURCE: &str = "calendar";

/// 접힌 줄(RFC 5545 line folding)을 편다.
/// iCal 은 75옥텟마다 줄을 끊고 다음 줄을 공백/탭으로 시작한다.
/// 이걸 펴지 않으면 긴 제목이 중간에서 잘린다.
fn unfold(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let last = out.last_mut().unwrap();
            last.push_str(&line[1..]);
        } else {
            out.push(line.to_string());
        }
    }
    out
}

/// `SUMMARY;LANGUAGE=ko:생일` → ("SUMMARY", {"LANGUAGE":"ko"}, "생일")
fn split_line(line: &str) -> Option<(String, Vec<(String, String)>, String)> {
    let colon = find_value_colon(line)?;
    let (head, value) = line.split_at(colon);
    let value = &value[1..];
    let mut parts = head.split(';');
    let name = parts.next()?.to_ascii_uppercase();
    let params = parts
        .filter_map(|p| {
            let mut kv = p.splitn(2, '=');
            Some((kv.next()?.to_ascii_uppercase(), kv.next()?.trim_matches('"').to_string()))
        })
        .collect();
    Some((name, params, value.to_string()))
}

/// 값을 여는 콜론의 위치. 따옴표 안의 콜론은 건너뛴다
/// (`TZID="Asia/Seoul"` 같은 값에 콜론이 들어갈 수 있다).
fn find_value_colon(line: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => return Some(i),
            _ => {}
        }
    }
    None
}

/// iCal 의 TEXT 값 이스케이프를 푼다.
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('N') => out.push('\n'),
            Some(other) => out.push(other), // \, \; \,
            None => {}
        }
    }
    out
}

/// 하루를 86400초로 보고 날짜를 더한다.
/// 이 프로젝트에는 날짜 라이브러리가 없고, libc 로 로컬 시간을 다룬다
/// (proactive::local_now 와 같은 방식).
fn ymd_to_epoch_utc(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> i64 {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = y - 1900;
    tm.tm_mon = m as i32 - 1;
    tm.tm_mday = d as i32;
    tm.tm_hour = hh as i32;
    tm.tm_min = mm as i32;
    unsafe { libc::timegm(&mut tm) as i64 }
}

fn epoch_to_local_ymd_hm(epoch: i64) -> (String, String) {
    let t = epoch as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm).is_null() } {
        return ("1970-01-01".into(), "00:00".into());
    }
    (
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
    )
}

/// 로컬 자정 기준 날짜 문자열에 days 를 더한다.
fn add_days(date: &str, days: i64) -> String {
    let (y, m, d) = match parse_ymd(date) {
        Some(v) => v,
        None => return date.to_string(),
    };
    // 정오를 기준으로 더해 서머타임 경계에서 날짜가 밀리지 않게 한다.
    let base = ymd_to_epoch_utc(y, m, d, 12, 0) + days * 86_400;
    let t = base as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::gmtime_r(&t, &mut tm).is_null() } {
        return date.to_string();
    }
    format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
}

fn parse_ymd(s: &str) -> Option<(i32, u32, u32)> {
    // 위와 같은 이유. UNTIL 값은 캘린더에서 그대로 온다.
    if !s.is_ascii() || s.len() < 10 {
        return None;
    }
    Some((s[0..4].parse().ok()?, s[5..7].parse().ok()?, s[8..10].parse().ok()?))
}

/// 요일 번호(0=일). 자이크 공식 대신 libc 로 계산해 다른 곳과 어긋나지 않게 한다.
fn weekday_of(date: &str) -> u32 {
    let Some((y, m, d)) = parse_ymd(date) else { return 0 };
    let t = ymd_to_epoch_utc(y, m, d, 12, 0) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::gmtime_r(&t, &mut tm).is_null() } {
        return 0;
    }
    tm.tm_wday as u32
}

/// DTSTART 값을 (날짜, 시각?) 으로 바꾼다.
///
/// 세 가지 꼴을 다룬다:
///   VALUE=DATE:20261103          → 종일 일정. 시각 없음.
///   TZID=Asia/Seoul:20261103T090000 → 그 지역의 벽시계 시각. 젯슨도 같은 지역이라 그대로 쓴다.
///   20261103T000000Z             → UTC. 로컬로 바꾼다.
fn parse_dtstart(params: &[(String, String)], value: &str) -> Option<(String, Option<String>)> {
    // 바이트 단위로 자르기 때문에 ASCII 가 아니면 문자 경계가 깨져 패닉한다.
    // 남의 서버에서 받은 글자라 "설마 이상한 게 올까"로 넘길 수 없다.
    if !value.is_ascii() {
        return None;
    }
    let is_date = params
        .iter()
        .any(|(k, v)| k == "VALUE" && v.eq_ignore_ascii_case("DATE"))
        || (value.len() == 8 && !value.contains('T'));
    if is_date {
        if value.len() < 8 {
            return None;
        }
        return Some((format!("{}-{}-{}", &value[0..4], &value[4..6], &value[6..8]), None));
    }

    if value.len() < 15 || value.as_bytes()[8] != b'T' {
        return None;
    }
    let y: i32 = value[0..4].parse().ok()?;
    let mo: u32 = value[4..6].parse().ok()?;
    let d: u32 = value[6..8].parse().ok()?;
    let hh: u32 = value[9..11].parse().ok()?;
    let mi: u32 = value[11..13].parse().ok()?;

    if value.ends_with('Z') {
        let (date, hm) = epoch_to_local_ymd_hm(ymd_to_epoch_utc(y, mo, d, hh, mi));
        return Some((date, Some(hm)));
    }
    // TZID 가 붙었거나 아무것도 없는 경우: 벽시계 시각 그대로.
    Some((format!("{y:04}-{mo:02}-{d:02}"), Some(format!("{hh:02}:{mi:02}"))))
}

/// RRULE 을 해석해 창 안의 날짜들을 만든다.
///
/// DAILY / WEEKLY 만 펼친다. MONTHLY·YEARLY 는 생일처럼 드물게 오고,
/// 잘못 펼치면 없는 날에 일정이 생겨 더 나쁘다. 못 펼치는 건 첫 날짜만 남긴다.
fn expand_rrule(rule: &str, start_date: &str, from: &str, to: &str) -> Vec<String> {
    let mut freq = "";
    let mut interval: i64 = 1;
    let mut count: Option<usize> = None;
    let mut until: Option<String> = None;
    let mut byday: Vec<u32> = Vec::new();

    for part in rule.split(';') {
        let mut kv = part.splitn(2, '=');
        let (Some(k), Some(v)) = (kv.next(), kv.next()) else { continue };
        match k.to_ascii_uppercase().as_str() {
            "FREQ" => freq = if v.eq_ignore_ascii_case("DAILY") {
                "DAILY"
            } else if v.eq_ignore_ascii_case("WEEKLY") {
                "WEEKLY"
            } else if v.eq_ignore_ascii_case("MONTHLY") {
                "MONTHLY"
            } else if v.eq_ignore_ascii_case("YEARLY") {
                "YEARLY"
            } else {
                ""
            },
            "INTERVAL" => interval = v.parse().unwrap_or(1).max(1),
            "COUNT" => count = v.parse().ok(),
            "UNTIL" => {
                if v.is_ascii() && v.len() >= 8 {
                    until = Some(format!("{}-{}-{}", &v[0..4], &v[4..6], &v[6..8]));
                }
            }
            "BYDAY" => {
                byday = v
                    .split(',')
                    .filter_map(|d| {
                        // "2MO" 처럼 앞에 숫자가 붙을 수 있다. 뒤 두 글자만 본다.
                        let d = d.trim();
                        // get() 은 문자 경계가 아니면 None 을 주므로 자르기는 안전하지만,
                        // 뜻이 분명하도록 ASCII 만 받는다.
                        if !d.is_ascii() {
                            return None;
                        }
                        let code = d.get(d.len().saturating_sub(2)..)?.to_ascii_uppercase();
                        Some(match code.as_str() {
                            "SU" => 0,
                            "MO" => 1,
                            "TU" => 2,
                            "WE" => 3,
                            "TH" => 4,
                            "FR" => 5,
                            "SA" => 6,
                            _ => return None,
                        })
                    })
                    .collect();
            }
            _ => {}
        }
    }

    if freq.is_empty() {
        // 모르는 반복 규칙(FREQ=HOURLY 같은 것)은 시작일 하나로만 본다.
        // **창 밖이면 버린다** — 전에는 그냥 내보내서, 2024년에 시작한
        // 해마다 생일이 2024-01-22 그대로 올해 목록에 섞여 있었다.
        return if start_date >= from && start_date <= to {
            vec![start_date.to_string()]
        } else {
            Vec::new()
        };
    }

    if freq == "YEARLY" || freq == "MONTHLY" {
        return expand_by_calendar(
            freq == "YEARLY",
            interval,
            count,
            until.as_deref(),
            start_date,
            from,
            to,
        );
    }

    let mut out = Vec::new();
    let mut emitted = 0usize;
    // 창 끝까지 하루씩 훑는다. 창이 2주라 비용이 문제되지 않고,
    // INTERVAL·BYDAY 조합을 따로 계산하는 것보다 틀릴 여지가 적다.
    //
    // 다만 **창 앞에서 시작한다**. 2024년에 시작한 매주 수업을 2026년 창까지
    // 걸어가려면 700번을 걸어야 하는데 상한이 414번이라 그냥 사라졌다.
    // DAILY·WEEKLY 의 간격 판정은 DTSTART 기준 나머지라서 어디서 시작해도
    // 결과가 같다. COUNT 가 있을 때만 처음부터 세어야 한다.
    let mut day = if count.is_none() && start_date < from {
        from.to_string()
    } else {
        start_date.to_string()
    };
    for _ in 0..(LOOKAHEAD_DAYS + 400) {
        if day.as_str() > to {
            break;
        }
        if let Some(u) = &until {
            if day.as_str() > u.as_str() {
                break;
            }
        }
        let hit = match freq {
            "DAILY" => days_between(start_date, &day) % interval == 0,
            "WEEKLY" => {
                let weeks_ok = (days_between(start_date, &day) / 7) % interval == 0;
                let day_ok = if byday.is_empty() {
                    weekday_of(&day) == weekday_of(start_date)
                } else {
                    byday.contains(&weekday_of(&day))
                };
                weeks_ok && day_ok
            }
            _ => false,
        };
        if hit {
            emitted += 1;
            if let Some(c) = count {
                if emitted > c {
                    break;
                }
            }
            if day.as_str() >= from {
                out.push(day.clone());
            }
        }
        day = add_days(&day, 1);
    }
    out
}

/// 그 달이 며칠까지 있는가. 2월 29일 생일을 평년에 만들지 않으려고 쓴다.
fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// 해마다·달마다 반복을 창 안에서 **바로 만든다**(하루씩 걷지 않는다).
///
/// 생일·기념일은 DTSTART 가 몇 년 전인 게 보통이다. 걸어서 가면 창에 닿기
/// 전에 반복 상한에 걸렸고, 그러면 시작일이 그대로 목록에 올라왔다.
fn expand_by_calendar(
    yearly: bool,
    interval: i64,
    count: Option<usize>,
    until: Option<&str>,
    start_date: &str,
    from: &str,
    to: &str,
) -> Vec<String> {
    let (Some((sy, sm, sd)), Some((fy, fm, _)), Some((ty, tm, _))) =
        (parse_ymd(start_date), parse_ymd(from), parse_ymd(to))
    else {
        return Vec::new();
    };

    // 창은 길어야 몇 주라 후보가 한 줌이다. 앞뒤로 한 칸씩 넉넉히 본다.
    let mut months: Vec<(i32, u32)> = Vec::new();
    if yearly {
        for y in (fy - 1)..=(ty + 1) {
            months.push((y, sm));
        }
    } else {
        let end = if tm == 12 { (ty + 1, 1) } else { (ty, tm + 1) };
        let (mut y, mut m) = if fm == 1 { (fy - 1, 12) } else { (fy, fm - 1) };
        while (y, m) <= end {
            months.push((y, m));
            if m == 12 {
                y += 1;
                m = 1;
            } else {
                m += 1;
            }
        }
    }

    let mut out = Vec::new();
    for (y, m) in months {
        let steps =
            if yearly { (y - sy) as i64 } else { (y - sy) as i64 * 12 + m as i64 - sm as i64 };
        if steps < 0 || steps % interval != 0 {
            continue;
        }
        if let Some(c) = count {
            if (steps / interval) as usize >= c {
                continue;
            }
        }
        // 2월 29일 생일은 평년에 날이 없다. 그런 해는 건너뛴다(30일로 밀지 않는다).
        if sd == 0 || sd > days_in_month(y, m) {
            continue;
        }
        let d = format!("{y:04}-{m:02}-{sd:02}");
        if let Some(u) = until {
            if d.as_str() > u {
                continue;
            }
        }
        if d.as_str() >= from && d.as_str() <= to {
            out.push(d);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn days_between(a: &str, b: &str) -> i64 {
    let (Some((y1, m1, d1)), Some((y2, m2, d2))) = (parse_ymd(a), parse_ymd(b)) else {
        return 0;
    };
    (ymd_to_epoch_utc(y2, m2, d2, 12, 0) - ymd_to_epoch_utc(y1, m1, d1, 12, 0)) / 86_400
}

/// iCal 본문에서 창(from..=to) 안의 일정을 뽑는다.
pub fn parse(ics: &str, from: &str, to: &str) -> Vec<(String, String, Option<String>)> {
    let mut out: Vec<(String, String, Option<String>)> = Vec::new();
    let mut in_event = false;
    let mut summary: Option<String> = None;
    let mut dtstart: Option<(String, Option<String>)> = None;
    let mut rrule: Option<String> = None;
    let mut cancelled = false;

    for line in unfold(ics) {
        let upper = line.trim_end().to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" {
            in_event = true;
            summary = None;
            dtstart = None;
            rrule = None;
            cancelled = false;
            continue;
        }
        if upper == "END:VEVENT" {
            in_event = false;
            if cancelled {
                continue;
            }
            if let (Some(title), Some((date, time))) = (summary.take(), dtstart.take()) {
                let dates = match &rrule {
                    Some(r) => expand_rrule(r, &date, from, to),
                    None => {
                        if date.as_str() >= from && date.as_str() <= to {
                            vec![date.clone()]
                        } else {
                            Vec::new()
                        }
                    }
                };
                for d in dates {
                    out.push((title.clone(), d, time.clone()));
                    if out.len() >= MAX_EVENTS {
                        return out;
                    }
                }
            }
            continue;
        }
        if !in_event {
            continue;
        }
        let Some((name, params, value)) = split_line(&line) else { continue };
        match name.as_str() {
            "SUMMARY" => summary = Some(unescape(&value)),
            "DTSTART" => dtstart = parse_dtstart(&params, value.trim()),
            "RRULE" => rrule = Some(value.trim().to_string()),
            "STATUS" => cancelled = value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }
    out
}

/// 캘린더를 한 번 읽어 일정 저장소에 반영한다.
/// 돌려주는 값은 들여온 개수.
pub async fn sync_once(url: &str, store: &EventStore) -> Result<usize, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(url).send().await.map_err(|e| format!("캘린더를 가져오지 못했습니다: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("캘린더 응답이 HTTP {}", resp.status()));
    }
    let body = resp.text().await.map_err(|e| format!("캘린더 본문을 읽지 못했습니다: {e}"))?;
    if !body.contains("BEGIN:VCALENDAR") {
        return Err("iCal 형식이 아닙니다. 캘린더의 '공개 주소(ICS)'인지 확인하세요.".into());
    }

    let today = crate::proactive::local_now().date;
    let to = add_days(&today, LOOKAHEAD_DAYS);
    let found = parse(&body, &today, &to);

    let events: Vec<Event> = found
        .into_iter()
        .map(|(title, date, time)| Event {
            // 같은 일정이 매번 같은 id 를 갖게 한다. 그래야 화면에서 깜빡이지 않는다.
            id: stable_id(&title, &date, time.as_deref()),
            title,
            date,
            time,
            note: None,
            source: Some(SOURCE.to_string()),
        })
        .collect();

    let n = events.len();
    store.replace_source(SOURCE, events)?;
    Ok(n)
}

fn stable_id(title: &str, date: &str, time: Option<&str>) -> String {
    // FNV-1a. 암호용이 아니라 목록에서 구분만 되면 된다 (system::device_id 와 같은 방식).
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in title.as_bytes().iter().chain(date.as_bytes()).chain(time.unwrap_or("").as_bytes()) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("cal{h:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 화면에 넘기는 값에 **토큰이 섞이면 안 된다**. 비공개 주소 한 줄이면
    /// 누구나 이 사람의 일정을 전부 읽는다.
    #[test]
    fn embed_id_never_carries_the_secret_token() {
        let url = "https://calendar.google.com/calendar/ical/me%40gmail.com/private-abc123deadbeef/basic.ics";
        let id = embed_id(url).expect("id 를 뽑아야 한다");
        assert_eq!(id, "me%40gmail.com");
        assert!(!id.contains("private"), "토큰이 새면 안 된다");
        assert!(!id.contains("abc123deadbeef"));
    }

    #[test]
    fn embed_id_gives_up_on_shapes_it_does_not_know() {
        assert_eq!(embed_id(""), None);
        assert_eq!(embed_id("https://example.com/foo.ics"), None);
        assert_eq!(embed_id("https://calendar.google.com/calendar/ical//private-x/basic.ics"), None);
    }

    const SAMPLE: &str = "BEGIN:VCALENDAR\r\n\
BEGIN:VEVENT\r\n\
SUMMARY:어머님 방문\r\n\
DTSTART;VALUE=DATE:20261103\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
SUMMARY:손님 방문\r\n\
DTSTART;TZID=Asia/Seoul:20261104T090000\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn reads_all_day_and_timed_events() {
        let got = parse(SAMPLE, "2026-11-01", "2026-11-30");
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], ("어머님 방문".into(), "2026-11-03".into(), None));
        assert_eq!(got[1], ("손님 방문".into(), "2026-11-04".into(), Some("09:00".into())));
    }

    #[test]
    fn events_outside_the_window_are_dropped() {
        let got = parse(SAMPLE, "2026-12-01", "2026-12-31");
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn folded_long_titles_are_joined() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:아주 긴 제\r\n 목입니다\r\nDTSTART;VALUE=DATE:20261103\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-01", "2026-11-30");
        assert_eq!(got[0].0, "아주 긴 제목입니다");
    }

    #[test]
    fn escaped_text_is_unescaped() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:회의\\, 2층\r\nDTSTART;VALUE=DATE:20261103\r\nEND:VEVENT\r\n";
        assert_eq!(parse(ics, "2026-11-01", "2026-11-30")[0].0, "회의, 2층");
    }

    #[test]
    fn cancelled_events_are_skipped() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:취소된 회의\r\nSTATUS:CANCELLED\r\nDTSTART;VALUE=DATE:20261103\r\nEND:VEVENT\r\n";
        assert!(parse(ics, "2026-11-01", "2026-11-30").is_empty());
    }

    #[test]
    fn utc_times_become_local() {
        // 20261103T000000Z 는 KST(+9)로 11월 3일 09:00 이다.
        // 젯슨이 KST 가 아니면 이 단언은 의미가 없으므로 날짜만 확인한다.
        let ics = "BEGIN:VEVENT\r\nSUMMARY:UTC 회의\r\nDTSTART:20261103T000000Z\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-01", "2026-11-30");
        assert_eq!(got.len(), 1);
        assert!(got[0].2.is_some(), "시각이 있어야 한다");
    }

    #[test]
    fn weekly_rrule_expands_within_window() {
        // 2026-11-02 는 월요일. 매주 월요일 반복.
        let ics = "BEGIN:VEVENT\r\nSUMMARY:주간 회의\r\n\
DTSTART;TZID=Asia/Seoul:20261102T100000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-02", "2026-11-23");
        let dates: Vec<&str> = got.iter().map(|(_, d, _)| d.as_str()).collect();
        assert_eq!(dates, vec!["2026-11-02", "2026-11-09", "2026-11-16", "2026-11-23"], "{got:?}");
    }

    #[test]
    fn daily_rrule_honours_count() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:3일 연속\r\n\
DTSTART;VALUE=DATE:20261103\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-01", "2026-11-30");
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[2].1, "2026-11-05");
    }

    #[test]
    fn daily_rrule_honours_until() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:기간 한정\r\n\
DTSTART;VALUE=DATE:20261103\r\nRRULE:FREQ=DAILY;UNTIL=20261105T000000Z\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-01", "2026-11-30");
        assert_eq!(got.len(), 3, "{got:?}");
    }

    /// 실제로 겪은 일이다. 2024년에 등록한 '병훈이생일'(FREQ=YEARLY)이
    /// **2024-01-22 그대로** 올해 목록에 올라와 있었다. 해마다 반복을 몰라서
    /// 시작일을 창 검사도 없이 내보냈기 때문이다.
    #[test]
    fn yearly_birthday_from_years_ago_lands_on_this_years_date() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:병훈이생일\r\n\
DTSTART;VALUE=DATE:20240122\r\nRRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n";

        // 올해 생일이 든 창: 올해 날짜로 한 번 나와야 한다.
        let got = parse(ics, "2027-01-15", "2027-01-31");
        let dates: Vec<&str> = got.iter().map(|(_, d, _)| d.as_str()).collect();
        assert_eq!(dates, vec!["2027-01-22"], "{got:?}");

        // 생일이 안 든 창: 2024년 날짜가 새어 나오면 안 된다.
        let got = parse(ics, "2026-11-01", "2026-11-18");
        assert!(got.is_empty(), "창 밖인데 올라왔다: {got:?}");
    }

    #[test]
    fn yearly_rrule_honours_interval() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:격년 행사\r\n\
DTSTART;VALUE=DATE:20240310\r\nRRULE:FREQ=YEARLY;INTERVAL=2\r\nEND:VEVENT\r\n";
        assert_eq!(parse(ics, "2026-03-01", "2026-03-31").len(), 1, "2026 은 짝수 해차");
        assert!(parse(ics, "2027-03-01", "2027-03-31").is_empty(), "2027 은 건너뛴다");
    }

    #[test]
    fn monthly_rrule_expands_within_window() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:월세\r\n\
DTSTART;VALUE=DATE:20240105\r\nRRULE:FREQ=MONTHLY\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-01", "2026-12-31");
        let dates: Vec<&str> = got.iter().map(|(_, d, _)| d.as_str()).collect();
        assert_eq!(dates, vec!["2026-11-05", "2026-12-05"], "{got:?}");
    }

    /// 2월 29일 생일을 평년에 3월 1일로 밀지 않는다. 없는 날은 없는 것이다.
    #[test]
    fn feb_29_is_skipped_in_a_common_year() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:윤일 생일\r\n\
DTSTART;VALUE=DATE:20240229\r\nRRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n";
        assert!(parse(ics, "2026-02-20", "2026-03-10").is_empty(), "2026 은 평년");
        assert_eq!(parse(ics, "2028-02-20", "2028-03-10").len(), 1, "2028 은 윤년");
    }

    /// 몇 년 전에 시작한 매주 일정도 지금 창에 나와야 한다.
    /// 전에는 하루씩 414번만 걸어서 조용히 사라졌다.
    #[test]
    fn weekly_rrule_started_years_ago_still_appears() {
        // 2024-01-01 은 월요일.
        let ics = "BEGIN:VEVENT\r\nSUMMARY:매주 수업\r\n\
DTSTART;VALUE=DATE:20240101\r\nRRULE:FREQ=WEEKLY;BYDAY=MO\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-02", "2026-11-16");
        let dates: Vec<&str> = got.iter().map(|(_, d, _)| d.as_str()).collect();
        assert_eq!(dates, vec!["2026-11-02", "2026-11-09", "2026-11-16"], "{got:?}");
    }

    /// 정말 모르는 규칙은 시작일 하나로 보되, 창 밖이면 버린다.
    #[test]
    fn unknown_rrule_keeps_the_first_date_only_inside_the_window() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:시간마다\r\n\
DTSTART;VALUE=DATE:20261103\r\nRRULE:FREQ=HOURLY\r\nEND:VEVENT\r\n";
        assert_eq!(parse(ics, "2026-11-01", "2026-11-30").len(), 1);
        assert!(parse(ics, "2026-12-01", "2026-12-31").is_empty(), "창 밖이면 버린다");
    }

    #[test]
    fn same_event_gets_the_same_id_every_time() {
        let a = stable_id("회의", "2026-11-03", Some("09:00"));
        let b = stable_id("회의", "2026-11-03", Some("09:00"));
        let c = stable_id("회의", "2026-11-04", Some("09:00"));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn garbage_dtstart_does_not_panic() {
        // 남의 서버에서 오는 값이라 무엇이든 올 수 있다. 터지지만 않으면 된다.
        for bad in [
            "BEGIN:VEVENT\r\nSUMMARY:깨짐\r\nDTSTART:한글입니다아아아아아\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nSUMMARY:짧음\r\nDTSTART:2026\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nSUMMARY:빈값\r\nDTSTART:\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nSUMMARY:콜론없음\r\nDTSTART\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261103\r\nEND:VEVENT\r\n", // SUMMARY 없음
        ] {
            let got = parse(bad, "2026-11-01", "2026-11-30");
            assert!(got.is_empty(), "{bad:?} → {got:?}");
        }
    }

    #[test]
    fn garbage_rrule_does_not_panic() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:이상한 반복\r\nDTSTART;VALUE=DATE:20261103\r\n\
RRULE:FREQ=WEEKLY;BYDAY=월,화;UNTIL=한글;INTERVAL=없음\r\nEND:VEVENT\r\n";
        let _ = parse(ics, "2026-11-01", "2026-11-30");
    }

    #[test]
    fn quoted_tzid_with_colon_is_parsed() {
        let ics = "BEGIN:VEVENT\r\nSUMMARY:따옴표\r\n\
DTSTART;TZID=\"Asia/Seoul\":20261103T090000\r\nEND:VEVENT\r\n";
        let got = parse(ics, "2026-11-01", "2026-11-30");
        assert_eq!(got[0].2, Some("09:00".into()));
    }
}
