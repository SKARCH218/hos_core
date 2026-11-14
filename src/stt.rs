//! Whisper STT (voice_server.py의 transcribe_wav 대응)
//!
//! faster-whisper(CTranslate2 포맷) 대신 whisper-rs(whisper.cpp 바인딩, GGML 포맷)를 쓴다.
//! 브라우저는 가변 샘플레이트(보통 48kHz)로 녹음해 보내므로, whisper.cpp가 기대하는
//! 16kHz mono f32 PCM으로 직접 리샘플링한다.

use std::io::Cursor;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// 받아쓰기를 멀리 맡길 때 기다리는 한계.
/// 전시에서 이보다 오래 걸리면 기다리느니 안 된다고 말하는 편이 낫다.
const REMOTE_TIMEOUT_SECS: u64 = 25;
/// 결과를 확인하는 주기. 너무 촘촘하면 남의 서버를 두드리기만 한다.
const POLL_MS: u64 = 250;

/// 게이트웨이(OpenAI 호환)에 받아쓰기를 맡긴다.
///
/// 왜 이 길을 두나:
///   젯슨에서 whisper.cpp 로 한 문장을 받아쓰는 데 **17~20초**가 걸렸고,
///   그마저 '세탁기'를 '새 탓기'로 적었다. 부스에서 관람객이 말하고 20초를
///   서 있을 수는 없다. 같은 문장을 게이트웨이는 6초에 정확히 적었다.
///
///   로컬을 지우지 않는 이유는 LLM 과 같다 — 이 시스템은 집 안에서 끝나는 것이
///   전제이고, 지금 멀리 맡기는 것은 **속도 때문에 고른 선택**이지 설계가 바뀐 게 아니다.
///   인터넷이 없으면 로컬로 돌아간다.
pub async fn transcribe_remote(
    wav_bytes: &[u8],
    base_url: &str,
    api_key: &str,
    model: &str,
) -> anyhow::Result<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(REMOTE_TIMEOUT_SECS))
        .build()?;
    let base = base_url.trim_end_matches('/');

    let part = reqwest::multipart::Part::bytes(wav_bytes.to_vec())
        .file_name("audio.wav")
        .mime_str("audio/wav")?;
    let form = reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", model.to_string());

    let resp = client
        .post(format!("{base}/audio/transcriptions"))
        .bearer_auth(api_key)
        .multipart(form)
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("받아쓰기 요청이 거부됐습니다 (HTTP {})", resp.status());
    }
    let first: serde_json::Value = resp.json().await?;

    // 바로 글을 주는 서버도 있고(OpenAI), 일감 번호만 주고 나중에 주는 서버도 있다.
    if let Some(t) = first.get("text").and_then(|v| v.as_str()) {
        return Ok(t.trim().to_string());
    }
    let op = match first.get("operation_id").and_then(|v| v.as_str()) {
        Some(o) => o.to_string(),
        None => anyhow::bail!("받아쓰기 응답을 알 수 없습니다: {first}"),
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(REMOTE_TIMEOUT_SECS);
    loop {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("받아쓰기가 제때 끝나지 않았습니다");
        }
        tokio::time::sleep(std::time::Duration::from_millis(POLL_MS)).await;
        let r: serde_json::Value = client
            .get(format!("{base}/audio/transcriptions/{op}"))
            .bearer_auth(api_key)
            .send()
            .await?
            .json()
            .await?;
        match r.get("status").and_then(|v| v.as_str()) {
            Some("processing") | Some("queued") | Some("pending") => continue,
            Some("completed") | Some("succeeded") | None => {
                let t = r
                    .get("text")
                    .or_else(|| r.get("transcript"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                return Ok(t.trim().to_string());
            }
            Some(other) => anyhow::bail!("받아쓰기 실패: {other}"),
        }
    }
}

pub struct Stt {
    ctx: WhisperContext,
}

impl Stt {
    pub fn load(model_path: &str) -> anyhow::Result<Self> {
        let ctx = WhisperContext::new_with_params(model_path, WhisperContextParameters::default())?;
        Ok(Stt { ctx })
    }

    /// WAV 오디오 바이트를 한국어 텍스트로 변환한다.
    pub fn transcribe_wav(&self, wav_bytes: &[u8]) -> anyhow::Result<String> {
        self.transcribe_wav_with_hint(wav_bytes, "")
    }

    /// 같은 일을 하되, **나올 만한 낱말**을 미리 건넨다.
    ///
    /// 왜: small 모델은 '세탁기'를 '세특기'로 적는다. whisper 는 initial_prompt
    /// 으로 받은 글을 디코더의 앞 문맥으로 깔아 주므로, 그 안에 있던 낱말로
    /// 기운다. 낱말 목록은 `tools::speech_vocabulary()` 가 **등록부에서** 만든다.
    ///
    /// 빈 글자를 주면 프롬프트를 걸지 않는다 — 걸 것이 없을 때 빈 프롬프트를
    /// 넣어 봐야 토큰만 쓴다.
    ///
    /// 무음에 기기 이름을 헛들을 위험은? 무음은 여기까지 오지 않는다 —
    /// `api::is_silent()` 가 앞에서 걸러낸다. 그 관문이 먼저다.
    pub fn transcribe_wav_with_hint(&self, wav_bytes: &[u8], hint: &str) -> anyhow::Result<String> {
        let mut reader = hound::WavReader::new(Cursor::new(wav_bytes))?;
        let spec = reader.spec();

        let samples_f32: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Int => reader
                .samples::<i16>()
                .filter_map(|s| s.ok())
                .map(|s| s as f32 / 32768.0)
                .collect(),
            hound::SampleFormat::Float => reader.samples::<f32>().filter_map(|s| s.ok()).collect(),
        };

        // 스테레오로 들어와도(현재 프론트엔드는 항상 mono로 보내지만 방어적으로) 첫 채널만 쓴다.
        let mono: Vec<f32> = if spec.channels > 1 {
            samples_f32.iter().step_by(spec.channels as usize).copied().collect()
        } else {
            samples_f32
        };

        let pcm16k = if spec.sample_rate != 16000 {
            resample_linear(&mono, spec.sample_rate, 16000)
        } else {
            mono
        };

        let mut state = self.ctx.create_state()?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some("ko"));
        params.set_print_progress(false);
        params.set_print_special(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_no_context(true);
        // no_context 가 먼저 지우고 그 다음에 initial_prompt 가 깔린다
        // (whisper.cpp 의 순서를 확인했다). 그래서 둘을 같이 써도 된다.
        let hint = hint.trim();
        if !hint.is_empty() {
            params.set_initial_prompt(hint);
        }

        state.full(params, &pcm16k)?;

        let num_segments = state.full_n_segments();
        let mut text = String::new();
        for i in 0..num_segments {
            if let Some(segment) = state.get_segment(i) {
                if let Ok(segment_text) = segment.to_str() {
                    text.push_str(segment_text);
                }
            }
        }
        Ok(text.trim().to_string())
    }
}

