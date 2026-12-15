#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="${1:?Usage: release.sh VERSION [TARGET]}"
TARGET="${2:-$(rustc -vV | sed -n 's/^host: //p')}"
ARCHIVE="dist/releases/oswg-v${VERSION}-${TARGET}.tar.gz"
[[ -f "$ARCHIVE" ]] || { echo "Missing $ARCHIVE; run package-release.sh first." >&2; exit 1; }
command -v gh >/dev/null || { echo "GitHub CLI (gh) is required." >&2; exit 1; }
gh release create "v${VERSION}" "$ARCHIVE" --title "OSWG v${VERSION}" --notes "OS-WiFi Gateway ${VERSION} release. Built locally; no CI build was used."
