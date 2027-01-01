//! Spoken commands. A sentence is a command only if it names an app, file or project that exists here; anything else is typed.
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

use crate::engine::Profile;

#[derive(Debug, PartialEq, Clone)]
pub enum Command {
    Open { name: String, desktop: PathBuf },
    Play { file: PathBuf, with: Option<PathBuf> },
    Task { project: PathBuf, prompt: String },
    Write(String),
    Language(Profile),
    /// It is clearly a command but something is missing; the text says what.
    Unclear(String),
}

pub struct App {
    name: String,
    words: Vec<String>,
    desktop: PathBuf,
}

pub struct Catalog {
    apps: Vec<App>,
    projects: Vec<PathBuf>,
    root: PathBuf,
    home: PathBuf,
}

const MEDIA: [&str; 12] = ["mp4", "mkv", "avi", "webm", "mov", "m4v", "mp3", "m4a", "flac", "ogg", "opus", "wav"];
const FOLDERS: [(&str, &str); 7] =
    [("downloads", "Downloads"), ("download", "Downloads"), ("videos", "Videos"), ("video", "Videos"), ("movies", "Videos"), ("music", "Music"), ("desktop", "Desktop")];
const POLITE: [&str; 11] = ["so", "um", "please", "hey", "ok", "okay", "now", "can", "could", "you", "just"];

struct Token {
    word: String,
    start: usize,
    end: usize,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut open = false;
    for (i, c) in text.char_indices() {
        if c.is_alphanumeric() {
            if !open {
                out.push(Token { word: String::new(), start: i, end: i });
            }
            let t = out.last_mut().unwrap();
            t.word.extend(c.to_lowercase());
            t.end = i + c.len_utf8();
        }
        open = c.is_alphanumeric();
    }
    out
}

fn words(text: &str) -> Vec<String> {
    tokens(text).into_iter().map(|t| t.word).collect()
}

