//! Finds a newer release on GitHub and installs it over the running copy.
//!
//! Every release file comes with a minisign signature made in CI. The signed comment
//! names the version and the file, so an old signed build cannot be passed off as a
//! new release.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, bail};
use eframe::egui;
use semver::Version;
use serde::Deserialize;
use tokio::{runtime::Handle, sync::Notify};

const LATEST: &str = "https://api.github.com/repos/bmikuska46/rust-torrent/releases/latest";
const PUBLIC_KEY: &str = include_str!("../../assets/update-key.pub");
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[cfg(target_os = "macos")]
const ASSET: &str = "rusTorrent-macos-arm64.dmg";
#[cfg(windows)]
const ASSET: &str = "rusTorrent-windows-x64.exe";
#[cfg(not(any(target_os = "macos", windows)))]
const ASSET: &str = "rusTorrent-linux-amd64.deb";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    /// The release page on GitHub, with the release notes.
    pub page: String,
    asset: String,
    signature: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing newer is known, the check is off, or it failed. A failed check stays quiet.
    Current,
    Available(Release),
    Installing(Release),
    Failed(Release, String),
    /// The new version is in place and the app should restart into it.
    Installed,
}

/// How this copy was installed, which decides how it gets replaced.
#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    /// An app bundle, replaced as a whole from the release disk image.
    MacApp(PathBuf),
    /// rusTorrent.exe, renamed aside while it runs and replaced by the new one.
    WindowsExe(PathBuf),
    /// The .deb package, upgraded through apt with the desktop's password prompt.
    Deb,
    /// A build from source or a copy this code cannot safely replace. The user only gets
    /// a link to the release.
    Manual,
}

impl Install {
    pub fn detect() -> Install {
        std::env::current_exe().map_or(Install::Manual, |exe| Install::of(&exe))
    }

    fn of(exe: &Path) -> Install {
        if cfg!(target_os = "macos") {
            // The release ships only an Apple Silicon app, which an Intel Mac cannot run.
            if !cfg!(target_arch = "aarch64") {
                return Install::Manual;
            }
            let bundle = exe.ancestors().nth(3);
            let in_bundle = exe.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
                && bundle.is_some_and(|b| b.extension().is_some_and(|e| e == "app"));
            // A quarantined app runs from a read-only copy until the user moves it.
            let translocated = exe.components().any(|c| c.as_os_str() == "AppTranslocation");
            match bundle {
                Some(bundle) if in_bundle && !translocated => Install::MacApp(bundle.to_owned()),
                _ => Install::Manual,
            }
        } else if cfg!(windows) {
            // rt.exe is a console build from source; the release ships only rusTorrent.exe.
            if exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("rusTorrent.exe")) {
                Install::WindowsExe(exe.to_owned())
            } else {
                Install::Manual
            }
        } else if exe == Path::new("/usr/bin/rt") {
            Install::Deb
        } else {
            Install::Manual
        }
    }

    /// The command that starts the installed copy again.
    fn relaunch(&self) -> Option<Command> {
        match self {
            Install::MacApp(bundle) => {
                let mut cmd = Command::new("open");
                cmd.arg("-n").arg(bundle);
                Some(cmd)
            }
            Install::WindowsExe(exe) => Some(Command::new(exe)),
            Install::Deb => Some(Command::new("/usr/bin/rt")),
            Install::Manual => None,
        }
    }
}

#[derive(Clone)]
pub struct Updater(Arc<Inner>);

struct Inner {
    rt: Handle,
    install: Install,
    shared: Mutex<Shared>,
    wake: Notify,
    ctx: OnceLock<egui::Context>,
}

struct Shared {
    state: State,
    enabled: bool,
    /// The version the user chose Later for, which is not offered again this session.
    dismissed: Option<Version>,
}

impl Updater {
    pub fn new(rt: Handle, enabled: bool) -> Updater {
        let install = Install::detect();
        if let Install::WindowsExe(exe) = &install {
            let _ = std::fs::remove_file(aside(exe));
        }
        Updater(Arc::new(Inner {
            rt,
            install,
            shared: Mutex::new(Shared { state: State::Current, enabled, dismissed: None }),
            wake: Notify::new(),
            ctx: OnceLock::new(),
        }))
    }

