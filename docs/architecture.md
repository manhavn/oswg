# Architecture

M0 uses a small Rust workspace:

- `oswg-core`: configuration model and read-only diagnostics.
- `oswg-api`: Axum server and embedded static CMS.
- `oswg-cli`: Clap commands and systemd integration.

The authenticated dashboard manages Wi-Fi on an existing bridge. `oswg wifi reconcile` manages auxiliary hostapd services. The primary AP remains under the distribution's hostapd service.

## Network design target

Intended topology: upstream router -> Ethernet `eth0` -> Linux bridge `br0` -> Wi-Fi AP interface. DHCP remains on the upstream router. This requires verifying the selected radio/driver supports the required AP bridge mode (often four-address/WDS behavior); a normal AP interface is not automatically transparent-bridge capable.

## Privilege boundary

The loopback HTTP service runs as `oswg` and reads the root-owned admin key on each protected request. Systemd restricts the privileged helper socket to `oswg` and root. Each helper receives one status, apply or key rotation request on stdin and returns JSON on stdout. The browser cannot choose commands, network interfaces or files.
