#!/bin/sh
# Builds build/Refill.app, with the refill CLI in Contents/Helpers. With --install, also copies
# the app to /Applications.
set -eu
cd "$(dirname "$0")/.."
PATH="$HOME/.blood/bin:$PATH"
version=0.1.0

mkdir -p build
blood build app.main -o build/refill-app
blood build refill_cli.main -o build/refill
app="build/Refill.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
mv build/refill-app "$app/Contents/MacOS/Refill"
mv build/refill "$app/Contents/Helpers/refill"
cp assets/Refill.icns "$app/Contents/Resources/Refill.icns"
cp assets/tray.png "$app/Contents/Resources/tray.png"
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
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign -f -s - "$app/Contents/Helpers/refill"
codesign -f -s - "$app"
echo "built $app"

if [ "${1:-}" = "--install" ]; then
  rm -rf /Applications/Refill.app
  ditto "$app" /Applications/Refill.app
  echo "installed /Applications/Refill.app"
fi
