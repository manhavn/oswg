mod manage;
mod profiles;
pub(crate) mod radio;

use anyhow::{Result, ensure};
use clap::Subcommand;
use oswg_core::Config;
use radio::Radio;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const RUNTIME: &str = "/run/oswg-wifi";

#[derive(Subcommand)]
pub(super) enum Action {
    /// List wireless devices and allowed AP frequencies by band.
    Status,
    /// Synchronize per-module Wi-Fi profiles and hostapd instances (root).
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
            manage::reconcile_entry(&Config::load()?)
        }
        Action::Manage => {
            super::require_root()?;
            manage::run()
        }
    }
}

pub(super) fn runtime_lock() -> Result<fs::File> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(RUNTIME)?;
    let dir = fs::File::open(RUNTIME)?;
    dir.try_lock()?;
    Ok(dir)
}

pub(super) fn setting<'a>(conf: &'a str, key: &str) -> Option<&'a str> {
    conf.lines()
        .filter_map(|l| l.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

pub(super) fn unit(iface: &str) -> String {
    format!("oswg-radio@{iface}.service")
}

pub(super) fn systemctl(action: &str, service: &str) -> Result<bool> {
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

pub(super) type AuxConfigs = BTreeMap<String, String>;

pub(super) fn existing() -> Result<AuxConfigs> {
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

pub(super) fn bridge_ready(cfg: &Config) -> bool {
    cfg.network.mode == "bridge"
        && radio::safe_name(&cfg.network.bridge)
        && Path::new("/sys/class/net")
            .join(&cfg.network.bridge)
            .join("bridge")
            .is_dir()
}

pub(super) fn install(path: &Path, content: Option<&str>, mode: u32) -> Result<()> {
    let Some(content) = content else {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        };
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

#[derive(Default)]
pub(super) struct Changes {
    files: Vec<(PathBuf, Option<String>, u32)>,
    services: Vec<(String, bool)>,
    created: Vec<(String, String)>,
    removed: Vec<(String, String, String)>,
}

impl Changes {
    pub(super) fn write(
        &mut self,
        path: PathBuf,
        before: Option<&str>,
        after: Option<&str>,
        mode: u32,
    ) -> Result<()> {
        if before != after {
            install(&path, after, mode)?;
            self.files.push((path, before.map(str::to_owned), mode));
        }
        Ok(())
    }

    pub(super) fn service(&mut self, name: String, action: &str) -> Result<()> {
        let active = systemctl("is-active", &name)?;
        let result = systemctl(action, &name);
        self.services.push((name, active));
        result.map(|_| ())
    }

    pub(super) fn sync_aux(&mut self, current: &AuxConfigs, desired: &AuxConfigs) -> Result<()> {
        let path = |iface: &str| Path::new(RUNTIME).join(format!("{iface}.conf"));
        for (iface, conf) in current {
            if !desired.contains_key(iface) {
                self.service(unit(iface), "stop")?;
                if let (Some(parent), Some(mac)) =
                    (setting(conf, "# parent"), setting(conf, "# mac"))
                    && Path::new("/sys/class/net").join(iface).exists()
                {
                    radio::remove_secondary(iface, mac, false)?;
                    self.removed
                        .push((parent.into(), iface.clone(), mac.into()));
                }
                self.write(path(iface), Some(conf), None, 0o600)?;
            }
        }
        for (iface, conf) in desired {
            if let (Some(parent), Some(mac)) = (setting(conf, "# parent"), setting(conf, "# mac"))
                && radio::create_secondary(parent, iface, mac)?
            {
                self.created.push((iface.clone(), mac.into()));
            }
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

    pub(super) fn rollback(self) -> bool {
        let mut ok = true;
        for (path, content, mode) in self.files.into_iter().rev() {
            ok &= install(&path, content.as_deref(), mode).is_ok();
        }
        for (parent, iface, mac) in self.removed {
            ok &= radio::create_secondary(&parent, &iface, &mac).is_ok();
        }
        for (name, active) in self.services.into_iter().rev() {
            ok &= systemctl(if active { "restart" } else { "stop" }, &name).is_ok();
        }
        for (iface, mac) in self.created {
            ok &= radio::remove_secondary(&iface, &mac, true).is_ok();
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
}
