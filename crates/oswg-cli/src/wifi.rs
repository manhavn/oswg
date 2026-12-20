mod manage;
mod radio;

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use oswg_core::Config;
use radio::{Assignment, Band, Radio};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const RUNTIME: &str = "/run/oswg-wifi";
const PRIMARY: &str = "/etc/hostapd/hostapd.conf";

#[derive(Subcommand)]
pub(super) enum Action {
    /// List wireless devices and allowed AP frequencies by band.
    Status,
    /// Synchronize auxiliary hostapd instances with the available radios (root).
    Reconcile,
    /// Read a single Wi-Fi management request from standard input (root).
    Manage,
}

pub(super) fn run(action: Action) -> Result<()> {
    match action {
        Action::Status => {
            for radio in radio::discover()? {
                radio.report();
            }
            Ok(())
        }
        Action::Reconcile => {
            super::require_root()?;
            let _lock = runtime_lock()?;
            reconcile(&Config::load()?)
        }
        Action::Manage => {
            super::require_root()?;
            manage::run()
        }
    }
}

fn runtime_lock() -> Result<fs::File> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(RUNTIME)?;
    let dir = fs::File::open(RUNTIME)?;
    dir.try_lock()?;
    Ok(dir)
}

fn setting<'a>(conf: &'a str, key: &str) -> Option<&'a str> {
    conf.lines()
        .filter_map(|l| l.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

fn primary_band(conf: &str, cfg: &Config) -> Result<Band> {
    ensure!(
        setting(conf, "interface") == Some(&cfg.wifi.interface)
            && setting(conf, "bridge") == Some(&cfg.network.bridge),
        "primary interface or bridge mismatch"
    );
    ensure!(
        setting(conf, "ssid").is_some_and(|s| !s.is_empty())
            && setting(conf, "country_code") == Some(&cfg.wifi.country)
            && setting(conf, "bss").is_none()
            && setting(conf, "wpa") == Some("2")
            && setting(conf, "wpa_key_mgmt") == Some("WPA-PSK")
            && setting(conf, "rsn_pairwise") == Some("CCMP")
            && (setting(conf, "wpa_passphrase").is_some() || setting(conf, "wpa_psk").is_some()),
        "expected a single WPA2-PSK/CCMP AP with the configured country code"
    );
    match setting(conf, "hw_mode") {
        Some("g") => Ok(Band::Two),
        Some("a") => Ok(Band::Five),
        _ => bail!("unsupported primary hw_mode"),
    }
}

fn render(primary: &str, ap: &Assignment) -> String {
    let mut out = format!(
        "# mac={}\ninterface={}\nhw_mode={}\nchannel={}\n",
        ap.radio.mac,
        ap.radio.iface,
        ap.band.mode(),
        ap.channel
    );
    for line in primary.lines() {
        // Copy security policy as a whole. Never print the resulting config.
        if let Some((key, _)) = line.split_once('=')
            && !matches!(
                key,
                "interface"
                    | "hw_mode"
                    | "channel"
                    | "bssid"
                    | "ht_capab"
                    | "op_class"
                    | "ieee80211ac"
                    | "ieee80211ax"
            )
            && !key.starts_with("vht_")
            && !key.starts_with("he_")
        {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn unit(iface: &str) -> String {
    format!("oswg-radio@{iface}.service")
}

fn systemctl(action: &str, service: &str) -> Result<bool> {
    // The management helper's stdin/stdout may be a client socket.
    let status = Command::new("systemctl")
        .args(["--quiet", action, service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(
        status.success() || (action == "is-active" && matches!(status.code(), Some(3 | 4))),
        "systemctl {action} {service} failed"
    );
    Ok(status.success())
}

type AuxConfigs = BTreeMap<String, String>;

fn existing() -> Result<AuxConfigs> {
    let mut files = BTreeMap::new();
    for file in fs::read_dir(RUNTIME)? {
        let path = file?.path();
        if path.extension().is_some_and(|s| s == "conf")
            && let Some(name) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| radio::safe_name(s))
        {
            files.insert(name.to_string(), fs::read_to_string(path)?);
        }
    }
    Ok(files)
}

fn plan(cfg: &Config, primary: &str, radios: &[Radio], current: &AuxConfigs) -> Result<AuxConfigs> {
    let band = primary_band(primary, cfg)?;
    let mut managed = BTreeMap::new();
    for r in radios {
        if let Some(conf) = current.get(&r.iface)
            && setting(conf, "# mac") == Some(&r.mac)
            && (r.idle || systemctl("is-active", &unit(&r.iface))?)
        {
            managed.insert(&r.iface, conf);
        }
    }
    let owned = |r: &Radio| {
        let conf = managed.get(&r.iface)?;
        match setting(conf, "hw_mode")? {
            "a" => Some(Band::Five),
            "g" => Some(Band::Two),
            _ => None,
        }
    };
    Ok(radio::select(radios, &cfg.wifi.interface, band, owned)
        .into_iter()
        .map(|ap| (ap.radio.iface.clone(), render(primary, &ap)))
        .collect())
}

fn bridge_ready(cfg: &Config) -> bool {
    cfg.network.mode == "bridge"
        && radio::safe_name(&cfg.network.bridge)
        && Path::new("/sys/class/net")
            .join(&cfg.network.bridge)
            .join("bridge")
            .is_dir()
}

fn reconcile(cfg: &Config) -> Result<()> {
    let current = existing()?;
    let desired = if cfg.wifi.enabled && bridge_ready(cfg) {
        let primary = fs::read_to_string(PRIMARY).context(PRIMARY)?;
        plan(cfg, &primary, &radio::discover()?, &current)?
    } else {
        AuxConfigs::new()
    };
    Changes::default().sync_aux(&current, &desired)
}

fn install(path: &Path, content: Option<&str>, mode: u32) -> Result<()> {
    let Some(content) = content else {
        return Ok(fs::remove_file(path)?);
    };
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(content.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    Ok(result?)
}

// Keep previous contents in memory only. Record successful writes and attempted
// service transitions separately: even a failed restart can stop a working AP.
#[derive(Default)]
struct Changes<'a> {
    files: Vec<(PathBuf, Option<&'a str>, u32)>,
    services: Vec<(String, bool)>,
}

impl<'a> Changes<'a> {
    fn write(
        &mut self,
        path: PathBuf,
        before: Option<&'a str>,
        after: Option<&str>,
        mode: u32,
    ) -> Result<()> {
        if before != after {
            install(&path, after, mode)?;
            self.files.push((path, before, mode));
        }
        Ok(())
    }

    fn service(&mut self, name: String, action: &str) -> Result<()> {
        let active = systemctl("is-active", &name)?;
        let result = systemctl(action, &name);
        self.services.push((name, active));
        result.map(|_| ())
    }

    fn sync_aux(&mut self, current: &'a AuxConfigs, desired: &AuxConfigs) -> Result<()> {
        let path = |iface: &str| Path::new(RUNTIME).join(format!("{iface}.conf"));
        for (iface, conf) in current {
            if !desired.contains_key(iface) {
                self.service(unit(iface), "stop")?;
                self.write(path(iface), Some(conf), None, 0o600)?;
            }
        }
        for (iface, conf) in desired {
            let before = current.get(iface);
            if before != Some(conf) {
                self.write(path(iface), before.map(String::as_str), Some(conf), 0o600)?;
            } else if systemctl("is-active", &unit(iface))? {
                continue;
            }
            self.service(unit(iface), "restart")?;
        }
        Ok(())
    }

    fn rollback(self) -> bool {
        let mut ok = true;
        for (path, content, mode) in self.files.into_iter().rev() {
            ok &= install(&path, content, mode).is_ok();
        }
        for (name, active) in self.services {
            ok &= systemctl(if active { "restart" } else { "stop" }, &name).is_ok();
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_restores_files_and_removes_new_auxiliary_credentials() {
        let dir = std::env::temp_dir().join(format!("oswg-wifi-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let primary = dir.join("primary.conf");
        let aux = dir.join("aux.conf");
        let gateway = dir.join("gateway.toml");
        fs::write(&primary, "old").unwrap();
        fs::write(&gateway, "before").unwrap();
        let mut changes = Changes::default();
        changes
            .write(primary.clone(), Some("old"), Some("new"), 0o600)
            .unwrap();
        changes
            .write(aux.clone(), None, Some("new"), 0o600)
            .unwrap();
        changes
            .write(gateway.clone(), Some("before"), Some("after"), 0o644)
            .unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(fs::read_to_string(&primary).unwrap(), "new");
        assert_eq!(mode(&primary), 0o600);
        assert_eq!(mode(&aux), 0o600);
        assert_eq!(mode(&gateway), 0o644);
        assert!(changes.rollback());
        assert_eq!(fs::read_to_string(&primary).unwrap(), "old");
        assert_eq!(fs::read_to_string(&gateway).unwrap(), "before");
        assert!(!aux.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn auxiliary_ap_keeps_security_and_bridge_but_not_primary_radio_settings() {
        let cfg = Config::default();
        let primary = "interface=wlan0\nbridge=br0\nssid=Test LAN\ncountry_code=VN\nhw_mode=g\nchannel=1\nwpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase=test-only=pass\nbssid=02:00:00:00:00:01\n";
        assert_eq!(primary_band(primary, &cfg).unwrap(), Band::Two);
        assert!(primary_band(&primary.replace("wpa=2", "wpa=0"), &cfg).is_err());
        assert!(primary_band(&primary.replace("br0", "docker0"), &cfg).is_err());
        let radio = Radio {
            iface: "wlan1".into(),
            mac: "02:00:00:00:00:02".into(),
            phy: "phy1".into(),
            idle: true,
            channels: Default::default(),
        };
        let result = render(
            primary,
            &Assignment {
                radio: &radio,
                band: Band::Five,
                channel: 36,
            },
        );
        for key in [
            "bridge",
            "ssid",
            "wpa_passphrase",
            "wpa_key_mgmt",
            "rsn_pairwise",
            "country_code",
        ] {
            assert_eq!(setting(&result, key), setting(primary, key));
        }
        assert_eq!(setting(&result, "bssid"), None);
        assert_eq!(setting(&result, "interface"), Some("wlan1"));
        assert_eq!(setting(&result, "channel"), Some("36"));
        assert_eq!(setting(&result, "hw_mode"), Some("a"));
        assert!(!result.lines().any(|line| line == "channel=1"));
    }
}
