//! local-device TTS on Linux via espeak-ng / espeak.
//!
//! The oracle (`ttsProviders/localDevice.js`) only implements
//! macOS `say` + Windows SAPI; on Linux it spawns `say` and
//! fails. Round 6 kept that as a precise 501. This module is the
//! product-completeness extension (documented divergence, not
//! oracle parity): when `espeak-ng` (preferred) or `espeak` is
//! installed on the host, voices are enumerated from
//! `--voices` and synthesis writes a WAV that the existing
//! ffmpeg step converts to MP3, matching the mac/win output
//! shape (`{base64, format: "mp3"}`).
//!
//! Hosts without espeak keep the precise 501 naming the missing
//! synthesizer — no fake audio is ever produced.

#![forbid(unsafe_code)]

use crate::precise_media::{LocalVoice, TransportError, TransportResult};
use base64::Engine as _;

/// Candidate synthesizer binaries, in preference order.
/// `CLI_LOCAL_TTS_BIN` overrides (tests / packaging).
pub fn linux_tts_bin() -> Option<String> {
    if let Ok(bin) = std::env::var("CLI_LOCAL_TTS_BIN")
        && !bin.trim().is_empty()
    {
        return Some(bin.trim().to_string());
    }
    for candidate in ["espeak-ng", "espeak"] {
        if which(candidate).is_some() {
            return Some(candidate.to_string());
        }
    }
    None
}

fn which(program: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Parse `espeak-ng --voices` output:
/// ```text
/// Pty Language       Age/Gender VoiceName       File                 Other Languages
///  5  en             --/M      English         gmw/en
///  5  en-US          --/M      English (America) gmw/en-US
///  5  pt-BR          --/F      Portuguese (Brazil) roa/pt-BR
/// ```
/// The header row and malformed lines are skipped. Voice id is
/// the VoiceName (what `espeak-ng -v` accepts alongside language
/// codes); locale is the language with `-` → `_`.
pub fn parse_espeak_voices(stdout: &str) -> Vec<LocalVoice> {
    let mut voices = Vec::new();
    for line in stdout.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 || fields[0] == "Pty" {
            continue;
        }
        // Priority must be numeric; language like en / en-US / pt-BR.
        if fields[0].parse::<u32>().is_err() {
            continue;
        }
        let language = fields[1];
        let mut lang_parts = language.splitn(2, '-');
        let lang = lang_parts.next().unwrap_or_default();
        if lang.len() < 2 || !lang.chars().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let country = lang_parts.next().unwrap_or_default().to_string();
        let gender = if fields[2].ends_with("/M") {
            "Male"
        } else if fields[2].ends_with("/F") {
            "Female"
        } else {
            ""
        };
        // VoiceName may contain spaces/parentheses; File is the
        // token containing '/' after the name (or the 5th field).
        let file_idx = fields[3..]
            .iter()
            .position(|f| f.contains('/'))
            .map(|i| i + 3)
            .unwrap_or(4.min(fields.len() - 1));
        if file_idx <= 3 {
            continue;
        }
        let name = fields[3..file_idx].join(" ");
        if name.is_empty() {
            continue;
        }
        voices.push(LocalVoice {
            id: name.clone(),
            name,
            locale: language.replacen('-', "_", 1),
            lang: lang.to_string(),
            country,
            gender: gender.to_string(),
        });
    }
    voices
}