/// 아주 단순한 선형보간 리샘플러. Whisper는 짧은 발화(몇 초) 위주라 고급 리샘플링까지는 필요 없다.
fn resample_linear(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if input.is_empty() || from_rate == to_rate {
        return input.to_vec();
    }
    let ratio = from_rate as f64 / to_rate as f64;
    let out_len = ((input.len() as f64) / ratio) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = src_pos as usize;
        let frac = src_pos - idx as f64;
        let a = *input.get(idx).unwrap_or(&0.0);
        let b = *input.get(idx + 1).unwrap_or(&a);
        out.push((a as f64 + (b as f64 - a as f64) * frac) as f32);
    }
    out
}

// ===================== 음성 호출 (호출어 인식) =====================

/// 비교를 위해 문장을 정규화한다.
///
/// Whisper 받아쓰기는 같은 말을 해도 "하이, 호스." / "하이 호스" / "하이호스"처럼
/// 들쭉날쭉하게 적는다. 공백과 문장부호를 지우고 소문자로 맞춰야 비교가 된다.
fn normalize_for_wake(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// 받아적은 문장이 호출어로 시작하면, 호출어를 뗀 **명령 부분**을 돌려준다.
///
/// - 호출어만 말했으면 `Some("")` — "불렀지만 아직 명령은 없다"는 뜻이다.
/// - 호출어로 시작하지 않으면 `None` — 조용히 무시해야 한다.
///
/// 호출어를 문장 "앞"에서만 찾는 이유: 아무 데나 이름이 섞여 있다고 반응하면
/// 옆 사람이 "호스가 뭐야?"라고 말할 때도 깨어난다.
pub fn match_wake_word(transcript: &str, agent_name: &str) -> Option<String> {
    let name = normalize_for_wake(agent_name);
    if name.is_empty() {
        return None;
    }

    // 사람들은 이름만 부르지 않고 "하이 호스", "헤이 호스"처럼 앞에 말을 붙인다.
    const PREFIXES: &[&str] = &["하이", "헤이", "야", "저기", "hi", "hey", "ok", "okay"];

    let flat = normalize_for_wake(transcript);
    if flat.is_empty() {
        return None;
    }

    // 호출어가 시작되는 위치를 찾는다. 앞에 붙은 인사말은 건너뛴다.
    let mut rest: Option<&str> = None;
    if let Some(r) = flat.strip_prefix(&name) {
        rest = Some(r);
    } else {
        for p in PREFIXES {
            let p = normalize_for_wake(p);
            if let Some(after_prefix) = flat.strip_prefix(&p) {
                if let Some(r) = after_prefix.strip_prefix(&name) {
                    rest = Some(r);
                    break;
                }
            }
        }
    }
    let rest = rest?;

    // 정규화하면 원문의 공백이 사라지므로, 명령 부분은 원문에서 다시 잘라낸다.
    // 정규화 길이를 원문 길이로 되짚어 "앞에서 몇 글자를 떼야 하는지" 찾는다.
    let consumed = flat.chars().count() - rest.chars().count();
    let mut seen = 0usize;
    let mut cut_at = transcript.len();
    for (idx, ch) in transcript.char_indices() {
        if seen >= consumed {
            cut_at = idx;
            break;
        }
        if ch.is_alphanumeric() {
            seen += 1;
        }
    }
    if seen < consumed {
        cut_at = transcript.len();
    }

    let tail = &transcript[cut_at..];

    // 이름 뒤에 조사가 **붙어 있으면** 집을 부른 것이 아니라 집에 대해 말한 것이다.
    // "루미가 뭐야?", "루미는 누가 만들었어?" 는 호출이 아니다. 전시장에서
    // 관람객이 가장 많이 할 말이라, 이걸 안 막으면 집이 남의 대화에 끼어든다.
    //
    // **띄어쓰기가 있으면 막지 않는다.** "루미 가스 꺼줘"는 멀쩡한 명령인데,
    // 붙었는지 띄었는지를 안 보고 첫 글자만 보면 이것까지 잡아먹는다.
    // 그래서 정규화한 글이 아니라 **원문의 띄어쓰기**로 판단한다.
    //
    // '야'·'아'는 넣지 않는다 — "루미야 불 켜줘"는 부르는 말이다.
    if starts_with_particle(tail) {
        return None;
    }

    // "루미야 불 켜줘" 처럼 부르는 말이 붙어 있으면 떼어 낸다. 안 떼면 명령이
    // "야 불 켜줘"가 되어 모델에게 군더더기가 넘어간다.
    // 띄어쓰기가 있으면("루미 아침에 깨워줘") 붙은 것이 아니므로 건드리지 않는다.
    let tail = tail.strip_prefix('야').or_else(|| tail.strip_prefix('아')).unwrap_or(tail);

    Some(tail.trim_start_matches([' ', ',', '.', '!', '?', '·']).trim().to_string())
}

/// 이름에 **붙어 있는** 조사로 시작하는가.
///
/// 긴 것부터 본다. "한테"를 "하"로 끊으면 뒤가 엉뚱하게 남는다.
fn starts_with_particle(tail: &str) -> bool {
    const PARTICLES: &[&str] = &[
        "한테서", "에게서", "한테", "에게", "이랑", "보다", "처럼",
        "가", "는", "은", "를", "을", "이", "의", "도", "만", "랑", "와", "과",
    ];
    PARTICLES.iter().any(|p| tail.starts_with(p))
}

#[cfg(test)]
mod wake_tests {
    use super::match_wake_word;

    #[test]
    fn plain_name_then_command() {
        assert_eq!(match_wake_word("호스 에어컨 켜줘", "호스").as_deref(), Some("에어컨 켜줘"));
    }

    /// Whisper는 쉼표와 마침표를 제멋대로 넣는다. 그래도 같은 말로 봐야 한다.
    #[test]
    fn tolerates_whisper_punctuation_and_spacing() {
        for t in ["하이, 호스. 에어컨 켜줘", "하이 호스 에어컨 켜줘", "하이호스 에어컨 켜줘"] {
            assert_eq!(match_wake_word(t, "호스").as_deref(), Some("에어컨 켜줘"), "{t}");
        }
    }

    #[test]
    fn greeting_prefixes_are_allowed() {
        for t in ["헤이 호스 불 꺼줘", "야 호스 불 꺼줘", "Hey 호스 불 꺼줘"] {
            assert!(match_wake_word(t, "호스").is_some(), "{t}");
        }
    }

    /// 이름만 부른 경우 — 깨어나되 실행할 명령은 없다.
    #[test]
    fn name_only_returns_empty_command() {
        assert_eq!(match_wake_word("하이 호스", "호스").as_deref(), Some(""));
        assert_eq!(match_wake_word("호스!", "호스").as_deref(), Some(""));
    }

    /// 이름이 문장 중간에 있으면 반응하지 않는다.
    /// 이름 뒤에 조사가 붙으면 집을 부른 것이 아니다.
    /// 전시장에서 관람객이 가장 많이 하는 말이라, 안 막으면 남의 대화에 끼어든다.
    #[test]
    fn name_with_a_particle_is_talking_about_not_talking_to() {
        for t in [
            "루미가 뭐야?",
            "루미는 누가 만들었어?",
            "루미를 불러봐",
            "루미한테 말해봐",
            "루미의 이름은",
            "루미도 할 수 있어?",
        ] {
            assert_eq!(match_wake_word(t, "루미"), None, "{t} 에 깨어나면 안 된다");
        }
    }

    /// 띄어쓰기가 있으면 멀쩡한 명령이다. 조사처럼 생긴 글자로 시작한다고
    /// 잡아먹으면 안 된다 — 막는 것보다 못 듣는 쪽이 더 나쁘다.
    #[test]
    fn a_space_means_it_is_a_command_even_if_it_starts_like_a_particle() {
        assert_eq!(match_wake_word("루미 가스 꺼줘", "루미").as_deref(), Some("가스 꺼줘"));
        assert_eq!(match_wake_word("루미 이제 자자", "루미").as_deref(), Some("이제 자자"));
        assert_eq!(match_wake_word("루미 도와줘", "루미").as_deref(), Some("도와줘"));
        assert_eq!(match_wake_word("루미 만들어줘", "루미").as_deref(), Some("만들어줘"));
    }

    /// '야'는 조사가 아니라 부르는 말이다. "루미야 불 켜줘"는 호출이다.
    #[test]
    fn calling_with_ya_still_wakes() {
        assert_eq!(match_wake_word("루미야 불 켜줘", "루미").as_deref(), Some("불 켜줘"));
        assert_eq!(match_wake_word("루미야", "루미").as_deref(), Some(""));
    }

    /// 옆 사람이 "호스가 뭐야?"라고 말할 때 깨어나면 안 된다.
    #[test]
    fn does_not_wake_on_name_in_the_middle() {
        assert_eq!(match_wake_word("그런데 호스가 뭐야", "호스"), None);
        assert_eq!(match_wake_word("에어컨 켜줘", "호스"), None);
        assert_eq!(match_wake_word("", "호스"), None);
    }

    /// 사용자가 이름을 바꾸면 그 이름으로 반응해야 한다(기획서 §8.2 체험 요소).
    #[test]
    fn follows_a_custom_agent_name() {
        assert_eq!(match_wake_word("자비스 불 켜줘", "자비스").as_deref(), Some("불 켜줘"));
        assert_eq!(match_wake_word("호스 불 켜줘", "자비스"), None);
    }

    /// 이름이 비어 있으면 아무 말에나 반응하게 된다. 그건 막아야 한다.
    #[test]
    fn empty_name_never_matches() {
        assert_eq!(match_wake_word("아무 말", ""), None);
    }
}
