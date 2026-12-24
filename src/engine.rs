use std::{
    collections::HashSet,
    net::{Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListOnlyResponse, ListenerMode, ListenerOptions, ManagedTorrent,
    Magnet, Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState, api::TorrentIdOrHash,
    dht::{DhtPersistenceConfig, Id20},
    limits::LimitsConfig,
};
use serde::{Deserialize, Serialize};
use tokio::{runtime::Handle, task::AbortHandle};

pub struct EngineConfig {
    pub download_dir: PathBuf,
    /// Where the torrent list, fastresume data and DHT routing table are kept.
    /// `None` keeps nothing between runs.
    pub state_dir: Option<PathBuf>,
    /// DHT and local service discovery. Trackers stay on either way.
    pub discovery: bool,
    /// Peers handed to every added torrent, on top of whatever discovery finds.
    pub peers: Vec<SocketAddr>,
    /// TCP port for incoming peers. 0 picks a free one, and so does a port that is taken.
    pub listen_port: u16,
    /// Asks the router to forward `listen_port` to this machine.
    pub upnp: bool,
    pub limits: SpeedLimits,
    /// Whether a torrent keeps uploading once it has finished downloading.
    pub seed: bool,
}

/// Session-wide caps in bytes per second. `None` is unlimited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeedLimits {
    pub down_bps: Option<NonZeroU32>,
    pub up_bps: Option<NonZeroU32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TorrentId {
    /// Still fetching the .torrent file or magnet metadata; not in the session yet.
    Adding(u64),
    Managed(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TorrentState {
    Resolving,
    Checking,
    Downloading,
    Seeding,
    /// Held until the user resumes it or rusTorrent quits.
    Paused,
    /// Held until the user resumes it, across restarts.
    Stopped,
    Error(String),
}

impl TorrentState {
    pub fn label(&self) -> &'static str {
        match self {
            TorrentState::Resolving => "resolving",
            TorrentState::Checking => "checking",
            TorrentState::Downloading => "downloading",
            TorrentState::Seeding => "seeding",
            TorrentState::Paused => "paused",
            TorrentState::Stopped => "stopped",
            TorrentState::Error(_) => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TorrentRow {
    pub id: TorrentId,
    pub name: String,
    pub state: TorrentState,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub down_bps: u64,
    pub up_bps: u64,
    pub peers: u32,
    pub eta: Option<Duration>,
}

impl TorrentRow {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.done_bytes as f64 / self.total_bytes as f64) as f32
        }
    }
}

pub struct ListedFile {
    pub path: PathBuf,
    pub len: u64,
}

/// What the GUI shows for one selected torrent, beyond its `TorrentRow`.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentDetails {
    pub info_hash: String,
    /// For a multi-file torrent this is its own subfolder; for a single file, the folder holding it.
    pub folder: PathBuf,
    pub files: Vec<TorrentFile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TorrentFile {
    /// Relative to `TorrentDetails::folder`.
    pub path: PathBuf,
    pub len: u64,
    pub done: u64,
}

struct Adding {
    key: u64,
    source: String,
    out_dir: Option<PathBuf>,
    name: String,
    /// Known once the metadata is resolved. `snapshot` uses it to hide this entry as soon as
    /// the session lists the same torrent, so a torrent never shows up as two rows.
    info_hash: Option<Id20>,
    error: Option<String>,
    task: AbortHandle,
}

/// An add that has not reached the session yet, saved so it survives a restart.
#[derive(Serialize, Deserialize)]
struct PendingAdd {
    source: String,
    out_dir: Option<PathBuf>,
}

struct Inner {
    session: Arc<Session>,
    peers: Vec<SocketAddr>,
    download_dir: PathBuf,
    adding: Mutex<Vec<Adding>>,
    /// Where `adding` is saved. librqbit only persists torrents once they are in the session.
    pending_file: Option<PathBuf>,
    /// librqbit's JSON store hands out the next id from what it has already saved, so two
    /// adds racing past each other get the same id and the second one is dropped.
    add_lock: tokio::sync::Mutex<()>,
    next_key: AtomicU64,
    seed: AtomicBool,
    /// Finished torrents the user resumed by hand, which keep seeding even when `seed` is off.
    resumed: Mutex<HashSet<usize>>,
    stopped: Mutex<HashSet<Id20>>,
    /// Where `stopped` is saved. librqbit keeps a stopped torrent paused on its own, but
    /// cannot tell it apart from a paused one, which `Engine::start` resumes.
    stopped_file: Option<PathBuf>,
    rt: Handle,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    /// Must be called from inside a tokio runtime; later calls may come from any thread.
    pub async fn start(config: EngineConfig) -> anyhow::Result<Engine> {
        std::fs::create_dir_all(&config.download_dir)
            .with_context(|| format!("creating {}", config.download_dir.display()))?;

        let session = match Self::session(&config, config.listen_port).await {
            Err(e) if config.listen_port != 0 => {
                eprintln!("listening on port {}: {e:#}; using a free port instead", config.listen_port);
                Self::session(&config, 0).await?
            }
            result => result?,
        };

        let pending_file = config.state_dir.as_ref().map(|dir| dir.join("pending.json"));
        let pending: Vec<PendingAdd> = pending_file.as_deref().and_then(load_json).unwrap_or_default();
        let stopped_file = config.state_dir.as_ref().map(|dir| dir.join("stopped.json"));
        let stopped: HashSet<Id20> = stopped_file
            .as_deref()
            .and_then(load_json::<Vec<String>>)
            .unwrap_or_default()
            .iter()
            .filter_map(|hex| hex.parse().ok())
            .collect();

        let engine = Engine {
            inner: Arc::new(Inner {
                session,
                peers: config.peers,
                download_dir: config.download_dir,
                adding: Mutex::new(Vec::new()),
                pending_file,
                add_lock: tokio::sync::Mutex::new(()),
                next_key: AtomicU64::new(0),
                seed: AtomicBool::new(config.seed),
                resumed: Mutex::new(HashSet::new()),
                stopped: Mutex::new(stopped),
                stopped_file,
                rt: Handle::current(),
            }),
        };
        for p in pending {
            engine.add(&p.source, p.out_dir);
        }
        engine.inner.resume_paused();
        tokio::spawn(stop_seeding_loop(Arc::downgrade(&engine.inner)));
        Ok(engine)
    }

    async fn session(config: &EngineConfig, port: u16) -> anyhow::Result<Arc<Session>> {
        let mut opts = SessionOptions {
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (Ipv6Addr::UNSPECIFIED, port).into(),
                enable_upnp_port_forwarding: config.upnp,
                ..Default::default()
            }),
            disable_local_service_discovery: !config.discovery,
            runtime_worker_threads: Some(4),
            ratelimits: LimitsConfig {
                download_bps: config.limits.down_bps,
                upload_bps: config.limits.up_bps,
            },
            ..Default::default()
        };

        match (&config.state_dir, config.discovery) {
            (_, false) => opts.dht = None,
            (Some(dir), true) => {
                if let Some(dht) = opts.dht.as_mut() {
                    dht.persistence = Some(DhtPersistenceConfig {
                        config_filename: Some(dir.join("dht.json")),
                        ..Default::default()
                    });
                }
            }
            (None, true) => {
                if let Some(dht) = opts.dht.as_mut() {
                    dht.persistence = None;
                }
            }
        }

        if let Some(dir) = &config.state_dir {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            opts.persistence = Some(SessionPersistenceConfig::Json {
                folder: Some(dir.join("session")),
            });
            opts.fastresume = true;
        }

        Session::new_with_opts(config.download_dir.clone(), opts)
            .await
            .context("starting torrent session")
    }

    /// Starts adding `source` in the background. Failures show up as an `Error` row.
    pub fn add(&self, source: &str, out_dir: Option<PathBuf>) -> TorrentId {
        let key = self.inner.next_key.fetch_add(1, Ordering::Relaxed);
        let inner = self.inner.clone();
        let name = display_name(source);
        let task_source = source.to_owned();
        let task_out_dir = out_dir.clone();

        // Held across the spawn so a task that finishes instantly cannot look for its row
        // before the row exists.
        let mut adding = self.inner.adding.lock().unwrap();
        let task = self.inner.rt.spawn(async move {
            let result = inner.add_now(key, &task_source, task_out_dir).await;
            let mut adding = inner.adding.lock().unwrap();
            match result {
                Ok(()) => {
                    adding.retain(|a| a.key != key);
                    inner.save_pending(&adding);
                }
                Err(e) => {
                    if let Some(a) = adding.iter_mut().find(|a| a.key == key) {
                        a.error = Some(format!("{e:#}"));
                    }
                }
            }
        });
        adding.push(Adding {
            key,
            source: source.to_owned(),
            out_dir,
            name,
            info_hash: None,
            error: None,
            task: task.abort_handle(),
        });
        self.inner.save_pending(&adding);
        TorrentId::Adding(key)
    }

    pub async fn list_files(&self, source: &str) -> anyhow::Result<(String, Vec<ListedFile>)> {
        let list = self
            .inner
            .resolve(source)
            .await?
            .context("torrent is already in the session")?;
        let name = list
            .info
            .name()
            .map(|n| n.into_owned())
            .unwrap_or_else(|| list.info_hash.as_string());
        let files = list
            .info
            .iter_file_details()
            .map(|fd| ListedFile {
                path: fd.filename.to_pathbuf(),
                len: fd.len,
            })
            .collect();
        Ok((name, files))
    }

    pub fn snapshot(&self) -> Vec<TorrentRow> {
        // Read before the session: an add finishes by entering the session and only then
        // leaving this list, so this order can show a torrent twice but never zero times,
        // and the info hash check below removes the double.
        let adding: Vec<(Option<Id20>, TorrentRow)> = self
            .inner
            .adding
            .lock()
            .unwrap()
            .iter()
            .map(|a| {
                let row = TorrentRow {
                    id: TorrentId::Adding(a.key),
                    name: a.name.clone(),
                    state: match &a.error {
                        Some(e) => TorrentState::Error(e.clone()),
                        None => TorrentState::Resolving,
                    },
                    done_bytes: 0,
                    total_bytes: 0,
                    down_bps: 0,
                    up_bps: 0,
                    peers: 0,
                    eta: None,
                };
                (a.info_hash, row)
            })
            .collect();

        let stopped = self.inner.stopped.lock().unwrap().clone();
        let mut live: Vec<(Id20, TorrentRow)> = self.inner.session.with_torrents(|torrents| {
            torrents
                .map(|(id, handle)| {
                    let mut row = row_for(id, handle);
                    if row.state == TorrentState::Paused && stopped.contains(&handle.info_hash()) {
                        row.state = TorrentState::Stopped;
                    }
                    (handle.info_hash(), row)
                })
                .collect()
        });
        live.sort_unstable_by_key(|(_, r)| match r.id {
            TorrentId::Managed(id) => id,
            TorrentId::Adding(_) => usize::MAX,
        });
        let (managed, mut rows): (Vec<Id20>, Vec<TorrentRow>) = live.into_iter().unzip();
        rows.extend(
            adding
                .into_iter()
                .filter(|(hash, _)| hash.is_none_or(|h| !managed.contains(&h)))
                .map(|(_, row)| row),
        );
        rows
    }

    /// Calls `on_change` with a fresh snapshot every `every`, but only when it differs from
    /// the previous one, so an idle client causes no work downstream.
    pub fn watch(&self, every: Duration, on_change: impl Fn(Vec<TorrentRow>) + Send + 'static) {
        let engine = self.clone();
        self.inner.rt.spawn(async move {
            let mut last = None;
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let rows = engine.snapshot();
                if last.as_ref() != Some(&rows) {
                    on_change(rows.clone());
                    last = Some(rows);
                }
            }
        });
    }

    /// `None` while the torrent is still being added, or once it is gone.
    pub fn details(&self, id: TorrentId) -> Option<TorrentDetails> {
        let TorrentId::Managed(id) = id else { return None };
        let handle = self.inner.session.get(TorrentIdOrHash::Id(id))?;
        let done = handle.stats().file_progress;
        let files = handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .enumerate()
                    .map(|(i, f)| TorrentFile {
                        path: f.relative_filename.clone(),
                        len: f.len,
                        done: done.get(i).copied().unwrap_or(0),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(TorrentDetails {
            info_hash: handle.info_hash().as_string(),
            folder: handle.output_folder().to_owned(),
            files,
        })
    }

    pub fn pause(&self, id: TorrentId) {
        if let TorrentId::Managed(id) = id {
            self.inner.resumed.lock().unwrap().remove(&id);
        }
        self.with_handle(id, |session, handle| async move { session.pause(&handle).await });
    }

    /// Like `pause`, but the torrent stays paused when rusTorrent starts again.
    pub fn stop(&self, id: TorrentId) {
        self.set_stopped(id, true);
        self.pause(id);
    }

    pub fn resume(&self, id: TorrentId) {
        if let TorrentId::Managed(id) = id {
            self.inner.resumed.lock().unwrap().insert(id);
        }
        self.set_stopped(id, false);
        self.with_handle(id, |session, handle| async move { session.unpause(&handle).await });
    }

    fn set_stopped(&self, id: TorrentId, on: bool) {
        let TorrentId::Managed(id) = id else { return };
        let Some(handle) = self.inner.session.get(TorrentIdOrHash::Id(id)) else { return };
        let mut stopped = self.inner.stopped.lock().unwrap();
        let changed = if on { stopped.insert(handle.info_hash()) } else { stopped.remove(&handle.info_hash()) };
        if changed {
            self.inner.save_stopped(&stopped);
        }
    }

    /// Turning seeding off also pauses torrents that are seeding right now.
    pub fn set_seed(&self, seed: bool) {
        self.inner.seed.store(seed, Ordering::Relaxed);
    }

    pub fn set_limits(&self, limits: SpeedLimits) {
        let session_limits = &self.inner.session.ratelimits;
        session_limits.set_download_bps(limits.down_bps);
        session_limits.set_upload_bps(limits.up_bps);
    }

    pub fn listen_port(&self) -> Option<u16> {
        self.inner.session.listen_addr().map(|a| a.port())
    }

    pub fn remove(&self, id: TorrentId, delete_files: bool) {
        match id {
            TorrentId::Adding(key) => {
                let mut adding = self.inner.adding.lock().unwrap();
                if let Some(pos) = adding.iter().position(|a| a.key == key) {
                    adding.remove(pos).task.abort();
                    self.inner.save_pending(&adding);
                }
            }
            TorrentId::Managed(id) => {
                self.inner.resumed.lock().unwrap().remove(&id);
                self.set_stopped(TorrentId::Managed(id), false);
                let session = self.inner.session.clone();
                self.inner.rt.spawn(async move {
                    if let Err(e) = session.delete(TorrentIdOrHash::Id(id), delete_files).await {
                        eprintln!("removing torrent {id}: {e:#}");
                    }
                });
            }
        }
    }

    /// Pauses everything so partial pieces and fastresume state are flushed.
    pub async fn shutdown(&self) {
        self.inner.session.stop().await;
    }

    fn with_handle<F, Fut>(&self, id: TorrentId, op: F)
    where
        F: FnOnce(Arc<Session>, Arc<ManagedTorrent>) -> Fut,
        Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let TorrentId::Managed(id) = id else { return };
        let session = self.inner.session.clone();
        let Some(handle) = session.get(TorrentIdOrHash::Id(id)) else {
            return;
        };
        let fut = op(session, handle);
        self.inner.rt.spawn(async move {
            if let Err(e) = fut.await {
                eprintln!("torrent {id}: {e:#}");
            }
        });
    }
}

