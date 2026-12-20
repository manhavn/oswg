#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Keep the tag, manifest and embedded CLI version in sync.
pkg=$(cargo pkgid --locked -p oswg-cli)
version=${pkg##*[#@]}
requested=${1-$version}
if (( $# > 1 )) || [[ ${requested#v} != "$version" ]]; then
    echo "Usage: $0 [v$version] (set the version in Cargo.toml and update Cargo.lock first)" >&2
    exit 2
fi

targets=(
    x86_64-unknown-linux-gnu
    x86_64-unknown-linux-musl
    aarch64-unknown-linux-gnu
    aarch64-unknown-linux-musl
)
if command -v rustup >/dev/null; then
    rustup target add "${targets[@]}"
fi
build=(cargo zigbuild --locked --release -p oswg-cli)
if command -v mise >/dev/null; then
    export MISE_ACTIVATE_AGGRESSIVE=1
    build=(mise exec zig cargo-zigbuild -- "${build[@]}")
fi

out="dist/releases/v$version"
mkdir -p "$out"
work=$(mktemp -d "$out/.build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
for target in "${targets[@]}"; do
    echo "Building oswg $version for $target"
    "${build[@]}" --target "$target"
    RELEASE_DIR="$work" ./scripts/package-release.sh "$version" "$target"
done
(
    cd "$work"
    sha256sum *.tar.gz > SHA256SUMS
    sha256sum -c SHA256SUMS
)
mv "$work"/*.tar.gz "$work/SHA256SUMS" "$out/"
printf 'Upload the four archives and SHA256SUMS from %s to GitHub Release v%s.\n' "$out" "$version"
