use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Band {
    Five,
    Two,
}

impl Band {
    pub fn mode(self) -> &'static str {
        match self {
            Self::Five => "a",
            Self::Two => "g",
        }
    }
}

#[derive(Default)]
pub(super) struct Channels {
    ap: bool,
    two: Vec<u16>,
    five: Vec<u16>,
}

impl Channels {
    fn parse(info: &str) -> Self {
        let mut result = Self::default();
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

    fn channel(&self, band: Band) -> Option<u16> {
        let available = self.allowed(band);
        let preferred: &[u16] = match band {
            Band::Two => &[1, 6, 11],
            Band::Five => &[36, 40, 44, 48, 149, 153, 157, 161, 165],
        };
        preferred.iter().find(|c| available.contains(c)).copied()
    }
}

pub(super) struct Radio {
    pub iface: String,
    pub phy: String,
    pub mac: String,
    pub idle: bool,
    pub channels: Channels,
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

impl Radio {
    pub fn report(&self) {
        let (id, driver) = identity(&self.iface);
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
        if !safe_name(&iface) {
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
        radios.push(Radio {
            iface,
            phy,
            mac,
            idle,
            channels,
        });
    }
    radios.sort_by(|a, b| a.iface.cmp(&b.iface));
    Ok(radios)
}

pub(super) struct Assignment<'a> {
    pub radio: &'a Radio,
    pub band: Band,
    pub channel: u16,
}

pub(super) fn select<'a>(
    radios: &'a [Radio],
    primary: &str,
    primary_band: Band,
    owned: impl Fn(&Radio) -> Option<Band>,
) -> Vec<Assignment<'a>> {
    let mut selected: Vec<Assignment> = Vec::new();
    let present = radios.iter().any(|r| r.iface == primary);
    for band in [Band::Five, Band::Two] {
        if present && band == primary_band {
            continue;
        }
        let best = radios
            .iter()
            .filter(|r| {
                safe_name(&r.iface)
                    && (r.idle || owned(r).is_some())
                    && !radios.iter().any(|other| {
                        other.phy == r.phy
                            && (other.iface == primary || (!other.idle && owned(other).is_none()))
                    })
                    && !selected.iter().any(|a| a.radio.phy == r.phy)
            })
            .filter_map(|r| {
                Some(Assignment {
                    radio: r,
                    band,
                    channel: r.channels.channel(band)?,
                })
            })
            .min_by_key(|a| {
                (
                    owned(a.radio) != Some(band),
                    band == Band::Five && a.radio.channels.channel(Band::Two).is_some(),
                )
            });
        if let Some(a) = best {
            selected.push(a);
        }
    }
    selected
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
            channels: Channels::parse(&format!(
                "Supported interface modes:\n * managed\n * AP\nBand 1:\n{freqs}"
            )),
        }
    }

    #[test]
    fn recognizes_armbian_iw_decimal_frequencies() {
        let r = radio(
            "usb",
            "\t\t\t* 2412.0 MHz [1] (20.0 dBm)\n\t\t\t* 5180.0 MHz [36] (no IR)\n\t\t\t* 5200.0 MHz [40] (17.0 dBm)",
        );
        assert_eq!(r.channels.channel(Band::Two), Some(1));
        assert_eq!(r.channels.channel(Band::Five), Some(40));
    }

    #[test]
    fn excludes_restricted_channels_and_non_ap_radios() {
        let c = Channels::parse(
            "Supported interface modes:\n * AP/VLAN\nSupported TX frame types:\n * AP\n * 5180 MHz [36] (20.0 dBm)",
        );
        assert_eq!(c.channel(Band::Five), None);
        assert!(c.allowed(Band::Five).is_empty());
        let r = radio(
            "usb",
            "* 5180 MHz [36] (disabled)\n* 5200 MHz [40] (no IR)\n* 5220 MHz [44] (radar detection)\n* 5240 MHz [48] (20.0 dBm)\n* 5955 MHz [1] (20.0 dBm)",
        );
        assert_eq!(r.channels.channel(Band::Five), Some(48));
        assert_eq!(r.channels.channel(Band::Two), None);
        assert_eq!(r.channels.allowed(Band::Five), [48]);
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

    #[test]
    fn add_remove_and_replug_leave_primary_alone() {
        let mut radios = vec![radio("main", "* 2412 MHz [1]")];
        let plan = |rs: &[Radio]| {
            select(rs, "main", Band::Two, |_| None)
                .into_iter()
                .map(|a| (a.radio.iface.clone(), a.band))
                .collect::<Vec<_>>()
        };
        assert!(plan(&radios).is_empty());
        radios.push(radio("usb", "* 2412 MHz [1]\n* 5180 MHz [36]"));
        assert_eq!(plan(&radios), [("usb".into(), Band::Five)]);
        let mut extra = radios.pop().unwrap();
        assert!(plan(&radios).is_empty());
        extra.iface = "wlan2".into();
        radios.push(extra);
        assert_eq!(plan(&radios), [("wlan2".into(), Band::Five)]);
        radios[1].idle = false;
        assert!(plan(&radios).is_empty());
        radios[1].idle = true;
        radios[1].phy = "main".into();
        assert!(plan(&radios).is_empty());
    }

    #[test]
    fn fills_both_bands_without_moving_a_working_five_ghz_ap() {
        let mut radios = vec![
            radio("dual", "* 2412 MHz [1]\n* 5180 MHz [36]"),
            radio("five", "* 5200 MHz [40]"),
        ];
        let assignments = select(&radios, "absent", Band::Two, |_| None);
        assert_eq!(
            assignments.iter().map(|a| a.channel).collect::<Vec<_>>(),
            [40, 1]
        );
        radios[0].idle = false;
        let assignments = select(&radios, "main", Band::Two, |r| {
            (r.iface == "dual").then_some(Band::Five)
        });
        assert_eq!(assignments[0].channel, 36);
    }
}