impl Inner {
    fn save_pending(&self, adding: &[Adding]) {
        let Some(file) = &self.pending_file else { return };
        let pending: Vec<PendingAdd> = adding
            .iter()
            .map(|a| PendingAdd {
                source: a.source.clone(),
                out_dir: a.out_dir.clone(),
            })
            .collect();
        save_json(file, &pending);
    }

    fn save_stopped(&self, stopped: &HashSet<Id20>) {
        let Some(file) = &self.stopped_file else { return };
        save_json(file, &stopped.iter().map(|h| h.as_string()).collect::<Vec<_>>());
    }

    /// A pause lasts until rusTorrent quits, so torrents librqbit restored as paused start
    /// again, unless they were stopped or are finished while seeding is off.
    fn resume_paused(&self) {
        let stopped = self.stopped.lock().unwrap().clone();
        let paused: Vec<Arc<ManagedTorrent>> = self.session.with_torrents(|torrents| {
            torrents
                .filter(|(_, handle)| handle.is_paused() && !stopped.contains(&handle.info_hash()))
                .map(|(_, handle)| handle.clone())
                .collect()
        });
        for handle in paused {
            let session = self.session.clone();
            let seed = self.seed.load(Ordering::Relaxed);
            self.rt.spawn(async move {
                // An unpause while librqbit is still checking the files is lost.
                handle.wait_until_initialized().await?;
                if seed || !handle.stats().finished {
                    session.unpause(&handle).await?;
                }
                anyhow::Ok(())
            });
        }
    }

