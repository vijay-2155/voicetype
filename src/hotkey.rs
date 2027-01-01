//! Hold Ctrl to talk. Desktops don't offer a lone modifier as a shortcut, so this reads the keyboards directly.
use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HOLD: Duration = Duration::from_millis(300);
const CTRL: [u16; 2] = [29, 97];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Input {
    Press(u16),
    Release(u16),
    Scroll,
}

#[derive(Debug, PartialEq)]
enum State {
    Idle,
    Down(u16, Instant),
    Talking(u16),
    /// Ctrl is part of a normal shortcut: ignore it until it is released.
    Shortcut(u16),
}

impl State {
    /// Returns the daemon command to run, if any.
    fn input(&mut self, e: Input, now: Instant) -> Option<&'static str> {
        match (&*self, e) {
            (State::Idle, Input::Press(k)) if CTRL.contains(&k) => {
                *self = State::Down(k, now);
                Some("press")
            }
            (State::Down(c, _), Input::Release(k)) if *c == k => {
                *self = State::Idle;
                Some("unpress")
            }
            (State::Talking(c), Input::Release(k)) if *c == k => {
                *self = State::Idle;
                Some("stop")
            }
            (State::Shortcut(c), Input::Release(k)) if *c == k => {
                *self = State::Idle;
                None
            }
            (State::Down(c, _), Input::Press(_) | Input::Scroll) => {
                *self = State::Shortcut(*c);
                Some("unpress")
            }
            (State::Talking(c), Input::Press(_) | Input::Scroll) => {
                *self = State::Shortcut(*c);
                Some("cancel")
            }
            _ => None,
        }
    }

    fn held(&mut self, now: Instant) -> Option<&'static str> {
        match *self {
            State::Down(c, since) if now.duration_since(since) >= HOLD => {
                *self = State::Talking(c);
                Some("hold")
            }
            _ => None,
        }
    }
}

// shortcut: the 24-byte struct input_event of 64-bit Linux, use the evdev crate if 32-bit machines matter
fn parse(ev: &[u8; 24]) -> Option<Input> {
    let kind = u16::from_ne_bytes([ev[16], ev[17]]);
    let code = u16::from_ne_bytes([ev[18], ev[19]]);
    let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
    // Keys and mouse buttons. A finger resting on a touchpad (codes from 0x140) must not count.
    let button = code < 0x100 || (0x110..0x118).contains(&code);
    match (kind, value) {
        (1, 1) if button => Some(Input::Press(code)),
        (1, 0) if button => Some(Input::Release(code)),
        (2, _) if matches!(code, 6 | 8) => Some(Input::Scroll),
        _ => None,
    }
}

fn watch_devices(tx: Sender<Input>) {
    let open: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    let mut warned = false;
    loop {
        let mut keyboards = 0;
        for path in std::fs::read_dir("/dev/input").into_iter().flatten().flatten().map(|e| e.path()) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()).filter(|n| n.starts_with("event")) else { continue };
            let label = std::fs::read_to_string(format!("/sys/class/input/{name}/device/name")).unwrap_or_default();
            if label.contains("ydotool") {
                continue;
            }
            if open.lock().unwrap().contains(&path) {
                keyboards += 1;
                continue;
            }
            let Ok(mut file) = std::fs::File::open(&path) else { continue };
            keyboards += 1;
            open.lock().unwrap().insert(path.clone());
            let (tx, open) = (tx.clone(), open.clone());
            std::thread::spawn(move || {
                let mut ev = [0u8; 24];
                while file.read_exact(&mut ev).is_ok() {
                    if let Some(e) = parse(&ev) {
                        if tx.send(e).is_err() {
                            break;
                        }
                    }
                }
                open.lock().unwrap().remove(&path);
                // An unplugged keyboard never reports its keys as released.
                for ctrl in CTRL {
                    let _ = tx.send(Input::Release(ctrl));
                }
            });
        }
        if keyboards == 0 && !warned {
            warned = true;
            eprintln!("hold-Ctrl is off: no permission to read the keyboard (run ./install.sh for the fix). `voicetype toggle` still works");
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

pub fn run(command: impl Fn(&str)) {
    let (tx, rx) = channel();
    std::thread::spawn(move || watch_devices(tx));
    let mut state = State::Idle;
    loop {
        let wait = match state {
            State::Down(_, since) => HOLD.saturating_sub(since.elapsed()),
            _ => Duration::from_secs(3600),
        };
        let cmd = match rx.recv_timeout(wait) {
            Ok(e) => state.input(e, Instant::now()),
            Err(RecvTimeoutError::Timeout) => state.held(Instant::now()),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(c) = cmd {
            command(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_talks_and_shortcuts_do_not() {
        let t = Instant::now();
        let later = t + HOLD;
        let mut s = State::Idle;
        assert_eq!(s.input(Input::Press(29), t), Some("press"));
        assert_eq!(s.held(t), None);
        assert_eq!(s.held(later), Some("hold"));
        assert_eq!(s.input(Input::Release(29), later), Some("stop"));

        // Ctrl+C, pressed quickly and after a long hold.
        s.input(Input::Press(29), t);
        assert_eq!(s.input(Input::Press(46), t), Some("unpress"));
        assert_eq!(s.held(later), None);
        assert_eq!(s.input(Input::Release(46), later), None);
        assert_eq!(s.input(Input::Release(29), later), None);
        assert_eq!(s, State::Idle);
        s.input(Input::Press(97), t);
        s.held(later);
        assert_eq!(s.input(Input::Scroll, later), Some("cancel"));
        assert_eq!(s.input(Input::Release(97), later), None);

        // A quick tap.
        s.input(Input::Press(29), t);
        assert_eq!(s.input(Input::Release(29), t), Some("unpress"));

        // Typing without Ctrl does nothing.
        assert_eq!(s.input(Input::Press(30), t), None);
        assert_eq!(s, State::Idle);
    }

    #[test]
    fn ignores_key_repeat_and_touchpad_contact() {
        let ev = |kind: u16, code: u16, value: i32| {
            let mut b = [0u8; 24];
            b[16..18].copy_from_slice(&kind.to_ne_bytes());
            b[18..20].copy_from_slice(&code.to_ne_bytes());
            b[20..24].copy_from_slice(&value.to_ne_bytes());
            parse(&b)
        };
        assert_eq!(ev(1, 29, 1), Some(Input::Press(29)));
        assert_eq!(ev(1, 29, 2), None);
        assert_eq!(ev(1, 0x14a, 1), None);
        assert_eq!(ev(1, 0x110, 1), Some(Input::Press(0x110)));
        assert_eq!(ev(2, 8, -1), Some(Input::Scroll));
        assert_eq!(ev(2, 0, 5), None);
    }
}
