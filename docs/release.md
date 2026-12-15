# Local release workflow

1. Update workspace version and changelog.
2. Run `mise run fmt`, `mise run check`, `mise run test`, and `mise run lint`.
3. Build native or cross target with `scripts/build-local.sh [TARGET]`.
4. Package with `scripts/package-release.sh VERSION TARGET`.
5. Inspect archive and checksums.
6. Publish with `scripts/release.sh VERSION TARGET`.

No GitHub Actions or remote build is used. Keep the signing private key offline. A future OTA client must verify a detached signature against a public key embedded in the installed device image before executing an update.