    /// Pauses finished torrents while seeding is off, except ones the user resumed by hand.
    async fn stop_seeding(&self) {
        if self.seed.load(Ordering::Relaxed) {
            return;
        }
        let resumed = self.resumed.lock().unwrap().clone();
        let seeding: Vec<Arc<ManagedTorrent>> = self.session.with_torrents(|torrents| {
            torrents
                .filter(|(id, _)| !resumed.contains(id))
                .filter(|(_, handle)| {
                    let stats = handle.stats();
                    stats.finished && matches!(stats.state, TorrentStatsState::Live)
                })
                .map(|(_, handle)| handle.clone())
                .collect()
        });
        for handle in seeding {
            if let Err(e) = self.session.pause(&handle).await {
                eprintln!("pausing finished torrent: {e:#}");
            }
        }
    }

    fn initial_peers(&self) -> Option<Vec<SocketAddr>> {
        (!self.peers.is_empty()).then(|| self.peers.clone())
    }

    /// Fetches metadata without starting the torrent. `None` if the session already has it.
    async fn resolve(&self, source: &str) -> anyhow::Result<Option<ListOnlyResponse>> {
        let resp = self
            .session
            .add_torrent(
                parse_source(source)?,
                Some(AddTorrentOptions {
                    list_only: true,
                    initial_peers: self.initial_peers(),
                    ..Default::default()
                }),
            )
            .await?;
        Ok(match resp {
            AddTorrentResponse::ListOnly(list) => Some(list),
            AddTorrentResponse::AlreadyManaged(..) | AddTorrentResponse::Added(..) => None,
        })
    }

