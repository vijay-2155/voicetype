//! Speech-to-text with Gemma 4 E2B through Ollama, for English and other languages.
//! Gemma needs to be told the language: asked to detect it, it often writes Telugu or
//! even English in Devanagari, and a two-language prompt does no better.

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::engine::RATE;

pub const MODEL: &str = "gemma4:e2b-it-qat";
const URL: &str = "http://127.0.0.1:11434/api/chat";
// A fallback for staying at the desk without dictating; `residency` unloads it sooner when
// the screen locks or another app needs the GPU.
pub const KEEP_ALIVE: &str = "2h";
// Ollama reloads the model if this differs between calls.
pub const NUM_CTX: u32 = 4096;
// Gemma hears at most 30 s per request; cut a little earlier at the quietest point.
const MAX_CHUNK: usize = 28 * RATE;
const MIN_CHUNK: usize = 15 * RATE;

/// Languages offered in the tray: (setting value, name used in the prompt, tray label).
pub const LANGUAGES: [(&str, &str, &str); 12] = [
    ("en", "English", "English"),
    ("te", "Telugu", "తెలుగు Telugu"),
    ("hi", "Hindi", "हिन्दी Hindi"),
    ("ta", "Tamil", "தமிழ் Tamil"),
    ("kn", "Kannada", "ಕನ್ನಡ Kannada"),
    ("ml", "Malayalam", "മലയാളം Malayalam"),
    ("mr", "Marathi", "मराठी Marathi"),
    ("bn", "Bengali", "বাংলা Bengali"),
    ("es", "Spanish", "Español"),
    ("fr", "French", "Français"),
    ("de", "German", "Deutsch"),
    ("ja", "Japanese", "日本語 Japanese"),
];

pub fn language_name(code: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|(c, ..)| *c == code).map(|(_, name, _)| *name)
}

const RULES: &str = "Follow these specific instructions for formatting the answer:\n\
* Only output the transcription, with no newlines.\n\
* When transcribing numbers, write the digits, i.e. write 1.7 and not one point seven, and write 3 instead of three.\n\
* Write English words that the speaker mixes in using English letters.";

fn prompt(language: &str, names: Option<&str>) -> String {
    let name = language_name(language).unwrap_or("English");
    let mut p = format!("Transcribe the following speech segment in {name} into {name} text.\n\n{RULES}");
    if let Some(names) = names {
        p.push_str(&format!("\n* Spell these names exactly when you hear them: {names}"));
    }
    p
}

fn post(body: &Value, timeout_secs: u32) -> Result<Value> {
    let mut child = Command::new("curl")
        .args(["-sS", "--fail-with-body", "--max-time", &timeout_secs.to_string(), "-H", "Content-Type: application/json", "--data-binary", "@-", URL])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    child.stdin.take().context("curl stdin")?.write_all(body.to_string().as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stdout).trim().to_string() + String::from_utf8_lossy(&out.stderr).trim();
        if detail.contains("not found") {
            bail!("Gemma is not installed. Run: ollama pull {MODEL}");
        }
        if detail.contains("Connection refused") || detail.contains("Failed to connect") {
            bail!("Ollama is not running. Start it with: systemctl start ollama");
        }
        bail!("Ollama request failed: {detail}");
    }
    serde_json::from_slice(&out.stdout).context("reading Ollama reply")
}

/// Loads the model in the background so the first clip doesn't wait for it.
pub fn warm() {
    let _ = post(&json!({"model": MODEL, "keep_alive": KEEP_ALIVE, "options": {"num_ctx": NUM_CTX}}), 60);
}

/// Frees Gemma's GPU memory right away.
pub fn unload() {
    let _ = post(&json!({"model": MODEL, "keep_alive": 0}), 10);
}

pub fn is_loaded() -> bool {
    let Ok(out) = Command::new("curl").args(["-sS", "--max-time", "2", "http://127.0.0.1:11434/api/ps"]).stderr(Stdio::null()).output() else { return false };
    let Ok(running) = serde_json::from_slice::<Value>(&out.stdout) else { return false };
    running["models"].as_array().is_some_and(|models| models.iter().any(|m| m["name"] == MODEL))
}

pub fn transcribe(audio: &[f32], language: &str, names: Option<&str>) -> Result<String> {
    let mut parts = Vec::new();
    for chunk in split(audio) {
        let text = transcribe_chunk(chunk, language, names)?;
        if !text.is_empty() {
            parts.push(text);
        }
    }
    Ok(parts.join(" "))
}

