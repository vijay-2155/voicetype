mod audio;
mod commands;
mod engine;
mod gemma;
mod history;
mod hotkey;
mod output;
mod overlay;
mod tray;
mod window;
mod writer;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use smithay_client_toolkit::reexports::calloop::channel;

use audio::Recorder;
use commands::{Catalog, Command};
use engine::{Engine, Profile, RATE};
use overlay::UiMsg;
use tray::{State, VoiceTray};

type Tray = Option<ksni::blocking::Handle<VoiceTray>>;

fn set_tray(tray: &Tray, f: impl FnOnce(&mut VoiceTray)) {
    if let Some(h) = tray {
        h.update(f);
    }
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn sock_path() -> PathBuf {
    runtime_dir().join("voicetype.sock")
}

type Spec = Arc<Mutex<Option<(usize, String)>>>;

struct Session {
    id: u64,
    rec: Recorder,
    profile: Profile,
    stop: Arc<AtomicBool>,
    spec: Spec,
    held: bool,
}

struct Ctl {
    engine: Arc<Mutex<Engine>>,
    ui: channel::Sender<UiMsg>,
    session: Option<Session>,
    busy: Arc<AtomicBool>,
    /// True while the popup waits before acting; clearing it cancels.
    confirming: Arc<AtomicBool>,
    /// Recording since Ctrl went down, so words spoken before it counts as held are not cut off.
    early: Option<Recorder>,
    settings: history::Settings,
    tray: Tray,
    next_id: u64,
}

impl Ctl {
    fn command(&mut self, line: &str) -> String {
        let mut parts = line.split_whitespace();
        match parts.next().unwrap_or("") {
            "toggle" => {
                let profile = parts.next().and_then(Profile::parse).unwrap_or_else(|| self.profile());
                if self.session.is_some() {
                    self.finish();
                    "stopped".into()
                } else if self.busy.load(Ordering::SeqCst) {
                    "busy".into()
                } else {
                    match self.start(profile, false) {
                        Ok(()) => "recording".into(),
                        Err(e) => {
                            let _ = self.ui.send(UiMsg::Error(format!("Mic failed: {e}")));
                            format!("error: {e}")
                        }
                    }
                }
            }
            "hold" => {
                if self.session.is_none() && !self.busy.load(Ordering::SeqCst) {
                    if let Err(e) = self.start(self.profile(), true) {
                        let _ = self.ui.send(UiMsg::Error(format!("Mic failed: {e}")));
                    }
                }
                self.early = None;
                "ok".into()
            }
            "press" => {
                let acting = self.confirming.swap(false, Ordering::SeqCst);
                if !acting && self.session.is_none() && !self.busy.load(Ordering::SeqCst) {
                    self.early = self.record().ok();
                }
                "ok".into()
            }
            "unpress" => {
                self.early = None;
                "ok".into()
            }
            "cancel" if self.session.is_none() && self.confirming.swap(false, Ordering::SeqCst) => "cancelled".into(),
            "cancel" => match self.session.take() {
                Some(s) => {
                    s.stop.store(true, Ordering::SeqCst);
                    drop(s.rec);
                    eprintln!("recording cancelled");
                    let _ = self.ui.send(UiMsg::Hide);
                    set_tray(&self.tray, |t| t.state = State::Idle);
                    "cancelled".into()
                }
                None => "idle".into(),
            },
            "status" => if self.session.is_some() {
                "recording"
            } else if self.busy.load(Ordering::SeqCst) {
                "busy"
            } else {
                "idle"
            }
            .into(),
            "stop" => {
                let id = parts.next().and_then(|n| n.parse::<u64>().ok());
                if self.session.as_ref().is_some_and(|s| id.is_none_or(|id| id == s.id)) {
                    self.finish();
                    "stopped".into()
                } else {
                    "idle".into()
                }
            }
            "autostop" => match parts.next().and_then(|n| n.parse::<f32>().ok()) {
                Some(secs) => {
                    self.settings.auto_stop = secs.max(0.0);
                    self.settings.save();
                    set_tray(&self.tray, |t| t.auto_stop = secs.max(0.0));
                    format!("autostop {secs}")
                }
                None => "usage: autostop <seconds> (0 = off)".into(),
            },
            "mode" => match parts.next().and_then(Profile::parse) {
                Some(p) => {
                    self.settings.profile = p.name().into();
                    self.settings.save();
                    set_tray(&self.tray, |t| t.profile = p);
                    format!("mode {}", p.name())
                }
                None => "usage: mode en|te|hi|auto".into(),
            },
            "gemma" => match parts.next() {
                Some(word @ ("on" | "off")) => {
                    let on = word == "on";
                    gemma::ON.store(on, Ordering::SeqCst);
                    self.settings.gemma = on;
                    self.settings.save();
                    set_tray(&self.tray, |t| t.gemma = on);
                    let ui = self.ui.clone();
                    std::thread::spawn(move || {
                        if !on {
                            gemma::stop();
                        } else if let Err(e) = gemma::warm() {
                            let _ = ui.send(UiMsg::Error(format!("{e}")));
                        }
                    });
                    format!("gemma {word}")
                }
                _ => "usage: gemma on|off".into(),
            },
            "mic" => {
                let mic = parts.next().filter(|m| *m != "default").map(str::to_string);
                self.settings.mic = mic.clone();
                self.settings.save();
                set_tray(&self.tray, |t| t.mic = mic);
                "ok".into()
            }
            "retype" => match history::load().pop() {
                Some(e) => {
                    std::thread::spawn(move || output::type_text(&format!("{} ", e.text)));
                    "typing".into()
                }
                None => "nothing to type".into(),
            },
            "typelater" => {
                let text = parts.collect::<Vec<_>>().join(" ");
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(500));
                    output::type_text(&format!("{text} "));
                });
                "typing".into()
            }
            _ => "unknown command".into(),
        }
    }

    fn profile(&self) -> Profile {
        Profile::parse(&self.settings.profile).unwrap_or(Profile::En)
    }

    fn record(&self) -> Result<Recorder> {
        let ui = self.ui.clone();
        Recorder::start(self.settings.mic.as_deref(), move |l| {
            let _ = ui.send(UiMsg::Level(l));
        })
    }

    fn start(&mut self, profile: Profile, held: bool) -> Result<()> {
        let rec = match self.early.take() {
            Some(rec) => rec,
            None => self.record()?,
        };
        let _ = self.ui.send(UiMsg::Listening(profile.label()));
        if gemma::on() && matches!(profile, Profile::En | Profile::Auto) {
            std::thread::spawn(|| {
                if let Err(e) = gemma::warm() {
                    eprintln!("Gemma isn't ready: {e:#}");
                }
            });
        }
        let stop = Arc::new(AtomicBool::new(false));
        let samples = rec.samples.clone();
        let vad = rec.vad.clone();
        let engine = self.engine.clone();
        let ui = self.ui.clone();
        self.next_id += 1;
        let id = self.next_id;
        if !held {
            let (vad, ui, flag, wait) = (rec.vad.clone(), self.ui.clone(), stop.clone(), self.settings.auto_stop);
            std::thread::spawn(move || watch_pause(id, wait, &vad, &ui, &flag));
        }
        let spec: Spec = Arc::new(Mutex::new(None));
        let flag = stop.clone();
        let spec_w = spec.clone();
        std::thread::spawn(move || {
            let mut last = 0;
            let mut last_run = Instant::now() - Duration::from_secs(1);
            while !flag.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
                let (heard, quiet, vlen) = {
                    let v = vad.lock().unwrap();
                    (audio::heard_speech(&v), audio::trailing_silence(&v), v.len())
                };
                if !heard {
                    continue;
                }
                if quiet >= SPEC_AFTER {
                    let fresh = spec_w.lock().unwrap().as_ref().is_none_or(|(l, _)| *l < vlen.saturating_sub((quiet * 100.0) as usize));
                    if !fresh {
                        continue;
                    }
                    let (clip, l) = {
                        let s = samples.lock().unwrap();
                        let v = vad.lock().unwrap();
                        (audio::finish_clip(&s, &v), v.len())
                    };
                    let mut eng = engine.lock().unwrap();
                    if let Ok(text) = eng.transcribe(profile, &clip, false, None) {
                        if !flag.load(Ordering::SeqCst) && !text.is_empty() {
                            let _ = ui.send(UiMsg::Partial(text.clone()));
                        }
                        *spec_w.lock().unwrap() = Some((l, text));
                    }
                    continue;
                }
                if last_run.elapsed() < Duration::from_millis(500) {
                    continue;
                }
                let snap = {
                    let s = samples.lock().unwrap();
                    if s.len() < RATE * 3 / 4 || s.len() - last < RATE / 3 {
                        continue;
                    }
                    last = s.len();
                    s[s.len().saturating_sub(RATE * 25)..].to_vec()
                };
                let Ok(mut eng) = engine.try_lock() else { continue };
                last_run = Instant::now();
                if let Ok(text) = eng.transcribe(profile, &snap, true, Some(&flag)) {
                    if !flag.load(Ordering::SeqCst) && !text.is_empty() {
                        let _ = ui.send(UiMsg::Partial(text));
                    }
                }
            }
        });
        self.session = Some(Session { id, rec, profile, stop, spec, held });
        set_tray(&self.tray, |t| t.state = State::Recording(profile));
        eprintln!("recording [{}]", profile.label());
        Ok(())
    }

    fn finish(&mut self) {
        let Some(s) = self.session.take() else { return };
        s.stop.store(true, Ordering::SeqCst);
        self.busy.store(true, Ordering::SeqCst);
        let _ = self.ui.send(UiMsg::Transcribing);
        set_tray(&self.tray, |t| t.state = State::Busy);
        let tray = self.tray.clone();
        let engine = self.engine.clone();
        let ui = self.ui.clone();
        let busy = self.busy.clone();
        let confirming = self.confirming.clone();
        let catalog = Catalog::load(&self.settings.projects);
        std::thread::spawn(move || {
            let t = Instant::now();
            let (audio, vad) = s.rec.stop();
            let _ = audio::write_wav(&runtime_dir().join("voicetype-last.wav"), &audio);
            let result = if audio.is_empty() {
                Ok(Heard::default())
            } else {
                let mut eng = engine.lock().unwrap();
                eng.hints = catalog.hints();
                let early = s.spec.lock().unwrap().take().filter(|(l, _)| !audio::speech_after(&vad, *l));
                if early.is_some() {
                    eprintln!("used the transcript made during the pause");
                }
                hear(&mut eng, s.profile, &audio, early.map(|(_, text)| text), &catalog)
            };
            // The engine is free again here, so a slow AI service never blocks the next recording.
            let result = result.map(|heard| corrected(heard, &catalog));
            match result {
                Ok(text) if !text.is_empty() => {
                    eprintln!("{:.1}s audio -> {:.2}s: {text}", audio.len() as f32 / RATE as f32, t.elapsed().as_secs_f32());
                    act(&text, &catalog, &ui, &confirming);
                    history::append(s.profile.name(), audio.len() as f32 / RATE as f32, &text);
                    set_tray(&tray, |t| {
                        t.recent.push(text.clone());
                        if t.recent.len() > 10 {
                            t.recent.remove(0);
                        }
                    });
                }
                Ok(_) if s.held => {
                    eprintln!("nothing heard while Ctrl was held");
                    let _ = ui.send(UiMsg::Hide);
                }
                Ok(_) => {
                    eprintln!("{:.1}s audio -> nothing heard", audio.len() as f32 / RATE as f32);
                    let _ = ui.send(UiMsg::Error("Didn't catch that — try again".into()));
                }
                Err(e) => {
                    eprintln!("transcribe failed: {e:#}");
                    let _ = ui.send(UiMsg::Error(format!("{e}")));
                }
            }
            busy.store(false, Ordering::SeqCst);
            set_tray(&tray, |t| t.state = State::Idle);
        });
    }
}

