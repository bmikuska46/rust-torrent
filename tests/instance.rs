use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use rust_torrent::{
    engine::absolute_source,
    instance::{HandOver, Instance, hand_over},
};

const PATIENCE: Duration = Duration::from_secs(20);
const MAGNET: &str = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rt-instance-{}-{id}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn claim(state_dir: &Path) -> Option<Instance> {
    Instance::claim(state_dir).unwrap()
}

/// `None` until a request arrives, then the sources of all requests found together.
fn take(instance: &Instance) -> Option<Vec<String>> {
    let mut sources = Vec::new();
    instance.take_requests(|s| sources.push(s.to_owned())).then_some(sources)
}

fn wait_for<T>(what: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn only_one_copy_at_a_time_gets_a_data_folder() {
    let (dir, other) = (Scratch::new(), Scratch::new());
    let first = claim(&dir.0).expect("nobody else runs");
    assert!(claim(&dir.0).is_none(), "a second copy got the same data folder");
    assert!(claim(&other.0).is_some(), "another data folder is free");
    drop(first);
    assert!(claim(&dir.0).is_some(), "still locked after the first copy quit");
}

#[test]
fn what_a_second_copy_opens_reaches_the_running_one_once() {
    let dir = Scratch::new();
    let running = claim(&dir.0).unwrap();
    assert_eq!(take(&running), None);

    let sources = [MAGNET.to_owned(), "/tmp/a file.torrent".to_owned()];
    let second = std::thread::spawn({
        let (dir, sources) = (dir.0.clone(), sources.clone());
        move || hand_over(&dir, &sources, PATIENCE).unwrap()
    });
    assert_eq!(wait_for("the request", || take(&running)), sources);
    assert_eq!(second.join().unwrap(), HandOver::Taken);
    assert_eq!(take(&running), None, "the same request came twice");
}

#[test]
fn opening_the_app_again_without_a_source_is_still_noticed() {
    let dir = Scratch::new();
    let running = claim(&dir.0).unwrap();
    let second = std::thread::spawn({
        let dir = dir.0.clone();
        move || hand_over(&dir, &[], PATIENCE).unwrap()
    });
    assert!(wait_for("the request", || take(&running)).is_empty());
    assert_eq!(second.join().unwrap(), HandOver::Taken);
}

#[test]
fn a_request_nobody_took_waits_for_the_next_copy() {
    let dir = Scratch::new();
    let sources = [MAGNET.to_owned()];

    let stuck = claim(&dir.0).unwrap();
    hand_over(&dir.0, &sources, Duration::ZERO).expect_err("the running copy never answered");
    drop(stuck);
    assert_eq!(take(&claim(&dir.0).unwrap()).unwrap(), sources);

    assert_eq!(hand_over(&dir.0, &sources, PATIENCE).unwrap(), HandOver::NobodyRunning);
    assert_eq!(take(&claim(&dir.0).unwrap()).unwrap(), sources);
}

/// Not a test of its own: `a_crashed_copy_does_not_lock_anyone_out` runs it as another process.
#[test]
fn hold_the_data_folder_until_killed() {
    let Some(dir) = std::env::var_os("RT_TEST_HOLD") else { return };
    let dir = PathBuf::from(dir);
    let _running = claim(&dir).unwrap();
    std::fs::write(dir.join("ready"), "").unwrap();
    std::thread::sleep(PATIENCE * 2);
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_crashed_copy_does_not_lock_anyone_out() {
    let dir = Scratch::new();
    let running = KillOnDrop(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "hold_the_data_folder_until_killed"])
            .env("RT_TEST_HOLD", &dir.0)
            .spawn()
            .unwrap(),
    );
    wait_for("the other process", || dir.0.join("ready").exists().then_some(()));
    assert!(claim(&dir.0).is_none(), "a second process got the same data folder");

    drop(running);
    // Windows may release the lock of a killed process a moment later.
    wait_for("the lock of the killed process", || claim(&dir.0));
}

#[test]
fn a_relative_path_still_works_in_another_working_folder() {
    let expected = std::env::current_dir().unwrap().join("some.torrent");
    assert_eq!(Path::new(&absolute_source("some.torrent")), expected);
    assert_eq!(Path::new(&absolute_source(expected.to_str().unwrap())), expected);
    let file_uri = if cfg!(windows) { "file:///C:/some.torrent" } else { "file:///tmp/some.torrent" };
    for link in [MAGNET, "https://example.org/some.torrent", file_uri] {
        assert_eq!(absolute_source(link), link);
    }
}

/// Needs no display: the second copy quits before it opens a window. On Windows the data
/// folder cannot be moved with an environment variable, so there only the parts are tested.
#[cfg(all(unix, feature = "gui"))]
#[test]
fn the_app_hands_over_to_the_running_copy_and_quits() {
    let home = Scratch::new();
    let state_dir = home.0.join(if cfg!(target_os = "macos") {
        "Library/Application Support/rust-torrent"
    } else {
        ".local/share/rust-torrent"
    });
    let running = claim(&state_dir).unwrap();
    let mut second = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_rt"))
            .args(["gui", MAGNET, "some.torrent"])
            .current_dir(&home.0)
            .env("HOME", &home.0)
            .env_remove("XDG_DATA_HOME")
            .spawn()
            .unwrap(),
    );
    let sources = wait_for("the request", || take(&running));
    let status = wait_for("the second copy to quit", || second.0.try_wait().unwrap());
    assert!(status.success(), "{status}");
    assert_eq!(sources[0], MAGNET);
    assert!(Path::new(&sources[1]).is_absolute());
    assert!(sources[1].ends_with("some.torrent"));
    assert!(!state_dir.join("session").exists(), "the second copy touched the torrent list");
}
