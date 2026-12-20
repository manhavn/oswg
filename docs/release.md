# GitHub Releases

1. Update the workspace version in `Cargo.toml`, refresh `Cargo.lock` with `cargo check --workspace`, and commit the changes.
2. Tag the commit (for example, `git tag -a v0.3.1 -m 'OSWG v0.3.1'`) and push with `git push --atomic origin main v0.3.1`.
3. Check **Actions → CI and release**. After formatting, Clippy and tests pass, the tag must match the CLI version. GitHub Actions builds Linux amd64 and arm64 for GNU and musl, verifies `SHA256SUMS` and publishes the four archives and checksums. Rerunning the release job replaces matching assets.
4. After publication, run `mise use -g github:manhavn/oswg@0.3.1` and `mise exec -- oswg version`.

To build locally without publishing, install Rust/rustup, Zig and cargo-zigbuild, then run `./scripts/build-all.sh v0.3.1` and `(cd dist/releases/v0.3.1 && sha256sum -c SHA256SUMS)`.

Keep the signing private key offline. Checksums are not signatures.
