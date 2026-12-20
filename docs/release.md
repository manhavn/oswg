# Local release workflow

1. Update workspace version and changelog.
2. Run `mise run fmt`, `mise run check`, `mise run test`, and `mise run lint`.
3. Install rustup, Zig and cargo-zigbuild. Run `./scripts/build-all.sh` or `mise run build-all`. The optional argument `v0.1.1` checks the CLI version; it does not relabel the binary.
4. For version `0.1.1`, verify with `(cd dist/releases/v0.1.1 && sha256sum -c SHA256SUMS)`.
5. Manually upload `SHA256SUMS` and all four `.tar.gz` files in that directory to GitHub Releases under tag `v0.1.1`. No `gh` or CI job is required.
6. After publication, run `mise use -g github:manhavn/oswg@0.1.1` and `mise exec -- oswg version`. See the [GitHub backend](https://mise.jdx.dev/dev-tools/backends/github.html) for asset selection and [system installs](https://mise.jdx.dev/dev-tools/system-installs.html) for shared shims.

No GitHub Actions or remote build is used. Keep the signing private key offline. A future OTA client must verify a detached signature against a public key embedded in the installed device image before executing an update.