fn dir_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The consonants a word is heard by: "Konsole" and "console" match, and so do "Ramayana" and "Romeana".
fn sound(w: &str) -> String {
    let mut out = String::new();
    for c in w.chars() {
        let c = match c {
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | 'w' => continue,
            'c' | 'q' => 'k',
            'z' => 's',
            c => c,
        };
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

fn sounds_like(a: &str, b: &str, least: usize) -> bool {
    let s = sound(a);
    s.len() >= least && s == sound(b)
}

/// Same word allowing for a different ending: "ramayan" and "ramayana".
fn similar(a: &str, b: &str) -> bool {
    let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let longest = a.chars().count().max(b.chars().count());
    a == b || sounds_like(a, b, 3) || (common >= 5 && common * 4 >= longest * 3)
}

impl Catalog {
    pub fn load(projects_dir: &str) -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let data = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let mut dirs = vec![home.join(".local/share"), home.join(".local/share/flatpak/exports/share")];
        dirs.extend(data.split(':').map(PathBuf::from));
        dirs.push("/var/lib/flatpak/exports/share".into());
        let mut apps: Vec<App> = Vec::new();
        for path in dirs.iter().flat_map(|d| std::fs::read_dir(d.join("applications")).into_iter().flatten().flatten()).map(|e| e.path()) {
            let Some(app) = std::fs::read_to_string(&path).ok().and_then(|raw| parse_desktop(&raw, path)) else { continue };
            if !apps.iter().any(|a| a.desktop.file_name() == app.desktop.file_name()) {
                apps.push(app);
            }
        }
        let root = projects_dir.strip_prefix("~/").map_or_else(|| PathBuf::from(projects_dir), |r| home.join(r));
        let subdirs = |d: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && !dir_name(p).starts_with('.')).collect()
        };
        let mut projects = Vec::new();
        for dir in subdirs(&root) {
            if !dir.join(".git").exists() {
                projects.extend(subdirs(&dir).into_iter().filter(|p| p.join(".git").exists()));
            }
            projects.push(dir);
        }
        projects.sort();
        Self { apps, projects, root, home }
    }

    /// The first of new-project, new-project-2 and so on that is unused or still empty.
    fn blank(&self) -> PathBuf {
        let name = |n: u32| self.root.join(if n == 1 { "new-project".to_string() } else { format!("new-project-{n}") });
        (1..).map(name).find(|p| std::fs::read_dir(p).map_or(!p.exists(), |mut d| d.next().is_none())).unwrap()
    }

    fn media_dirs(&self) -> Vec<PathBuf> {
        ["Downloads", "Videos", "Music", "Desktop"].iter().map(|d| self.home.join(d)).collect()
    }

    /// "Play Ramayana" for the newest files that have a readable title.
    fn titles(&self) -> Vec<String> {
        let mut found: Vec<(SystemTime, String)> = Vec::new();
        for dir in self.media_dirs() {
            find_media(&dir, 4, &mut |path, modified| found.extend(title(&path.file_stem().unwrap_or_default().to_string_lossy()).map(|t| (modified, t))));
        }
        found.sort_by(|a, b| b.cmp(a));
        found.into_iter().take(8).map(|(_, t)| format!("Play {t}")).collect()
    }

    /// What the speech model should expect. It takes 64 at most, so the likeliest go first.
    /// Titles of personal files are in here, so this must stay on this computer.
    pub fn hints(&self) -> Vec<String> {
        let mut all = self.names();
        all.splice(4..4, self.titles());
        all
    }

    /// Commands, projects and apps. The AI service gets these.
    pub fn names(&self) -> Vec<String> {
        let spoken = |p: &PathBuf| dir_name(p).replace(['-', '_'], " ");
        ["Claude Code", "Switch to Telugu", "Switch to Hindi", "Switch to English"].map(String::from).into_iter().chain(self.projects.iter().map(spoken)).chain(self.apps.iter().map(|a| a.name.clone())).collect()
    }

    /// `window` is the title of the focused window, asked for only when a task names no project.
    pub fn parse(&self, text: &str, window: impl Fn() -> String) -> Option<Command> {
        let all = tokens(text);
        let skip = all.iter().take_while(|t| POLITE.contains(&t.word.as_str())).count();
        let toks = &all[skip..];
        let w: Vec<&str> = toks.iter().map(|t| t.word.as_str()).collect();
        let verb = *w.first()?;
        if let Some(task) = self.task(text, toks, &w, window) {
            return Some(task);
        }
        match verb {
            "open" | "launch" | "start" | "run" => {
                // "open VLC and play Ramayana"
                if let Some(i) = w.iter().position(|x| *x == "play").filter(|i| *i > 1 && matches!(w[i - 1], "and" | "then")) {
                    let app = self.app(&w[1..i - 1]).map(|a| a.desktop.clone());
                    if let Some(Command::Play { file, with }) = self.play(&w[i + 1..]) {
                        return Some(Command::Play { file, with: with.or(app) });
                    }
                }
                let mut rest = w[1..].to_vec();
                rest.retain(|x| !matches!(*x, "the" | "app" | "application" | "please"));
                self.app(&rest).map(|a| Command::Open { name: a.name.clone(), desktop: a.desktop.clone() })
            }
            // What "play" is misheard as. It still has to name a file that exists.
            "play" | "slay" | "clay" | "replay" | "playing" | "lay" => self.play(&w[1..]),
            // A clipped "switch" is heard as "twitch".
            "switch" | "twitch" | "change" | "set" => language(&w[1..]),
            "write" | "draft" | "compose" => {
                const KINDS: [&str; 12] = ["email", "mail", "message", "reply", "note", "post", "prompt", "letter", "comment", "text", "caption", "tweet"];
                w.iter().skip(1).take(4).any(|x| KINDS.contains(x)).then(|| Command::Write(text[toks[0].start..].to_string()))
            }
            "reply" => w.get(1).is_some_and(|x| matches!(*x, "that" | "saying" | "to" | "and" | "with")).then(|| Command::Write(text[toks[0].start..].to_string())),
            _ => None,
        }
    }

    fn app(&self, spoken: &[&str]) -> Option<&App> {
        let mut joined = spoken.concat();
        if joined.len() < 2 {
            return None;
        }
        // Spelled-out letters are hard to hear: these were all "VLC".
        if joined.len() <= 5 && joined.ends_with("lc") || matches!(joined.as_str(), "velsi" | "vyelsi" | "wheels" | "vlsi") {
            joined = "vlc".into();
        }
        self.apps
            .iter()
            // "v l c" is heard as three words, so also compare without spaces.
            .filter(|a| spoken.iter().all(|s| a.words.iter().any(|w| w == s || sounds_like(w, s, 4))) || a.words.contains(&joined) || a.name.to_lowercase().replace(' ', "") == joined)
            .min_by_key(|a| (a.name.to_lowercase().replace(' ', "") != joined, a.words.len()))
    }

    fn play(&self, spoken: &[&str]) -> Option<Command> {
        let mut rest = spoken.to_vec();
        let mut with = None;
        if let Some(i) = rest.iter().rposition(|x| matches!(*x, "in" | "with" | "on" | "using")) {
            if let Some(app) = self.app(&rest[i + 1..]) {
                with = Some(app.desktop.clone());
                rest.truncate(i);
            } else if rest[i] == "using" {
                // The player's name wasn't clear, so the default one has to do.
                rest.truncate(i);
            }
        }
        let mut dirs = self.media_dirs();
        if rest.last() == Some(&"folder") {
            rest.pop();
        }
        if let Some((_, dir)) = rest.last().and_then(|l| FOLDERS.iter().find(|(s, _)| s == l)) {
            let named = rest.len() - 1;
            let before = rest[..named].iter().rposition(|x| !matches!(*x, "my" | "the")).map_or(0, |i| i + 1);
            // "in downloads" is easily heard as "and downloads".
            if before > 1 && matches!(rest[before - 1], "in" | "from" | "and" | "on") {
                rest.truncate(before - 1);
                dirs = vec![self.home.join(dir)];
            }
        }
        rest.retain(|x| !matches!(*x, "the" | "a" | "movie" | "film" | "song" | "video" | "me"));
        if rest.is_empty() {
            return None;
        }
        // "Rama" finds "Ramayana", unless another file fits better.
        let starts = |s: &str, n: &String| s.len() >= 4 && n.starts_with(s);
        let mut best: Option<((bool, SystemTime), PathBuf)> = None;
        for dir in dirs {
            find_media(&dir, 4, &mut |path, modified| {
                let name = words(&path.file_stem().unwrap_or_default().to_string_lossy());
                let good = rest.iter().all(|s| name.iter().any(|n| similar(s, n)));
                let hit = good || rest.iter().all(|s| name.iter().any(|n| similar(s, n) || starts(s, n)));
                if hit && best.as_ref().is_none_or(|(b, _)| (good, modified) > *b) {
                    best = Some(((good, modified), path));
                }
            });
        }
        best.map(|(_, file)| Command::Play { file, with })
    }

    fn task(&self, text: &str, toks: &[Token], w: &[&str], window: impl Fn() -> String) -> Option<Command> {
        // "Claude Code" is often heard as "cloud code".
        let at = w.iter().take(4).position(|x| matches!(*x, "claude" | "claud" | "cloud"))?;
        let opening = at > 0 && matches!(w[0], "open" | "start" | "launch" | "run");
        // "Open Claude port" and the like can only mean Claude Code.
        let code = w.get(at + 1).is_some_and(|x| *x == "code" || opening && w[at] == "claude" && matches!(*x, "port" | "court" | "cord" | "coat" | "cold" | "quote" | "core"));
        let asked = at > 0 && matches!(w[0], "open" | "ask" | "tell" | "start" | "launch" | "run" | "use" | "get");
        if w[at] != "claude" && !code || !(asked || at == 0 && code) {
            return None;
        }
        let mut from = at + 1 + code as usize;
        while w.get(from).is_some_and(|x| matches!(*x, "and" | "to" | "please")) {
            from += 1;
        }
        let rest = &w[from..];
        let blank = rest.windows(2).any(|p| matches!(p[0], "new" | "blank" | "empty" | "fresh") && matches!(p[1], "project" | "folder"));
        let project = match self.project(rest) {
            Ok(Some((p, span))) => Some((p, span)),
            Ok(None) if blank || rest.is_empty() => Some((self.blank(), 0..0)),
            Ok(None) => self.project_in_title(&window()).map(|p| (p, 0..0)),
            Err(names) => return Some(Command::Unclear(format!("Which project? {}", names.join(", ")))),
        };
        let filler = |(i, x): (usize, &&str)| {
            project.as_ref().is_some_and(|(_, s)| s.contains(&i)) || matches!(*x, "in" | "on" | "for" | "the" | "my" | "project" | "repo" | "folder" | "this")
                || blank && matches!(*x, "with" | "as" | "a" | "an" | "new" | "blank" | "empty" | "fresh")
        };
        let has_task = !rest.iter().enumerate().all(filler);
        let Some((project, _)) = project else {
            // Work on existing code needs to know where that code is. Anything else can start from nothing.
            let existing = rest.iter().any(|x| matches!(*x, "project" | "repo" | "codebase")) || matches!(rest[0], "fix" | "debug" | "refactor" | "review" | "test" | "update" | "check" | "continue" | "list");
            if has_task && !existing {
                return Some(Command::Task { project: self.blank(), prompt: text[toks[from].start..].trim().to_string() });
            }
            return Some(Command::Unclear("Say which project, like \"in tele-crm\"".into()));
        };
        let prompt = if has_task { text[toks[from].start..].trim().to_string() } else { String::new() };
        Some(Command::Task { project, prompt })
    }

    /// Finds "in <project>" or "<project> project". Err lists the candidates when several fit.
    fn project(&self, w: &[&str]) -> Result<Option<(PathBuf, std::ops::Range<usize>)>, Vec<String>> {
        let mut exact: Option<(usize, PathBuf, std::ops::Range<usize>)> = None;
        let mut partial: Vec<PathBuf> = Vec::new();
        let mut partial_span = 0..0;
        for i in 0..w.len() {
            for end in i + 1..=(i + 5).min(w.len()) {
                let before = w[..i].iter().rev().find(|x| !matches!(**x, "the" | "my"));
                let marked = before.is_some_and(|x| matches!(*x, "in" | "on" | "for" | "at" | "inside"));
                if !marked && !w.get(end).is_some_and(|x| matches!(*x, "project" | "repo")) {
                    continue;
                }
                let said = w[i..end].concat();
                for p in &self.projects {
                    let name = words(&dir_name(p)).concat();
                    if name == said && exact.as_ref().is_none_or(|(len, ..)| said.len() > *len) {
                        exact = Some((said.len(), p.clone(), i..end));
                    } else if said.len() >= 4 && name.starts_with(&said) {
                        if end - i > partial_span.len() {
                            partial.clear();
                            partial_span = i..end;
                        }
                        if partial_span == (i..end) {
                            partial.push(p.clone());
                        }
                    }
                }
            }
        }
        match (exact, partial.len()) {
            (Some((_, p, span)), _) => Ok(Some((p, span))),
            (None, 0) => Ok(None),
            (None, 1) => Ok(Some((partial.remove(0), partial_span))),
            (None, _) => Err(partial.iter().map(|p| dir_name(p)).collect()),
        }
    }

    fn project_in_title(&self, title: &str) -> Option<PathBuf> {
        let title = title.to_lowercase();
        let whole = |name: &str| title.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).any(|part| part == name);
        self.projects.iter().find(|p| whole(&dir_name(p).to_lowercase())).cloned()
    }
}

