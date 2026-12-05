#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

echo ">>> Cleaning & building apps/desktop frontend..."
rm -rf apps/desktop/dist
(
  cd apps/desktop
  if [ ! -d "node_modules" ]; then
    npm install
  fi
  npm run build
)

test -f "apps/desktop/dist/index.html" || {
  echo "ERROR: apps/desktop/dist/index.html missing after frontend build" >&2
  exit 1
}

echo ">>> Building whoosh-desktop (release)..."
cargo build --release -p whoosh-desktop

APP_DIR="$ROOT_DIR/dist/macos/whoosh!.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources/dist"

cp "$ROOT_DIR/target/release/whoosh-desktop" "$APP_DIR/Contents/MacOS/whoosh-desktop"
chmod +x "$APP_DIR/Contents/MacOS/whoosh-desktop"
cp -R "$ROOT_DIR/apps/desktop/dist/." "$APP_DIR/Contents/Resources/dist/"
if [ -f "$ROOT_DIR/apps/desktop/src-tauri/icons/AppIcon.icns" ]; then
  cp "$ROOT_DIR/apps/desktop/src-tauri/icons/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi

cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>whoosh!</string>
  <key>CFBundleExecutable</key>
  <string>whoosh-desktop</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>app.whoosh.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>whoosh!</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.2.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>whoosh! 需要在局域网中发现并直连附近设备进行高速 P2P 文件传输</string>
  <key>NSBonjourServices</key>
  <array>
    <string>_whoosh._tcp</string>
  </array>
</dict>
</plist>
PLIST

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_DIR"
fi

echo ">>> macOS bundle ready: $APP_DIR"
