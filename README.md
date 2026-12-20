# rusTorrent

A small BitTorrent client for macOS, Windows, and Linux. Download and seed torrents from the desktop or the command line. Built in Rust with [librqbit](https://github.com/ikatson/rqbit).

![rusTorrent showing sample downloads, progress, and a speed graph for the selected torrent](docs/window.png)

## Install

Choose your platform on the [Releases page](https://github.com/bmikuska46/rust-torrent/releases).

| Platform | Installation |
| --- | --- |
| macOS (Apple Silicon) | Open the `.dmg` and drag rusTorrent to Applications. |
| Windows (x64) | Run the standalone `.exe`. It includes the desktop app only. |
| Ubuntu / Debian (amd64) | Run `sudo apt install ./rusTorrent-linux-amd64.deb` in the download folder. |

The macOS app is not notarized and the Windows app is unsigned. You may see a warning on first launch.

## Start a download

On macOS, Windows, and Linux (X11 or Wayland), drag a magnet link or a direct torrent download link from your browser into the window. You can also drop one or more `.torrent` files from your file manager. Downloads start in your configured folder.

Use a link to the torrent itself. A link to a web page describing it will fail. You can also paste a magnet link or click **Add torrent** to browse for a file or enter a torrent URL.

Select a torrent to see its speed and peers in **Overview** or check individual progress in **Files**. Click the gear to change the download folder, set speed limits, or turn off seeding.

The app resumes unfinished downloads when it reopens. **Pause** lasts until the next launch. **Stop** keeps a torrent stopped until you resume it.

## Command line

The Linux package includes `rt`. On other platforms, build it from source.

```sh
rt list-files ubuntu.torrent
rt get ubuntu.torrent -o ~/Downloads
```

Run the same download command again to resume. Add `--seed` to keep sharing after the download finishes. Press Ctrl+C to stop.

## Build from source

Install [Rust](https://rustup.rs). On Ubuntu or Debian, install `build-essential`, `pkg-config`, and `libssl-dev` first.

```sh
cargo build --release
./target/release/rt
```

For a CLI-only build, use `cargo build --release --no-default-features`.

See the [reference](docs/reference.md) for packaging, shortcuts, settings, updates, and tests.

## License

[MIT](LICENSE). The bundled fonts have their own [licenses](assets/fonts/).