/// "www.site.com - Ramayana (2026) 1080p" is "Ramayana". None for names like "A1_e6de3995".
fn title(stem: &str) -> Option<String> {
    let all = tokens(stem);
    let year = all.iter().find(|t| t.word.len() == 4 && (t.word.starts_with("19") || t.word.starts_with("20")) && t.word.parse::<u32>().is_ok());
    let name = words(stem[..year.map_or(stem.len(), |y| y.start)].rsplit(" - ").next()?);
    let readable = (1..=5).contains(&name.len()) && name.iter().all(|w| w.chars().all(char::is_alphabetic)) && name.iter().any(|w| w.len() >= 4);
    let capital = |w: &String| w[..1].to_uppercase() + &w[1..];
    (readable && name.iter().all(|w| w.is_ascii())).then(|| name.iter().map(capital).collect::<Vec<_>>().join(" "))
}

/// "to Telugu", "language to Hindi".
fn language(w: &[&str]) -> Option<Command> {
    let mut rest = w.to_vec();
    rest.retain(|x| !matches!(*x, "to" | "it" | "the" | "language" | "mode" | "typing" | "please"));
    let [name] = rest[..] else { return None };
    let p = match name {
        "english" => Profile::En,
        "hindi" => Profile::Hi,
        n if sounds_like(n, "telugu", 3) => Profile::Te,
        _ => return None,
    };
    Some(Command::Language(p))
}