    async fn add_now(&self, key: u64, source: &str, out_dir: Option<PathBuf>) -> anyhow::Result<()> {
        let Some(list) = self.resolve(source).await? else {
            return Ok(());
        };
        if let Some(a) = self.adding.lock().unwrap().iter_mut().find(|a| a.key == key) {
            a.info_hash = Some(list.info_hash);
        }
        // librqbit only puts multi-file torrents in their own subfolder when it picks the
        // folder itself, so take the subfolder it chose and move it under `out_dir`.
        let subfolder = list
            .output_folder
            .strip_prefix(&self.download_dir)
            .unwrap_or(Path::new(""));
        let folder = out_dir.as_deref().unwrap_or(&self.download_dir).join(subfolder);
        let output_folder = folder
            .to_str()
            .context("output folder path is not valid UTF-8")?
            .to_owned();

        let mut peers = self.peers.clone();
        peers.extend(list.seen_peers);
        let _one_at_a_time = self.add_lock.lock().await;
        self.session
            .add_torrent(
                AddTorrent::from_bytes(list.torrent_bytes),
                Some(AddTorrentOptions {
                    // Lets librqbit verify and reuse data already on disk, which is how a
                    // rerun into the same folder resumes instead of failing.
                    overwrite: true,
                    output_folder: Some(output_folder),
                    initial_peers: Some(peers),
                    ..Default::default()
                }),
            )
            .await?;
        Ok(())
    }
}

