//! The optional AI model: it corrects what the speech model misheard, and writes text for "write an email ..." and "reply that ...".
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

// Condensed from https://github.com/blader/humanizer (MIT, Copyright (c) 2025 Siqi Chen).
const RULES: &str = include_str!("writing.md");
const FIXING: &str = include_str!("fixing.md");
/// Past this, typing the uncorrected text is better than waiting.
const FIX_SECONDS: u32 = 4;

pub fn config_file() -> PathBuf {
    crate::history::words_file().with_file_name("ai.json")
}

/// Any OpenAI-compatible service: Amazon Bedrock, OpenAI, Ollama and so on.
pub fn write(speech: &str, window: &str, selected: &str) -> Result<String> {
    let path = config_file();
    let raw = std::fs::read_to_string(&path).with_context(|| format!("Writing needs an AI service. Set it up in {}", path.display()))?;
    let cfg: Value = serde_json::from_str(&raw).with_context(|| format!("{} is not valid JSON", path.display()))?;
    let mut ask = format!("Active window: {window}\n");
    if !selected.trim().is_empty() {
        ask += &format!("Selected text:\n<selected>\n{}\n</selected>\n", selected.trim().chars().take(20_000).collect::<String>());
    }
    ask += &format!("Speech: {speech}");
    complete(&cfg, RULES, &ask, 60)
}

/// Corrects a transcript. None if no AI service is set up or `"fix": false` turns this off.
/// `english` is a second reading of the same audio by the English model.
pub fn fix(text: &str, english: Option<&str>, names: &[String]) -> Result<Option<String>> {
    let Ok(raw) = std::fs::read_to_string(config_file()) else { return Ok(None) };
    let cfg: Value = serde_json::from_str(&raw).with_context(|| format!("{} is not valid JSON", config_file().display()))?;
    if cfg["fix"] == false {
        return Ok(None);
    }
    let mut ask = format!("Transcript: {text}");
    if let Some(english) = english.filter(|e| !e.is_empty()) {
        ask += &format!("\nEnglish-only reading: {english}");
    }
    let fixed = complete(&cfg, &format!("{FIXING}Names: {}", names.join(", ")), &ask, FIX_SECONDS)?;
    if !same_size(text, &fixed) {
        bail!("the correction doesn't look like the transcript: {fixed}");
    }
    Ok(Some(fixed))
}

/// A correction is about as long as the original. Anything else is an answer or a comment.
fn same_size(old: &str, new: &str) -> bool {
    let (old, len) = (old.chars().count(), new.chars().count());
    !new.contains('\n') && len <= old * 2 + 15 && len * 2 + 15 >= old
}

fn complete(cfg: &Value, rules: &str, ask: &str, seconds: u32) -> Result<String> {
    let (Some(url), Some(model)) = (cfg["url"].as_str(), cfg["model"].as_str()) else { bail!("{} needs \"url\" and \"model\"", config_file().display()) };
    let mut body = json!({"model": model, "max_completion_tokens": 6000, "messages": [{"role": "system", "content": rules}, {"role": "user", "content": ask}]});
    if let Some(effort) = cfg["reasoning_effort"].as_str() {
        body["reasoning_effort"] = effort.into();
    }
    answer(&post(url, cfg["key"].as_str(), &body, seconds)?)
}

/// The key and text go to curl on stdin, where other programs can't see them.
fn post(url: &str, key: Option<&str>, body: &Value, seconds: u32) -> Result<String> {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', ""));
    let mut conf = format!("url = {}\nheader = \"Content-Type: application/json\"\ndata-raw = {}\n", quote(url), quote(&body.to_string()));
    if let Some(key) = key.filter(|k| !k.is_empty()) {
        conf += &format!("header = {}\n", quote(&format!("Authorization: Bearer {key}")));
    }
    let mut child = Command::new("curl").args(["-sS", "--max-time", &seconds.to_string(), "-K", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running curl")?;
    child.stdin.take().context("no curl stdin")?.write_all(conf.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("AI service: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn answer(reply: &str) -> Result<String> {
    let v: Value = serde_json::from_str(reply).with_context(|| format!("AI service sent: {}", reply.chars().take(200).collect::<String>()))?;
    let choice = &v["choices"][0];
    let mut text = choice["message"]["content"].as_str().unwrap_or("").trim();
    // Some models put their thinking in the answer.
    if let Some((_, rest)) = text.strip_prefix("<reasoning>").and_then(|t| t.split_once("</reasoning>")) {
        text = rest.trim();
    }
    if choice["finish_reason"] == "length" {
        bail!("The text was too long and got cut off");
    }
    if text.is_empty() {
        let why = v["error"]["message"].as_str().or(v["message"].as_str()).or(v["Message"].as_str()).unwrap_or("it sent no text");
        bail!("AI service: {why}");
    }
    Ok(tidy(text))
}

/// Models use these however firmly the rules forbid them.
fn tidy(text: &str) -> String {
    text.replace(" — ", ", ").replace('—', ", ").replace(['\u{2010}', '\u{2011}'], "-").replace(['\u{00a0}', '\u{202f}'], " ").replace(['‘', '’'], "'").replace(['“', '”'], "\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers_and_errors() {
        let ok = json!({"choices": [{"finish_reason": "stop", "message": {"content": "<reasoning>hmm</reasoning>Hi Ravi,\n\nFriday works—I’ll be there."}}]}).to_string();
        assert_eq!(answer(&ok).unwrap(), "Hi Ravi,\n\nFriday works, I'll be there.");
        let cut = json!({"choices": [{"finish_reason": "length", "message": {"content": "Hi Ra"}}]}).to_string();
        assert!(answer(&cut).unwrap_err().to_string().contains("cut off"));
        assert!(answer(r#"{"error":{"message":"bad key"}}"#).unwrap_err().to_string().contains("bad key"));
        assert!(answer("<html>").is_err());
    }

    #[test]
    fn refuses_answers_instead_of_corrections() {
        assert!(same_size("ఓపెన్ క్లాట్ కోడ్.", "Open Claude Code."));
        assert!(same_size("Worpe MVLC.", "Open VLC."));
        assert!(!same_size("What is the capital of France?", "The capital of France is Paris, a city on the Seine with about two million people."));
        assert!(!same_size("write a poem", "The sea\nis blue"));
        assert!(!same_size(&"many words here ".repeat(10), "ok"));
    }

    #[test]
    fn sends_key_and_text_intact() {
        use std::io::{BufRead, BufReader, Read};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        let got = std::thread::spawn(move || {
            let (mut c, _) = server.accept().unwrap();
            let mut r = BufReader::new(c.try_clone().unwrap());
            let (mut head, mut len) = (String::new(), 0);
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
                head += &line;
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
            (head, serde_json::from_slice::<Value>(&body).unwrap())
        });
        let body = json!({"t": "say \"hi\"\\ @file\nరవి\ttab"});
        assert_eq!(post(&url, Some("k3y"), &body, 5).unwrap(), "{}");
        let (head, sent) = got.join().unwrap();
        assert!(head.contains("Authorization: Bearer k3y"));
        assert_eq!(sent, body);
    }
}
