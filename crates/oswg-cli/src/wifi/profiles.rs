use super::radio::{Band, Radio};
use anyhow::{Context, Result, ensure};
use oswg_core::Config;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(super) const PATH: &str = "/etc/oswg/wifi-profiles.toml";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WifiProfile {
    pub interface: String,
    pub mac: String,
    pub hardware: String,
    pub enabled: bool,
    pub ssid: String,
    pub password: String,
    pub channel: u16,
    pub secondary_channel: Option<u16>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct WifiProfiles {
    #[serde(default)]
    pub modules: BTreeMap<String, WifiProfile>,
}

pub(super) fn id_for(radio: &Radio) -> String {
    format!("wifi-{}", radio.mac.replace(':', ""))
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
}

pub(super) fn validate_ssid(ssid: &str) -> Result<()> {
    ensure!(
        (1..=32).contains(&ssid.len())
            && ssid.trim() == ssid
            && !ssid.contains('\\')
            && !ssid.chars().any(char::is_control),
        "Tên Wi-Fi phải dài 1–32 byte, không có ký tự điều khiển, dấu \\ hoặc khoảng trắng ở hai đầu."
    );
    Ok(())
}

pub(super) fn validate_password(password: &str) -> Result<()> {
    ensure!(
        (8..=63).contains(&password.len()) && password.bytes().all(|b| (b' '..=b'~').contains(&b)),
        "Mật khẩu phải gồm 8–63 ký tự ASCII in được."
    );
    Ok(())
}

pub(super) fn load() -> Result<WifiProfiles> {
    if !Path::new(PATH).exists() {
        return Ok(WifiProfiles::default());
    }
    let raw = fs::read_to_string(PATH).with_context(|| format!("read {PATH}"))?;
    toml::from_str(&raw).with_context(|| format!("parse {PATH}"))
}

pub(super) fn write_private(path: &str, content: &str, mode: u32) -> Result<()> {
    let path = Path::new(path);
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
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
        let _ = fs::remove_file(&tmp);
    }
    result?;
    Ok(())
}

pub(super) fn serialize(profiles: &WifiProfiles) -> Result<String> {
    Ok(toml::to_string_pretty(profiles)?)
}

pub(super) fn save(profiles: &WifiProfiles) -> Result<()> {
    let raw = serialize(profiles)?;
    write_private(PATH, &raw, 0o600)
}