fn parse_desktop(raw: &str, desktop: PathBuf) -> Option<App> {
    let entry = raw.split("\n[").find(|s| s.trim_start_matches('[').starts_with("Desktop Entry]"))?;
    let get = |key: &str| entry.lines().find_map(|l| l.strip_prefix(key)?.trim_start().strip_prefix('=')).map(str::trim);
    if get("Type") != Some("Application") || get("NoDisplay") == Some("true") || get("Hidden") == Some("true") {
        return None;
    }
    let name = get("Name")?.to_string();
    let mut all = words(&name);
    for w in words(&desktop.file_stem()?.to_string_lossy()) {
        if !matches!(w.as_str(), "org" | "com" | "net" | "io" | "kde" | "gnome") && !all.contains(&w) {
            all.push(w);
        }
    }
    Some(App { name, words: all, desktop })
}

fn find_media(dir: &Path, depth: u32, found: &mut impl FnMut(PathBuf, SystemTime)) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() && depth > 1 && !dir_name(&path).starts_with('.') {
            find_media(&path, depth - 1, found);
        } else if kind.is_file() && path.extension().is_some_and(|x| MEDIA.contains(&x.to_string_lossy().to_lowercase().as_str())) {
            let modified = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            found(path, modified);
        }
    }
}

/// Claude Code refuses a worktree in a folder it was never trusted in, and the window would close before you can read that.
const KEEP_OPEN: &str = r#""$0" "$@" || {
printf '\n%s\n' 'Claude Code could not start. If it mentions trust: type claude, accept, leave with /exit, then say the task again.'
exec "${SHELL:-sh}"; }"#;

