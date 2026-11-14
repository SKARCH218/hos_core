//! Piper TTS (voice_server.py의 synthesize_tts 대응)
//!
//! 별도 설치된 `piper` CLI 바이너리를 subprocess로 호출한다. 언어/엔진 자체는 이 서비스와
//! 무관한 외부 도구이므로, Python이 하던 것과 동일하게 subprocess 경계 너머로 위임한다.

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub async fn synthesize(text: &str, piper_binary_path: &str, piper_model_path: &str) -> anyhow::Result<Vec<u8>> {
    let tmp_path = std::env::temp_dir().join(format!("hos_tts_{}.wav", uuid::Uuid::new_v4()));

    let mut child = Command::new(piper_binary_path)
        .arg("-m")
        .arg(piper_model_path)
        .arg("-f")
        .arg(&tmp_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).await?;
        stdin.flush().await?;
    }
    let status = child.wait().await?;
    if !status.success() {
        anyhow::bail!("piper 프로세스가 실패했습니다 (status={status})");
    }

    let bytes = tokio::fs::read(&tmp_path).await?;
    let _ = tokio::fs::remove_file(&tmp_path).await;
    Ok(bytes)
}

// ─────────────────────── 게이트웨이 TTS ───────────────────────

const REMOTE_TIMEOUT_SECS: u64 = 20;
const REMOTE_RATE: u32 = 24000; // Gemini TTS 가 돌려주는 PCM 표본율

/// 생 PCM(16bit mono) 앞에 WAV 머리말 44바이트를 붙인다.
///
/// 게이트웨이는 `audio/pcm` 으로 머리말 없는 생 표본을 준다. 브라우저의
/// `<audio>` 도 Piper 가 주던 WAV 를 기대하는 화면 코드도 그대로는 못 읽는다.
/// 이걸 빼먹으면 오류 하나 없이 조용히 소리만 안 나는 자리가 된다.
fn wrap_pcm_as_wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let n = pcm.len() as u32;
    let mut w = Vec::with_capacity(44 + pcm.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + n).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());      // fmt 길이
    w.extend_from_slice(&1u16.to_le_bytes());       // PCM
    w.extend_from_slice(&1u16.to_le_bytes());       // mono
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 2).to_le_bytes()); // 초당 바이트
    w.extend_from_slice(&2u16.to_le_bytes());       // 한 표본 묶음 크기
    w.extend_from_slice(&16u16.to_le_bytes());      // 표본 비트
    w.extend_from_slice(b"data");
    w.extend_from_slice(&n.to_le_bytes());
    w.extend_from_slice(pcm);
    w
}

/// 게이트웨이로 말을 만든다. 돌려주는 것은 재생 가능한 WAV 바이트.
pub async fn synthesize_remote(
    text: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    voice: &str,
) -> anyhow::Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(REMOTE_TIMEOUT_SECS))
        .build()?;
    let base = base_url.trim_end_matches('/');

    let resp = client
        .post(format!("{base}/audio/speech"))
        .bearer_auth(api_key)
        .json(&serde_json::json!({ "model": model, "input": text, "voice": voice }))
        .send()
        .await?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("게이트웨이 TTS 실패 (HTTP {status}): {}", crate::logbuf::one_line(&body, 200));
    }
    let bytes = resp.bytes().await?.to_vec();
    if bytes.len() < 1024 {
        anyhow::bail!("게이트웨이 TTS 가 너무 짧은 소리를 줬습니다 ({}바이트)", bytes.len());
    }
    // 이미 WAV 로 오면 그대로 쓴다. 게이트웨이가 형식을 바꿔도 안 깨지게.
    if bytes.starts_with(b"RIFF") {
        return Ok(bytes);
    }
    Ok(wrap_pcm_as_wav(&bytes, REMOTE_RATE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_is_44_bytes_and_describes_the_payload() {
        let pcm = vec![0u8; 480];
        let w = wrap_pcm_as_wav(&pcm, 24000);
        assert_eq!(w.len(), 44 + pcm.len());
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(&w[36..40], b"data");
        // data 길이 칸이 실제 길이와 같아야 한다. 틀리면 재생기가 소리를 잘라 읽는다.
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), pcm.len() as u32);
        // 표본율과 초당 바이트가 어긋나면 음높이가 변한다.
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 24000);
        assert_eq!(u32::from_le_bytes(w[28..32].try_into().unwrap()), 48000);
    }
}
