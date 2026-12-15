#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

HOST_TARGET="$(rustc -vV | sed -n 's/^host: //p')"
TARGET="${1:-$HOST_TARGET}"
BIN_TARGET="${TARGET%%.*}"
TARGET_ENV_KEY="CARGO_TARGET_$(printf '%s' "$BIN_TARGET" | tr '[:lower:]-' '[:upper:]_')_LINKER"

echo "Building oswg for $TARGET"

if [[ "$BIN_TARGET" == "$HOST_TARGET" ]]; then
  cargo build -p oswg-cli --release --target "$TARGET"
elif [[ -n "${!TARGET_ENV_KEY:-}" ]]; then
  cargo build -p oswg-cli --release --target "$TARGET"
elif command -v mise >/dev/null 2>&1; then
  MISE_ACTIVATE_AGGRESSIVE=1 mise exec zig cargo-zigbuild -- \
    cargo zigbuild -p oswg-cli --release --target "$TARGET"
elif command -v cargo-zigbuild >/dev/null 2>&1 && command -v zig >/dev/null 2>&1; then
  cargo zigbuild -p oswg-cli --release --target "$TARGET"
elif [[ "$BIN_TARGET" == "aarch64-unknown-linux-gnu" ]] && command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    cargo build -p oswg-cli --release --target "$TARGET"
else
  cat >&2 <<EOF
No cross-linker available for $TARGET.
Install zig and cargo-zigbuild via mise:
  mise install zig cargo-zigbuild
Or install a GNU cross-compiler and set $TARGET_ENV_KEY (for example aarch64-linux-gnu-gcc).
EOF
  exit 1
fi

BIN="target/$BIN_TARGET/release/oswg"
mkdir -p dist
cp "$BIN" dist/oswg
if [[ "$BIN_TARGET" == "$HOST_TARGET" ]]; then
  strip dist/oswg 2>/dev/null || true
elif command -v llvm-strip >/dev/null 2>&1; then
  llvm-strip dist/oswg 2>/dev/null || true
fi
sha256sum dist/oswg > dist/oswg.sha256
printf 'Built: %s\n' "$PWD/dist/oswg"
