//! Opening rusTorrent at login. The login entry itself is the setting, so there is no
//! copy in settings.json that could disagree with it.

#[cfg(windows)]
pub use windows::{enabled, set};

#[cfg(not(windows))]
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
use anyhow::Context;

#[cfg(not(windows))]
pub fn enabled() -> bool {
    entry().is_some_and(|path| path.exists())
}

#[cfg(not(windows))]
pub fn set(on: bool) -> anyhow::Result<()> {
    let path = entry().context("cannot find the home folder")?;
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe().context("cannot find the rusTorrent program")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(&path, contents(&exe)).with_context(|| format!("writing {}", path.display()))
}

#[cfg(target_os = "macos")]
fn entry() -> Option<PathBuf> {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join("Library/LaunchAgents/local.rust-torrent.rusTorrent.plist"))
}

#[cfg(target_os = "macos")]
fn contents(exe: &Path) -> String {
    // Opening the bundle, not the binary inside it, makes it an ordinary app launch that
    // launchd does not keep as its child.
    let args = match exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) {
        Some(app) => vec!["/usr/bin/open".to_owned(), app.display().to_string()],
        None => vec![exe.display().to_string()],
    };
    let args: String = args.iter().map(|a| format!("        <string>{}</string>\n", xml_escape(a))).collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>local.rust-torrent.rusTorrent</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>RunAtLoad</key><true/>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#
    )
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn entry() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.config_dir().join("autostart/rustorrent.desktop"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn contents(exe: &Path) -> String {
    let quoted: String = exe
        .display()
        .to_string()
        .chars()
        // The desktop entry spec unescapes strings before it unquotes arguments, so a
        // literal backslash takes four.
        .flat_map(|c| match c {
            '\\' => vec!['\\'; 4],
            '"' | '`' | '$' => vec!['\\', c],
            '%' => vec!['%', '%'],
            c => vec![c],
        })
        .collect();
    format!(
        "[Desktop Entry]\nType=Application\nName=rusTorrent\nExec=\"{quoted}\"\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Windows starts the programs listed under the per-user Run key at login.
#[cfg(windows)]
mod windows {
    use anyhow::Context;
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "rusTorrent";

    pub fn enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_value::<String, _>(VALUE))
            .is_ok()
    }

    pub fn set(on: bool) -> anyhow::Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY).context("opening the Run registry key")?;
        if !on {
            return match key.delete_value(VALUE) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("removing the Run registry value"),
                _ => Ok(()),
            };
        }
        let mut exe = std::env::current_exe().context("cannot find the rusTorrent program")?;
        // rt.exe would open a console window at every login, so prefer the GUI build next to it.
        let app = exe.with_file_name("rusTorrent.exe");
        if app.exists() {
            exe = app;
        }
        key.set_value(VALUE, &format!("\"{}\"", exe.display())).context("writing the Run registry value")
    }
}