    /// Starts checking, now and then every [`CHECK_EVERY`] while checking is on.
    pub fn start(&self, ctx: egui::Context) {
        let _ = self.0.ctx.set(ctx);
        let this = self.clone();
        self.0.rt.spawn(async move {
            loop {
                if this.0.shared.lock().unwrap().enabled {
                    match latest().await {
                        Ok(release) => this.offer(release),
                        Err(e) => eprintln!("checking for updates: {e:#}"),
                    }
                }
                let _ = tokio::time::timeout(CHECK_EVERY, this.0.wake.notified()).await;
            }
        });
    }

    pub fn state(&self) -> State {
        self.0.shared.lock().unwrap().state.clone()
    }

    /// Whether the Update button can install in place, rather than only link to the release.
    pub fn can_install(&self) -> bool {
        self.0.install != Install::Manual
    }

    pub fn set_enabled(&self, on: bool) {
        let mut shared = self.0.shared.lock().unwrap();
        if shared.enabled == on {
            return;
        }
        shared.enabled = on;
        if on {
            self.0.wake.notify_one();
        } else if matches!(shared.state, State::Available(_) | State::Failed(..)) {
            shared.state = State::Current;
        }
    }

    pub fn dismiss(&self) {
        let mut shared = self.0.shared.lock().unwrap();
        if let State::Available(r) | State::Failed(r, _) = &shared.state {
            shared.dismissed = Some(r.version.clone());
            shared.state = State::Current;
        }
    }

