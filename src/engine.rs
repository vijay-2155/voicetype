use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, Transcription, lid};

pub const RATE: usize = 16000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    Auto,
    En,
    Te,
    Hi,
}

impl Profile {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "en" => Some(Self::En),
            "te" => Some(Self::Te),
            "hi" => Some(Self::Hi),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::En => "EN",
            Self::Te => "తెలుగు",
            Self::Hi => "हिन्दी",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::Te => "te",
            Self::Hi => "hi",
        }
    }
}

pub fn model_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("VOICETYPE_MODELS") {
        return PathBuf::from(dir);
    }
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
        .join("voicetype/models")
}

/// Packs are named after the languages they hold, e.g. `ta-te-kn-ml.tzf`.
fn pack_for(lang: &str) -> Option<PathBuf> {
    let mut packs: Vec<PathBuf> = std::fs::read_dir(model_dir())
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "tzf"))
        .filter(|p| p.file_stem().is_some_and(|s| s.to_string_lossy().split('-').any(|l| l == lang)))
        .collect();
    packs.sort();
    packs.into_iter().next()
}

pub struct Engine {
    packs: HashMap<PathBuf, Models>,
    lid: Option<lid::Model>,
    threads: usize,
    pub last_lang: Option<String>,
    /// The last full transcript came from Gemma, not TinyASR.
    pub by_gemma: bool,
    pub auto_languages: Vec<String>,
    /// App and project names, so spoken commands are heard right.
    pub hints: Vec<String>,
}

impl Engine {
    pub fn new() -> Self {
        // More threads than fast cores slow TinyASR down; its authors measured 4 as the useful limit.
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
        Self { packs: HashMap::new(), lid: None, threads, last_lang: None, by_gemma: false, auto_languages: vec!["en".into(), "te".into()], hints: Vec::new() }
    }

    pub fn preload(&mut self) -> Result<()> {
        for lang in self.auto_languages.clone() {
            self.load(&lang)?;
        }
        if self.auto_languages.len() > 1 {
            self.lid()?;
        }
        Ok(())
    }

    fn load(&mut self, lang: &str) -> Result<&Models> {
        let path = pack_for(lang).ok_or_else(|| anyhow!("no speech model for \"{lang}\" in {}", model_dir().display()))?;
        if !self.packs.contains_key(&path) {
            let t = Instant::now();
            let mut m = Models::load_file(&path, model_dir().join("silero_vad.onnx")).map_err(|e| anyhow!("loading {}: {e}", path.display()))?;
            m.set_threads(self.threads);
            eprintln!("loaded {} in {:.2}s", path.display(), t.elapsed().as_secs_f32());
            self.packs.insert(path.clone(), m);
        }
        Ok(&self.packs[&path])
    }

    fn lid(&mut self) -> Result<&lid::Model> {
        if self.lid.is_none() {
            let path = model_dir().join("tinylid.bin");
            let mut m = lid::Model::from_file(&path).map_err(|e| anyhow!("loading {}: {e}", path.display()))?;
            let vad = std::fs::read(model_dir().join("silero_vad.onnx")).context("reading silero_vad.onnx")?;
            m.set_vad(&vad).map_err(|e| anyhow!("{e}"))?;
            m.set_threads(self.threads);
            self.lid = Some(m);
        }
        Ok(self.lid.as_ref().unwrap())
    }

    fn pick_language(&mut self, audio: &[f32]) -> Result<String> {
        let langs: Vec<String> = self.auto_languages.iter().filter(|l| pack_for(l).is_some()).cloned().collect();
        match langs.as_slice() {
            [] => bail!("no speech models in {}. Run ./install.sh", model_dir().display()),
            [only] => return Ok(only.clone()),
            _ => {}
        }
        let codes: Vec<&str> = langs.iter().map(String::as_str).collect();
        let found = likeliest(self.lid()?, audio, &codes);
        if std::env::var_os("VOICETYPE_DEBUG").is_some() {
            eprintln!("language: {found:?}");
        }
        let last = self.last_lang.clone().filter(|l| langs.contains(l)).unwrap_or_else(|| langs[0].clone());
        let lang = match found {
            Some((l, p)) if p >= sure_enough(audio.len()) => l,
            _ => last,
        };
        Ok(lang)
    }

    /// `fast` is the live preview, which always uses TinyASR.
    pub fn transcribe(&mut self, profile: Profile, audio: &[f32], fast: bool, abort: Option<&Arc<AtomicBool>>) -> Result<String> {
        let lang = match profile {
            Profile::Auto => self.pick_language(audio)?,
            p => p.name().to_string(),
        };
        self.last_lang = Some(lang.clone());
        if !fast {
            self.by_gemma = false;
            if lang == "en" && crate::gemma::on() {
                match crate::gemma::transcribe(audio) {
                    Ok(text) => {
                        self.by_gemma = true;
                        return Ok(crate::history::apply_fixes(&text, &crate::history::words().fixes));
                    }
                    Err(e) => eprintln!("using TinyASR instead: {e:#}"),
                }
            }
        }
        self.tiny(&lang, audio, fast, abort)
    }

    pub fn tiny(&mut self, lang: &str, audio: &[f32], fast: bool, abort: Option<&Arc<AtomicBool>>) -> Result<String> {
        let words = crate::history::words();
        let hints: Vec<String> = if fast { Vec::new() } else { words.names.iter().chain(&self.hints).cloned().collect() };
        let models = self.load(lang)?;
        let mut t = Transcription::new(models, lang, if fast { 1 } else { DEFAULT_BEAM }).map_err(|e| anyhow!(e))?;
        t.set_context_phrases(&hints.iter().map(String::as_str).collect::<Vec<_>>(), DEFAULT_CONTEXT_SCORE);
        t.push(audio);
        t.finish();
        let mut text = String::new();
        for w in t.flatten() {
            if abort.is_some_and(|f| f.load(Ordering::SeqCst)) {
                bail!("aborted");
            }
            if !text.is_empty() && !w.join {
                text.push(' ');
            }
            text.push_str(&w.text);
        }
        // TinyASR ends a clip with "..." when it expects more speech, which short phrases often trigger.
        // The Telugu model likes to end with a stray quote mark.
        let text = text.trim().trim_end_matches('\'');
        Ok(crate::history::apply_fixes(text.strip_suffix("...").unwrap_or(text), &words.fixes))
    }
}

/// The likeliest of `langs` and its share among them. `Model::detect` reports the share among all 78 languages instead.
fn likeliest(m: &lid::Model, audio: &[f32], langs: &[&str]) -> Option<(String, f32)> {
    let speech = m.speech(audio).filter(|s| !s.is_empty())?;
    let p = m.restrict(&m.predict_parallel(&speech, lid::Mode::Fast), langs);
    let of = |l: &str| m.languages().iter().position(|x| x == l).map_or(0.0, |i| p[i]);
    let total: f32 = langs.iter().map(|l| of(l)).sum();
    let best = langs.iter().max_by(|a, b| of(a).total_cmp(&of(b)))?;
    (total > 0.0).then(|| (best.to_string(), of(best) / total))
}

/// How sure the language detector must be to switch language. Short clips fool it; the limits are TinyASR's own advice.
fn sure_enough(samples: usize) -> f32 {
    match samples as f32 / RATE as f32 {
        s if s < 2.0 => 0.85,
        s if s < 5.0 => 0.75,
        _ => 0.6,
    }
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}
