#!/bin/sh
# Builds target/release/Refill.app. With --install, also copies it to /Applications.
# assets/Refill.icns is generated from assets/icon.svg (see the comment in that file).
set -eu
cd "$(dirname "$0")/.."

cargo build --release -p refill-app
app=target/release/Refill.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/refill-app "$app/Contents/MacOS/Refill"
cp assets/Refill.icns "$app/Contents/Resources/Refill.icns"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Refill</string>
  <key>CFBundleDisplayName</key><string>Refill</string>
  <key>CFBundleIdentifier</key><string>dev.refill.app</string>
  <key>CFBundleExecutable</key><string>Refill</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>Refill</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign -f -s - "$app"
echo "built $app"

if [ "${1:-}" = "--install" ]; then
  rm -rf /Applications/Refill.app
  ditto "$app" /Applications/Refill.app
  echo "installed /Applications/Refill.app"
fi