    pub fn install(&self) {
        let release = {
            let mut shared = self.0.shared.lock().unwrap();
            let (State::Available(r) | State::Failed(r, _)) = &shared.state else { return };
            let r = r.clone();
            shared.state = State::Installing(r.clone());
            r
        };
        let this = self.clone();
        self.0.rt.spawn(async move {
            let install = this.0.install.clone();
            let result = match download(&release).await {
                Ok(file) => tokio::task::spawn_blocking(move || {
                    let applied = apply(&install, &file);
                    if let Some(dir) = file.parent() {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                    applied
                })
                .await
                    .unwrap_or_else(|e| Err(e.into())),
                Err(e) => Err(e),
            };
            this.set(match result {
                Ok(()) => State::Installed,
                Err(e) => State::Failed(release, format!("{e:#}")),
            });
        });
    }

    /// After the window has closed: starts the new version if one was installed.
    pub fn relaunch_if_installed(&self) {
        if self.state() != State::Installed {
            return;
        }
        if let Some(mut cmd) = self.0.install.relaunch()
            && let Err(e) = cmd.spawn()
        {
            eprintln!("starting the new version: {e}");
        }
    }

    fn offer(&self, release: Release) {
        let mut shared = self.0.shared.lock().unwrap();
        let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("the package version is semver");
        // A newer release replaces a failed one, since it may be the fix for that failure.
        let replaceable = match &shared.state {
            State::Current | State::Available(_) => true,
            State::Failed(failed, _) => release.version > failed.version,
            State::Installing(_) | State::Installed => false,
        };
        let wanted = shared.enabled
            && release.version.pre.is_empty()
            && release.version > current
            && shared.dismissed.as_ref() != Some(&release.version)
            && replaceable;
        if wanted {
            shared.state = State::Available(release);
            drop(shared);
            self.repaint();
        }
    }

    fn set(&self, state: State) {
        self.0.shared.lock().unwrap().state = state;
        self.repaint();
    }

    fn repaint(&self) {
        if let Some(ctx) = self.0.ctx.get() {
            ctx.request_repaint();
        }
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("rusTorrent/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .expect("the HTTP client settings are valid")
}

async fn get(url: &str, timeout: Duration) -> anyhow::Result<Vec<u8>> {
    let response = client().get(url).timeout(timeout).send().await?.error_for_status()?;
    Ok(response.bytes().await?.to_vec())
}

async fn latest() -> anyhow::Result<Release> {
    // For testing against a local copy of the releases API.
    let url = std::env::var("RUSTORRENT_UPDATE_URL").unwrap_or_else(|_| LATEST.to_owned());
    parse_release(&get(&url, Duration::from_secs(30)).await?, ASSET)
}

fn parse_release(json: &[u8], asset_name: &str) -> anyhow::Result<Release> {
    #[derive(Deserialize)]
    struct GhRelease {
        tag_name: String,
        html_url: String,
        assets: Vec<GhAsset>,
    }
    #[derive(Deserialize)]
    struct GhAsset {
        name: String,
        browser_download_url: String,
    }

    let release: GhRelease = serde_json::from_slice(json).context("reading the release")?;
    let tag = &release.tag_name;
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .with_context(|| format!("release tag {tag} is not a version"))?;
    let url = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
            .with_context(|| format!("release {tag} has no {name}"))
    };
    Ok(Release {
        asset: url(asset_name)?,
        signature: url(&format!("{asset_name}.minisig"))?,
        version,
        page: release.html_url,
    })
}

/// What a release file's signature must say, so a signature made for another file or
/// version does not pass.
fn signed_comment(version: &Version, asset_name: &str) -> String {
    format!("rusTorrent {version} {asset_name}")
}

fn verify(data: &[u8], signature: &str, version: &Version, asset_name: &str) -> anyhow::Result<()> {
    let key = minisign_verify::PublicKey::decode(PUBLIC_KEY).expect("the bundled update key is valid");
    let signature = minisign_verify::Signature::decode(signature).context("reading the signature")?;
    key.verify(data, &signature, false).context("the update's signature does not match")?;
    let expected = signed_comment(version, asset_name);
    if signature.trusted_comment() != expected {
        bail!("the update is signed as \"{}\", not \"{expected}\"", signature.trusted_comment());
    }
    Ok(())
}

/// Downloads and verifies the release file into a fresh folder, and returns its path.
async fn download(release: &Release) -> anyhow::Result<PathBuf> {
    let (data, signature) = tokio::try_join!(
        get(&release.asset, Duration::from_secs(15 * 60)),
        get(&release.signature, Duration::from_secs(30)),
    )
    .context("downloading the update")?;
    let signature = String::from_utf8(signature).context("reading the signature")?;
    verify(&data, &signature, &release.version, ASSET)?;

    // On Linux the temp folder is shared with other users, and the file is installed as
    // root. A new private folder keeps anyone else from swapping it after the check.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dir = std::env::temp_dir().join(format!("rusTorrent-update-{}-{nanos}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = dir.join(ASSET);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| f.write_all(&data))
        .with_context(|| format!("writing {}", file.display()))?;
    Ok(file)
}

fn apply(install: &Install, file: &Path) -> anyhow::Result<()> {
    match install {
        Install::MacApp(bundle) => apply_dmg(file, bundle),
        Install::WindowsExe(exe) => {
            // A rename cannot cross drives, so the new exe goes next to the old one first.
            let staged = sibling(exe, "new");
            std::fs::copy(file, &staged).with_context(|| format!("writing {}", staged.display()))?;
            let swapped = swap(&staged, exe);
            remove(&staged);
            swapped
        }
        Install::Deb => apply_deb(file),
        Install::Manual => bail!("this copy of rusTorrent cannot update itself"),
    }
}

fn apply_dmg(dmg: &Path, bundle: &Path) -> anyhow::Result<()> {
    let mount = dmg.with_extension("mount");
    run(Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
        .arg(&mount)
        .arg(dmg))?;
    let staged = sibling(bundle, "update");
    let _ = std::fs::remove_dir_all(&staged);
    let copied = run(Command::new("ditto").arg(mount.join("rusTorrent.app")).arg(&staged));
    let _ = run(Command::new("hdiutil").args(["detach", "-force"]).arg(&mount));
    copied?;
    let swapped = swap(&staged, bundle);
    let _ = std::fs::remove_dir_all(&staged);
    swapped
}

fn apply_deb(deb: &Path) -> anyhow::Result<()> {
    // pkexec shows the desktop's password prompt and runs apt as root.
    run(Command::new("pkexec").args(["apt-get", "install", "-y"]).arg(deb))
        .context("installing the package was cancelled or failed")
}

/// Puts `new` where `installed` is. `installed` may be a running program or the bundle
/// it runs from: both stay usable after a rename, and the old copy is deleted when it is
/// no longer in use. If the second rename fails, the old copy goes back.
fn swap(new: &Path, installed: &Path) -> anyhow::Result<()> {
    let old = aside(installed);
    remove(&old);
    std::fs::rename(installed, &old).with_context(|| format!("moving {} aside", installed.display()))?;
    if let Err(e) = std::fs::rename(new, installed) {
        let _ = std::fs::rename(&old, installed);
        return Err(e).with_context(|| format!("replacing {}", installed.display()));
    }
    // A running Windows exe cannot be deleted; the next launch removes it instead.
    remove(&old);
    Ok(())
}

fn remove(path: &Path) {
    let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
}

/// Where the old copy goes during [`swap`]: hidden next to it, on the same volume.
fn aside(installed: &Path) -> PathBuf {
    sibling(installed, "old")
}

fn sibling(path: &Path, tag: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{tag}"))
}

fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().with_context(|| format!("running {program}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("{program} failed: {}", stderr.trim());
    }
    Ok(())
}

/// Opens a web page in the default browser.
pub fn open_page(url: &str) {
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(url).spawn();
    #[cfg(windows)]
    let result = Command::new("explorer").arg(url).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    let result = Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = result {
        eprintln!("opening {url}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_json(tag: &str, names: &[&str]) -> Vec<u8> {
        let assets: Vec<_> = names
            .iter()
            .map(|n| serde_json::json!({ "name": n, "browser_download_url": format!("https://dl/{n}") }))
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag,
            "html_url": "https://github.com/x/y/releases/tag/v1",
            "assets": assets,
        }))
        .unwrap()
    }