/// List Linux voices via the given synthesizer (`[]` on failure,
/// oracle `fetchLocalDeviceVoices` contract).
pub fn linux_voices_with_bin(bin: &str) -> Vec<LocalVoice> {
    match std::process::Command::new(bin).arg("--voices").output() {
        Ok(out) if out.status.success() => {
            parse_espeak_voices(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Vec::new(),
    }
}

pub fn linux_voices() -> Vec<LocalVoice> {
    match linux_tts_bin() {
        Some(bin) => linux_voices_with_bin(&bin),
        None => Vec::new(),
    }
}

/// Synthesize with espeak(-ng) → WAV → ffmpeg MP3 base64.
/// Synchronous subprocess work; callers should `spawn_blocking`.
pub fn linux_synthesize_with_bin(
    bin: &str,
    text: &str,
    voice: Option<&str>,
) -> TransportResult<(String, &'static str)> {
    let dir = std::env::temp_dir().join(format!("tts-{}", crate::entropy::random_uuid()));
    std::fs::create_dir_all(&dir).map_err(|e| TransportError::new(502, e.to_string()))?;
    let result = (|| {
        let wav = dir.join("out.wav");
        let mp3 = dir.join("out.mp3");
        let mut cmd = std::process::Command::new(bin);
        if let Some(voice) = voice.filter(|v| !v.is_empty()) {
            cmd.args(["-v", voice]);
        }
        let out = cmd
            .arg("-w")
            .arg(&wav)
            .arg(text)
            .output()
            .map_err(|e| TransportError::new(502, format!("{bin} spawn failed: {e}")))?;
        if !out.status.success() {
            return Err(TransportError::new(
                502,
                format!(
                    "{bin} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            ));
        }
        crate::precise_media::run_ffmpeg_to_mp3(&wav, &mp3)?;
        let buf = std::fs::read(&mp3)
            .map_err(|e| TransportError::new(502, format!("local TTS output missing: {e}")))?;
        Ok((
            base64::engine::general_purpose::STANDARD.encode(&buf),
            "mp3",
        ))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

pub fn linux_synthesize(
    text: &str,
    voice: Option<&str>,
) -> TransportResult<(String, &'static str)> {
    match linux_tts_bin() {
        Some(bin) => linux_synthesize_with_bin(&bin, text, voice),
        None => Err(TransportError::new(
            501,
            crate::precise_media::LOCAL_DEVICE_UNSUPPORTED,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_voices() {
        let stdout = "\
Pty Language       Age/Gender VoiceName       File                 Other Languages
 5  en             --/M      English         gmw/en
 5  en-US          --/M      English (America) gmw/en-US
 5  pt-BR          --/F      Portuguese (Brazil) roa/pt-BR
 5  vi             --/M      Vietnamese      aav/vi
garbage line
";
        let voices = parse_espeak_voices(stdout);
        assert_eq!(voices.len(), 4);
        assert_eq!(voices[0].id, "English");
        assert_eq!(voices[0].locale, "en");
        assert_eq!(voices[0].gender, "Male");
        assert_eq!(voices[1].name, "English (America)");
        assert_eq!(voices[1].locale, "en_US");
        assert_eq!(voices[1].country, "US");
        assert_eq!(voices[2].gender, "Female");
        assert_eq!(voices[2].lang, "pt");
    }

    /// Fake espeak-ng: `--voices` prints a table; `-w out.wav text`
    /// writes a real (silent) WAV so the real ffmpeg step runs.
    /// Compiled fake (not a #!/bin/sh script) so the fixture also
    /// spawns on Windows, even though the product path is
    /// Linux-only; see crate::test_fake_bin.
    #[test]
    fn synthesize_with_fake_espeak_and_real_ffmpeg() {
        let dir =
            std::env::temp_dir().join(format!("fake-espeak-{}", crate::entropy::random_uuid()));
        let script = crate::test_fake_bin::compile_fake_bin(&dir, "espeak-ng", FAKE_ESPEAK_SOURCE);
        let bin = script.to_string_lossy().into_owned();
        let voices = linux_voices_with_bin(&bin);
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].id, "English");
        // ffmpeg is required for the mp3 step; skip if absent.
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let (b64, format) = linux_synthesize_with_bin(&bin, "hello", Some("English")).unwrap();
        assert_eq!(format, "mp3");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&b64)
            .unwrap();
        assert!(bytes.len() > 100, "mp3 bytes {}", bytes.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    const FAKE_ESPEAK_SOURCE: &str = r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--voices") {
        println!("Pty Language Age/Gender VoiceName File");
        println!(" 5  en --/M English gmw/en");
        return;
    }
    let out = args
        .windows(2)
        .find(|w| w[0] == "-w")
        .map(|w| w[1].clone())
        .expect("-w out.wav");
    // Minimal PCM16 mono 22050 Hz WAV, 2205 silent frames.
    let frames: u32 = 2205;
    let data_len = frames * 2;
    let mut wav: Vec<u8> = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&22050u32.to_le_bytes());
    wav.extend_from_slice(&44100u32.to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits/sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(wav.len() + data_len as usize, 0);
    std::fs::write(out, wav).unwrap();
}
"#;
}
