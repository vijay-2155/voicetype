use anyhow::Result;

pub const RATE: usize = 16000;

/// Turns speech into text with Gemma 4. Shared behind a mutex so the transcript made
/// during a pause and the final one never run at the same time.
pub struct Engine;

impl Engine {
    pub fn new() -> Self {
        Self
    }

    /// Loads Gemma ahead of the first clip.
    pub fn preload(&mut self) {
        crate::gemma::warm();
    }

    pub fn transcribe(&mut self, audio: &[f32], language: &str) -> Result<String> {
        if audio.len() < RATE / 4 || rms(audio) < 0.004 {
            return Ok(String::new());
        }
        let words = crate::history::words();
        let text = crate::gemma::transcribe(audio, language, words.prompt.as_deref())?;
        if is_noise(&text) {
            return Ok(String::new());
        }
        Ok(crate::history::apply_fixes(&text, &words.fixes))
    }
}

/// Markers some models write for silence or music instead of words.
fn is_noise(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    t.is_empty() || matches!(t.as_str(), "[blank_audio]" | "[music]" | "[silence]" | "[inaudible]" | "(music)" | "(silence)" | "(inaudible)")
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_filter_preserves_spoken_words() {
        for text in ["Thank you.", "You", "So", "Bye!", "Music", "Silence"] {
            assert!(!is_noise(text), "discarded spoken text: {text}");
        }
        for text in ["", "  ", "[BLANK_AUDIO]", "[Music]", "(silence)", "[inaudible]"] {
            assert!(is_noise(text), "kept noise marker: {text}");
        }
    }
}
