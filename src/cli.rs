use std::{
    fmt::Write as _,
    io::{IsTerminal, Write as _},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand};
use rust_torrent::engine::{Engine, EngineConfig, SpeedLimits, TorrentRow, TorrentState};

use crate::fmt::{Bytes, Eta};

#[derive(Parser)]
#[command(name = "rt", version, about = "A small BitTorrent client. Without a command it opens the GUI, if built with one.")]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Download one or more torrents.
    Get {
        /// Magnet link, path to a .torrent file, or http(s) URL of one.
        #[arg(required = true)]
        sources: Vec<String>,
        /// Output folder. Rerunning into the same folder resumes.
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Keep seeding after the downloads finish, until Ctrl-C.
        #[arg(long)]
        seed: bool,
    },
    /// Print the files in a torrent without downloading it.
    ListFiles {
        source: String,
    },
    /// Open the GUI and add the given torrents to it.
    Gui {
        sources: Vec<String>,
    },
}

/// `Command::Gui` never gets here; `main` opens the window for it.
pub async fn run(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Gui { .. } => unreachable!("main dispatches the GUI"),
        Command::Get {
            sources,
            output,
            seed,
        } => get(sources, output, seed).await,
        Command::ListFiles { source } => list_files(&source).await,
    }
}

async fn get(sources: Vec<String>, output: PathBuf, seed: bool) -> anyhow::Result<ExitCode> {
    let engine = Engine::start(EngineConfig {
        download_dir: output.clone(),
        state_dir: None,
        discovery: true,
        peers: Vec::new(),
        listen_port: 0,
        upnp: false,
        limits: SpeedLimits::default(),
        seed: true,
    })
    .await?;
    for source in &sources {
        engine.add(source, Some(output.clone()));
    }

    let mut out = Progress::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = &mut ctrl_c => {
                out.finish(&engine.snapshot());
                eprintln!("interrupted, stopping");
                engine.shutdown().await;
                return Ok(ExitCode::from(130));
            }
        }

        let rows = engine.snapshot();
        out.draw(&rows);

        let settled = rows
            .iter()
            .all(|r| matches!(r.state, TorrentState::Seeding | TorrentState::Error(_)));
        if settled && !seed {
            out.finish(&rows);
            let failed = rows.iter().any(|r| matches!(r.state, TorrentState::Error(_)));
            return Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS });
        }
    }
}

async fn list_files(source: &str) -> anyhow::Result<ExitCode> {
    let engine = Engine::start(EngineConfig {
        download_dir: std::env::temp_dir(),
        state_dir: None,
        discovery: true,
        peers: Vec::new(),
        listen_port: 0,
        upnp: false,
        limits: SpeedLimits::default(),
        seed: true,
    })
    .await?;
    let (name, files) = engine.list_files(source).await?;
    println!("{name}");
    for f in files {
        println!("{:>10}  {}", Bytes(f.len).to_string(), f.path.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// Rewrites its lines in place on a terminal; elsewhere prints a plain line per torrent every
/// few seconds so logs stay readable.
struct Progress {
    tty: bool,
    drawn_lines: usize,
    last_plain: Option<Instant>,
    buf: String,
}

const PLAIN_EVERY: Duration = Duration::from_secs(5);

impl Progress {
    fn new() -> Self {
        Progress {
            tty: std::io::stdout().is_terminal(),
            drawn_lines: 0,
            last_plain: None,
            buf: String::new(),
        }
    }

    fn draw(&mut self, rows: &[TorrentRow]) {
        if !self.tty {
            if self.last_plain.is_some_and(|t| t.elapsed() < PLAIN_EVERY) {
                return;
            }
            self.last_plain = Some(Instant::now());
        }
        self.write(rows);
    }

    fn finish(&mut self, rows: &[TorrentRow]) {
        if !self.tty {
            self.write(rows);
        }
    }

    fn write(&mut self, rows: &[TorrentRow]) {
        self.buf.clear();
        if self.tty {
            // Autowrap off, so a line wider than the terminal stays one line and the
            // cursor-up count below stays right.
            self.buf.push_str("\x1b[?7l");
            if self.drawn_lines > 0 {
                let _ = write!(self.buf, "\x1b[{}A\x1b[J", self.drawn_lines);
            }
        }
        for row in rows {
            line(&mut self.buf, row);
            self.buf.push('\n');
        }
        if self.tty {
            self.buf.push_str("\x1b[?7h");
        }
        self.drawn_lines = rows.len();
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(self.buf.as_bytes());
        let _ = stdout.flush();
    }
}

fn line(buf: &mut String, row: &TorrentRow) {
    let name: String = row.name.chars().take(40).collect();
    let _ = write!(buf, "{name:<40} ");
    match &row.state {
        TorrentState::Error(e) => {
            let _ = write!(buf, "error: {e}");
        }
        TorrentState::Resolving => buf.push_str("resolving metadata"),
        state => {
            let _ = write!(
                buf,
                "{:>5.1}%  {} / {}  {}/s  {} {}  eta {}  {}",
                row.fraction() * 100.0,
                Bytes(row.done_bytes),
                Bytes(row.total_bytes),
                Bytes(row.down_bps),
                row.peers,
                if row.peers == 1 { "peer" } else { "peers" },
                Eta(row.eta),
                state.label(),
            );
        }
    }
}
