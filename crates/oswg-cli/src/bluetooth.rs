use anyhow::{Context, Result, anyhow, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
};

use crate::wifi::radio as wifi_radio;

const RUNTIME: &str = "/run/oswg-bt";
const PROFILES: &str = "/etc/oswg/bluetooth-profiles.toml";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";

#[derive(Subcommand)]
pub(super) enum Action {
    /// List Bluetooth adapters and saved state.
    Status,
    /// Scan and reconcile Bluetooth profiles after boot or hotplug (root).
    Reconcile,
    /// Read one Bluetooth management request from stdin (root).
    Manage,
}

unsafe extern "C" {
    fn geteuid() -> u32;
}

fn is_root() -> bool {
    unsafe { geteuid() == 0 }
}

fn root() -> Result<()> {
    ensure!(is_root(), "this operation requires root");
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Profile {
    pub hci: String,
    pub address: String,
    pub hardware: String,
    pub enabled: bool,
    pub name: String,
    pub discoverable: bool,
    pub pairable: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Profiles {
    #[serde(default)]
    modules: BTreeMap<String, Profile>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Module {
    id: String,
    hci: String,
    address: String,
    #[serde(skip)]
    hardware: String,
    device: String,
    driver: String,
    enabled: bool,
    powered: bool,
    name: String,
    discoverable: bool,
    pairable: bool,
    available: bool,
    error: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct AdapterState {
    address: String,
    powered: bool,
    alias: String,
    discoverable: bool,
    pairable: bool,
}

fn attr(path: &Path, key: &str) -> Option<String> {
    fs::read_to_string(path.join(key))
        .ok()
        .map(|s| s.trim().to_owned())
}

fn safe_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 248 && !name.chars().any(char::is_control)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
}

fn profiles_path() -> &'static str {
    PROFILES
}

fn load_profiles() -> Result<Profiles> {
    let path = Path::new(profiles_path());
    if !path.exists() {
        return Ok(Profiles::default());
    }
    let raw = fs::read_to_string(path)?;
    Ok(toml::from_str(&raw)?)
}

fn save_profiles(profiles: &Profiles) -> Result<()> {
    let raw = toml::to_string_pretty(profiles)?;
    let path = Path::new(profiles_path());
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(raw.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    Ok(())
}

fn adapter_index(hci: &str) -> Option<u32> {
    hci.strip_prefix("hci")?.parse().ok()
}

fn dbus_path(hci: &str) -> Result<String> {
    adapter_index(hci).context("invalid Bluetooth adapter name")?;
    Ok(format!("/org/bluez/{hci}"))
}

fn hci_address(sys: &Path, hci: &str) -> String {
    if let Some(a) = attr(sys, "address").filter(|s| !s.is_empty() && s != "00:00:00:00:00:00") {
        return a.to_ascii_lowercase();
    }
    if let Ok(out) = Command::new("hciconfig").arg(hci).output()
        && let Ok(text) = String::from_utf8(out.stdout)
    {
        for line in text.lines() {
            if let Some(rest) = line.split("BD Address:").nth(1)
                && let Some(addr) = rest.split_whitespace().next()
                && addr != "00:00:00:00:00:00"
            {
                return addr.to_ascii_lowercase();
            }
        }
    }
    String::new()
}

fn bus_value(value: &Value) -> Option<&Value> {
    value.get("data")
}

fn query(hci: &str) -> Option<AdapterState> {
    let path = dbus_path(hci).ok()?;
    let out = Command::new("busctl")
        .args([
            "get-property",
            "--json=short",
            "org.bluez",
            &path,
            ADAPTER_IFACE,
            "Address",
            "Powered",
            "Alias",
            "Discoverable",
            "Pairable",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).ok())
        .collect::<Option<_>>()?;
    if lines.len() != 5 {
        return None;
    }
    Some(AdapterState {
        address: bus_value(&lines[0])?.as_str()?.to_ascii_lowercase(),
        powered: bus_value(&lines[1])?.as_bool()?,
        alias: bus_value(&lines[2])?.as_str()?.to_owned(),
        discoverable: bus_value(&lines[3])?.as_bool()?,
        pairable: bus_value(&lines[4])?.as_bool()?,
    })
}

fn set_property(hci: &str, property: &str, signature: &str, value: &str) -> Result<()> {
    let path = dbus_path(hci)?;
    let status = Command::new("busctl")
        .args([
            "set-property",
            "--",
            "org.bluez",
            &path,
            ADAPTER_IFACE,
            property,
            signature,
            value,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    ensure!(
        status.success(),
        "failed to set Bluetooth property {property}"
    );
    Ok(())
}

fn set_bool(hci: &str, property: &str, value: bool) -> Result<()> {
    set_property(hci, property, "b", if value { "true" } else { "false" })
}

fn set_u32(hci: &str, property: &str, value: u32) -> Result<()> {
    set_property(hci, property, "u", &value.to_string())
}

fn scan() -> Result<Vec<Module>> {
    let profiles = load_profiles()?;
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/bluetooth") else {
        return Ok(out);
    };
    for entry in entries.flatten() {
        let hci = entry.file_name().to_string_lossy().into_owned();
        if adapter_index(&hci).is_none() {
            continue;
        }
        let device_path = fs::canonicalize(entry.path().join("device")).unwrap_or_default();
        let usb = device_path
            .ancestors()
            .find(|p| p.join("idVendor").exists());
        let (device, driver) = match usb {
            Some(p) => {
                let v = attr(p, "idVendor").unwrap_or_default();
                let d = attr(p, "idProduct").unwrap_or_default();
                let driver = fs::read_link(device_path.join("driver"))
                    .ok()
                    .and_then(|x| x.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "unknown".into());
                (
                    format!("{v}:{d} {}", attr(p, "product").unwrap_or_default()),
                    driver,
                )
            }
            None => ("unknown".into(), "unknown".into()),
        };
        let state = query(&hci);
        let address = state
            .as_ref()
            .map(|s| s.address.clone())
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| hci_address(&entry.path(), &hci));
        let hardware = usb
            .map(wifi_radio::hardware_id)
            .filter(|id| !id.is_empty() && id != "unknown")
            .unwrap_or_else(|| format!("hci:{hci}"));
        let id = if address.is_empty() {
            format!("bt-{hci}")
        } else {
            format!("bt-{}", address.replace([':', '-'], ""))
        };
        let profile = profiles.modules.get(&id);
        let powered = state.as_ref().is_some_and(|s| s.powered);
        let error = if address.is_empty() {
            Some("Adapter chưa sẵn sàng (cần driver/firmware Bluetooth).".into())
        } else if state.is_none() {
            Some("BlueZ chưa quản lý adapter này.".into())
        } else {
            None
        };
        out.push(Module {
            id,
            hci: hci.clone(),
            address,
            hardware,
            device,
            driver,
            enabled: profile.is_none_or(|p| p.enabled),
            powered,
            name: profile
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("OSWG {}", hci.to_uppercase())),
            discoverable: profile.is_some_and(|p| p.discoverable),
            pairable: profile.is_some_and(|p| p.pairable),
            available: error.is_none(),
            error,
        });
    }
    out.sort_by(|a, b| a.hci.cmp(&b.hci));
    Ok(out)
}

fn ensure_profiles(profiles: &mut Profiles, modules: &[Module]) -> Result<bool> {
    let mut changed = false;
    for module in modules {
        if let Some(p) = profiles.modules.get_mut(&module.id) {
            if p.hci != module.hci {
                p.hci = module.hci.clone();
                changed = true;
            }
            if !module.address.is_empty() && p.address != module.address {
                p.address = module.address.clone();
                changed = true;
            }
            if !module.hardware.is_empty() && p.hardware != module.hardware {
                p.hardware = module.hardware.clone();
                changed = true;
            }
            continue;
        }
        profiles.modules.insert(
            module.id.clone(),
            Profile {
                hci: module.hci.clone(),
                address: module.address.clone(),
                hardware: module.hardware.clone(),
                enabled: true,
                name: if module.name.is_empty() {
                    format!("OSWG {}", module.hci.to_uppercase())
                } else {
                    module.name.clone()
                },
                discoverable: false,
                pairable: false,
            },
        );
        changed = true;
    }
    Ok(changed)
}

fn apply_module(profile: &Profile, module: &Module) -> Result<()> {
    if !module.available {
        return Ok(());
    }
    let state = query(&module.hci).context("Bluetooth adapter is not available")?;
    if !profile.enabled {
        if state.discoverable {
            set_bool(&module.hci, "Discoverable", false)?;
        }
        if state.pairable {
            set_bool(&module.hci, "Pairable", false)?;
        }
        if state.powered {
            set_bool(&module.hci, "Powered", false)?;
        }
        return Ok(());
    }
    if !state.powered {
        set_bool(&module.hci, "Powered", true)?;
    }
    if state.alias != profile.name {
        set_property(&module.hci, "Alias", "s", &profile.name)?;
    }
    if profile.discoverable {
        set_u32(&module.hci, "DiscoverableTimeout", 0)?;
        if !state.discoverable {
            set_bool(&module.hci, "Discoverable", true)?;
        }
    } else if state.discoverable {
        set_bool(&module.hci, "Discoverable", false)?;
    }
    if profile.pairable {
        set_u32(&module.hci, "PairableTimeout", 0)?;
        if !state.pairable {
            set_bool(&module.hci, "Pairable", true)?;
        }
    } else if state.pairable {
        set_bool(&module.hci, "Pairable", false)?;
    }
    Ok(())
}

fn lock_runtime() -> Result<fs::File> {
    fs::create_dir_all(RUNTIME)?;
    let _ = fs::set_permissions(RUNTIME, fs::Permissions::from_mode(0o700));
    let dir = fs::File::open(RUNTIME)?;
    dir.try_lock()?;
    Ok(dir)
}

fn reconcile(profiles: &mut Profiles) -> Result<()> {
    let modules = scan()?;
    if ensure_profiles(profiles, &modules)? {
        save_profiles(profiles)?;
    }
    for module in &modules {
        let Some(profile) = profiles.modules.get(&module.id) else {
            continue;
        };
        if let Err(err) = apply_module(profile, module) {
            tracing::warn!(hci = %module.hci, error = %err, "apply Bluetooth profile failed");
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Status {},
    Reconcile {},
    Apply(Update),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    id: String,
    enabled: bool,
    name: String,
    discoverable: bool,
    pairable: bool,
}

fn execute(request: Request) -> Result<serde_json::Value> {
    let mut profiles = load_profiles()?;
    match request {
        Request::Status {} | Request::Reconcile {} => {
            let _lock = lock_runtime().map_err(|_| anyhow!("Bluetooth đang bận."))?;
            reconcile(&mut profiles)?;
            Ok(serde_json::json!({ "modules": scan()? }))
        }
        Request::Apply(update) => {
            let _lock = lock_runtime().map_err(|_| anyhow!("Bluetooth đang bận."))?;
            if !valid_id(&update.id) {
                return Ok(serde_json::json!({ "error": "Module Bluetooth không hợp lệ." }));
            }
            if !safe_name(&update.name) {
                return Ok(
                    serde_json::json!({ "error": "Tên Bluetooth không hợp lệ (1–248 ký tự, không ký tự điều khiển)." }),
                );
            }
            let modules = scan()?;
            let Some(module) = modules.iter().find(|m| m.id == update.id) else {
                return Ok(serde_json::json!({ "error": "Không tìm thấy module Bluetooth." }));
            };
            let previous = profiles.modules.get(&update.id).cloned();
            let mut profile = previous.unwrap_or_else(|| Profile {
                hci: module.hci.clone(),
                address: module.address.clone(),
                hardware: module.hardware.clone(),
                enabled: true,
                name: update.name.clone(),
                discoverable: false,
                pairable: false,
            });
            profile.enabled = update.enabled;
            profile.name = update.name.clone();
            profile.discoverable = update.discoverable;
            profile.pairable = update.pairable;
            profile.hci = module.hci.clone();
            if !module.address.is_empty() {
                profile.address = module.address.clone();
            }
            if !module.hardware.is_empty() {
                profile.hardware = module.hardware.clone();
            }
            profiles.modules.insert(update.id.clone(), profile.clone());
            save_profiles(&profiles)?;
            if let Err(err) = apply_module(&profile, module) {
                tracing::warn!(hci = %module.hci, error = %err, "apply Bluetooth profile failed");
                return Ok(serde_json::json!({ "error": "Không thể áp dụng cấu hình Bluetooth." }));
            }
            Ok(serde_json::json!({ "modules": scan()? }))
        }
    }
}

pub(super) fn run(action: Action) -> Result<()> {
    match action {
        Action::Status => {
            for m in scan()? {
                println!(
                    "{} {} device={} driver={} enabled={} powered={} name={:?} discoverable={} pairable={} available={} error={:?}",
                    m.hci,
                    m.address,
                    m.device,
                    m.driver,
                    m.enabled,
                    m.powered,
                    m.name,
                    m.discoverable,
                    m.pairable,
                    m.available,
                    m.error
                );
            }
            Ok(())
        }
        Action::Reconcile => {
            root()?;
            let _lock = lock_runtime()?;
            let mut profiles = load_profiles()?;
            reconcile(&mut profiles)
        }
        Action::Manage => {
            root()?;
            let mut input = Vec::new();
            io::stdin().take(4097).read_to_end(&mut input)?;
            ensure!(input.len() <= 4096, "Bluetooth request too large");
            let reply = match serde_json::from_slice::<Request>(&input) {
                Ok(request) => execute(request).unwrap_or_else(|e| {
                    let message = if e.to_string().contains("bận") {
                        "Bluetooth đang bận. Vui lòng thử lại."
                    } else {
                        "Không thể xử lý yêu cầu Bluetooth. Kiểm tra nhật ký oswg-bt."
                    };
                    serde_json::json!({ "error": message })
                }),
                Err(_) => serde_json::json!({ "error": "Yêu cầu Bluetooth không hợp lệ." }),
            };
            let mut output = io::stdout().lock();
            serde_json::to_writer(&mut output, &reply)?;
            output.flush()?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(id: &str, hci: &str, address: &str, hardware: &str) -> Module {
        Module {
            id: id.into(),
            hci: hci.into(),
            address: address.into(),
            hardware: hardware.into(),
            device: "x".into(),
            driver: "btusb".into(),
            enabled: true,
            powered: false,
            name: "x".into(),
            discoverable: false,
            pairable: false,
            available: true,
            error: None,
        }
    }

    #[test]
    fn names_and_persistent_profiles_are_safe() {
        assert!(safe_name("OSWG HCI0"));
        assert!(safe_name(&"é".repeat(124)));
        assert!(!safe_name(""));
        assert!(!safe_name("bad\nname"));
        assert!(!safe_name(&"a".repeat(249)));
        assert!(valid_id("bt-001122334455"));
        assert!(!valid_id("../etc"));
    }

    #[test]
    fn identical_hardware_adapters_keep_independent_profiles() {
        let a = module(
            "bt-001122334455",
            "hci0",
            "00:11:22:33:44:55",
            "usb:0bda:b851:shared-serial",
        );
        let b = module(
            "bt-001122334466",
            "hci1",
            "00:11:22:33:44:66",
            "usb:0bda:b851:shared-serial",
        );
        let mut profiles = Profiles::default();
        ensure_profiles(&mut profiles, &[a.clone(), b.clone()]).unwrap();
        assert_eq!(profiles.modules.len(), 2);
        profiles.modules.get_mut(&a.id).unwrap().enabled = false;
        profiles.modules.get_mut(&a.id).unwrap().name = "A".into();
        profiles.modules.get_mut(&b.id).unwrap().name = "B".into();
        assert!(!ensure_profiles(&mut profiles, &[a.clone(), b.clone()]).unwrap());
        assert!(!profiles.modules[&a.id].enabled);
        assert!(profiles.modules[&b.id].enabled);
        assert_eq!(profiles.modules[&a.id].name, "A");
        assert_eq!(profiles.modules[&b.id].name, "B");
    }

    #[test]
    fn new_adapter_profiles_default_enabled_and_keep_disabled_state() {
        let m = module(
            "bt-001122334455",
            "hci0",
            "00:11:22:33:44:55",
            "usb:0bda:b851:00e04c000001",
        );
        let mut profiles = Profiles::default();
        assert!(ensure_profiles(&mut profiles, std::slice::from_ref(&m)).unwrap());
        assert!(profiles.modules[&m.id].enabled);
        assert_eq!(profiles.modules[&m.id].hardware, m.hardware);
        profiles.modules.get_mut(&m.id).unwrap().enabled = false;
        let mut renamed = m.clone();
        renamed.hci = "hci1".into();
        assert!(ensure_profiles(&mut profiles, std::slice::from_ref(&renamed)).unwrap());
        assert!(!profiles.modules[&m.id].enabled);
        assert_eq!(profiles.modules[&m.id].hci, "hci1");
        assert!(!ensure_profiles(&mut profiles, &[renamed]).unwrap());
    }
}
