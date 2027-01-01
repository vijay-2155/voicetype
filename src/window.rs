//! The focused window, as "app: title". Empty when the desktop doesn't say.
use std::process::Command;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use zbus::blocking::{Connection, connection};

pub fn active() -> String {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return hyprland().unwrap_or_default();
    }
    kde().unwrap_or_default()
}

fn hyprland() -> Option<String> {
    let out = Command::new("hyprctl").args(["activewindow", "-j"]).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(format!("{}: {}", v["class"].as_str()?, v["title"].as_str()?))
}

struct Listener(Sender<String>);

#[zbus::interface(name = "io.github.voicetype.Window")]
impl Listener {
    fn active(&self, app: String, title: String) {
        let _ = self.0.send(format!("{app}: {title}"));
    }
}

/// KWin has no call for this, so a one-line script inside KWin sends it back to us.
fn kde() -> zbus::Result<String> {
    let (tx, rx) = channel();
    let conn: Connection = connection::Builder::session()?.serve_at("/voicetype", Listener(tx))?.build()?;
    let me = conn.unique_name().map(|n| n.to_string()).unwrap_or_default();
    let name = format!("voicetype-{}", me.trim_start_matches(':'));
    let file = crate::runtime_dir().join(format!("{name}.js"));
    std::fs::write(&file, format!("const w = workspace.activeWindow; callDBus(\"{me}\", \"/voicetype\", \"io.github.voicetype.Window\", \"Active\", w ? String(w.resourceClass) : \"\", w ? String(w.caption) : \"\");"))?;
    let kwin = |path: &str, iface: &str, method: &str, args: &[&str]| match args {
        [] => conn.call_method(Some("org.kde.KWin"), path, Some(iface), method, &()),
        [a] => conn.call_method(Some("org.kde.KWin"), path, Some(iface), method, &(*a,)),
        [a, b, ..] => conn.call_method(Some("org.kde.KWin"), path, Some(iface), method, &(*a, *b)),
    };
    let result = (|| {
        let id: i32 = kwin("/Scripting", "org.kde.kwin.Scripting", "loadScript", &[&file.to_string_lossy(), &name])?.body().deserialize()?;
        kwin(&format!("/Scripting/Script{id}"), "org.kde.kwin.Script", "run", &[])?;
        Ok(rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default())
    })();
    let _ = kwin("/Scripting", "org.kde.kwin.Scripting", "unloadScript", &[&name]);
    let _ = std::fs::remove_file(&file);
    result
}
