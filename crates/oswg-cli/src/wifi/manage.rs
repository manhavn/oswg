use super::{
    AuxConfigs, Band, Changes, Config, PRIMARY, Radio, bridge_ready, existing, plan, primary_band,
    radio, runtime_lock, setting,
};
use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use toml_edit::{DocumentMut, Item, Value};

const MAX_REQUEST: usize = 4096;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Status {},
    Apply(Update),
    Rotate { current: String, new_key: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    ssid: String,
    channel: u16,
    password: Option<String>,
}

fn parse(input: &[u8]) -> Result<Request, &'static str> {
    if input.len() > MAX_REQUEST {
        return Err("Yêu cầu Wi-Fi quá lớn.");
    }
    let request = serde_json::from_slice(input).map_err(|_| "Yêu cầu Wi-Fi không hợp lệ.")?;
    if let Request::Apply(update) = &request {
        let ssid = &update.ssid;
        if !(1..=32).contains(&ssid.len())
            || ssid.trim() != ssid
            || ssid.contains('\\')
            || ssid.chars().any(char::is_control)
        {
            return Err(
                "Tên Wi-Fi phải dài 1–32 byte, không có ký tự điều khiển, dấu \\ hoặc khoảng trắng ở hai đầu.",
            );
        }
        if let Some(password) = update.password.as_deref().filter(|p| !p.is_empty())
            && (!(8..=63).contains(&password.len())
                || !password.bytes().all(|b| (b' '..=b'~').contains(&b)))
        {
            return Err("Mật khẩu phải gồm 8–63 ký tự ASCII in được.");
        }
    }
    Ok(request)
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Rotated { changed: bool },
    Status(Status),
    Error { error: &'static str },
}

#[derive(Serialize)]
struct Status {
    ssid: String,
    channel: u16,
    interface: String,
    bridge: String,
    hostname: String,
    ip: String,
    radios: Vec<RadioStatus>,
}

#[derive(Serialize)]
struct RadioStatus {
    interface: String,
    driver: String,
    device: String,
    active: bool,
    channel: u16,
    frequency: u32,
    channels: Vec<u16>,
    clients: Vec<Client>,
}

#[derive(Default, Serialize)]
struct Client {
    mac: String,
    signal: Option<i32>,
    connected_time: Option<u64>,
    rx_bytes: Option<u64>,
    tx_bytes: Option<u64>,
}

