#!/usr/bin/env bash
set -euo pipefail

# Single-command source build & install for Estado v2 (macOS & Linux / exe.dev).
# Usage:
#   ./scripts/install.sh              # build web + Rust release binary, install binary + agent hooks
#   ./scripts/install.sh --server-only # build & install binary only (skip local AI tool hooks; ideal for exe.dev)
#   ./scripts/install.sh --no-web     # headless API-only build without Node/npm

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SERVER_ONLY=0
NO_WEB=0

for arg in "$@"; do
  case "$arg" in
    --server-only|--no-hooks) SERVER_ONLY=1 ;;
    --no-web) NO_WEB=1 ;;
    -h|--help)
      echo "Usage: ./scripts/install.sh [--server-only] [--no-web]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo (Rust toolchain) is required. Install via https://rustup.rs" >&2
  exit 1
fi

if [[ "$NO_WEB" -eq 0 ]]; then
  if ! command -v npm >/dev/null 2>&1 && [[ -x "${HOME}/.local/node/bin/npm" ]]; then
    export PATH="${HOME}/.local/node/bin:${PATH}"
  fi
  if ! command -v npm >/dev/null 2>&1; then
    echo "error: npm (Node.js) is required to build the embedded Web UI (or pass --no-web for headless API mode)." >&2
    exit 1
  fi
fi

echo "==> Building Estado v2 release binary (build.rs auto-builds clients/app/dist-web when missing or stale)..."
if [[ "$NO_WEB" -eq 1 ]]; then
  ESTADO_NO_WEB=1 cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" -p estado-cli
else
  cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" -p estado-cli
fi

BIN_DIR="${CARGO_HOME:-${HOME}/.cargo}/bin"
mkdir -p "${BIN_DIR}"
TARGET_BIN="${ROOT_DIR}/target/release/estado"
DEST_BIN="${BIN_DIR}/estado"

# Replace via fresh inode (prevents macOS Apple Silicon code-sign cache SIGKILL).
rm -f "${DEST_BIN}"
cp "${TARGET_BIN}" "${DEST_BIN}"
chmod 755 "${DEST_BIN}"

echo "==> Installed ${DEST_BIN}"

if [[ "$SERVER_ONLY" -eq 0 ]]; then
  echo "==> Installing agent skills & hooks..."
  "${DEST_BIN}" install || true
else
  echo "==> Skipping local agent hooks (--server-only)."
fi

echo "==> Done! Run 'estado serve' (local), 'estado serve --lan' (Wi-Fi + Android), or 'estado serve --mode team --bind 0.0.0.0:8000 --public-url https://...' (exe.dev)."