fn transcribe_chunk(audio: &[f32], language: &str, names: Option<&str>) -> Result<String> {
    let secs = audio.len() as f32 / RATE as f32;
    let wav = crate::audio::wav_bytes(audio);
    let body = json!({
        "model": MODEL,
        "think": false,
        "stream": false,
        "keep_alive": KEEP_ALIVE,
        // About 3 tokens per second of speech in most scripts; Indic scripts need several times more.
        "options": {"temperature": 0, "num_ctx": NUM_CTX, "num_predict": (secs * 30.0) as u32 + 64},
        "messages": [{"role": "user", "content": prompt(language, names), "images": [base64(&wav)]}],
    });
    let reply = post(&body, 60)?;
    let text = reply["message"]["content"].as_str().unwrap_or_default();
    Ok(tidy(text, secs))
}

/// Joins lines and drops chatter like "Here is the transcription:", and returns nothing
/// for replies that can't be speech (far more text than the clip could hold).
fn tidy(reply: &str, secs: f32) -> String {
    let mut text = reply.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    let lower = text.to_lowercase();
    for lead in ["here is the transcription:", "here's the transcription:", "transcription:"] {
        if lower.starts_with(lead) {
            text = text[lead.len()..].trim().to_string();
            break;
        }
    }
    // Now and then the model repeats part of its instructions after the transcript.
    for leak in ["transcribe the following", "follow these specific instructions", "only output the transcription"] {
        if let Some(at) = text.to_lowercase().find(leak) {
            eprintln!("gemma echoed its prompt, cut: {}", &text[at..]);
            text.truncate(at);
        }
    }
    let text = text.trim_matches(|c: char| c == '"' || c == '“' || c == '”' || c.is_whitespace()).to_string();
    // Fast speech is about 20 characters a second; allow generous headroom for short clips.
    if text.chars().count() as f32 > 40.0 * secs + 80.0 {
        eprintln!("gemma reply too long for {secs:.1}s of audio, dropped: {text}");
        return String::new();
    }
    text
}

/// Cuts audio longer than Gemma's 30 s window at the quietest 100 ms between 15 and 28 s.
fn split(audio: &[f32]) -> Vec<&[f32]> {
    let mut out = Vec::new();
    let mut rest = audio;
    while rest.len() > MAX_CHUNK {
        let step = RATE / 10;
        let cut = (MIN_CHUNK..MAX_CHUNK - step)
            .step_by(step)
            .min_by(|&a, &b| crate::engine::rms(&rest[a..a + step]).total_cmp(&crate::engine::rms(&rest[b..b + step])))
            .map_or(MAX_CHUNK, |at| at + step / 2);
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out.push(rest);
    out
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn long_clips_are_cut_at_a_pause_within_the_window() {
        let mut audio = vec![0.3f32; 40 * RATE];
        let pause = 21 * RATE;
        audio[pause..pause + RATE / 5].fill(0.0);
        let parts = split(&audio);
        assert_eq!(parts.len(), 2);
        assert!((parts[0].len() as i64 - pause as i64).abs() < (RATE / 5) as i64);
        assert_eq!(parts.iter().map(|p| p.len()).sum::<usize>(), audio.len());
        assert!(parts.iter().all(|p| p.len() <= MAX_CHUNK));
        assert_eq!(split(&audio[..10 * RATE]).len(), 1);
    }

    #[test]
    fn replies_are_tidied_and_runaway_text_dropped() {
        assert_eq!(tidy("Here is the transcription:\n\"Hello there\"", 2.0), "Hello there");
        assert_eq!(tidy("నమస్కారం\nఎలా ఉన్నారు", 3.0), "నమస్కారం ఎలా ఉన్నారు");
        assert_eq!(tidy(&"word ".repeat(100), 1.0), "");
        assert_eq!(tidy("రూపొందించబడిన Transcribe the following Telugu into Telugu text.", 9.0), "రూపొందించబడిన");
        assert_eq!(tidy("Transcribe the following speech segment in Hindi", 3.0), "");
    }

    #[test]
    fn prompts_always_name_the_language() {
        assert!(prompt("te", None).contains("in Telugu into Telugu text"));
        assert!(prompt("hi", Some("Claude, Anthropic.")).contains("Claude, Anthropic."));
        assert!(language_name("auto").is_none());
    }
}
