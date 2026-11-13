mod cli;
mod fmt;
#[cfg(feature = "gui")]
mod gui;

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let args = cli::Args::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: starting async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    let result = match args.command {
        None => run_gui(&rt, Vec::new()),
        Some(cli::Command::Gui { sources }) => run_gui(&rt, sources),
        Some(command) => rt.block_on(cli::run(command)),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "gui")]
fn run_gui(rt: &tokio::runtime::Runtime, sources: Vec<String>) -> anyhow::Result<ExitCode> {
    gui::run(rt, sources).map(|()| ExitCode::SUCCESS)
}

#[cfg(not(feature = "gui"))]
fn run_gui(_rt: &tokio::runtime::Runtime, _sources: Vec<String>) -> anyhow::Result<ExitCode> {
    anyhow::bail!("this build has no GUI; see `rt --help` for the command-line interface")
}
