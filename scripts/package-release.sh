#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="${1:?Usage: package-release.sh VERSION [TARGET]}"
TARGET="${2:-$(rustc -vV | sed -n 's/^host: //p')}"
BIN="target/$TARGET/release/oswg"
if [[ ! -f "$BIN" ]]; then echo "Missing $BIN; build it first." >&2; exit 1; fi
mkdir -p dist/releases
STAGE="dist/releases/oswg-v${VERSION}-${TARGET}"
rm -rf "$STAGE" && mkdir -p "$STAGE"
install -m 0755 "$BIN" "$STAGE/oswg"
install -m 0644 README.md LICENSE "$STAGE/"
cat > "$STAGE/manifest.json" <<EOF
{
  "name": "oswg",
  "version": "${VERSION}",
  "target": "${TARGET}",
  "channel": "stable",
  "ota_supported": false
}
EOF
(cd "$STAGE" && sha256sum oswg > checksums.txt)
ARCHIVE="dist/releases/oswg-v${VERSION}-${TARGET}.tar.gz"
tar -C "$(dirname "$STAGE")" -czf "$ARCHIVE" "$(basename "$STAGE")"
echo "Packaged: $ARCHIVE"
