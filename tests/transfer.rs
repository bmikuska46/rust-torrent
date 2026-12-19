use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use librqbit::{CreateTorrentOptions, ListenerOptions, Session, SessionOptions};
use rust_torrent::engine::{Engine, EngineConfig, SpeedLimits, TorrentRow, TorrentState};

const BIG_LEN: usize = 4 * 1024 * 1024 + 12_345;
const SMALL_LEN: usize = 70_001;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

fn scratch_dir() -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rt-transfer-{}-{id}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("could not create {}: {e}", dir.display()),
        }
    }
}

fn random_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.extend_from_slice(&seed.to_le_bytes());
    }
    out.truncate(len);
    out
}

struct Seeded {
    _session: Arc<Session>,
    torrent_path: PathBuf,
    peer: SocketAddr,
    big: Vec<u8>,
    small: Vec<u8>,
}

/// Each `name` gets different bytes, so different names make different torrents.
async fn seed_payload(root: &Path, name: &str) -> Seeded {
    let seed_dir = root.join(format!("seed-{name}"));
    let source = seed_dir.join(name);
    std::fs::create_dir_all(&source).unwrap();
    let salt = name.bytes().fold(0u64, |h, b| h.rotate_left(8) ^ u64::from(b));
    let big = random_bytes(BIG_LEN, 0x9e37_79b9_7f4a_7c15 ^ salt);
    let small = random_bytes(SMALL_LEN, 0x2545_f491_4f6c_dd1d ^ salt);
    std::fs::write(source.join("big.bin"), &big).unwrap();
    std::fs::write(source.join("small.bin"), &small).unwrap();

    let session = Session::new_with_opts(
        seed_dir,
        SessionOptions {
            dht: None,
            disable_local_service_discovery: true,
            disable_trackers: true,
            listen: Some(ListenerOptions::default()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (torrent, _handle) = session
        .create_and_serve_torrent(
            &source,
            CreateTorrentOptions {
                piece_length: Some(256 * 1024),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let torrent_path = root.join(format!("{name}.torrent"));
    std::fs::write(&torrent_path, torrent.as_bytes().unwrap()).unwrap();
    let port = session.listen_addr().expect("seeder is listening").port();
    Seeded {
        _session: session,
        torrent_path,
        peer: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        big,
        small,
    }
}

fn config(download_dir: &Path, state_dir: Option<PathBuf>, peers: Vec<SocketAddr>) -> EngineConfig {
    EngineConfig {
        download_dir: download_dir.to_owned(),
        state_dir,
        discovery: false,
        peers,
        listen_port: 0,
        upnp: false,
        limits: SpeedLimits::default(),
        seed: true,
    }
}

async fn start_engine(download_dir: &Path, state_dir: Option<PathBuf>, peer: SocketAddr) -> Engine {
    Engine::start(config(download_dir, state_dir, vec![peer])).await.unwrap()
}

/// Polls the single torrent in `engine` until `done` accepts it.
async fn wait_for(engine: &Engine, what: &str, done: impl Fn(&TorrentRow) -> bool) -> TorrentRow {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let rows = engine.snapshot();
        assert_eq!(rows.len(), 1, "exactly one torrent in the engine: {rows:?}");
        let row = rows.into_iter().next().unwrap();
        if let TorrentState::Error(e) = &row.state {
            panic!("download failed: {e}");
        }
        if done(&row) {
            return row;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}, last row: {row:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_until_seeding(engine: &Engine) -> TorrentRow {
    wait_for(engine, "seeding", |row| row.state == TorrentState::Seeding).await
}

fn assert_complete(row: &TorrentRow) {
    assert_eq!(row.name, "payload");
    assert_eq!(row.total_bytes, (BIG_LEN + SMALL_LEN) as u64);
    assert_eq!(row.done_bytes, row.total_bytes);
}

#[test]
fn downloads_a_multi_file_torrent_from_a_local_seeder_through_the_engine() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");

    let (big, small) = rt.block_on(async {
        let seeded = seed_payload(&root, "payload").await;
        let engine = start_engine(&download_dir, None, seeded.peer).await;
        engine.add(seeded.torrent_path.to_str().unwrap(), None);
        let row = wait_until_seeding(&engine).await;
        assert_complete(&row);

        let details = engine.details(row.id).expect("details for a managed torrent");
        assert_eq!(details.folder, download_dir.join("payload"));
        assert_eq!(details.info_hash.len(), 40, "hex info hash: {}", details.info_hash);
        let mut files: Vec<_> = details.files.iter().map(|f| (f.path.to_str().unwrap(), f.len, f.done)).collect();
        files.sort();
        assert_eq!(
            files,
            [("big.bin", BIG_LEN as u64, BIG_LEN as u64), ("small.bin", SMALL_LEN as u64, SMALL_LEN as u64)]
        );
        (seeded.big, seeded.small)
    });

    let folder = download_dir.join("payload");
    assert!(std::fs::read(folder.join("big.bin")).unwrap() == big, "big.bin differs from the source");
    assert!(std::fs::read(folder.join("small.bin")).unwrap() == small, "small.bin differs from the source");
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_finished_torrent_is_still_listed_after_the_engine_restarts_with_the_same_state_dir() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");
    let state_dir = root.join("state");

    rt.block_on(async {
        let seeded = seed_payload(&root, "payload").await;
        let first = start_engine(&download_dir, Some(state_dir.clone()), seeded.peer).await;
        first.add(seeded.torrent_path.to_str().unwrap(), None);
        assert_complete(&wait_until_seeding(&first).await);
        first.shutdown().await;
        drop(first);

        let second = start_engine(&download_dir, Some(state_dir.clone()), seeded.peer).await;
        let rows = second.snapshot();
        assert_eq!(rows.len(), 1, "torrent list restored on restart: {rows:?}");
        assert_complete(&wait_until_seeding(&second).await);
        second.shutdown().await;
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn two_torrents_added_at_the_same_moment_are_both_kept() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");

    rt.block_on(async {
        let a = seed_payload(&root, "alpha").await;
        let b = seed_payload(&root, "beta").await;
        let engine = Engine::start(config(&download_dir, Some(root.join("state")), vec![a.peer, b.peer]))
            .await
            .unwrap();
        engine.add(a.torrent_path.to_str().unwrap(), None);
        engine.add(b.torrent_path.to_str().unwrap(), None);

        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let rows = engine.snapshot();
            if rows.len() == 2 && rows.iter().all(|r| r.state == TorrentState::Seeding) {
                let mut names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
                names.sort();
                assert_eq!(names, ["alpha", "beta"]);
                break;
            }
            assert!(Instant::now() < deadline, "timed out, rows: {rows:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        engine.shutdown().await;
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_unfinished_download_continues_from_where_it_stopped_after_a_restart() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");
    let state_dir = root.join("state");
    let slow = SpeedLimits {
        down_bps: std::num::NonZeroU32::new(512 * 1024),
        up_bps: None,
    };
    const PART: u64 = 1024 * 1024;

    rt.block_on(async {
        let seeded = seed_payload(&root, "payload").await;
        let start = || Engine::start(EngineConfig { limits: slow, ..config(&download_dir, Some(state_dir.clone()), vec![seeded.peer]) });

        let first = start().await.unwrap();
        first.add(seeded.torrent_path.to_str().unwrap(), None);
        // While checking, done_bytes counts bytes checked, not bytes downloaded, so only a row
        // that is already downloading shows real progress.
        wait_for(&first, "a partial download", |r| r.state == TorrentState::Downloading && r.done_bytes >= PART).await;
        first.shutdown().await;
        drop(first);

        // librqbit does not persist `peers`, and discovery is off here, so the restored torrent
        // cannot reach the seeder again; seeing it pick up where it was is the whole check.
        let second = start().await.unwrap();
        let resumed = wait_for(&second, "the download to restart", |r| r.state == TorrentState::Downloading).await;
        assert!(resumed.done_bytes >= PART, "progress kept across the restart: {resumed:?}");
        second.shutdown().await;
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn with_seeding_off_a_finished_torrent_pauses_until_resumed_by_hand() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");

    rt.block_on(async {
        let seeded = seed_payload(&root, "payload").await;
        let engine = Engine::start(EngineConfig { seed: false, ..config(&download_dir, None, vec![seeded.peer]) })
            .await
            .unwrap();
        engine.add(seeded.torrent_path.to_str().unwrap(), None);
        let paused = wait_for(&engine, "the finished torrent to pause", |r| r.state == TorrentState::Paused).await;
        assert_complete(&paused);

        engine.resume(paused.id);
        wait_until_seeding(&engine).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(engine.snapshot()[0].state, TorrentState::Seeding, "a hand-resumed torrent keeps seeding");
        engine.shutdown().await;
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_magnet_that_is_still_resolving_at_shutdown_is_added_again_on_restart() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");
    let state_dir = root.join("state");
    let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=nobody-has-this";

    // Accepts connections and never answers, so the magnet stays resolving. With no peer at
    // all librqbit rejects it at once.
    let silent = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let peers = vec![silent.local_addr().unwrap()];

    rt.block_on(async {
        let first = Engine::start(config(&download_dir, Some(state_dir.clone()), peers.clone())).await.unwrap();
        first.add(magnet, None);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(first.snapshot()[0].state, TorrentState::Resolving);
        first.shutdown().await;
        drop(first);

        let second = Engine::start(config(&download_dir, Some(state_dir.clone()), peers)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let rows = second.snapshot();
        assert_eq!(rows.len(), 1, "pending add restored: {rows:?}");
        assert_eq!(rows[0].state, TorrentState::Resolving);
        assert_eq!(rows[0].name, "nobody-has-this");
        second.shutdown().await;
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

/// Polls until `done` accepts the whole torrent list.
async fn wait_for_rows(engine: &Engine, what: &str, done: impl Fn(&[TorrentRow]) -> bool) -> Vec<TorrentRow> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let rows = engine.snapshot();
        if done(&rows) {
            return rows;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}, rows: {rows:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn state_of<'a>(rows: &'a [TorrentRow], name: &str) -> Option<&'a TorrentState> {
    rows.iter().find(|r| r.name == name).map(|r| &r.state)
}

#[test]
fn a_paused_torrent_resumes_after_a_restart_but_a_stopped_one_stays_stopped() {
    let rt = runtime();
    let root = scratch_dir();
    let download_dir = root.join("download");
    let state_dir = root.join("state");

    rt.block_on(async {
        let a = seed_payload(&root, "paused").await;
        let b = seed_payload(&root, "stopped").await;
        let start = || Engine::start(config(&download_dir, Some(state_dir.clone()), vec![a.peer, b.peer]));

        let first = start().await.unwrap();
        first.add(a.torrent_path.to_str().unwrap(), None);
        first.add(b.torrent_path.to_str().unwrap(), None);
        let rows = wait_for_rows(&first, "both to seed", |rows| {
            rows.len() == 2 && rows.iter().all(|r| r.state == TorrentState::Seeding)
        })
        .await;
        for row in &rows {
            if row.name == "paused" {
                first.pause(row.id);
            } else {
                first.stop(row.id);
            }
        }
        wait_for_rows(&first, "pause and stop", |rows| {
            state_of(rows, "paused") == Some(&TorrentState::Paused)
                && state_of(rows, "stopped") == Some(&TorrentState::Stopped)
        })
        .await;
        first.shutdown().await;
        drop(first);

        let second = start().await.unwrap();
        wait_for_rows(&second, "the paused torrent to seed again", |rows| {
            state_of(rows, "paused") == Some(&TorrentState::Seeding)
        })
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let rows = second.snapshot();
        assert_eq!(state_of(&rows, "stopped"), Some(&TorrentState::Stopped), "still stopped after restart: {rows:?}");

        let stopped = rows.iter().find(|r| r.name == "stopped").unwrap().id;
        second.resume(stopped);
        wait_for_rows(&second, "the stopped torrent to resume by hand", |rows| {
            state_of(rows, "stopped") == Some(&TorrentState::Seeding)
        })
        .await;
        second.shutdown().await;
        drop(second);

        let third = start().await.unwrap();
        wait_for_rows(&third, "a resumed torrent to stay resumed", |rows| {
            state_of(rows, "stopped") == Some(&TorrentState::Seeding)
        })
        .await;
        third.shutdown().await;
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}