/// Keeps a relative path to a .torrent file valid in a process with another working folder.
pub fn absolute_source(source: &str) -> String {
    let source = source.trim();
    if is_link(source) || file_uri_path(source).is_some() {
        return source.to_owned();
    }
    std::path::absolute(source).map_or_else(|_| source.to_owned(), |path| path.to_string_lossy().into_owned())
}

fn is_link(source: &str) -> bool {
    source.starts_with("magnet:") || source.starts_with("http://") || source.starts_with("https://")
}

fn parse_source(source: &str) -> anyhow::Result<AddTorrent<'static>> {
    let source = source.trim();
    if is_link(source) {
        Ok(AddTorrent::from_url(source.to_owned()))
    } else if let Some(path) = file_uri_path(source) {
        AddTorrent::from_local_filename(path.to_str().context("file path is not valid UTF-8")?)
    } else {
        AddTorrent::from_local_filename(source)
    }
}

/// Linux desktop launchers pass opened files as file:// URIs.
fn file_uri_path(source: &str) -> Option<PathBuf> {
    let url = url::Url::parse(source).ok().filter(|u| u.scheme() == "file")?;
    url.to_file_path().ok()
}

async fn stop_seeding_loop(inner: Weak<Inner>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let Some(inner) = inner.upgrade() else { return };
        inner.stop_seeding().await;
    }
}