fn clients(output: &str) -> Vec<Client> {
    let mut clients = Vec::<Client>::new();
    for line in output.lines() {
        if line.len() == 17
            && line.bytes().enumerate().all(|(i, b)| {
                if i % 3 == 2 {
                    b == b':'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
        {
            clients.push(Client {
                mac: line.into(),
                ..Client::default()
            });
        } else if let Some(client) = clients.last_mut()
            && let Some((key, value)) = line.split_once('=')
        {
            match key {
                "signal" => client.signal = value.parse().ok(),
                "connected_time" => client.connected_time = value.parse().ok(),
                "rx_bytes" => client.rx_bytes = value.parse().ok(),
                "tx_bytes" => client.tx_bytes = value.parse().ok(),
                _ => (),
            }
        }
    }
    clients
}

fn hostapd(iface: &str, query: &str) -> Result<String> {
    // hostapd must see the reply socket even with systemd PrivateTmp enabled.
    let out = Command::new("hostapd_cli")
        .args(["-s", super::RUNTIME, "-i", iface, query])
        .output()?;
    // A discovered adapter need not be running hostapd.
    if !out.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn operating(status: &str) -> Option<(u16, u32)> {
    if setting(status, "state") != Some("ENABLED") {
        return None;
    }
    let channel = setting(status, "channel")?.parse().ok()?;
    let freq = setting(status, "freq")?.parse().ok()?;
    (channel > 0 && freq > 0).then_some((channel, freq))
}

fn radio_status(radio: &Radio) -> Result<RadioStatus> {
    let iface = &radio.iface;
    let (device, driver) = radio::identity(iface);
    let ap = operating(&hostapd(iface, "status")?);
    let (channel, frequency) = ap.unwrap_or_default();
    let channels = radio
        .channels
        .allowed(Band::Two)
        .iter()
        .chain(radio.channels.allowed(Band::Five))
        .copied()
        .collect();
    Ok(RadioStatus {
        interface: iface.clone(),
        driver,
        device,
        active: ap.is_some(),
        channel,
        frequency,
        channels,
        clients: if ap.is_some() {
            clients(&hostapd(iface, "all_sta")?)
        } else {
            Vec::new()
        },
    })
}

fn bridge_ip(bridge: &str) -> Result<String> {
    let out = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "dev", bridge, "scope", "global"])
        .output()?;
    let addresses = String::from_utf8(out.stdout)?;
    Ok(addresses
        .split_whitespace()
        .skip_while(|s| *s != "inet")
        .nth(1)
        .and_then(|cidr| cidr.split_once('/'))
        .map_or_else(String::new, |(addr, _)| addr.into()))
}

fn wait_ap(iface: &str, bridge: &str, channel: u16) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(6);
    let master = Path::new("/sys/class/net").join(iface).join("master");
    loop {
        if operating(&hostapd(iface, "status")?).is_some_and(|(ch, _)| ch == channel)
            && fs::read_link(&master).is_ok_and(|p| p.file_name() == Some(bridge.as_ref()))
        {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "AP not ready");
        thread::sleep(Duration::from_millis(200));
    }
}

fn channel(conf: &str) -> Result<u16> {
    Ok(setting(conf, "channel").context("channel")?.parse()?)
}

fn render_primary(primary: &str, update: &Update) -> Result<String> {
    // Never rewrite ambiguous credentials or a second BSS. Keep all unrelated
    // bytes (including comments, CRLF and a missing final newline) intact.
    let channel = update.channel.to_string();
    let mut result = String::with_capacity(primary.len());
    let mut seen = [false; 3];
    for line in primary.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let Some((key, old)) = body.split_once('=') else {
            result.push_str(line);
            continue;
        };
        let (index, value) = match key {
            "ssid" => (0, update.ssid.as_str()),
            "channel" if old.parse() == Ok(update.channel) => (1, old),
            "channel" => (1, channel.as_str()),
            "wpa_passphrase" => (
                2,
                update
                    .password
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(old),
            ),
            "bss" | "ssid2" | "wpa_psk" | "wpa_psk_file" => {
                anyhow::bail!("unsupported hostapd setting")
            }
            _ => {
                result.push_str(line);
                continue;
            }
        };
        ensure!(!seen[index], "duplicate hostapd setting");
        seen[index] = true;
        result.push_str(key);
        result.push('=');
        result.push_str(value);
        result.push_str(&line[body.len()..]);
    }
    ensure!(seen == [true; 3], "missing hostapd setting");
    Ok(result)
}

fn render_gateway(gateway: &str, ssid: &str) -> Result<String> {
    let mut doc: DocumentMut = gateway.parse()?;
    let wifi = doc
        .get_mut("wifi")
        .and_then(Item::as_table_like_mut)
        .context("wifi")?;
    let mut value = Value::from(ssid);
    if let Some(old) = wifi.get("ssid").and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    wifi.insert("ssid", Item::Value(value));
    Ok(doc.to_string())
}

struct Gateway {
    path: PathBuf,
    gateway: String,
    cfg: Config,
    primary: String,
    radios: Vec<Radio>,
}

impl Gateway {
    fn load() -> Result<Self> {
        let path = oswg_core::config_path();
        let gateway = fs::read_to_string(&path)?;
        let cfg: Config = toml_edit::de::from_str(&gateway)?;
        let primary = fs::read_to_string(PRIMARY)?;
        ensure!(
            radio::safe_name(&cfg.wifi.interface) && radio::safe_name(&cfg.network.bridge),
            "invalid interface"
        );
        primary_band(&primary, &cfg)?;
        Ok(Self {
            path,
            gateway,
            cfg,
            primary,
            radios: radio::discover()?,
        })
    }

    fn status(&self, primary: &str) -> Result<Reply> {
        let bridge = &self.cfg.network.bridge;
        Ok(Reply::Status(Status {
            ssid: setting(primary, "ssid").context("ssid")?.into(),
            channel: channel(primary)?,
            interface: self.cfg.wifi.interface.clone(),
            bridge: bridge.clone(),
            hostname: fs::read_to_string("/proc/sys/kernel/hostname")?
                .trim()
                .into(),
            ip: bridge_ip(bridge)?,
            radios: self
                .radios
                .iter()
                .map(radio_status)
                .collect::<Result<_>>()?,
        }))
    }

