//! Decides when Gemma sits in GPU memory. It loads at login and when you unlock the screen,
//! so the ~5 s load is done before you dictate; it unloads when the screen locks or the
//! laptop sleeps, and when another app needs the GPU memory, so Ollama never pushes the
//! model onto the CPU where every clip takes seconds. Pressing the shortcut still loads it
//! as a backstop, and Ollama drops it after `gemma::KEEP_ALIVE` without dictation.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::gemma;

const TICK: Duration = Duration::from_secs(5);
// With Gemma loaded, less free memory than this means another app is filling the GPU.
const SQUEEZED_MIB: u32 = 400;
// Gemma needs about 2.8 GB; reload only when it fits with a margin. The gap between the two
// thresholds is larger than the model, so unloading never triggers an immediate reload.
const ROOM_MIB: u32 = 3500;
// Never take the model away from someone who is in the middle of dictating.
const RECENT_USE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Unloaded {
    No,
    Locked,
    Squeezed,
}

pub fn free_gpu_mib() -> Option<u32> {
    let out = Command::new("nvidia-smi").args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()
}

/// Runs for the life of the daemon. `dictating` reports whether a clip is being recorded
/// or transcribed right now.
pub fn spawn(dictating: impl Fn() -> bool + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || watch_lock(tx));
    std::thread::spawn(move || {
        let mut locked = false;
        let mut state = Unloaded::No;
        let mut last_use = Instant::now();
        loop {
            match rx.recv_timeout(TICK) {
                Ok(now_locked) => {
                    locked = now_locked;
                    state = on_lock_change(locked, state, &dictating);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                // No lock signals on this desktop: keep handling GPU memory.
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(TICK),
            }
            if dictating() {
                last_use = Instant::now();
                continue;
            }
            if locked {
                continue;
            }
            let Some(free) = free_gpu_mib() else { continue };
            state = match decide(state, free, last_use.elapsed() >= RECENT_USE, gemma::is_loaded) {
                Action::Load => {
                    eprintln!("GPU memory is free again ({free} MiB), loading Gemma");
                    gemma::warm();
                    Unloaded::No
                }
                Action::Unload => {
                    eprintln!("another app needs GPU memory ({free} MiB free), unloading Gemma");
                    gemma::unload();
                    Unloaded::Squeezed
                }
                Action::Nothing => state,
            };
        }
    });
}

fn on_lock_change(locked: bool, state: Unloaded, dictating: &impl Fn() -> bool) -> Unloaded {
    if locked {
        if dictating() {
            return state;
        }
        eprintln!("screen locked, unloading Gemma");
        gemma::unload();
        return Unloaded::Locked;
    }
    if free_gpu_mib().is_none_or(|free| free >= ROOM_MIB) || gemma::is_loaded() {
        eprintln!("screen unlocked, loading Gemma");
        gemma::warm();
        Unloaded::No
    } else {
        eprintln!("screen unlocked, but the GPU is busy; Gemma loads when you dictate");
        Unloaded::Squeezed
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Action {
    Load,
    Unload,
    Nothing,
}

fn decide(state: Unloaded, free_mib: u32, idle: bool, is_loaded: impl Fn() -> bool) -> Action {
    match state {
        Unloaded::Squeezed if free_mib >= ROOM_MIB => Action::Load,
        Unloaded::No if free_mib < SQUEEZED_MIB && idle && is_loaded() => Action::Unload,
        _ => Action::Nothing,
    }
}

/// Sends true when the screen locks and false when it unlocks. KDE, GNOME and most other
/// desktops announce this on the session bus; KDE also locks before the laptop sleeps.
fn watch_lock(tx: mpsc::Sender<bool>) {
    loop {
        let child = Command::new("gdbus")
            .args(["monitor", "--session", "--dest", "org.freedesktop.ScreenSaver"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            eprintln!("gdbus not found; Gemma won't unload when the screen locks");
            return;
        };
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(locked) = parse_lock(&line) {
                    if tx.send(locked).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = child.wait();
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn parse_lock(line: &str) -> Option<bool> {
    let args = line.split_once("ScreenSaver.ActiveChanged")?.1;
    if args.contains("true") {
        Some(true)
    } else if args.contains("false") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_signals_are_read_from_gdbus_output() {
        assert_eq!(parse_lock("/ScreenSaver: org.freedesktop.ScreenSaver.ActiveChanged (true,)"), Some(true));
        assert_eq!(parse_lock("/org/freedesktop/ScreenSaver: org.freedesktop.ScreenSaver.ActiveChanged (false,)"), Some(false));
        assert_eq!(parse_lock("/ScreenSaver: org.freedesktop.ScreenSaver.AboutToLock ()"), None);
        assert_eq!(parse_lock("The name org.freedesktop.ScreenSaver is owned by :1.42"), None);
    }

    #[test]
    fn gemma_makes_way_for_other_apps_and_comes_back() {
        let loaded = || true;
        assert_eq!(decide(Unloaded::No, 200, true, loaded), Action::Unload);
        // Not while the speaker might dictate again any second.
        assert_eq!(decide(Unloaded::No, 200, false, loaded), Action::Nothing);
        // Not when Gemma isn't what holds the memory.
        assert_eq!(decide(Unloaded::No, 200, true, || false), Action::Nothing);
        assert_eq!(decide(Unloaded::No, 3000, true, loaded), Action::Nothing);
        // After unloading, 2.8 GB comes back; that alone must not reload it.
        assert_eq!(decide(Unloaded::Squeezed, 200 + 2800, true, loaded), Action::Nothing);
        assert_eq!(decide(Unloaded::Squeezed, ROOM_MIB, true, loaded), Action::Load);
        // A locked screen is handled by the lock signal, not by memory.
        assert_eq!(decide(Unloaded::Locked, 6000, true, loaded), Action::Nothing);
    }
}
