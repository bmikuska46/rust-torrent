//! Lets one copy of the app at a time use a data folder.
//!
//! librqbit rewrites the whole torrent list from memory, so of two copies sharing a data
//! folder the last one to save drops what the other one added. The running copy holds an
//! OS lock on a file in there, which the system releases even when the app crashes. Later
//! copies leave what they were asked to open as a request file and quit once it was taken.

use std::{
    fs::{File, TryLockError},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, bail};

/// The right to use a data folder, held until dropped.
pub struct Instance {
    inbox: PathBuf,
    lock: File,
}

impl Drop for Instance {
    /// Closing the file is not enough while a child process that is just starting shares it.
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

#[derive(Debug, PartialEq)]
pub enum HandOver {
    /// The running copy has the sources now.
    Taken,
    /// The running copy quit first. The request waits for the next copy to start.
    NobodyRunning,
}

impl Instance {
    /// `None` when another copy uses `state_dir`.
    pub fn claim(state_dir: &Path) -> anyhow::Result<Option<Instance>> {
        std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
        let file = state_dir.join("lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&file)
            .with_context(|| format!("opening {}", file.display()))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Instance { inbox: inbox(state_dir), lock })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e).with_context(|| format!("locking {}", file.display())),
        }
    }

    /// Passes every source other copies left to `add`, and tells whether there was a request.
    /// A request can be empty: someone opened the app while it was already running.
    pub fn take_requests(&self, mut add: impl FnMut(&str)) -> bool {
        let Ok(entries) = std::fs::read_dir(&self.inbox) else { return false };
        let mut requests: Vec<PathBuf> = entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .collect();
        requests.sort();
        for request in &requests {
            let sources = std::fs::read(request)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| Ok(serde_json::from_slice::<Vec<String>>(&bytes)?));
            match sources {
                Ok(sources) => sources.iter().for_each(|source| add(source)),
                Err(e) => eprintln!("reading {}: {e:#}", request.display()),
            }
            // Only now, so that a crash in between repeats the request instead of losing it.
            if let Err(e) = std::fs::remove_file(request) {
                eprintln!("removing {}: {e}", request.display());
            }
        }
        !requests.is_empty()
    }
}

/// Gives `sources` to the copy that uses `state_dir` and waits up to `patience` for it to
/// take them. After an error they still wait for that copy or the next one to start.
pub fn hand_over(state_dir: &Path, sources: &[String], patience: Duration) -> anyhow::Result<HandOver> {
    let inbox = inbox(state_dir);
    std::fs::create_dir_all(&inbox).with_context(|| format!("creating {}", inbox.display()))?;
    // Sorts by age, and the process id keeps two copies started together apart.
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let request = inbox.join(format!("{:032}-{}.json", now.as_nanos(), std::process::id()));
    let unfinished = request.with_extension("tmp");
    std::fs::write(&unfinished, serde_json::to_vec(sources)?)
        .and_then(|()| std::fs::rename(&unfinished, &request))
        .with_context(|| format!("writing {}", request.display()))?;

    let deadline = Instant::now() + patience;
    loop {
        if !request.exists() {
            return Ok(HandOver::Taken);
        }
        if Instance::claim(state_dir)?.is_some() {
            return Ok(HandOver::NobodyRunning);
        }
        if Instant::now() >= deadline {
            bail!("rusTorrent is already running but does not respond");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn inbox(state_dir: &Path) -> PathBuf {
    state_dir.join("inbox")
}
