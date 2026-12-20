# OS-WiFi Gateway (OSWG)

Rust-first Linux network appliance for Orange Pi and other Linux SBCs.

OSWG includes an authenticated Wi-Fi and Bluetooth dashboard, CLI diagnostics, and systemd helpers for independent Wi-Fi and Bluetooth modules, including hot-plug reconciliation. Initial bridge migration and OTA installation are not automated.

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
oswg wifi status
oswg bluetooth status
oswg serve --host 127.0.0.1 --port 8080
oswg config show
oswg service install --mode auto
oswg service install --mode auto --host 0.0.0.0 --port 28473
oswg service status
oswg service uninstall
```

The `service install` command writes `/etc/systemd/system/oswg.service` and enables it. Run it as root. `--host` and `--port` override the default `127.0.0.1:8080` passed to `oswg serve` and are written into the service unit. Binding to `0.0.0.0` exposes the plain-HTTP listener to the network; keep the default loopback listener behind the TLS reverse proxy unless the network is trusted. For the management dashboard, complete the web setup below before starting the service.

### Mise and systemd

After uploading the release, install the CLI for your account with `mise use -g github:manhavn/oswg@latest`. To select musl explicitly on a glibc host, use `mise use -g 'github:manhavn/oswg[libc=musl]@latest'`.

For systemd (250+), use a **system install**, not a shim under a personal home directory. Install the mise executable system-wide first (for example `/usr/local/bin/mise`). Add the following entry to the `[tools]` section of `/etc/mise/config.toml`, pinning the version you published:

```toml
[tools]
"github:manhavn/oswg" = "0.4.0"
```

```sh
mise install --system github:manhavn/oswg@0.4.0
mise reshim --system
sudo /usr/local/share/mise/shims/oswg service install --mode auto
```

`auto` and `mise` pin the web service to `/usr/local/share/mise/shims/oswg` when that system shim exists. The Wi-Fi and Bluetooth helper units use systemd's `ExecSearchPath` with the same system shim first. A missing shim in `auto` mode falls back to the current standalone executable; `--mode mise` fails if the shim is absent. `--mode standalone` pins the web service to the current executable. Reinstall existing units to adopt the explicit shim path. User shims are not trusted for root services and are hidden by `ProtectHome`.

## Multi-module Wi-Fi and Bluetooth (Linux, systemd)

A kernel driver and firmware must already expose each wireless interface. The helpers do not install drivers or firmware. `oswg wifi status` reports each physical Wi-Fi radio, chipset ID, driver, AP support and usable 2.4/5 GHz channels. `oswg bluetooth status` reports each BlueZ adapter.

For concurrent 2.4/5 GHz APs on a single RTL8851BU radio, apply `packaging/kernel/rtl8851bu-mcc.patch` to the rtl8851bu driver source, build `8851bu.ko` against the running kernel, install it under `/lib/modules/$(uname -r)/updates/`, run `depmod -a`, and add `options 8851bu rtw_country_code=VN rtw_mcc_en=1` to `/etc/modprobe.d/rtl8851bu.conf`. The unpatched driver advertises only one AP and one channel.

Set `[network] mode = "bridge"` with the Ethernet bridge, `[wifi] enabled = true`, and `country` in `/etc/oswg/gateway.toml`. The legacy `interface` and `ssid` fields are only used to migrate the old `/etc/hostapd/hostapd.conf` configuration and to seed default SSIDs. Each detected module gets its own persistent profile:

- `/etc/oswg/wifi-profiles.toml` (root-only, `0600`): interface, MAC, hardware, enabled state, SSID, password and channel per Wi-Fi module. Profiles are keyed by the module MAC, so interface renames preserve them.
- `/etc/oswg/bluetooth-profiles.toml` (root-only, `0600`): HCI name, address, hardware, enabled state, display name, discoverable and pairable flags per Bluetooth adapter. Profiles are keyed by adapter address.

On boot and after a module is plugged in, OSWG restores enabled profiles, leaves disabled ones off and creates an enabled profile for each unknown module. Bluetooth settings are applied per controller through BlueZ; the display name is the adapter alias.

Under **Băng tần và kênh phát**, select 2.4 GHz, 5 GHz or both and choose a channel per band. Clear both boxes and save to stop broadcasting without losing the profile. A module can broadcast on both bands with the same SSID and password only if its driver advertises two APs on two different channels in a single combination. Where the driver pre-registers a companion interface on the same phy, OSWG reuses it for the second band instead of creating another interface. Otherwise selecting one band replaces the other. Separate modules can always select bands independently. Disabled, no-IR and DFS channels are excluded.

Each selected band runs its own `oswg-radio@<interface>.service` hostapd instance with `/run/oswg-wifi/<interface>.conf`. The distribution `hostapd.service` is disabled after migration.

From the extracted archive (or the system mise installation directory), with the system shim or `/usr/local/bin/oswg` installed, run as root:

```sh
install -m 0644 packaging/systemd/oswg-{wifi.service,wifi.timer,radio@.service} /etc/systemd/system/
systemctl daemon-reload
udevadm control --reload-rules
systemctl enable --now oswg-wifi.timer
systemctl start oswg-wifi.service
```

Use `sudo sh packaging/web/install.sh` for the complete installation, including Bluetooth units (`oswg-bt.socket`, `oswg-bt@.service`, `oswg-bt.service`, `oswg-bt.timer`), udev rules (`80-oswg-wifi.rules`, `81-oswg-bluetooth.rules`, `81-oswg-aic8800dc.rules`), management sockets and the web service. The installer disables and removes legacy `hostapd.service` wants links and the old OSWG hostapd drop-in.

Check reconciliation with `journalctl -u oswg-wifi.service -u oswg-bt.service`, `hostapd_cli -s /run/oswg-wifi -p /run/oswg-wifi -i <interface> status`, and `oswg wifi status` / `oswg bluetooth status`. Set `[wifi] enabled = false` and start `oswg-wifi.service` to stop all managed Wi-Fi APs; profiles are retained. Disabling a Bluetooth profile through the dashboard or `oswg bluetooth manage` powers down that adapter while keeping its saved settings.

## Wi-Fi and Bluetooth web management

On a configured bridge, run `sudo sh packaging/web/install.sh`. This installs the management and Bluetooth sockets, starts the web service under the `oswg` account and generates a separate admin key on first install. The key is not the Wi-Fi password.

Use an SSH tunnel (`ssh -N -L 18080:127.0.0.1:8080 root@192.168.110.4`) and open http://127.0.0.1:18080. Retrieve the key with `ssh root@192.168.110.4 'cat /etc/oswg/admin.token'`. For LAN access use a TLS reverse proxy restricted to your management subnet and verify its certificate before entering the key. Never forward the HTTP listener directly to the LAN.

The dashboard shows one card per Wi-Fi module (SSID, channel, password, enabled state and live AP/station status) and one card per Bluetooth module (enabled, display name, discoverable, pairable and powered state). Saving a changed Wi-Fi SSID, channel or password briefly interrupts that module; leave the password empty to keep it. If you change an SSID or password, reconnect clients with the new settings. Keep Ethernet access available. Use **Đổi khóa** to change the admin key (8–64 printable ASCII characters, no spaces). All sessions must sign in again. This does not restart Wi-Fi or Bluetooth.

## Web updates

After signing in, choose **Kiểm tra cập nhật** under **Phiên bản OSWG**, then confirm the offered stable release. The page reconnects after the service restarts. No Wi-Fi settings are rewritten.

The **Phiên bản đã cài** list shows installed versions, sizes and protection badges, and lets you remove old ones with **Gỡ**. The running version, the version pinned in `/etc/mise/config.toml`, `latest` and custom aliases are protected. Automatic version prefixes such as `0.1` do not block removal. When the system pin matches the running version, a stale `global` link does not block removal either. Removal uses `mise uninstall` through the privileged updater socket and does not restart OSWG or Wi-Fi.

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

To package just one target, run `./scripts/package-release.sh 0.4.0 aarch64-unknown-linux-gnu` after building it. The separate `release.sh` command publishes a **single** archive via `gh`; do not run it for manual multi-platform uploads.

## Security and networking notes

- Keep the HTTP listener on `127.0.0.1`. API requests other than health require a bearer key. No endpoint accepts shell commands. Wi-Fi and Bluetooth credentials live in root-only profile files (`0600`); runtime hostapd configs are also root-only.
- The helper never migrates Ethernet. Moving SSH from `eth0` to a bridge requires a separate migration with timed rollback.
- In AP bridge mode, the upstream router should provide DHCP. Do not run a second DHCP server on OSWG.
- Wi-Fi four-address/WDS bridging support depends on the actual chipset, driver, and client compatibility. Hardware must be identified before implementing the production bridge path.
- OTA is a planned milestone only. Release assets will require signature verification against a pinned public key before installation.

## Layout

```text
crates/oswg-core  shared configuration and diagnostics
crates/oswg-api   Axum HTTP API and embedded CMS
crates/oswg-cli   CLI and service installer, Wi-Fi/Bluetooth reconcilers
web/              static dashboard source
configs/          default configuration
packaging/        systemd units, udev rules and web installer
scripts/          local build and release scripts
```

## License

MIT. See `LICENSE`.
