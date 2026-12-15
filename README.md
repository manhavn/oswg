# OS-WiFi Gateway (OSWG)

Rust-first Linux network appliance for Orange Pi and other Linux SBCs.

**M0 / v0.1.0 scaffold:** CLI, read-only diagnostics, Axum API, embedded dashboard, TOML configuration, systemd unit generation, and local release scripts. Wi-Fi/bridge mutation and OTA installation are intentionally not implemented yet.

## Current target

- Board: Orange Pi 5
- OS: Armbian Ubuntu 26.04 (reported)
- Kernel: 6.1.172-vendor-rk35xx (reported)
- Architecture: AArch64
- Uplink: Ethernet (`eth0`)
- Intended mode: Wi-Fi AP bridged to Ethernet
- Network manager: `systemd-networkd`

## Development

Install mise, then:

```sh
mise install
cargo check --workspace
cargo test --workspace
cargo run -p oswg-cli -- version
cargo run -p oswg-cli -- doctor
cargo run -p oswg-cli -- serve
```

Open http://127.0.0.1:8080.

## Configuration

The app reads `/etc/oswg/gateway.toml` when present, otherwise `./configs/default.toml`.
Override with `OSWG_CONFIG=/path/to/gateway.toml`.

## CLI

```sh
oswg version
oswg info
oswg doctor
oswg serve --host 127.0.0.1 --port 8080
oswg config show
oswg service install --mode auto
oswg service status
oswg service uninstall
```

The `service install` command writes `/etc/systemd/system/oswg.service` and enables it. Run it with sudo. The service currently runs as root for the initial appliance scaffold; before enabling network mutation in a later milestone, privileged operations will be isolated behind a narrow allowlisted helper and the web/API process will run unprivileged.

### Mise and systemd

When installed through mise, `--mode auto` prefers the `oswg` shim found on PATH and records its absolute path. It also writes the invoking user's HOME and mise-aware PATH into the unit. For production deployments, prefer the standalone release binary. Do not remove or upgrade a mise installation while a systemd unit still points to its shim.

## Local build and release (no CI)

Native build:

```sh
./scripts/build-local.sh
```

ARM64 cross build from another Linux architecture uses `zig` and `cargo-zigbuild` (managed via `mise`), or an AArch64 GNU cross linker (`CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER` / `.cargo/config.toml`):

```sh
mise install zig cargo-zigbuild
rustup target add aarch64-unknown-linux-gnu
./scripts/build-local.sh aarch64-unknown-linux-gnu
# or: mise run build-arm64
```

Package and publish manually:

```sh
./scripts/package-release.sh 0.1.0
./scripts/release.sh 0.1.0
```

`gh` must be installed and authenticated for publishing. The release script does not build; it uploads artifacts produced by the packaging script.

## Security and networking notes

- The HTTP server binds to `127.0.0.1` by default. Do not expose it to a LAN or the Internet until authentication, CSRF protections, and authorization are implemented.
- M0 endpoints are read-only. No command endpoint executes shell commands.
- Do not bridge `eth0` yet. Your current SSH address is assigned to `eth0`; a bridge migration can disconnect remote access. We will implement a validated, timed rollback before changing network configuration.
- In AP bridge mode, the upstream router should provide DHCP. Do not run a second DHCP server on OSWG.
- Wi-Fi four-address/WDS bridging support depends on the actual chipset, driver, and client compatibility. Hardware must be identified before implementing the production bridge path.
- OTA is a planned milestone only. Release assets will require signature verification against a pinned public key before installation.

## Layout

```text
crates/oswg-core  shared configuration and diagnostics
crates/oswg-api   Axum HTTP API and embedded CMS
crates/oswg-cli   CLI and service installer
web/              static dashboard source
configs/          default configuration
packaging/        systemd unit template
scripts/          local build and release scripts
```

## License

MIT. See `LICENSE`.