/// What was heard, and up to two readings of it for the AI model to compare, best one first.
#[derive(Default)]
struct Heard {
    text: String,
    readings: Vec<String>,
}

/// Commands are in English whatever language is chosen, and names like "Ramayana" in an Indian accent can pass for Telugu.
/// So a short clip that wasn't heard as a command is also read by TinyASR as English, which knows the app and file names.
/// That counts only if it is a command, or as a second reading for the AI model.
fn hear(eng: &mut Engine, profile: Profile, audio: &[f32], early: Option<String>, catalog: &Catalog) -> Result<Heard> {
    let text = match early {
        Some(text) => text,
        None => eng.transcribe(profile, audio, false, None)?,
    };
    let alone = |text: String| Heard { readings: vec![text.clone()], text };
    let english = eng.last_lang.as_deref() == Some("en");
    let short = audio.len() <= 12 * RATE;
    if catalog.parse(&text, window::active).is_some() || (english && !eng.by_gemma) || (!english && !short) {
        return Ok(alone(text));
    }
    Ok(match eng.tiny("en", audio, false, None) {
        Ok(en) if short && catalog.parse(&en, window::active).is_some() => alone(en),
        // Gemma can skip part of what was said without any error.
        Ok(en) if english && text.chars().count() * 3 < en.chars().count() * 2 => {
            eprintln!("Gemma left words out, using TinyASR: {text}");
            alone(en)
        }
        // In English the AI model did best with TinyASR's reading first: 41 of 80 clips right, against 36 with Gemma's first.
        Ok(en) if english && !en.is_empty() => Heard { readings: vec![en, text.clone()], text },
        Ok(en) => Heard { readings: vec![text.clone(), en], text },
        Err(_) => alone(text),
    })
}

