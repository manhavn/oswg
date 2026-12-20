# OS-WiFi Gateway (OSWG)

Rust-first Linux network appliance for Orange Pi and other Linux SBCs.

OSWG includes an authenticated Wi-Fi dashboard, CLI diagnostics, and an optional systemd helper for hot-plug Wi-Fi radios. Initial bridge migration and OTA installation are not automated.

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

Open http://127.0.0.1:8080. Without the management service and credentials, only the login page and health endpoint are available.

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

The `service install` command writes `/etc/systemd/system/oswg.service` and enables it. Run it as root. For the management dashboard, complete the web setup below before starting the service.

### Mise and systemd

After uploading the release, install the CLI for your account with `mise use -g github:manhavn/oswg@latest`. To select musl explicitly on a glibc host, use `mise use -g 'github:manhavn/oswg[libc=musl]@latest'`.

For systemd (250+), use a **system install**, not a shim under a personal home directory. Install the mise executable system-wide first (for example `/usr/local/bin/mise`). Add the following entry to the `[tools]` section of `/etc/mise/config.toml`, pinning the version you published:

```toml
[tools]
"github:manhavn/oswg" = "0.1.4"
```

```sh
mise install --system github:manhavn/oswg@0.1.4
mise reshim --system
sudo /usr/local/share/mise/shims/oswg service install --mode auto
```

`auto` uses systemd's `ExecSearchPath` to prefer `/usr/local/share/mise/shims/oswg` over `/usr/local/bin/oswg` at startup. The Wi-Fi helper units use the same search order. A missing shim falls back to the standalone install; a broken or unconfigured shim fails rather than downloading tools at boot. `--mode mise` requires the system shim. `--mode standalone` pins the web service to the current executable. Reinstall existing units to pick up the new search order. User shims are not trusted for root services and are hidden by `ProtectHome`.

## Plug & play Wi-Fi (Linux, systemd)

`oswg wifi status` reports each Wi-Fi interface, chipset ID, driver, AP support and usable channels. A kernel driver and firmware must already expose a wireless interface. The helper does not install drivers.

Start with a working WPA2-PSK/CCMP `hostapd.service` on the primary adapter, using `/etc/hostapd/hostapd.conf` (root-only, single SSID, `wpa_passphrase` or `wpa_psk`, country code, bridge). Set `[wifi] enabled = true`, `interface` to the primary name and `[network] mode = "bridge"` with the same bridge in `/etc/oswg/gateway.toml`. Keep the primary service bound to its device for unplug/replug. Leave spare radios unmanaged and down; enabling this feature authorizes OSWG to bridge idle Wi-Fi adapters to the LAN.

From the extracted archive (or the system mise installation directory), with the system shim or `/usr/local/bin/oswg` installed, run as root:

```sh
install -m 0644 packaging/systemd/oswg-{wifi.service,wifi.timer,radio@.service} /etc/systemd/system/
install -m 0644 packaging/udev/80-oswg-wifi.rules /etc/udev/rules.d/
systemctl daemon-reload
udevadm control --reload-rules
systemctl enable --now oswg-wifi.timer
systemctl start oswg-wifi.service
```

OSWG reserves the primary radio for its existing service, prefers a separate 5 GHz AP, and fills a missing 2.4 GHz band when possible. It uses one channel per physical radio, skipping disabled, no-IR and DFS channels. Each extra AP runs as `oswg-radio@<interface>.service` with the primary SSID and credentials. Unplugging it does not restart the primary AP. Device events trigger discovery; the timer also handles delayed driver readiness and changed credentials. Check `journalctl -u oswg-wifi.service` and `hostapd_cli -i <interface> status`. Set `[wifi] enabled = false` and start `oswg-wifi.service` to stop auxiliary APs; manage the primary with `hostapd.service`.

## Wi-Fi web management

On a configured bridge with the primary AP and plug & play installed as above, run `sudo sh packaging/web/install.sh`. This installs the management socket, starts the web service under the `oswg` account and generates a separate admin key on first install. The key is not the Wi-Fi password.

Use an SSH tunnel (`ssh -N -L 18080:127.0.0.1:8080 root@192.168.110.4`) and open http://127.0.0.1:18080. Retrieve the key with `ssh root@192.168.110.4 'cat /etc/oswg/admin.token'`. For LAN access use a TLS reverse proxy restricted to your management subnet and verify its certificate before entering the key. Never forward the HTTP listener directly to the LAN.

The dashboard shows live AP and station status. Saving a changed SSID, channel or password briefly interrupts Wi-Fi; leave the password empty to keep it. If you change the network name or password, reconnect with the new settings. Keep Ethernet access available. Use **Đổi khóa** to change the admin key (8–64 printable ASCII characters, no spaces). All sessions must sign in again. This does not restart Wi-Fi.

## Web updates

After signing in, choose **Kiểm tra cập nhật** under **Phiên bản OSWG**, then confirm the offered stable release. The page reconnects after the service restarts. No Wi-Fi settings are rewritten.

The **Phiên bản đã cài** list shows installed versions, sizes and protection badges, and lets you remove old ones with **Gỡ**. The running version, the version pinned in `/etc/mise/config.toml`, and versions referenced by mise aliases are protected. Removal uses `mise uninstall` through the privileged updater socket and does not restart OSWG or Wi-Fi.

This requires Python 3.11+, `/usr/local/bin/mise`, the system GitHub pin shown above, and the default loopback health endpoint on port 8080. Run `packaging/web/install.sh` as root to install the update socket on existing systems. The updater trusts GitHub Releases for `manhavn/oswg`, verifies the archive against GitHub's SHA-256 digest and compares the installed binary before switching. This is not independent signature verification. A failed restart or health check restores the previous mise pin. Inspect `journalctl -u 'oswg-update@*'` for failures.

## Build and release

GitHub Actions runs only on pushes of `vX.Y.Z` tags. It checks the code, then builds and publishes all four Linux archives and `SHA256SUMS`. Branch pushes and pull requests do not run CI.

Build the four Linux GitHub assets with Rust/rustup, Zig and cargo-zigbuild:

```sh
mise install zig cargo-zigbuild
./scripts/build-all.sh
# equivalent: mise run build-all
```

Local builds write four `.tar.gz` files and `SHA256SUMS` to `dist/releases/v<VERSION>/` without publishing. See [release instructions](docs/release.md).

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

To package just one target, run `./scripts/package-release.sh 0.1.4 aarch64-unknown-linux-gnu` after building it. The separate `release.sh` command publishes a **single** archive via `gh`; do not run it for manual multi-platform uploads.

## Security and networking notes

- Keep the HTTP listener on `127.0.0.1`. API requests other than health require a bearer key. No endpoint accepts shell commands.
- The helper never migrates Ethernet. Moving SSH from `eth0` to a bridge requires a separate migration with timed rollback.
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
