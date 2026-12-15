# Architecture

M0 uses a small Rust workspace:

- `oswg-core`: configuration model and read-only diagnostics.
- `oswg-api`: Axum server and embedded static CMS.
- `oswg-cli`: Clap commands and systemd integration.

The CLI and web interface call the same core model. Network changes are deliberately absent in M0. Later, Linux operations should be implemented through typed adapters rather than arbitrary shell execution.

## Network design target

Intended topology: upstream router -> Ethernet `eth0` -> Linux bridge `br0` -> Wi-Fi AP interface. DHCP remains on the upstream router. This requires verifying the selected radio/driver supports the required AP bridge mode (often four-address/WDS behavior); a normal AP interface is not automatically transparent-bridge capable.

## Privilege boundary

M0 service currently uses root for simplicity, but the HTTP listener binds loopback only and exposes read-only endpoints. Before remote administration or network mutation, split the web process from a narrow privileged helper, add authentication/authorization, and restrict helper operations to explicit typed requests.
