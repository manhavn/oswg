use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Band {
    Five,
    Two,
}

#[derive(Clone, Default)]
pub(super) struct Channels {
    ap: bool,
    concurrent: bool,
    two: Vec<u16>,
    five: Vec<u16>,
}

// A single iw combination must permit both two APs and two different
// channels. Limits from separate combinations cannot be combined.
fn permits_two_aps(combination: &str) -> bool {
    fn limit(text: &str) -> bool {
        text.trim_start()
            .strip_prefix("<=")
            .and_then(|s| s.split_whitespace().next())
            .and_then(|n| n.trim_end_matches(',').parse::<u32>().ok())
            .is_some_and(|n| n >= 2)
    }
    combination.split("#{").skip(1).any(|group| {
        group.split_once('}').is_some_and(|(types, rest)| {
            types.split(',').any(|kind| kind.trim() == "AP") && limit(rest)
        })
    }) && combination
        .split_once("total")
        .is_some_and(|(_, rest)| limit(rest))
        && combination
            .split_once("#channels")
            .is_some_and(|(_, rest)| limit(rest))
}

impl Channels {
    pub(super) fn parse(info: &str) -> Self {
        let mut result = Self::default();
        if let Some((_, combinations)) = info.split_once("valid interface combinations:") {
            result.concurrent = combinations.split('*').skip(1).any(permits_two_aps);
        }
        let mut modes = false;
        for line in info.lines().map(str::trim) {
            if !line.starts_with('*') {
                modes = line == "Supported interface modes:";
                continue;
            }
            if modes && line == "* AP" {
                result.ap = true;
            }
            let Some((freq, details)) = line[1..].trim().split_once(" MHz [") else {
                continue;
            };
            let Some((number, flags)) = details.split_once(']') else {
                continue;
            };
            // iw reports whole MHz as either "2412" or "2412.0".
            let freq = freq.strip_suffix(".0").unwrap_or(freq);
            let (Ok(mhz), Ok(channel)) = (freq.parse::<u32>(), number.parse::<u16>()) else {
                continue;
            };
            if [
                "disabled",
                "no IR",
                "no-IR",
                "radar",
                "no 20MHz",
                "passive scan",
            ]
            .iter()
            .any(|flag| flags.contains(flag))
            {
                continue;
            }
            match mhz {
                2412..=2472 => result.two.push(channel),
                5180..=5885 => result.five.push(channel),
                _ => (),
            }
        }
        result
    }

    pub(super) fn allowed(&self, band: Band) -> &[u16] {
        match band {
            _ if !self.ap => &[],
            Band::Two => &self.two,
            Band::Five => &self.five,
        }
    }

    pub(super) fn bands(&self) -> (Vec<u16>, Vec<u16>) {
        (
            self.allowed(Band::Two).to_vec(),
            self.allowed(Band::Five).to_vec(),
        )
    }

    pub(super) fn concurrent(&self) -> bool {
        self.ap && self.concurrent && !self.two.is_empty() && !self.five.is_empty()
    }

    pub(super) fn supports_pair(&self, a: u16, b: u16) -> bool {
        self.concurrent()
            && ((self.two.contains(&a) && self.five.contains(&b))
                || (self.five.contains(&a) && self.two.contains(&b)))
    }

    pub(super) fn is_ap_supported(&self) -> bool {
        self.ap
    }
}

#[derive(Clone)]
pub(super) struct Radio {
    pub iface: String,
    pub phy: String,
    pub mac: String,
    pub idle: bool,
    pub channels: Channels,
    pub device: String,
    pub driver: String,
    pub hardware: String,
}

fn attribute(path: &Path, name: &str) -> Option<String> {
    fs::read_to_string(path.join(name))
        .ok()
        .map(|s| s.trim().to_owned())
}

