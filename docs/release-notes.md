### Coming from 0.1.0? Update by hand once

Version 0.1.0 cannot update itself. Quit it first, then install this version over it:

- **macOS (Apple Silicon):** open `rusTorrent-macos-arm64.dmg`, drag rusTorrent to Applications and choose Replace.
- **Windows (x64):** replace your old `.exe` with `rusTorrent-windows-x64.exe` and name it `rusTorrent.exe`, so that it can update itself from now on.
- **Ubuntu / Debian (amd64):** run `sudo apt install ./rusTorrent-linux-amd64.deb` in the download folder.

Your torrents and settings stay. Quit 0.1.0 before you start this version, because it does not notice that another copy is running.

### What is new

- **Updates from inside the app.** rusTorrent tells you when a newer version is out and installs it when you click "Update and restart". It checks the signature of every download first. You can turn the check off in Settings.
- **Only one copy runs at a time.** Two copies could overwrite each other's torrent list. If you open the app, a magnet link or a torrent file while rusTorrent runs, it goes to the running window, which comes to the front.
- **Drop links from the browser.** Drag a magnet link or a direct torrent link into the window on macOS, Windows and Linux.
- **A tidier window.** The table, toolbar and details panel have a new compact look, and long folder names are shortened to fit.
- **Security fixes** in the libraries that read web addresses and JSON data.

The macOS app is not notarized and the Windows app is unsigned, so the system may block the first launch. On macOS, click Open Anyway in System Settings under Privacy & Security. On Windows, click More info, then Run anyway.
