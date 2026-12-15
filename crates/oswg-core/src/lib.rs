use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub system: SystemConfig,
    pub web: WebConfig,
    pub network: NetworkConfig,
    pub wifi: WifiConfig,
    pub update: UpdateConfig,
    pub storage: StorageConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemConfig {
    pub hostname: String,
    pub log_level: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub manager: String,
    pub mode: String,
    pub uplink: String,
    pub bridge: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WifiConfig {
    pub enabled: bool,
    pub interface: String,
    pub ssid: String,
    pub country: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    pub enabled: bool,
    pub channel: String,
    pub provider: String,
    pub repository: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub database: String,
    pub config_dir: String,
    pub data_dir: String,
}

impl Default for SystemConfig {
    fn default() -> Self {
        Self {
            hostname: "oswg-gateway".into(),
            log_level: "info".into(),
        }
    }
}
impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 8080,
        }
    }
}
impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            manager: "systemd-networkd".into(),
            mode: "bridge".into(),
            uplink: "eth0".into(),
            bridge: "br0".into(),
        }
    }
}
impl Default for WifiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interface: "wlan0".into(),
            ssid: "OSWG-Gateway".into(),
            country: "VN".into(),
        }
    }
}
impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            channel: "stable".into(),
            provider: "github".into(),
            repository: "OWNER/os-wifi-gateway".into(),
        }
    }
}
impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            database: "/var/lib/oswg/oswg.db".into(),
            config_dir: "/etc/oswg".into(),
            data_dir: "/var/lib/oswg".into(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path();
        if path.exists() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("read config {}", path.display()))?;
            toml::from_str(&raw).with_context(|| format!("parse config {}", path.display()))
        } else {
            Ok(Self::default())
        }
    }
    pub fn to_pretty_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("OSWG_CONFIG") {
        return PathBuf::from(p);
    }
    let system = PathBuf::from("/etc/oswg/gateway.toml");
    if system.exists() {
        system
    } else {
        PathBuf::from("configs/default.toml")
    }
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub status: String,
    pub detail: String,
}

pub fn diagnostics() -> Vec<Check> {
    let mut out = Vec::new();
    out.push(Check {
        name: "architecture".into(),
        status: "ok".into(),
        detail: std::env::consts::ARCH.into(),
    });
    out.push(Check {
        name: "os".into(),
        status: "ok".into(),
        detail: read_os_release(),
    });
    for (name, args) in [
        ("ip", vec!["-brief", "address"]),
        ("iw", vec!["dev"]),
        ("systemctl", vec!["is-active", "systemd-networkd"]),
    ] {
        out.push(run_check(name, &args));
    }
    out
}

fn read_os_release() -> String {
    fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("PRETTY_NAME="))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".into())
}
fn run_check(program: &str, args: &[&str]) -> Check {
    match Command::new(program).args(args).output() {
        Ok(o) => Check {
            name: format!("{} {}", program, args.join(" ")),
            status: if o.status.success() { "ok" } else { "warning" }.into(),
            detail: String::from_utf8_lossy(&o.stdout).trim().to_string(),
        },
        Err(e) => Check {
            name: program.into(),
            status: "unavailable".into(),
            detail: e.to_string(),
        },
    }
}

pub fn path_is_executable(path: &Path) -> bool {
    path.is_file()
}
