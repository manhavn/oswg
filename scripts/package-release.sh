#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="${1:?Usage: package-release.sh VERSION [TARGET]}"
TARGET="${2:-$(rustc -vV | sed -n 's/^host: //p')}"
BIN="${CARGO_TARGET_DIR:-target}/$TARGET/release/oswg"
if [[ ! -f "$BIN" ]]; then echo "Missing $BIN; build it first." >&2; exit 1; fi
RELEASE_DIR=${RELEASE_DIR:-dist/releases}
mkdir -p "$RELEASE_DIR"
WORK=$(mktemp -d "$RELEASE_DIR/.package.XXXXXXXX")
trap 'rm -rf "$WORK"' EXIT
NAME="oswg-v${VERSION}-${TARGET}"
STAGE="$WORK/$NAME"
mkdir "$STAGE"
install -m 0755 "$BIN" "$STAGE/oswg"
install -m 0644 README.md LICENSE "$STAGE/"
install -Dm 0644 docs/release.md "$STAGE/docs/release.md"
install -Dm 0644 -t "$STAGE/packaging/systemd" packaging/systemd/*
install -Dm 0644 -t "$STAGE/packaging/udev" packaging/udev/*.rules
install -Dm 0644 -t "$STAGE/packaging/kernel" packaging/kernel/rtl8851bu-mcc.patch
install -Dm 0644 -t "$STAGE/packaging/web" packaging/web/management.conf packaging/web/update.py
install -Dm 0755 -t "$STAGE/packaging/web" packaging/web/install.sh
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
ARCHIVE="$RELEASE_DIR/$NAME.tar.gz"
tar -C "$WORK" -czf "$WORK/$NAME.tar.gz" "$NAME"
mv "$WORK/$NAME.tar.gz" "$ARCHIVE"
echo "Packaged: $ARCHIVE"