/// Lets the AI model correct the text, if one is set up. A sentence that already is a command needs no help.
fn corrected(heard: Heard, catalog: &Catalog) -> String {
    let Heard { text, readings } = heard;
    if text.is_empty() || catalog.parse(&text, window::active).is_some() {
        return text;
    }
    let names: Vec<String> = history::words().names.into_iter().chain(catalog.names()).collect();
    let t = Instant::now();
    match writer::fix(&readings[0], readings.get(1).map(String::as_str), &names) {
        Ok(Some(fixed)) => {
            eprintln!("AI correction in {:.2}s, heard: {}", t.elapsed().as_secs_f32(), readings.join(" | "));
            fixed
        }
        Ok(None) => text,
        Err(e) => {
            eprintln!("AI correction skipped: {e:#}");
            text
        }
    }
}

/// Runs the command in `text`, or types it.
fn act(text: &str, catalog: &Catalog, ui: &channel::Sender<UiMsg>, confirming: &AtomicBool) {
    let Some(command) = catalog.parse(text, window::active) else {
        let _ = ui.send(UiMsg::Done(text.to_string()));
        output::type_text(&format!("{text} "));
        return;
    };
    confirming.store(true, Ordering::SeqCst);
    let result = match &command {
        Command::Unclear(why) => Err(anyhow::anyhow!("{why}")),
        Command::Write(speech) => {
            let _ = ui.send(UiMsg::Partial(command.describe()));
            // Only a reply, or a mention of "this", is about the selected text.
            let about = speech.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "reply" | "this"));
            writer::write(speech, &window::active(), &if about { output::selected() } else { String::new() }).map(|t| {
                if confirm(&t, ui, confirming) {
                    let _ = ui.send(UiMsg::Done(t.clone()));
                    output::type_text(&t);
                }
            })
        }
        Command::Task { project, prompt } => {
            let lower = prompt.to_lowercase();
            let about: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).collect();
            let this = about.iter().zip(about.iter().skip(1).chain([&""])).any(|(a, b)| *a == "this" && !matches!(*b, "project" | "repo" | "folder" | "app"));
            let copied = if this { output::copied() } else { String::new() };
            let note = if copied.is_empty() { "" } else { " (+ copied text)" };
            if confirm(&format!("{}{note}", command.describe()), ui, confirming) {
                let prompt = if copied.is_empty() { prompt.clone() } else { format!("{prompt}\n\nCopied text:\n{copied}") };
                let _ = ui.send(UiMsg::Done(command.describe()));
                Command::Task { project: project.clone(), prompt }.run()
            } else {
                Ok(())
            }
        }
        _ => {
            let _ = ui.send(UiMsg::Done(command.describe()));
            command.run()
        }
    };
    confirming.store(false, Ordering::SeqCst);
    if let Err(e) = result {
        eprintln!("command failed: {e:#}");
        let _ = ui.send(UiMsg::Error(format!("{e}")));
    }
}