    fn apply(&self, update: Update) -> Result<Reply> {
        let cfg = &self.cfg;
        let iface = &cfg.wifi.interface;
        if !bridge_ready(cfg) || primary_band(&self.primary, cfg)? != Band::Two {
            return Ok(Reply::Error {
                error: "Cần điểm phát Wi-Fi chính 2,4 GHz và cầu mạng đang hoạt động.",
            });
        }
        if !self
            .radios
            .iter()
            .any(|r| r.iface == *iface && r.channels.allowed(Band::Two).contains(&update.channel))
        {
            return Ok(Reply::Error {
                error: "Kênh không được phép phát trên thiết bị Wi-Fi chính.",
            });
        }
        let Ok(primary) = render_primary(&self.primary, &update) else {
            return Ok(Reply::Error {
                error: "Cấu hình Wi-Fi phải dùng một SSID và một mật khẩu WPA2.",
            });
        };
        let changed = primary != self.primary;
        let current = if changed {
            existing()?
        } else {
            AuxConfigs::new()
        };
        let mut changes = Changes::default();
        let result = (|| {
            if cfg.wifi.ssid != update.ssid {
                let gateway = render_gateway(&self.gateway, &update.ssid)?;
                let mode = fs::metadata(&self.path)?.permissions().mode() & 0o644;
                changes.write(self.path.clone(), Some(&self.gateway), Some(&gateway), mode)?;
            }
            if changed {
                let desired = if cfg.wifi.enabled {
                    plan(cfg, &primary, &self.radios, &current)?
                } else {
                    AuxConfigs::new()
                };
                changes.write(PRIMARY.into(), Some(&self.primary), Some(&primary), 0o600)?;
                changes.service("hostapd.service".into(), "restart")?;
                wait_ap(iface, &cfg.network.bridge, update.channel)?;
                changes.sync_aux(&current, &desired)?;
                for (name, conf) in desired {
                    wait_ap(&name, &cfg.network.bridge, channel(&conf)?)?;
                }
            }
            self.status(&primary)
        })();
        match result {
            Ok(reply) => Ok(reply),
            Err(_) => Ok(Reply::Error {
                error: if changes.rollback() {
                    "Không thể áp dụng Wi-Fi. Đã khôi phục cấu hình cũ."
                } else {
                    "Không thể khôi phục đầy đủ Wi-Fi. Vui lòng kiểm tra thiết bị."
                },
            }),
        }
    }
}