impl Command {
    pub fn describe(&self) -> String {
        match self {
            Self::Open { name, .. } => format!("Opening {name}"),
            Self::Play { file, .. } => format!("Playing {}", dir_name(file)),
            Self::Task { project, prompt } if prompt.is_empty() => format!("Claude Code → {}", dir_name(project)),
            Self::Task { project, prompt } => format!("Claude Code → {}: {prompt}", dir_name(project)),
            Self::Write(_) => "Writing…".into(),
            Self::Language(p) => format!("Now typing in {}", p.label()),
            Self::Unclear(why) => why.clone(),
        }
    }

    pub fn run(&self) -> Result<()> {
        match self {
            Self::Open { desktop, .. } => spawn(Path::new("/"), "gio", &["launch".as_ref(), desktop.as_ref()]),
            Self::Play { file, with: Some(app) } => spawn(Path::new("/"), "gio", &["launch".as_ref(), app.as_ref(), file.as_ref()]),
            Self::Play { file, with: None } => spawn(Path::new("/"), "xdg-open", &[file.as_ref()]),
            Self::Task { project, prompt } => {
                std::fs::create_dir_all(project).with_context(|| format!("creating {}", project.display()))?;
                let terminal = ["konsole", "alacritty", "kitty", "foot", "xterm"].into_iter().find(|t| on_path(t)).context("no terminal found (konsole, alacritty, kitty, foot or xterm)")?;
                let local = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/bin/claude");
                let claude = if local.exists() { local } else { "claude".into() };
                let mut args: Vec<&std::ffi::OsStr> = vec!["-e".as_ref(), "sh".as_ref(), "-c".as_ref(), KEEP_OPEN.as_ref(), claude.as_ref()];
                if !prompt.is_empty() {
                    args.extend::<[&std::ffi::OsStr; 3]>([prompt.as_ref(), "--permission-mode".as_ref(), "auto".as_ref()]);
                    if project.join(".git").exists() {
                        args.push("--worktree".as_ref());
                    }
                }
                spawn(project, terminal, &args)
            }
            Self::Language(p) => {
                crate::send(&format!("mode {}", p.name()));
                Ok(())
            }
            Self::Write(_) | Self::Unclear(_) => bail!("nothing to run"),
        }
    }
}