    #[test]
    fn picks_this_platforms_file_and_signature() {
        let json = release_json("v1.2.3", &["a.dmg", "a.dmg.minisig", "b.exe", "b.exe.minisig"]);
        let release = parse_release(&json, "b.exe").unwrap();
        assert_eq!(release.version, Version::new(1, 2, 3));
        assert_eq!(release.asset, "https://dl/b.exe");
        assert_eq!(release.signature, "https://dl/b.exe.minisig");
    }

    #[test]
    fn a_release_without_a_signature_is_not_offered() {
        let err = parse_release(&release_json("v1.2.3", &["b.exe"]), "b.exe").unwrap_err();
        assert_eq!(err.to_string(), "release v1.2.3 has no b.exe.minisig");
    }

    // Made with the release key: `minisign -S -t "rusTorrent 9.9.9 update-test.bin" -m update-test.bin`
    // on a file holding "rusTorrent update test\n".
    const DATA: &[u8] = b"rusTorrent update test\n";
    const SIGNATURE: &str = include_str!("../../tests/update-test.bin.minisig");

    #[test]
    fn accepts_a_signed_file() {
        verify(DATA, SIGNATURE, &Version::new(9, 9, 9), "update-test.bin").unwrap();
    }

    #[test]
    fn rejects_a_changed_file() {
        let err = verify(b"rusTorrent update test!\n", SIGNATURE, &Version::new(9, 9, 9), "update-test.bin");
        assert_eq!(err.unwrap_err().to_string(), "the update's signature does not match");
    }