pub(super) fn identity(iface: &str) -> (String, String) {
    let Ok(device) = fs::canonicalize(format!("/sys/class/net/{iface}/device")) else {
        return ("unknown".into(), "unknown".into());
    };
    let driver = |p: &Path| {
        fs::read_link(p.join("driver"))
            .ok()?
            .file_name()?
            .to_str()
            .map(String::from)
    };
    let mut name = driver(&device);
    // Some vendor drivers attach the phy to the USB device, not its interface.
    if name.as_deref() == Some("usb") {
        let prefix = format!(
            "{}:",
            device.file_name().unwrap_or_default().to_string_lossy()
        );
        if let Ok(entries) = device.read_dir() {
            name = entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
                .filter_map(|e| driver(&e.path()))
                .find(|d| d != "btusb");
        }
    }
    let id = device.ancestors().find_map(|p| {
        if let (Some(v), Some(d)) = (attribute(p, "idVendor"), attribute(p, "idProduct")) {
            return Some(format!(
                "{v}:{d} {}",
                attribute(p, "product").unwrap_or_default()
            ));
        }
        Some(format!(
            "{}:{}",
            attribute(p, "vendor")?,
            attribute(p, "device")?
        ))
    });
    (
        id.unwrap_or_else(|| "unknown".into()),
        name.unwrap_or_else(|| "unknown".into()),
    )
}

/// Stable hardware identity for a sysfs device (USB/PCI path).
pub(crate) fn hardware_id(device: &Path) -> String {
    for p in device.ancestors() {
        if let (Some(v), Some(d)) = (attribute(p, "idVendor"), attribute(p, "idProduct")) {
            let serial = attribute(p, "serial").filter(|s| !s.is_empty());
            let fallback = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .replace('.', "_");
            return format!("usb:{v}:{d}:{}", serial.unwrap_or(fallback));
        }
        if let (Some(v), Some(d)) = (attribute(p, "vendor"), attribute(p, "device")) {
            return format!(
                "pci:{v}:{d}:{}",
                p.file_name().unwrap_or_default().to_string_lossy()
            );
        }
    }
    "unknown".into()
}

impl Radio {
    pub fn report(&self) {
        let id = &self.device;
        let driver = &self.driver;
        println!(
            "{} {} device={} driver={} AP={} 2.4GHz={:?} 5GHz={:?} idle={}",
            self.iface,
            self.phy,
            id,
            driver,
            self.channels.ap,
            self.channels.two,
            self.channels.five,
            self.idle
        );
    }
}

