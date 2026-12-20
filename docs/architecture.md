# Architecture

M0 uses a small Rust workspace:

- `oswg-core`: configuration model and read-only diagnostics.
- `oswg-api`: Axum server and embedded static CMS.
- `oswg-cli`: Clap commands, systemd integration, Wi-Fi/Bluetooth reconcilers.

The authenticated dashboard manages per-module Wi-Fi and Bluetooth profiles on an existing bridge. `oswg wifi reconcile` starts one `oswg-radio@<interface>.service` hostapd instance per selected band; legacy `hostapd.service` is stopped. A second band uses a virtual AP on the same physical radio only when the driver permits two APs on distinct channels, reusing a driver-provided companion interface when present. RTL8851BU concurrent AP+AP operation requires the MCC driver patch under `packaging/kernel/`; the stock driver advertises one AP and one channel. Clearing both bands disables the profile without deleting it. `oswg bluetooth reconcile` scans BlueZ adapters and applies each saved Bluetooth profile through per-controller D-Bus properties.

Profiles are keyed by stable module identity: Wi-Fi by module MAC (`wifi-<mac>`) and Bluetooth by adapter address (`bt-<address>`). A replug or interface/HCI rename updates the runtime path in the saved profile without losing enabled state, credentials or settings. Unknown modules get a new enabled profile with unique Wi-Fi defaults and default Bluetooth flags.

## Network design target

Intended topology: upstream router -> Ethernet `eth0` -> Linux bridge `br0` -> Wi-Fi AP interface. DHCP remains on the upstream router. This requires verifying the selected radio/driver supports the required AP bridge mode (often four-address/WDS behavior); a normal AP interface is not automatically transparent-bridge capable.

## Privilege boundary

The loopback HTTP service runs as `oswg` and reads the root-owned admin key on each protected request. Systemd restricts the privileged helper sockets (`/run/oswg-manage.sock` and `/run/oswg-bt.sock`) to `oswg` and root. Each helper receives one status, apply or key rotation request on stdin and returns JSON on stdout. The browser cannot choose commands, network interfaces, D-Bus object paths or files. Wi-Fi and Bluetooth profiles are stored in root-only `0600` TOML files under `/etc/oswg`; hostapd configs are generated as root-only files under `/run/oswg-wifi`.
