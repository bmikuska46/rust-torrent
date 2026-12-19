# rusTorrent

rusTorrent is a small BitTorrent client written in Rust. It has a minimal desktop GUI and a command-line interface. The protocol work is done by [librqbit](https://github.com/ikatson/rqbit).

## Download

Every push to `main` builds the app on GitHub Actions for Ubuntu, Windows and macOS on Apple Silicon. The files are on the run's page under Artifacts. Pushing a tag like `v0.1.0` also publishes them on the [Releases](https://github.com/bmikuska46/rust-torrent/releases) page.

- Ubuntu and other Debian-based distributions: `rusTorrent-linux-amd64.deb`. Install it with `sudo apt install ./rusTorrent-linux-amd64.deb`. This puts `rt` on the PATH, adds rusTorrent to the app menu and registers it for magnet links and `.torrent` files.
- macOS on Apple Silicon: `rusTorrent-macos-arm64.dmg`. Open it and drag rusTorrent onto the Applications folder. The app is not notarized, so macOS blocks the first launch. Open it once, then click Open Anyway in System Settings, Privacy & Security, or run `xattr -dr com.apple.quarantine /Applications/rusTorrent.app`.
- Windows: `rusTorrent-windows-x64.exe`. It is the app itself, with nothing to install, so keep it in a folder of your choice and run it from there. SmartScreen warns about it because it is not signed. Click More info, then Run anyway. The download has no command line; build `rt.exe` from source for that.

## Build

```sh
cargo build --release                        # GUI and CLI, binary at target/release/rt
cargo build --release --no-default-features  # CLI only, no GUI dependencies
```

On Windows, add `--features windows-app` to also get `target/release/rusTorrent.exe`. It is the same program, linked so that it opens without a console window.

### macOS app

```sh
scripts/macos-app.sh               # build rusTorrent.app and install it into /Applications
scripts/macos-app.sh --no-install  # only build target/release/rusTorrent.app
```

Run the script again after changing the code to replace the installed app. The app is signed ad hoc, not with a developer certificate.

### Linux

It builds and runs on macOS and Linux. On Ubuntu and other Debian-based distributions, install the build tools first:

```sh
sudo apt install build-essential pkg-config libssl-dev
```

Rust itself comes from [rustup](https://rustup.rs). The compiler packaged by Ubuntu is too old for this project.

The GUI runs on both X11 and Wayland and needs OpenGL, which every Ubuntu desktop install already has. On a minimal system without a desktop, these are the runtime packages:

```sh
sudo apt install libgl1 libegl1 libxkbcommon0 libxkbcommon-x11-0 libx11-6 libxcursor1 libxi6 libxrandr2 libwayland-client0 libwayland-egl1
```

To build the `.deb` package yourself, install [cargo-deb](https://github.com/kornelski/cargo-deb) with `cargo install cargo-deb`, then run `cargo deb`. The package lands in `target/debian/`.

The file dialogs use the desktop's own picker through xdg-desktop-portal, which Ubuntu desktops ship. The CLI needs none of the GUI packages.

## Command line

The command is `rt`.

```sh
rt get <SOURCE>... [-o DIR] [--seed]
rt list-files <SOURCE>
rt gui [SOURCE]...
```

`SOURCE` is a magnet link, a path to a `.torrent` file, or an http(s) URL of one.

`rt get` shows one progress line per torrent and exits with status 0 when every torrent is complete. With `--seed` it keeps seeding until you press Ctrl-C. Ctrl-C stops cleanly with exit status 130. Run the same command into the same `-o` folder again to resume. Existing data is checked and only the missing pieces are fetched. When stdout is not a terminal, it prints a plain line every 5 seconds instead of redrawing.

`rt list-files` prints a torrent's files and sizes without downloading anything.

## GUI

Run `rt` with no arguments, or `rt gui <SOURCE>...` to open the window with torrents already added. To add a torrent, use any of these:

- Click "+ Add", then paste a magnet link or a `.torrent` URL and press Enter, or pick a file with "Open .torrent...".
- Paste a magnet link anywhere in the window when no text field has focus.
- Drop a `.torrent` file on the window.
- On macOS, click a magnet link in the browser or open a `.torrent` file. The installed app registers itself as the handler for both. If another torrent app already owns them, pick rusTorrent once from the browser's prompt or from the file's Get Info window.

The window is a table of torrents with a toolbar above it and a details panel below it. The toolbar acts on the selected row. Apart from "+ Add", its buttons are icons with a tooltip. The first is Pause, Resume or Retry, depending on the torrent's state. Then come Stop, Show in Finder (Show in folder on Linux) and Remove, which asks whether to keep or delete the downloaded files. Right-click a torrent for the same actions plus Copy magnet link. The Filter field narrows the table by name.

Pause and Stop both halt a torrent until you resume it. They differ when rusTorrent restarts. A paused torrent starts again, and a stopped one stays stopped. Double-click a finished torrent to open it in the file manager. Double-clicking any other torrent opens its details.

The details panel has two tabs. Overview shows state, peers, sizes, speeds, ETA, the folder and the info hash. Files lists each file with its size and progress. The arrow at the right of the panel collapses it to a one-line summary.

Keyboard shortcuts work when no text field has focus. The up and down arrows move the selection, Space runs the first toolbar action, and Delete or Backspace removes. The status bar shows total speeds and the download folder. Click the folder to change it. The window follows the system light or dark setting and redraws about once per second while torrents are active.

The gear button at the right of the toolbar, or Cmd+, (Ctrl+, on Linux), opens Settings:

- Download to. The folder new torrents are saved in.
- Keep seeding to other peers. When this is off, a torrent pauses as soon as it finishes. Resuming a finished torrent by hand keeps it seeding until you pause it again.
- Open rusTorrent when you log in. On macOS this adds `~/Library/LaunchAgents/local.rust-torrent.rusTorrent.plist`, which shows up in System Settings under General, Login Items. On Linux it adds `~/.config/autostart/rustorrent.desktop`. On Windows it adds a `rusTorrent` value under `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`, which shows up in Task Manager under Startup apps. Unticking the box removes the entry. If you move the app, tick the box again so it points at the new place.
- Download limit and Upload limit. Each one is off by default and takes a value in KB/s.
- Port. Off means a free port is picked on every launch. Fixed keeps one port, which helps if you forward it on the router yourself. If the fixed port is taken, rusTorrent falls back to a free one.
- Forward the port on the router (UPnP). On by default.

- Check for new versions. On by default. See Updates below.

Changes save as you make them. Speed limits and seeding apply right away, and port changes apply the next time rusTorrent starts.

### Updates

The GUI checks the [latest release](https://github.com/bmikuska46/rust-torrent/releases/latest) when it starts and every 6 hours after that. When a newer version is out, a bar above the table says so. Click "Update and restart" to install it, or Later to hide the bar until the next version. Torrents pick up where they left off after the restart.

- macOS: the new `rusTorrent.app` replaces the one you started, wherever it is. This needs write access to its folder. An app that macOS runs from a translocated copy, because it was never moved out of Downloads, only gets a Download button.
- Windows: the new `rusTorrent.exe` replaces the one you started. Other file names, such as `rt.exe`, only get a Download button.
- Linux: the new `.deb` is installed with `pkexec apt-get install`, which asks for your password. Only the packaged `/usr/bin/rt` updates itself.
- Builds from source only get a Download button that opens the release page.

Every release file is signed with [minisign](https://jedisct1.github.io/minisign/). rusTorrent carries the public key, `assets/update-key.pub`, and refuses a download whose signature does not match it. The signature also names the version and the file, so an older release or a different file cannot pass as the update.

To publish a release, set `version` in `Cargo.toml`, commit, and push a tag with the same version, such as `v0.2.0`. The build fails if the two differ. The release job signs the files with the secret key stored in the `MINISIGN_SECRET_KEY` repository secret and uploads a `.minisig` file next to each one. A tag with a suffix, such as `v0.3.0-rc.1`, is published as a pre-release, and the app does not offer it.

The key pair was made with `minisign -G -E -W`. Keep that form if you ever replace it: `-E` makes an Ed25519 key that the app can check, and `-W` leaves the secret key without a password, which CI needs. A new key also means replacing `assets/update-key.pub`, and copies built with the old key cannot verify releases signed with the new one.

When you quit and reopen rusTorrent, every torrent comes back in the state you left it. Unfinished downloads continue from where they stopped, paused torrents start again, stopped torrents stay stopped, and links that were still fetching metadata are added again.

The GUI keeps its state in the per-user data folder, which is `~/Library/Application Support/rust-torrent` on macOS and `~/.local/share/rust-torrent` on Linux:

- `session/` holds the torrent list and resume data, so torrents come back after a restart.
- `dht.json` holds the DHT routing table.
- `settings.json` holds the settings above.
- `pending.json` holds torrents that were still being added, such as a magnet link waiting for metadata.
- `stopped.json` holds the info hashes of stopped torrents.

The CLI keeps no state of its own. Resuming works from the files already in the output folder.

## Tests

```sh
cargo test --release
```

The integration tests seed a random multi-file torrent from a local librqbit session. They download it through the app's engine with DHT off and compare the bytes. They also check that the torrent list survives an engine restart, and that a paused torrent starts again after a restart while a stopped one does not.

## License

MIT. See [LICENSE](LICENSE). The bundled Inter and Phosphor fonts keep their own licenses, which are next to them in `assets/fonts/`.