pub(super) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn iw(args: &[&str]) -> Result<String> {
    let out = Command::new("iw")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .context("running iw")?;
    ensure!(
        out.status.success(),
        "iw {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn ip(args: &[&str]) -> Result<()> {
    let status = Command::new("ip")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("running ip")?;
    ensure!(status.success(), "ip {args:?} failed");
    Ok(())
}

fn same_phy(a: &Path, b: &Path) -> Result<bool> {
    Ok(fs::canonicalize(a.join("phy80211"))? == fs::canonicalize(b.join("phy80211"))?)
}

fn find_companion(parent: &str, address: &str) -> Result<Option<String>> {
    let net = Path::new("/sys/class/net");
    let parent_path = net.join(parent);
    for entry in fs::read_dir(net)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name != parent
            && safe_name(&name)
            && path.join("phy80211").exists()
            && same_phy(&parent_path, &path)?
            && attribute(&path, "address").is_some_and(|a| a.eq_ignore_ascii_case(address))
        {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

pub(super) fn secondary_name(mac: &str) -> String {
    format!("owg{}", mac.replace(':', ""))
}

fn secondary_address(mac: &str) -> Result<String> {
    let (first, rest) = mac.split_once(':').context("invalid radio MAC")?;
    let first = u8::from_str_radix(first, 16)?;
    // Locally administered unicast address distinct from the parent.
    let prefix = if first & 2 == 0 {
        first | 2
    } else {
        first ^ 0x80
    };
    Ok(format!("{prefix:02x}:{rest}"))
}

pub(super) fn create_secondary(parent: &str, iface: &str, mac: &str) -> Result<bool> {
    ensure!(
        iface == secondary_name(mac) && safe_name(iface),
        "invalid AP interface"
    );
    let net = Path::new("/sys/class/net");
    let address = secondary_address(mac)?;
    let parent_path = net.join(parent);
    ensure!(parent_path.exists(), "parent Wi-Fi interface missing");
    let path = net.join(iface);
    if path.exists() {
        ensure!(
            attribute(&path, "address").as_deref() == Some(address.as_str())
                && same_phy(&parent_path, &path)?,
            "AP interface name already in use"
        );
        return Ok(false);
    }
    // Realtek USB parts register both adapters up front. Rename that
    // existing companion instead of asking the driver for a third adapter.
    if let Some(companion) = find_companion(parent, &address)? {
        let companion_path = net.join(&companion);
        ensure!(
            !companion_path.join("master").exists(),
            "secondary Wi-Fi interface is already in a bridge"
        );
        ip(&["link", "set", "dev", &companion, "down"])?;
        ip(&["link", "set", "dev", &companion, "name", iface])?;
        ensure!(
            attribute(&path, "address").as_deref() == Some(address.as_str())
                && same_phy(&parent_path, &path)?,
            "could not rename companion Wi-Fi interface"
        );
        return Ok(false);
    }
    iw(&[
        "dev",
        parent,
        "interface",
        "add",
        iface,
        "type",
        "__ap",
        "addr",
        &address,
    ])?;
    Ok(true)
}

pub(super) fn remove_secondary(iface: &str, mac: &str, delete: bool) -> Result<()> {
    let path = Path::new("/sys/class/net").join(iface);
    if path.exists() {
        ensure!(
            iface == secondary_name(mac)
                && attribute(&path, "address").as_deref() == Some(secondary_address(mac)?.as_str()),
            "refusing to remove unrelated interface"
        );
        if path.join("master").exists() {
            let _ = ip(&["link", "set", "dev", iface, "nomaster"]);
        }
        let _ = ip(&["link", "set", "dev", iface, "down"]);
        if delete {
            iw(&["dev", iface, "del"])?;
        }
    }
    Ok(())
}

pub(super) fn discover() -> Result<Vec<Radio>> {
    let mut radios = Vec::new();
    for entry in fs::read_dir("/sys/class/net")? {
        let entry = entry?;
        let path = entry.path();
        let Some(index) = attribute(&path, "phy80211/index") else {
            continue;
        };
        let iface = entry.file_name().to_string_lossy().into_owned();
        let phy = format!("phy{index}");
        if !safe_name(&iface)
            || (iface.len() == 15
                && iface.starts_with("owg")
                && iface[3..].bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let mac = attribute(&path, "address").context("reading radio MAC")?;
        let flags = attribute(&path, "flags").context("reading radio flags")?;
        let up = u32::from_str_radix(flags.trim_start_matches("0x"), 16)? & 1 != 0;
        let idle = !up
            && !path.join("master").exists()
            && iw(&["dev", &iface, "info"])?
                .lines()
                .any(|l| l.trim() == "type managed");
        let channels = Channels::parse(&iw(&["phy", &phy, "info"])?);
        let (device, driver) = identity(&iface);
        let hardware = fs::canonicalize(format!("/sys/class/net/{iface}/device"))
            .map(|p| hardware_id(&p))
            .unwrap_or_else(|_| "unknown".into());
        radios.push(Radio {
            iface,
            phy,
            mac,
            idle,
            channels,
            device,
            driver,
            hardware,
        });
    }
    // A physical radio can expose several virtual interfaces; manage one only.
    // Prefer the interface whose address matches the phy's permanent address;
    // the companion adapter created by Realtek uses a locally administered MAC.
    let mut by_phy: std::collections::BTreeMap<String, Vec<Radio>> =
        std::collections::BTreeMap::new();
    for radio in radios {
        by_phy.entry(radio.phy.clone()).or_default().push(radio);
    }
    let mut radios = Vec::new();
    for (phy, mut group) in by_phy {
        let phy_mac = fs::read_to_string(format!("/sys/class/ieee80211/{phy}/macaddress"))
            .ok()
            .map(|s| s.trim().to_owned());
        group.sort_by_key(|radio| {
            let matches_phy = phy_mac
                .as_deref()
                .is_some_and(|mac| mac.eq_ignore_ascii_case(&radio.mac));
            (!matches_phy, radio.iface.clone())
        });
        radios.push(group.remove(0));
    }
    radios.sort_by(|a, b| a.iface.cmp(&b.iface));
    Ok(radios)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn radio(name: &str, freqs: &str) -> Radio {
        Radio {
            iface: name.into(),
            phy: name.into(),
            mac: name.into(),
            idle: true,
            device: "test".into(),
            driver: "test".into(),
            hardware: "test".into(),
            channels: Channels::parse(&format!(
                "Supported interface modes:\n * managed\n * AP\nBand 1:\n{freqs}"
            )),
        }
    }

    #[test]
    fn companion_address_is_locally_administered_and_distinct() {
        assert_eq!(
            secondary_address("90:de:80:8c:61:4d").unwrap(),
            "92:de:80:8c:61:4d"
        );
        assert_eq!(
            secondary_address("02:00:00:00:00:01").unwrap(),
            "82:00:00:00:00:01"
        );
    }

    #[test]
    fn concurrent_bands_require_two_aps_and_two_channels_in_one_combination() {
        let info = "Supported interface modes:\n * AP\nBand 1:\n * 2412 MHz [1]\n * 2437 MHz [6]\n * 5180 MHz [36]\nvalid interface combinations:\n";
        let single = Channels::parse(&format!(
            "{info} * #{{ AP, P2P-GO }} <= 1,\n total <= 2, #channels <= 2\n * #{{ AP }} <= 2, total <= 2, #channels <= 1"
        ));
        assert!(!single.concurrent());
        let dual = Channels::parse(&format!(
            "{info} * #{{ managed }} <= 1, #{{ AP, P2P-GO }} <= 2,\n total <= 3, #channels <= 2"
        ));
        assert!(dual.supports_pair(1, 36) && dual.supports_pair(36, 6));
        assert!(!dual.supports_pair(1, 6));
        assert!(!dual.supports_pair(36, 11));
        assert!(!permits_two_aps(
            "#{ AP/VLAN } <= 2, total <= 2, #channels <= 2"
        ));
    }

    #[test]
    fn recognizes_armbian_iw_decimal_frequencies() {
        let r = radio(
            "usb",
            "\t\t\t* 2412.0 MHz [1] (20.0 dBm)\n\t\t\t* 5180.0 MHz [36] (no IR)\n\t\t\t* 5200.0 MHz [40] (17.0 dBm)",
        );
        assert_eq!(r.channels.allowed(Band::Two), [1]);
        assert_eq!(r.channels.allowed(Band::Five), [40]);
    }

    #[test]
    fn excludes_restricted_channels_and_non_ap_radios() {
        let c = Channels::parse(
            "Supported interface modes:\n * AP/VLAN\nSupported TX frame types:\n * AP\n * 5180 MHz [36] (20.0 dBm)",
        );
        assert!(c.allowed(Band::Five).is_empty());
        let r = radio(
            "usb",
            "* 5180 MHz [36] (disabled)\n* 5200 MHz [40] (no IR)\n* 5220 MHz [44] (radar detection)\n* 5240 MHz [48] (20.0 dBm)\n* 5955 MHz [1] (20.0 dBm)",
        );
        assert_eq!(r.channels.allowed(Band::Five), [48]);
        assert!(r.channels.allowed(Band::Two).is_empty());
    }

    #[test]
    fn manual_channels_include_non_preferred_but_not_restricted_frequencies() {
        let r = radio(
            "main",
            "* 2417 MHz [2]\n* 2422 MHz [3] (no-IR)\n* 2432 MHz [5] (passive scan)\n* 5180 MHz [36]",
        );
        assert_eq!(r.channels.allowed(Band::Two), [2]);
        assert_eq!(r.channels.allowed(Band::Five), [36]);
    }
}