fn rotate(path: &Path, current: &str, new_key: &str) -> Result<Reply> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown};
    if !(8..=64).contains(&new_key.len())
        || !new_key.bytes().all(|b| b.is_ascii_graphic())
        || new_key == current
    {
        return Ok(Reply::Error {
            error: "Khóa mới phải khác khóa cũ và gồm 8–64 ký tự ASCII không có khoảng trắng.",
        });
    }
    // Recheck under the shared lock in case another session rotated first.
    let mut old = fs::File::open(path)?;
    let mut saved = String::new();
    old.read_to_string(&mut saved)?;
    if saved.trim_end_matches(['\r', '\n']) != current {
        return Ok(Reply::Error {
            error: "Khóa hiện tại không đúng.",
        });
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| -> io::Result<()> {
        writeln!(file, "{new_key}")?;
        fchown(&file, None, Some(old.metadata()?.gid()))?;
        file.set_permissions(fs::Permissions::from_mode(0o640))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result?;
    Ok(Reply::Rotated { changed: true })
}

fn execute(request: Request) -> Result<Reply> {
    let _lock = match runtime_lock() {
        Ok(lock) => lock,
        Err(err) if matches!(err.downcast_ref(), Some(fs::TryLockError::WouldBlock)) => {
            return Ok(Reply::Error {
                error: "Wi-Fi đang bận. Vui lòng thử lại.",
            });
        }
        Err(err) => return Err(err),
    };
    match request {
        Request::Rotate { current, new_key } => {
            rotate(Path::new("/etc/oswg/admin.token"), &current, &new_key)
        }
        Request::Status {} => {
            let gateway = Gateway::load()?;
            gateway.status(&gateway.primary)
        }
        Request::Apply(update) => Gateway::load()?.apply(update),
    }
}

pub(super) fn run() -> Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut input)?;
    // Never propagate parser diagnostics, hostapd responses or TOML source to
    // the systemd journal. Only the explicitly selected fields go on the wire.
    let reply = match parse(&input) {
        Ok(request) => execute(request).map_err(|_| anyhow!("Không thể đọc trạng thái Wi-Fi."))?,
        Err(error) => Reply::Error { error },
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &reply)?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rotation_rejects_stale_or_invalid_changes() {
        let dir = std::env::temp_dir().join(format!("oswg-key-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("admin.token");
        fs::write(&path, "previous\n").unwrap();
        for key in ["previous", "short", "bad key!", "newline\n"] {
            assert!(matches!(
                rotate(&path, "previous", key).unwrap(),
                Reply::Error { .. }
            ));
        }
        assert!(matches!(
            rotate(&path, "previous", "next-key").unwrap(),
            Reply::Rotated { .. }
        ));
        assert!(matches!(
            rotate(&path, "previous", "stale-key").unwrap(),
            Reply::Error { .. }
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "next-key\n");
        fs::remove_dir_all(dir).unwrap();
    }

    fn valid(ssid: &str, password: &str) -> bool {
        let request = json!({
            "action": "apply", "ssid": ssid, "password": password, "channel": 1
        });
        parse(request.to_string().as_bytes()).is_ok()
    }

    #[test]
    fn request_is_one_bounded_command() {
        assert!(parse(br#"{"action":"status"} {"action":"status"}"#).is_err());
        assert!(parse(br#"{"action":"status","password":"private"}"#).is_err());
        let mut oversized = br#"{"action":"status"}"#.to_vec();
        oversized.resize(MAX_REQUEST + 1, b' ');
        assert!(parse(&oversized).is_err());
    }

    #[test]
    fn validates_ssid_bytes_and_printable_ascii_credentials() {
        assert!(valid(&"é".repeat(16), ""));
        assert!(!valid(&"é".repeat(17), ""));
        for ssid in ["", " a", "a ", "a\\b", "a\nb", "a\u{7f}"] {
            assert!(!valid(ssid, ""));
        }
        assert!(valid("Nhà tôi", " a=#\\12 "));
        assert!(valid("Nhà tôi", &"a".repeat(63)));
        for password in ["1234567", "1234567\n", "1234567é", &"a".repeat(64)] {
            assert!(!valid("Nhà tôi", password));
        }
    }

    #[test]
    fn no_op_keeps_exact_passphrase_and_unrelated_settings() {
        let conf = "# ssid=old\r\nssid=Nhà\r\nchannel=01\r\nwpa_passphrase=a=b#cdef";
        let Request::Apply(mut update) =
            parse(r#"{"action":"apply","ssid":"Nhà","channel":1}"#.as_bytes()).unwrap()
        else {
            panic!();
        };
        assert_eq!(render_primary(conf, &update).unwrap(), conf);
        update.ssid = "Mới".into();
        update.password = Some(String::new());
        update.channel = 6;
        assert_eq!(
            render_primary(conf, &update).unwrap(),
            "# ssid=old\r\nssid=Mới\r\nchannel=6\r\nwpa_passphrase=a=b#cdef"
        );
        update.password = Some("x#z=1234".into());
        assert!(
            render_primary(conf, &update)
                .unwrap()
                .ends_with("wpa_passphrase=x#z=1234")
        );
        for extra in ["ssid=shadow", "wpa_psk=key", "bss=wlan2", "ssid2=abcd"] {
            assert!(render_primary(&format!("{conf}\n{extra}"), &update).is_err());
        }
    }

    #[test]
    fn gateway_edit_preserves_comments_and_unknown_tables() {
        let source = "[wifi]\nssid = 'old' # name\n[other]\nssid = 'unrelated'\n";
        let next = render_gateway(source, "Nhà \"A\"").unwrap();
        let cfg: Config = toml_edit::de::from_str(&next).unwrap();
        assert_eq!(cfg.wifi.ssid, "Nhà \"A\"");
        assert!(next.ends_with(" # name\n[other]\nssid = 'unrelated'\n"));
    }

    #[test]
    fn disabled_ap_and_missing_station_fields_do_not_reuse_stale_values() {
        assert_eq!(operating("state=DISABLED\nfreq=2412\nchannel=1"), None);
        assert_eq!(
            operating("state=ENABLED\nfreq=5180\nchannel=36\n"),
            Some((36, 5180))
        );
        let stations = clients(
            "00:11:22:33:44:55\nsignal=-47\nconnected_time=9\nrx_bytes=4294967296\n\
             aa:bb:cc:dd:ee:ff\nsignal=unknown\ntx_bytes=42\n",
        );
        assert_eq!(
            serde_json::to_value(stations).unwrap(),
            json!([
                {"mac":"00:11:22:33:44:55","signal":-47,"connected_time":9,
                 "rx_bytes":4294967296_u64,"tx_bytes":null},
                {"mac":"aa:bb:cc:dd:ee:ff","signal":null,"connected_time":null,
                 "rx_bytes":null,"tx_bytes":42}
            ])
        );
    }
}