/// Shows what is about to happen. Tapping Ctrl, or `voicetype cancel`, stops it.
fn confirm(text: &str, ui: &channel::Sender<UiMsg>, confirming: &AtomicBool) -> bool {
    let _ = ui.send(UiMsg::Confirm(text.to_string()));
    let began = Instant::now();
    while began.elapsed() < overlay::CONFIRM {
        if !confirming.load(Ordering::SeqCst) {
            eprintln!("stopped with Ctrl before acting");
            let _ = ui.send(UiMsg::Hide);
            return false;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    true
}

const GRACE: f32 = 0.5;
const SPEC_AFTER: f32 = 0.35;
const NO_SPEECH_LIMIT: Duration = Duration::from_secs(10);

fn watch_pause(id: u64, wait: f32, vad: &Mutex<Vec<f32>>, ui: &channel::Sender<UiMsg>, flag: &AtomicBool) {
    let began = Instant::now();
    let mut shown = 0.0f32;
    while !flag.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
        let (heard, quiet) = {
            let v = vad.lock().unwrap();
            (audio::heard_speech(&v), audio::trailing_silence(&v))
        };
        if !heard {
            if began.elapsed() > NO_SPEECH_LIMIT {
                send(&format!("stop {id}"));
                return;
            }
            continue;
        }
        if wait <= 0.0 {
            continue;
        }
        let progress = ((quiet - GRACE) / (wait - GRACE).max(0.1)).clamp(0.0, 1.0);
        if (progress - shown).abs() > 0.02 || (progress == 0.0 && shown != 0.0) {
            shown = progress;
            let _ = ui.send(UiMsg::Pause(progress));
        }
        if quiet >= wait {
            send(&format!("stop {id}"));
            return;
        }
    }
}

fn daemon() -> Result<()> {
    let engine = Arc::new(Mutex::new({
        let mut e = Engine::new();
        e.auto_languages = history::Settings::load().languages;
        e
    }));
    {
        let engine = engine.clone();
        std::thread::spawn(move || {
            if let Err(e) = engine.lock().unwrap().preload() {
                eprintln!("preload failed: {e:#}");
            }
        });
    }
    std::thread::spawn(gemma::stop_when_idle);
    let (tx, rx) = channel::channel();
    let settings = history::Settings::load();
    gemma::ON.store(settings.gemma, Ordering::SeqCst);
    engine.lock().unwrap().hints = Catalog::load(&settings.projects).hints();
    let recent = history::load().into_iter().rev().take(10).rev().map(|e| e.text).collect();
    let tray = {
        use ksni::blocking::TrayMethods;
        let t = VoiceTray {
            state: State::Idle,
            profile: Profile::parse(&settings.profile).unwrap_or(Profile::En),
            mic: settings.mic.clone(),
            mics: tray::list_mics(),
            recent,
            auto_stop: settings.auto_stop,
            gemma: settings.gemma,
        };
        match t.spawn() {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("tray unavailable: {e}");
                None
            }
        }
    };
    let ctl = Arc::new(Mutex::new(Ctl { engine, ui: tx, session: None, busy: Arc::new(AtomicBool::new(false)), confirming: Arc::new(AtomicBool::new(false)), early: None, settings, tray, next_id: 0 }));

    let path = sock_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
    let keys = ctl.clone();
    std::thread::spawn(move || {
        hotkey::run(|cmd| {
            keys.lock().unwrap().command(cmd);
        })
    });
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut line = String::new();
            let mut reader = BufReader::new(&conn);
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let line = line.trim();
            // These belong to the Ctrl key. From outside, a missing release would leave the microphone on.
            let reply = if matches!(line.split_whitespace().next(), Some("press" | "unpress" | "hold")) { "unknown command".into() } else { ctl.lock().unwrap().command(line) };
            let _ = (&conn).write_all(reply.as_bytes());
        }
    });
    eprintln!("ready on {}", path.display());
    overlay::run(rx)
}

