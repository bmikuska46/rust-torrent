#!/bin/sh
# Builds rusTorrent.app and installs it into /Applications.
# Usage: scripts/macos-app.sh [--no-install]
set -eu

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
app=target/release/rusTorrent.app
work=target/macos-app

cargo build --release

rm -rf "$app" "$work"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/rt.iconset"
cp target/release/rt "$app/Contents/MacOS/rt"

cat > "$work/icon.swift" <<'EOF'
import AppKit

let size = 1024.0
let image = NSImage(size: NSSize(width: size, height: size))
image.lockFocus()
let tile = NSRect(x: 100, y: 100, width: 824, height: 824)
let shape = NSBezierPath(roundedRect: tile, xRadius: 185, yRadius: 185)
NSGradient(starting: NSColor(srgbRed: 0.33, green: 0.52, blue: 1.0, alpha: 1),
           ending: NSColor(srgbRed: 0.16, green: 0.30, blue: 0.82, alpha: 1))!.draw(in: shape, angle: -90)

NSColor.white.setFill()
let arrow = NSBezierPath()
arrow.move(to: NSPoint(x: 462, y: 760))
arrow.line(to: NSPoint(x: 562, y: 760))
arrow.line(to: NSPoint(x: 562, y: 520))
arrow.line(to: NSPoint(x: 672, y: 520))
arrow.line(to: NSPoint(x: 512, y: 340))
arrow.line(to: NSPoint(x: 352, y: 520))
arrow.line(to: NSPoint(x: 462, y: 520))
arrow.close()
arrow.fill()
NSBezierPath(roundedRect: NSRect(x: 322, y: 250, width: 380, height: 52), xRadius: 26, yRadius: 26).fill()
image.unlockFocus()

let bitmap = NSBitmapImageRep(data: image.tiffRepresentation!)!
try! bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
EOF
swift "$work/icon.swift" "$work/icon.png"
for s in 16 32 128 256 512; do
    sips -z $s $s "$work/icon.png" --out "$work/rt.iconset/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$work/icon.png" --out "$work/rt.iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$work/rt.iconset" -o "$app/Contents/Resources/rt.icns"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>rusTorrent</string>
    <key>CFBundleDisplayName</key><string>rusTorrent</string>
    <key>CFBundleIdentifier</key><string>local.rust-torrent.rt</string>
    <key>CFBundleExecutable</key><string>rt</string>
    <key>CFBundleIconFile</key><string>rt</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key><string>BitTorrent magnet link</string>
            <key>CFBundleURLSchemes</key><array><string>magnet</string></array>
        </dict>
    </array>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>BitTorrent file</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>Owner</string>
            <key>CFBundleTypeExtensions</key><array><string>torrent</string></array>
            <key>LSItemContentTypes</key><array><string>org.bittorrent.torrent</string></array>
        </dict>
    </array>
    <key>UTImportedTypeDeclarations</key>
    <array>
        <dict>
            <key>UTTypeIdentifier</key><string>org.bittorrent.torrent</string>
            <key>UTTypeDescription</key><string>BitTorrent file</string>
            <key>UTTypeConformsTo</key><array><string>public.data</string></array>
            <key>UTTypeTagSpecification</key>
            <dict><key>public.filename-extension</key><array><string>torrent</string></array></dict>
        </dict>
    </array>
</dict>
</plist>
EOF

codesign --force --sign - "$app"

if [ "${1:-}" != "--no-install" ]; then
    # The app was called rt.app before it was renamed.
    rm -rf /Applications/rt.app /Applications/rusTorrent.app
    cp -R "$app" /Applications/rusTorrent.app
    # Registers the magnet: and .torrent handlers now instead of whenever Finder notices the copy.
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f /Applications/rusTorrent.app
    echo "Installed /Applications/rusTorrent.app"
else
    echo "Built $app"
fi
