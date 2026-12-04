#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

NO_KILL=0
for arg in "$@"; do
  case "$arg" in
    --no-kill)
      NO_KILL=1
      ;;
    *)
      echo "Unknown option: $arg (supported: --no-kill)" >&2
      exit 1
      ;;
  esac
done

if [ "$NO_KILL" -eq 0 ]; then
  echo ">>> Stopping any running whoosh desktop/signaling processes..."
  pkill -f "whoosh-desktop" >/dev/null 2>&1 || true
  pkill -f "whoosh-signaling" >/dev/null 2>&1 || true
fi

echo ">>> [1/5] Cleaning & building apps/desktop frontend..."
rm -rf "$ROOT_DIR/apps/desktop/dist"
(
  cd "$ROOT_DIR/apps/desktop"
  if [ ! -d "node_modules" ]; then
    npm install
  fi
  npm run build
)

test -f "$ROOT_DIR/apps/desktop/dist/index.html" || {
  echo "ERROR: apps/desktop/dist/index.html not generated!" >&2
  exit 1
}

if [ -f "$ROOT_DIR/apps/web/package.json" ]; then
  echo ">>> [2/5] Cleaning & building apps/web frontend..."
  rm -rf "$ROOT_DIR/apps/web/dist"
  (
    cd "$ROOT_DIR/apps/web"
    if [ ! -d "node_modules" ]; then
      npm install
    fi
    npm run build
  )
else
  echo ">>> [2/5] Skipping apps/web (no package.json)"
fi

echo ">>> [3/5] Building full Rust workspace (release)..."
cargo build --release --workspace

echo ">>> [4/5] Syncing fresh apps/desktop/dist -> target/release/dist..."
rm -rf "$ROOT_DIR/target/release/dist"
mkdir -p "$ROOT_DIR/target/release/dist"
cp -R "$ROOT_DIR/apps/desktop/dist/." "$ROOT_DIR/target/release/dist/"

if [ "$(uname -s)" = "Darwin" ]; then
  echo ">>> [5/5] Packaging macOS bundle..."
  "$ROOT_DIR/scripts/build-macos.sh"
  BUNDLE_INDEX="$ROOT_DIR/dist/macos/whoosh!.app/Contents/Resources/dist/index.html"
  if ! cmp -s "$ROOT_DIR/apps/desktop/dist/index.html" "$BUNDLE_INDEX"; then
    echo "ERROR: Bundle dist/index.html out of sync with apps/desktop/dist/index.html!" >&2
    exit 1
  fi
  echo ">>> Verified fresh frontend synced in bundle: $BUNDLE_INDEX"
else
  echo ">>> [5/5] Non-macOS host; skipping .app packaging."
fi

echo ">>> ALL BUILDS SUCCEEDED (frontend + Rust workspace + desktop bundle)"