    #[test]
    fn rejects_a_signature_made_for_another_version() {
        let err = verify(DATA, SIGNATURE, &Version::new(10, 0, 0), "update-test.bin").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the update is signed as \"rusTorrent 9.9.9 update-test.bin\", not \"rusTorrent 10.0.0 update-test.bin\""
        );
    }

    #[test]
    fn swap_replaces_a_bundle_and_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("rt-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let installed = dir.join("rusTorrent.app");
        let new = dir.join("staged.app");
        std::fs::create_dir_all(installed.join("Contents")).unwrap();
        std::fs::write(installed.join("Contents/v"), "old").unwrap();
        std::fs::create_dir_all(new.join("Contents")).unwrap();
        std::fs::write(new.join("Contents/v"), "new").unwrap();
        // Left over from an update that crashed halfway.
        std::fs::create_dir_all(aside(&installed)).unwrap();

        swap(&new, &installed).unwrap();

        assert_eq!(std::fs::read_to_string(installed.join("Contents/v")).unwrap(), "new");
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["rusTorrent.app"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn swap_keeps_the_old_copy_when_the_new_one_is_missing() {
        let dir = std::env::temp_dir().join(format!("rt-swap-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let installed = dir.join("rusTorrent.exe");
        std::fs::write(&installed, "old").unwrap();

        assert!(swap(&dir.join("gone.exe"), &installed).is_err());

        assert_eq!(std::fs::read_to_string(&installed).unwrap(), "old");
        assert!(!aside(&installed).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_installed_copies_update_in_place() {
        if cfg!(target_os = "macos") {
            let exe = Path::new("/Applications/rusTorrent.app/Contents/MacOS/rt");
            let expected = if cfg!(target_arch = "aarch64") {
                Install::MacApp("/Applications/rusTorrent.app".into())
            } else {
                Install::Manual
            };
            assert_eq!(Install::of(exe), expected);
            let translocated =
                Path::new("/private/var/folders/x/AppTranslocation/ABC/d/rusTorrent.app/Contents/MacOS/rt");
            assert_eq!(Install::of(translocated), Install::Manual);
            assert_eq!(Install::of(Path::new("/Users/me/rust-torrent/target/release/rt")), Install::Manual);
        } else if cfg!(windows) {
            let exe = Path::new(r"C:\Apps\rusTorrent.exe");
            assert_eq!(Install::of(exe), Install::WindowsExe(exe.into()));
            assert_eq!(Install::of(Path::new(r"C:\src\target\release\rt.exe")), Install::Manual);
        } else {
            assert_eq!(Install::of(Path::new("/usr/bin/rt")), Install::Deb);
            assert_eq!(Install::of(Path::new("/home/me/target/release/rt")), Install::Manual);
        }
    }
    #[test]
    fn offers_only_newer_stable_releases_and_replaces_a_failed_one() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let updater = Updater::new(rt.handle().clone(), true);
        let release = |v: &str| Release {
            version: Version::parse(v).unwrap(),
            page: String::new(),
            asset: String::new(),
            signature: String::new(),
        };
        let version = |updater: &Updater| match updater.state() {
            State::Available(r) | State::Failed(r, _) => Some(r.version.to_string()),
            _ => None,
        };

        updater.offer(release(env!("CARGO_PKG_VERSION")));
        assert_eq!(updater.state(), State::Current, "the running version is not an update");
        updater.offer(release("99.0.0-rc.1"));
        assert_eq!(updater.state(), State::Current, "pre-releases are not offered");

        updater.offer(release("99.0.0"));
        assert_eq!(version(&updater).as_deref(), Some("99.0.0"));
        updater.set(State::Failed(release("99.0.0"), "broken".into()));
        updater.offer(release("99.0.0"));
        assert!(matches!(updater.state(), State::Failed(..)), "the same release keeps its error");
        updater.offer(release("99.0.1"));
        assert_eq!(updater.state(), State::Available(release("99.0.1")), "a newer release replaces a failed one");

        updater.dismiss();
        updater.offer(release("99.0.1"));
        assert_eq!(updater.state(), State::Current, "a dismissed release stays hidden");

        updater.offer(release("99.0.2"));
        updater.set_enabled(false);
        assert_eq!(updater.state(), State::Current, "turning checks off hides the bar");
        updater.offer(release("99.0.3"));
        assert_eq!(updater.state(), State::Current, "nothing is offered while checks are off");
    }
}