fn random_password() -> Result<String> {
    let mut bytes = [0u8; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn truncate_ssid(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if out.len() + ch.len_utf8() > 32 {
            break;
        }
        out.push(ch);
    }
    out
}

fn default_ssid(base: &str, used: &BTreeSet<String>) -> String {
    let base = if base.is_empty() {
        "OSWG-Gateway"
    } else {
        base
    };
    for n in 1..1000 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let room = 32usize.saturating_sub(suffix.len());
        let mut head = String::new();
        for ch in base.chars() {
            if head.len() + ch.len_utf8() > room {
                break;
            }
            head.push(ch);
        }
        let candidate = format!("{head}{suffix}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    truncate_ssid(&format!("OSWG-{}", random_suffix()))
}

fn random_suffix() -> String {
    random_password().unwrap_or_else(|_| "Gateway".into())
}

pub(super) fn channel_allowed(radio: &Radio, channel: u16) -> bool {
    radio.channels.allowed(Band::Two).contains(&channel)
        || radio.channels.allowed(Band::Five).contains(&channel)
}

fn default_channel(radio: &Radio, used: &BTreeSet<u16>) -> u16 {
    let preferred: &[(&[u16], Band)] = &[
        (&[36, 40, 44, 48, 149, 153, 157, 161, 165], Band::Five),
        (&[1, 6, 11], Band::Two),
    ];
    for (choices, band) in preferred {
        let allowed = radio.channels.allowed(*band);
        if let Some(channel) = choices
            .iter()
            .find(|c| allowed.contains(c) && !used.contains(c))
        {
            return *channel;
        }
    }
    for band in [Band::Five, Band::Two] {
        if let Some(channel) = radio
            .channels
            .allowed(band)
            .iter()
            .find(|c| !used.contains(c))
        {
            return *channel;
        }
    }
    for band in [Band::Five, Band::Two] {
        if let Some(channel) = radio.channels.allowed(band).first() {
            return *channel;
        }
    }
    1
}

fn legacy_profile(radio: &Radio, cfg: &Config) -> Option<WifiProfile> {
    if radio.iface != cfg.wifi.interface {
        return None;
    }
    let raw = fs::read_to_string("/etc/hostapd/hostapd.conf").ok()?;
    let value = |key: &str| {
        raw.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
    };
    if value("interface") != Some(radio.iface.as_str()) {
        return None;
    }
    let ssid = value("ssid")?.to_owned();
    let password = value("wpa_passphrase")?.to_owned();
    let channel: u16 = value("channel")?.parse().ok()?;
    if validate_ssid(&ssid).is_err() || validate_password(&password).is_err() {
        return None;
    }
    Some(WifiProfile {
        interface: radio.iface.clone(),
        mac: radio.mac.clone(),
        hardware: radio.hardware.clone(),
        enabled: true,
        ssid,
        password,
        secondary_channel: None,
        channel: if channel_allowed(radio, channel) {
            channel
        } else {
            default_channel(radio, &BTreeSet::new())
        },
    })
}

/// Create a default enabled profile for newly plugged modules, preserve existing
/// profiles (including disabled ones), and remember the last interface name.
pub(super) fn ensure(profiles: &mut WifiProfiles, radios: &[Radio], cfg: &Config) -> Result<bool> {
    let mut changed = false;
    let mut used_ssids: BTreeSet<String> =
        profiles.modules.values().map(|p| p.ssid.clone()).collect();
    let mut used_channels: BTreeSet<u16> = profiles
        .modules
        .values()
        .flat_map(|p| std::iter::once(p.channel).chain(p.secondary_channel))
        .collect();
    for radio in radios {
        let id = id_for(radio);
        if let Some(mut profile) = profiles.modules.remove(&id) {
            if profile.interface != radio.iface {
                profile.interface = radio.iface.clone();
                changed = true;
            }
            if profile.mac != radio.mac {
                profile.mac = radio.mac.clone();
                changed = true;
            }
            if profile.hardware != radio.hardware {
                profile.hardware = radio.hardware.clone();
                changed = true;
            }
            for channel in
                std::iter::once(&mut profile.channel).chain(&mut profile.secondary_channel)
            {
                let band = if *channel > 14 { Band::Five } else { Band::Two };
                let allowed = radio.channels.allowed(band);
                if !allowed.contains(channel)
                    && let Some(&replacement) = allowed.first()
                {
                    *channel = replacement;
                    changed = true;
                }
                used_channels.insert(*channel);
            }
            used_ssids.insert(profile.ssid.clone());
            profiles.modules.insert(id, profile);
            continue;
        }
        let imported = legacy_profile(radio, cfg);
        let profile = if let Some(mut profile) = imported {
            profile.hardware = radio.hardware.clone();
            profile
        } else {
            let ssid = default_ssid(&cfg.wifi.ssid, &used_ssids);
            let password = random_password()?;
            let channel = default_channel(radio, &used_channels);
            WifiProfile {
                interface: radio.iface.clone(),
                mac: radio.mac.clone(),
                hardware: radio.hardware.clone(),
                enabled: true,
                ssid,
                password,
                channel,
                secondary_channel: None,
            }
        };
        used_ssids.insert(profile.ssid.clone());
        used_channels.insert(profile.channel);
        profiles.modules.insert(id, profile);
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi::radio::Channels;

    fn radio(name: &str, mac: &str, freqs: &str) -> Radio {
        Radio {
            iface: name.into(),
            phy: name.into(),
            mac: mac.into(),
            idle: true,
            device: "usb".into(),
            driver: "drv".into(),
            hardware: format!("usb:test:{mac}"),
            channels: Channels::parse(&format!(
                "Supported interface modes:\n * managed\n * AP\nBand 1:\n{freqs}"
            )),
        }
    }

    #[test]
    fn new_modules_are_created_enabled_with_unique_defaults() {
        let cfg = Config::default();
        let radios = vec![
            radio(
                "wlan0",
                "00:00:00:00:00:01",
                "* 2412 MHz [1]\n* 5180 MHz [36]",
            ),
            radio("wlan1", "00:00:00:00:00:02", "* 2437 MHz [6]"),
        ];
        let mut profiles = WifiProfiles::default();
        assert!(ensure(&mut profiles, &radios, &cfg).unwrap());
        assert_eq!(profiles.modules.len(), 2);
        let a = &profiles.modules["wifi-000000000001"];
        let b = &profiles.modules["wifi-000000000002"];
        assert!(a.enabled && b.enabled);
        assert_ne!(a.ssid, b.ssid);
        assert_ne!(a.password, b.password);
        assert_eq!(a.channel, 36);
        assert_eq!(b.channel, 6);
        assert!(a.password.len() >= 8 && b.password.len() >= 8);
    }

    #[test]
    fn replug_keeps_configuration_and_disabled_state_while_new_hardware_gets_defaults() {
        let cfg = Config::default();
        let a = radio(
            "wlx-old",
            "00:11:22:33:44:55",
            "* 2412 MHz [1]\n* 5180 MHz [36]",
        );
        let mut profiles = WifiProfiles::default();
        ensure(&mut profiles, std::slice::from_ref(&a), &cfg).unwrap();
        let id = id_for(&a);
        let p = profiles.modules.get_mut(&id).unwrap();
        p.enabled = false;
        p.ssid = "Khach".into();
        p.password = "matkhau123".into();
        p.channel = 6;
        let mut replugged = radio(
            "wlx-new",
            "00:11:22:33:44:55",
            "* 2437 MHz [6]\n* 5180 MHz [36]",
        );
        replugged.hardware = "usb:test:newpath".into();
        assert!(ensure(&mut profiles, std::slice::from_ref(&replugged), &cfg).unwrap());
        let kept = &profiles.modules[&id];
        assert!(!kept.enabled);
        assert_eq!(kept.ssid, "Khach");
        assert_eq!(kept.interface, "wlx-new");
        assert_eq!(profiles.modules.len(), 1);
        let extra = radio("wlan2", "00:11:22:33:44:66", "* 2412 MHz [1]");
        ensure(&mut profiles, std::slice::from_ref(&extra), &cfg).unwrap();
        assert_eq!(profiles.modules.len(), 2);
        assert!(profiles.modules["wifi-001122334466"].enabled);
    }

    #[test]
    fn identical_hardware_with_different_macs_gets_independent_profiles() {
        let cfg = Config::default();
        let mut a = radio("wlan0", "00:11:22:33:44:55", "* 2412 MHz [1]");
        let mut b = radio("wlan1", "00:11:22:33:44:66", "* 2437 MHz [6]");
        a.hardware = "usb:0bda:b851:shared-serial".into();
        b.hardware = a.hardware.clone();
        let mut profiles = WifiProfiles::default();
        ensure(&mut profiles, &[a.clone(), b.clone()], &cfg).unwrap();
        assert_eq!(profiles.modules.len(), 2);
        profiles.modules.get_mut(&id_for(&a)).unwrap().enabled = false;
        profiles.modules.get_mut(&id_for(&a)).unwrap().ssid = "A".into();
        profiles.modules.get_mut(&id_for(&b)).unwrap().ssid = "B".into();
        ensure(&mut profiles, &[a, b], &cfg).unwrap();
        assert_eq!(profiles.modules["wifi-001122334455"].ssid, "A");
        assert!(!profiles.modules["wifi-001122334455"].enabled);
        assert!(profiles.modules["wifi-001122334466"].enabled);
        assert_eq!(profiles.modules["wifi-001122334466"].ssid, "B");
    }

    #[test]
    fn validates_credentials_and_ids() {
        assert!(validate_ssid("Nhà tôi").is_ok());
        assert!(validate_ssid(&"é".repeat(17)).is_err());
        for bad in ["", " a", "a ", "a\\b", "a\nb"] {
            assert!(validate_ssid(bad).is_err());
        }
        for bad in ["1234567", "1234567\n", "1234567é", &"a".repeat(64)] {
            assert!(validate_password(bad).is_err());
        }
        assert!(validate_password(" a=#\\12 ").is_ok());
        assert!(valid_id("wifi-8800c1015dbe"));
        assert!(!valid_id("../etc"));
    }
}