pub fn send(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(sock_path()).ok()?;
    s.write_all(format!("{}\n", cmd.replace('\n', " ")).as_bytes()).ok()?;
    s.shutdown(std::net::Shutdown::Write).ok()?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).ok()?;
    Some(reply)
}

fn client(args: &[String]) -> Result<()> {
    let cmd = if args.is_empty() { "toggle".to_string() } else { args.join(" ") };
    let mut s = match UnixStream::connect(sock_path()) {
        Ok(s) => s,
        Err(_) => {
            let _ = std::process::Command::new("notify-send")
                .args(["-a", "Voice typing", "Voice typing is not running", "systemctl --user start voicetype"])
                .status();
            anyhow::bail!("daemon not running");
        }
    };
    s.write_all(format!("{cmd}\n").as_bytes())?;
    s.shutdown(std::net::Shutdown::Write)?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply)?;
    println!("{reply}");
    Ok(())
}

fn files(args: &[String]) -> Result<()> {
    let (profile, rest) = match args.first().and_then(|a| Profile::parse(a)) {
        Some(p) => (p, &args[1..]),
        None => (Profile::Auto, args),
    };
    let mut engine = Engine::new();
    let settings = history::Settings::load();
    engine.auto_languages = settings.languages;
    gemma::ON.store(settings.gemma, Ordering::SeqCst);
    let catalog = Catalog::load(&settings.projects);
    engine.hints = catalog.hints();
    let result = rest.iter().try_for_each(|f| -> Result<()> {
        let audio = audio::decode_file(f, std::env::var_os("VOICETYPE_RAW").is_none())?;
        let t = Instant::now();
        let text = corrected(hear(&mut engine, profile, &audio, None, &catalog)?, &catalog);
        eprintln!("-- {f} ({:.1}s audio, {:.2}s)", audio.len() as f32 / RATE as f32, t.elapsed().as_secs_f32());
        println!("{text}");
        Ok(())
    });
    gemma::stop();
    result
}

/// Shows what a sentence would do, without doing it.
fn try_sentence(text: &str) {
    match Catalog::load(&history::Settings::load().projects).parse(text, window::active) {
        Some(c) => println!("{}", c.describe()),
        None => println!("Types: {text}"),
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("daemon") => daemon(),
        Some("file") => files(&args[1..]),
        Some("try") => {
            try_sentence(&args[1..].join(" "));
            Ok(())
        }
        Some("history") => history::window(),
        _ => client(&args),
    }
}