fn load_json<T: serde::de::DeserializeOwned>(file: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

fn save_json(file: &Path, value: &impl Serialize) {
    let result = serde_json::to_vec(value)
        .map_err(std::io::Error::from)
        .and_then(|bytes| std::fs::write(file, bytes));
    if let Err(e) = result {
        eprintln!("saving {}: {e}", file.display());
    }
}

fn display_name(source: &str) -> String {
    if let Ok(magnet) = Magnet::parse(source)
        && let Some(name) = magnet.name
    {
        return name;
    }
    source.rsplit(['/', '\\']).next().unwrap_or(source).to_owned()
}

fn row_for(id: usize, handle: &Arc<ManagedTorrent>) -> TorrentRow {
    let stats = handle.stats();
    let (down_bps, up_bps, peers) = stats
        .live
        .as_ref()
        .map(|l| {
            (
                l.download_speed.as_bytes(),
                l.upload_speed.as_bytes(),
                l.snapshot.peer_stats.live,
            )
        })
        .unwrap_or_default();

    let state = match stats.state {
        TorrentStatsState::Initializing { .. } => TorrentState::Checking,
        TorrentStatsState::Paused => TorrentState::Paused,
        TorrentStatsState::Live if stats.finished => TorrentState::Seeding,
        TorrentStatsState::Live => TorrentState::Downloading,
        TorrentStatsState::Error => {
            TorrentState::Error(stats.error.unwrap_or_else(|| "unknown error".to_owned()))
        }
    };

    let remaining = stats.total_bytes.saturating_sub(stats.progress_bytes);
    let eta = (state == TorrentState::Downloading && down_bps > 0)
        .then(|| Duration::from_secs(remaining.div_ceil(down_bps)));

    TorrentRow {
        id: TorrentId::Managed(id),
        name: handle
            .name()
            .unwrap_or_else(|| handle.info_hash().as_string()),
        state,
        done_bytes: stats.progress_bytes,
        total_bytes: stats.total_bytes,
        down_bps,
        up_bps,
        peers,
        eta,
    }
}