fn on_path(cmd: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| d.join(cmd).is_file())
}

/// Runs in its own systemd scope, so restarting VoiceType doesn't close what it opened.
fn spawn(dir: &Path, cmd: &str, args: &[&std::ffi::OsStr]) -> Result<()> {
    let mut child = Process::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", cmd])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {cmd}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, file: &str) -> App {
        parse_desktop(&format!("[Desktop Entry]\nType=Application\nName={name}\n\n[Desktop Action x]\nName=New Window\n"), PathBuf::from(file)).unwrap()
    }

    fn catalog(home: &Path) -> Catalog {
        Catalog {
            apps: vec![app("VLC media player", "vlc.desktop"), app("Brave", "brave-browser.desktop"), app("Visual Studio Code", "code.desktop"), app("System Settings", "systemsettings.desktop"), app("Konsole", "org.kde.konsole.desktop")],
            projects: ["tele-crm", "tele-crm-indian", "fleetwatch-v2", "fleetwatch-local", "guard", "voicetype", "new-project-2"].iter().map(|p| PathBuf::from("/p").join(p)).collect(),
            root: "/p".into(),
            home: home.into(),
        }
    }

    fn parse(text: &str) -> Option<Command> {
        catalog(Path::new("/nonexistent")).parse(text, String::new)
    }

    fn task(project: &str, prompt: &str) -> Option<Command> {
        Some(Command::Task { project: Path::new("/p").join(project), prompt: prompt.into() })
    }

    #[test]
    fn opens_only_real_apps() {
        for (said, want) in [("Open VLC.", "vlc.desktop"), ("open V L C", "vlc.desktop"), ("Can you open Brave browser?", "brave-browser.desktop"), ("Launch code", "code.desktop"), ("open the settings app", "systemsettings.desktop"), ("Open console.", "org.kde.konsole.desktop")] {
            assert!(matches!(parse(said), Some(Command::Open { desktop, .. }) if desktop == Path::new(want)), "{said}");
        }
        for said in ["Open the discussion with Sam tomorrow.", "Start with the budget", "open", "Run it again", "I will open VLC later", "", "తెలుగు"] {
            assert_eq!(parse(said), None, "{said}");
        }
    }

    #[test]
    fn reads_titles_from_file_names() {
        assert_eq!(title("www.5Site.com - Ramayana (2026) 1080p Telugu - x264").as_deref(), Some("Ramayana"));
        assert_eq!(title("Garividi.Lakshmi.2026.720p").as_deref(), Some("Garividi Lakshmi"));
        for junk in ["A1_e6de3995", "4e818837-c5e9-4873", "తెలుగు పాట", ""] {
            assert_eq!(title(junk), None, "{junk}");
        }
    }

    #[test]
    fn switches_language() {
        for (said, p) in [("Switch to Telugu.", Profile::Te), ("So switch to telegu", Profile::Te), ("Twitch to Telugu.", Profile::Te), ("Switch it to English", Profile::En), ("change the language to Hindi", Profile::Hi), ("Switch to English mode", Profile::En)] {
            assert_eq!(parse(said), Some(Command::Language(p)), "{said}");
        }
        for said in ["Switch to the Hindi version of the page", "Change the English text", "switch to", "Telugu"] {
            assert_eq!(parse(said), None, "{said}");
        }
    }

    #[test]
    fn claude_tasks_find_the_project() {
        assert_eq!(parse("Open Claude Code."), task("new-project", ""));
        for said in ["Open Claude Port.", "Open Claude Code with a new project.", "open Claude Code in a blank project"] {
            assert_eq!(parse(said), task("new-project", ""), "{said}");
        }
        assert_eq!(parse("Ask Claude to fix the header in new project 2"), task("new-project-2", "fix the header in new project 2"));
        assert_eq!(parse("Open Claude Code in a new project"), task("new-project", ""));
        assert_eq!(parse("Ask Claude to build a todo app"), task("new-project", "build a todo app"));
        assert_eq!(parse("Ask Claude to add a new project page in tele crm"), task("tele-crm", "add a new project page in tele crm"));
        assert!(matches!(parse("Ask Claude to fix the login bug in telescorem"), Some(Command::Unclear(_))));
        assert_eq!(parse("Open Claude Code and fix the login error in tele crm."), task("tele-crm", "fix the login error in tele crm."));
        assert_eq!(parse("ask Claude to add tests on the tele-crm-indian project"), task("tele-crm-indian", "add tests on the tele-crm-indian project"));
        assert_eq!(parse("Open cloud code in voice type"), task("voicetype", ""));
        assert_eq!(parse("Ask Claude to fix the guard clause in tele crm"), task("tele-crm", "fix the guard clause in tele crm"));
        assert!(matches!(parse("ask Claude to fix the map in fleetwatch"), Some(Command::Unclear(s)) if s.contains("fleetwatch-v2, fleetwatch-local")));
        assert!(matches!(parse("Open Claude Code and fix this issue on this project"), Some(Command::Unclear(_))));
        let from_title = catalog(Path::new("/")).parse("Open Claude Code and fix this issue on this project", || "main.rs - tele-crm - Visual Studio Code".into());
        assert_eq!(from_title, task("tele-crm", "fix this issue on this project"));
        for said in ["Claude wrote this in tele crm", "The cloud bill in tele crm went up", "Open the cloud console"] {
            assert_eq!(parse(said), None, "{said}");
        }
    }

    #[test]
    fn plays_files_by_name() {
        let home = std::env::temp_dir().join(format!("voicetype-test-{}", std::process::id()));
        std::fs::create_dir_all(home.join("Downloads/films")).unwrap();
        std::fs::create_dir_all(home.join("Music")).unwrap();
        let movie = home.join("Downloads/films/www.site - Ramayana (2026) 1080p.mkv");
        let song = home.join("Music/Ramayana theme.mp3");
        std::fs::write(&movie, "").unwrap();
        std::fs::write(&song, "").unwrap();
        std::fs::write(home.join("Downloads/ramayana.txt"), "").unwrap();
        let c = catalog(&home);
        let p = |s: &str| c.parse(s, String::new);
        for said in ["Play Ramayana in downloads", "play Ramayana and Downloads.", "play the Ramayan movie from my downloads folder", "Play Romeana in downloads."] {
            assert_eq!(p(said), Some(Command::Play { file: movie.clone(), with: None }), "{said}");
        }
        assert_eq!(p("play Ramayana in music"), Some(Command::Play { file: song, with: None }));
        assert_eq!(p("play Ramayana in downloads with VLC"), Some(Command::Play { file: movie.clone(), with: Some("vlc.desktop".into()) }));
        let vlc = || Some(Command::Play { file: movie.clone(), with: Some("vlc.desktop".into()) });
        let c = catalog(&home);
        assert!(c.hints().contains(&"Play Ramayana".to_string()) && !c.names().iter().any(|n| n.contains("Ramayana")));
        for said in ["Play Rama in downloads folder using VLC.", "Open VLC and play Ramayan in download.", "Slay Ramayana in downloads in VLC", "Play Rama and downloads folder using the LC.", "Open wheels and play Ramayan in download.", "Play Ramayana in downloads in NBLC"] {
            assert_eq!(p(said), vlc(), "{said}");
        }
        assert_eq!(p("Play Ramayana in downloads using something"), Some(Command::Play { file: movie.clone(), with: None }));
        assert_eq!(p("play Mahabharata"), None);
        assert_eq!(p("play it safe"), None);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn writing_needs_a_kind_of_text() {
        assert_eq!(parse("Please write an email to Priya saying the invoice was wrong"), Some(Command::Write("write an email to Priya saying the invoice was wrong".into())));
        assert!(matches!(parse("Reply that Friday works"), Some(Command::Write(_))));
        assert_eq!(parse("Write the tests first"), None);
        assert_eq!(parse("Reply speed matters"), None);
    }

    #[test]
    fn hidden_desktop_files_are_skipped() {
        assert!(parse_desktop("[Desktop Entry]\nType=Application\nName=VLC\nNoDisplay=true\n", "x.desktop".into()).is_none());
    }
}
