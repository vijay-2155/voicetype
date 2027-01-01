//! Speech to text with Gemma 4 E2B through Ollama. Ollama runs only while it is needed.
//! Only for English: on 30 clips each, it got 33% of Telugu words wrong against TinyASR's 21%, and 19% against 12% in Hindi.
//! It gets no names list: with one, it got more words wrong (19% instead of 13% on 80 Indian English clips).
use std::io::Write;
use std::net::{Ipv4Addr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::engine::RATE;

const MODEL: &str = "gemma4:e2b-it-qat";
const PORT: u16 = 11434;
const KEEP: Duration = Duration::from_secs(300);
// Loading takes about 7 s. Past this, the caller uses TinyASR instead.
const SECONDS: u32 = 15;
// Ollama loads the model again if this changes between calls.
const NUM_CTX: u32 = 4096;
// Gemma hears at most 30 s at a time.
const MAX_CHUNK: usize = 28 * RATE;
const MIN_CHUNK: usize = 15 * RATE;

const RULES: &str = "Follow these specific instructions for formatting the answer:\n\
* Only output the transcription, with no newlines.\n\
* When transcribing numbers, write the digits, i.e. write 1.7 and not one point seven, and write 3 instead of three.\n\
* Write English words that the speaker mixes in using English letters.";

/// Whether the user chose Gemma.
pub static ON: AtomicBool = AtomicBool::new(false);

pub fn on() -> bool {
    ON.load(Ordering::SeqCst)
}

struct Server {
    /// Set only if VoiceType started Ollama. One that was already running is left alone.
    child: Option<Child>,
    used: Instant,
}

static SERVER: Mutex<Option<Server>> = Mutex::new(None);

fn up() -> bool {
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, PORT).into(), Duration::from_millis(300)).is_ok()
}

fn ensure_running() -> Result<()> {
    let mut server = SERVER.lock().unwrap();
    let s = server.get_or_insert_with(|| Server { child: None, used: Instant::now() });
    s.used = Instant::now();
    if up() {
        return Ok(());
    }
    stop_child(s);
    let child = Command::new("ollama")
        .arg("serve")
        .env("OLLAMA_HOST", format!("127.0.0.1:{PORT}"))
        .env("OLLAMA_NO_CLOUD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Gemma needs Ollama, which isn't installed")?;
    s.child = Some(child);
    let began = Instant::now();
    while !up() {
        if began.elapsed() > Duration::from_secs(10) {
            stop_child(s);
            bail!("Ollama did not start");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("started Ollama in {:.1}s", began.elapsed().as_secs_f32());
    Ok(())
}

/// Ends Ollama politely, so it also ends the process that holds the graphics memory.
fn stop_child(s: &mut Server) {
    if let Some(mut child) = s.child.take() {
        let _ = Command::new("kill").arg(child.id().to_string()).status();
        let _ = child.wait();
    }
}

/// Stops Ollama if VoiceType started it.
pub fn stop() {
    if let Some(s) = SERVER.lock().unwrap().as_mut() {
        stop_child(s);
    }
}

/// Runs for the life of the daemon, so Gemma never stays loaded when it isn't used.
pub fn stop_when_idle() {
    loop {
        std::thread::sleep(Duration::from_secs(15));
        if let Some(s) = SERVER.lock().unwrap().as_mut().filter(|s| s.child.is_some() && s.used.elapsed() > KEEP) {
            stop_child(s);
            eprintln!("stopped Ollama, not used for {} minutes", KEEP.as_secs() / 60);
        }
    }
}

/// Starts loading Gemma while the user is still speaking.
pub fn warm() -> Result<()> {
    ensure_running()?;
    chat(json!({"messages": []}), 60).map(|_| ())
}

fn chat(mut body: Value, seconds: u32) -> Result<Value> {
    body["model"] = MODEL.into();
    body["think"] = false.into();
    body["stream"] = false.into();
    body["keep_alive"] = KEEP.as_secs().into();
    body["options"]["temperature"] = 0.into();
    body["options"]["num_ctx"] = NUM_CTX.into();
    let mut child = Command::new("curl")
        .args(["-q", "-sS", "--noproxy", "*", "--max-time", &seconds.to_string(), "-H", "Content-Type: application/json", "--data-binary", "@-", &format!("http://127.0.0.1:{PORT}/api/chat")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    child.stdin.take().context("no curl stdin")?.write_all(body.to_string().as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("Ollama: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let reply: Value = serde_json::from_slice(&out.stdout).context("reading Ollama's reply")?;
    match reply["error"].as_str() {
        Some(e) if e.contains("not found") => bail!("Gemma isn't downloaded. Run: ollama pull {MODEL}"),
        Some(e) => bail!("Ollama: {e}"),
        None => Ok(reply),
    }
}

pub fn transcribe(audio: &[f32]) -> Result<String> {
    ensure_running()?;
    let mut parts = Vec::new();
    for chunk in split(audio) {
        let secs = chunk.len() as f32 / RATE as f32;
        let reply = chat(
            json!({
                // Speech is about 3 tokens a second. This leaves plenty of room but ends a runaway reply.
                "options": {"num_predict": (secs * 30.0) as u32 + 64},
                "messages": [{"role": "user", "content": format!("Transcribe the following speech segment in English into English text.\n\n{RULES}"), "images": [base64(&crate::audio::wav(chunk))]}],
            }),
            SECONDS,
        )?;
        parts.push(read(&reply, secs)?);
    }
    Ok(parts.join(" "))
}

/// A piece that came back empty, cut off or garbled is an error, so TinyASR does the whole clip and no words go missing.
fn read(reply: &Value, secs: f32) -> Result<String> {
    if reply["done_reason"] != "stop" {
        bail!("Gemma's reply was cut off");
    }
    let text = tidy(reply["message"]["content"].as_str().unwrap_or_default(), secs);
    if text.is_empty() {
        bail!("Gemma gave no usable text for {secs:.0} s of speech");
    }
    Ok(text)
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
    // Now and then the model repeats part of its instructions.
    let lower = text.to_lowercase();
    if ["transcribe the following", "follow these specific instructions", "only output the transcription"].iter().any(|leak| lower.contains(leak)) {
        eprintln!("gemma echoed its prompt: {text}");
        return String::new();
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
    fn a_bad_piece_is_an_error_not_a_gap() {
        let reply = |text: &str, why: &str| json!({"done_reason": why, "message": {"content": text}});
        assert_eq!(read(&reply("Hello there", "stop"), 2.0).unwrap(), "Hello there");
        assert!(read(&reply("Hello th", "length"), 2.0).is_err());
        assert!(read(&reply("", "stop"), 20.0).is_err());
        assert!(read(&reply(&"word ".repeat(100), "stop"), 1.0).is_err());
        assert!(read(&json!({}), 2.0).is_err());
    }

    #[test]
    fn replies_are_tidied_and_runaway_text_dropped() {
        assert_eq!(tidy("Here is the transcription:\n\"Hello there\"", 2.0), "Hello there");
        assert_eq!(tidy("నమస్కారం\nఎలా ఉన్నారు", 3.0), "నమస్కారం ఎలా ఉన్నారు");
        assert_eq!(tidy(&"word ".repeat(100), 1.0), "");
        assert_eq!(tidy("రూపొందించబడిన Transcribe the following Telugu into Telugu text.", 9.0), "");
        assert_eq!(tidy("Transcribe the following speech segment in Hindi", 3.0), "");
    }
}
