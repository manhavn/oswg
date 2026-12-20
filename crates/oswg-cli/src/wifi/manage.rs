use super::{
    AuxConfigs, Changes, Config, Radio, bridge_ready, existing, profiles, radio, runtime_lock,
    setting,
};
use anyhow::{Result, ensure};
use profiles::{WifiProfile, WifiProfiles};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

const MAX_REQUEST: usize = 16384;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Status {},
    Apply(ModuleUpdate),
    Rotate { current: String, new_key: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleUpdate {
    id: String,
    enabled: bool,
    ssid: String,
    password: Option<String>,
    channel: u16,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Rotated { changed: bool },
    Status(Status),
    Error { error: String },
}

#[derive(Serialize)]
struct Status {
    hostname: String,
    ip: String,
    bridge: String,
    modules: Vec<ModuleStatus>,
}

#[derive(Serialize)]
struct ModuleStatus {
    id: String,
    interface: String,
    mac: String,
    phy: String,
    device: String,
    driver: String,
    enabled: bool,
    active: bool,
    ssid: String,
    password: String,
    channel: u16,
    frequency: u32,
    channels: Channels,
    clients: Vec<Client>,
    error: Option<String>,
}

#[derive(Default, Serialize)]
struct Channels {
    two: Vec<u16>,
    five: Vec<u16>,
}

#[derive(Default, Serialize)]
struct Client {
    mac: String,
    signal: Option<i32>,
    connected_time: Option<u64>,
    rx_bytes: Option<u64>,
    tx_bytes: Option<u64>,
}

fn parse(input: &[u8]) -> Result<Request, &'static str> {
    if input.len() > MAX_REQUEST {
        return Err("Yêu cầu Wi-Fi quá lớn.");
    }
    let request: Request =
        serde_json::from_slice(input).map_err(|_| "Yêu cầu Wi-Fi không hợp lệ.")?;
    if let Request::Apply(update) = &request {
        if !profiles::valid_id(&update.id) {
            return Err("Module Wi-Fi không hợp lệ.");
        }
        if update.enabled {
            profiles::validate_ssid(&update.ssid).map_err(|_| {
                "Tên Wi-Fi phải dài 1–32 byte, không có ký tự điều khiển, dấu \\ hoặc khoảng trắng ở hai đầu."
            })?;
        } else if !update.ssid.is_empty() {
            profiles::validate_ssid(&update.ssid).map_err(|_| {
                "Tên Wi-Fi phải dài 1–32 byte, không có ký tự điều khiển, dấu \\ hoặc khoảng trắng ở hai đầu."
            })?;
        }
        if let Some(password) = update.password.as_deref().filter(|p| !p.is_empty()) {
            profiles::validate_password(password)
                .map_err(|_| "Mật khẩu phải gồm 8–63 ký tự ASCII in được.")?;
        }
    }
    Ok(request)
}

fn clients(output: &str) -> Vec<Client> {
    let mut list = Vec::<Client>::new();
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
            list.push(Client {
                mac: line.into(),
                ..Client::default()
            });
        } else if let Some(client) = list.last_mut()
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
    list
}

fn hostapd(iface: &str, query: &str) -> Result<String> {
    let out = Command::new("hostapd_cli")
        .args([
            "-s",
            super::RUNTIME,
            "-p",
            super::RUNTIME,
            "-i",
            iface,
            query,
        ])
        .stdin(std::process::Stdio::null())
        .output()?;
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

fn channel_of_ap(conf: &str) -> Option<u16> {
    setting(conf, "channel")?.parse().ok()
}

fn wait_ap(iface: &str, bridge: &str, channel: u16) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(8);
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

fn bridge_ip(bridge: &str) -> Result<String> {
    let out = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "dev", bridge, "scope", "global"])
        .stdout(std::process::Stdio::piped())
        .output()?;
    let text = String::from_utf8(out.stdout)?;
    Ok(text
        .split_whitespace()
        .skip_while(|s| *s != "inet")
        .nth(1)
        .and_then(|cidr| cidr.split_once('/'))
        .map_or_else(String::new, |(addr, _)| addr.into()))
}

fn render_profile(
    profile: &WifiProfile,
    radio: &Radio,
    channel: u16,
    bridge: &str,
    country: &str,
) -> String {
    let hw_mode = if channel > 14 { "a" } else { "g" };
    format!(
        "# id={}\n# mac={}\ninterface={}\ndriver=nl80211\nbridge={}\nctrl_interface=/run/oswg-wifi\nssid={}\ncountry_code={}\nieee80211d=1\nhw_mode={}\nchannel={}\nieee80211n=1\nwmm_enabled=1\nauth_algs=1\nwpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase={}\n",
        profiles::id_for(radio),
        radio.mac,
        radio.iface,
        bridge,
        profile.ssid,
        country,
        hw_mode,
        channel,
        profile.password
    )
}

fn profile_configs(
    cfg: &Config,
    radios: &[Radio],
    profiles: &WifiProfiles,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if !cfg.wifi.enabled || !bridge_ready(cfg) {
        return out;
    }
    for radio in radios {
        let id = profiles::id_for(radio);
        let Some(profile) = profiles.modules.get(&id) else {
            continue;
        };
        if !profile.enabled || !radio.channels.is_ap_supported() {
            continue;
        }
        let allowed = radio
            .channels
            .allowed(radio::Band::Two)
            .contains(&profile.channel)
            || radio
                .channels
                .allowed(radio::Band::Five)
                .contains(&profile.channel);
        if !allowed {
            continue;
        }
        let config = render_profile(
            profile,
            radio,
            profile.channel,
            &cfg.network.bridge,
            &cfg.wifi.country,
        );
        out.insert(radio.iface.clone(), config);
    }
    out
}

fn status_json(
    cfg: &Config,
    radios: &[Radio],
    profiles: &WifiProfiles,
    current_aux: &AuxConfigs,
) -> Result<Status> {
    let mut modules = Vec::new();
    for radio in radios {
        let id = profiles::id_for(radio);
        let Some(profile) = profiles.modules.get(&id) else {
            continue;
        };
        let aux = current_aux.get(&radio.iface);
        let config_ok = aux.is_some_and(|conf| {
            setting(conf, "# id") == Some(id.as_str())
                && setting(conf, "# mac") == Some(radio.mac.as_str())
        });
        let status = hostapd(&radio.iface, "status")?;
        let running = operating(&status);
        let master_ok = fs::read_link(
            Path::new("/sys/class/net")
                .join(&radio.iface)
                .join("master"),
        )
        .is_ok_and(|p| p.file_name() == Some(cfg.network.bridge.as_ref()));
        let active = profile.enabled && config_ok && running.is_some() && master_ok;
        let (channel, frequency) = running.unwrap_or((profile.channel, 0));
        let clients = if active {
            clients(&hostapd(&radio.iface, "all_sta")?)
        } else {
            Vec::new()
        };
        let (two, five) = radio.channels.bands();
        let error = if !profile.enabled {
            None
        } else if !radio.channels.is_ap_supported() {
            Some("Thiết bị không hỗ trợ chế độ AP.".to_owned())
        } else if aux.is_some() && !config_ok {
            Some("Cấu hình đang hoạt động khác hồ sơ. Hãy bấm Lưu để áp dụng.".to_owned())
        } else if config_ok && running.is_none() {
            Some("Bộ phát chưa hoạt động. Kiểm tra nhật ký oswg-radio@.".to_owned())
        } else if config_ok && running.is_some() && !master_ok {
            Some("Bộ phát chưa tham gia cầu mạng.".to_owned())
        } else if aux.is_none() {
            Some("Chưa có cấu hình cho module này. Hãy bấm Lưu cấu hình để phát.".to_owned())
        } else {
            None
        };
        let channel = if profile.enabled {
            channel
        } else {
            profile.channel
        };
        modules.push(ModuleStatus {
            id,
            interface: radio.iface.clone(),
            mac: radio.mac.clone(),
            phy: radio.phy.clone(),
            device: radio.device.clone(),
            driver: radio.driver.clone(),
            enabled: profile.enabled,
            active,
            ssid: profile.ssid.clone(),
            password: profile.password.clone(),
            channel,
            frequency: if active { frequency } else { 0 },
            channels: Channels { two, five },
            clients,
            error,
        });
    }
    Ok(Status {
        hostname: fs::read_to_string("/proc/sys/kernel/hostname")?
            .trim()
            .into(),
        ip: bridge_ip(&cfg.network.bridge)?,
        bridge: cfg.network.bridge.clone(),
        modules,
    })
}

fn load_state() -> Result<(Config, Vec<Radio>, WifiProfiles)> {
    let cfg = Config::load()?;
    ensure!(radio::safe_name(&cfg.network.bridge), "invalid bridge name");
    let radios = radio::discover()?;
    let mut profiles = profiles::load()?;
    if profiles::ensure(&mut profiles, &radios, &cfg)? {
        profiles::save(&profiles)?;
    }
    Ok((cfg, radios, profiles))
}

fn status() -> Result<Reply> {
    let (cfg, radios, profiles) = load_state()?;
    let current_aux = existing()?;
    Ok(Reply::Status(status_json(
        &cfg,
        &radios,
        &profiles,
        &current_aux,
    )?))
}

fn stop_legacy_hostapd(changes: &mut Changes) -> Result<()> {
    if super::systemctl("is-active", "hostapd.service")? {
        changes.service("hostapd.service".into(), "stop")?;
    }
    Ok(())
}

fn apply(update: ModuleUpdate) -> Result<Reply> {
    let (cfg, radios, mut profiles) = load_state()?;
    if !bridge_ready(&cfg) {
        return Ok(Reply::Error {
            error: "Cần cầu mạng đang hoạt động để phát Wi-Fi.".into(),
        });
    }
    let Some(radio) = radios
        .iter()
        .find(|r| profiles::id_for(r) == update.id || r.iface == update.id)
    else {
        return Ok(Reply::Error {
            error: "Không tìm thấy module Wi-Fi này.".into(),
        });
    };
    let id = profiles::id_for(radio);
    let Some(old_profile) = profiles.modules.get(&id).cloned() else {
        return Ok(Reply::Error {
            error: "Không tìm thấy hồ sơ Wi-Fi của module.".into(),
        });
    };
    if !radio::safe_name(&radio.iface) || !radio.channels.is_ap_supported() {
        return Ok(Reply::Error {
            error: "Module Wi-Fi không hỗ trợ chế độ AP.".into(),
        });
    }
    if update.channel != 0 {
        let allowed = radio
            .channels
            .allowed(radio::Band::Two)
            .contains(&update.channel)
            || radio
                .channels
                .allowed(radio::Band::Five)
                .contains(&update.channel);
        if !allowed {
            return Ok(Reply::Error {
                error: "Kênh không được phép phát trên module này.".into(),
            });
        }
    }
    let mut next = old_profile.clone();
    next.enabled = update.enabled;
    if !update.ssid.is_empty() {
        next.ssid = update.ssid.clone();
    }
    if let Some(password) = update.password.as_deref().filter(|p| !p.is_empty()) {
        next.password = password.to_owned();
    }
    if update.channel != 0 {
        next.channel = update.channel;
    }
    if next.enabled
        && let Err(err) = profiles::validate_ssid(&next.ssid)
            .and_then(|_| profiles::validate_password(&next.password))
    {
        return Ok(Reply::Error {
            error: err.to_string(),
        });
    }
    profiles.modules.insert(id.clone(), next.clone());
    let desired = profile_configs(&cfg, &radios, &profiles);
    let current = existing()?;
    let raw_profiles = profiles::serialize(&profiles)?;
    let old_profiles = fs::read_to_string(profiles::PATH).ok();
    let mut changes = Changes::default();
    let result = (|| -> Result<()> {
        stop_legacy_hostapd(&mut changes)?;
        changes.write(
            PathBuf::from(profiles::PATH),
            old_profiles.as_deref(),
            Some(&raw_profiles),
            0o600,
        )?;
        changes.sync_aux(&current, &desired)?;
        for (iface, conf) in &desired {
            if let Some(ch) = channel_of_ap(conf) {
                wait_ap(iface, &cfg.network.bridge, ch)?;
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            let current_aux = existing()?;
            Ok(Reply::Status(status_json(
                &cfg,
                &radios,
                &profiles,
                &current_aux,
            )?))
        }
        Err(_) => Ok(Reply::Error {
            error: if changes.rollback() {
                "Không thể áp dụng Wi-Fi. Đã khôi phục cấu hình cũ.".into()
            } else {
                "Không thể khôi phục đầy đủ Wi-Fi. Vui lòng kiểm tra thiết bị.".into()
            },
        }),
    }
}

pub(super) fn reconcile_entry(cfg: &Config) -> Result<()> {
    let radios = radio::discover()?;
    let mut profiles = profiles::load()?;
    if profiles::ensure(&mut profiles, &radios, cfg)? {
        profiles::save(&profiles)?;
    }
    let desired = profile_configs(cfg, &radios, &profiles);
    let current = existing()?;
    let mut changes = Changes::default();
    let result = (|| -> Result<()> {
        stop_legacy_hostapd(&mut changes)?;
        changes.sync_aux(&current, &desired)?;
        for (iface, conf) in &desired {
            if let Some(ch) = channel_of_ap(conf) {
                let _ = wait_ap(iface, &cfg.network.bridge, ch);
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = changes.rollback();
            Err(err)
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
            error: "Khóa mới phải khác khóa cũ và gồm 8–64 ký tự ASCII không có khoảng trắng."
                .into(),
        });
    }
    let mut old = fs::File::open(path)?;
    let mut saved = String::new();
    old.read_to_string(&mut saved)?;
    if saved.trim_end_matches(['\r', '\n']) != current {
        return Ok(Reply::Error {
            error: "Khóa hiện tại không đúng.".into(),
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
                error: "Wi-Fi đang bận. Vui lòng thử lại.".into(),
            });
        }
        Err(err) => return Err(err),
    };
    match request {
        Request::Rotate { current, new_key } => {
            rotate(Path::new("/etc/oswg/admin.token"), &current, &new_key)
        }
        Request::Status {} => status(),
        Request::Apply(update) => apply(update),
    }
}

pub(super) fn run() -> Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut input)?;
    let reply = match parse(&input) {
        Ok(request) => execute(request).unwrap_or_else(|_| Reply::Error {
            error: "Không thể đọc trạng thái Wi-Fi.".into(),
        }),
        Err(error) => Reply::Error {
            error: error.into(),
        },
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
        fs::create_dir_all(&dir).unwrap();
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

    #[test]
    fn module_update_validates_credentials_and_ids() {
        let ok = json!({"action":"apply","id":"wifi-001122334455","enabled":true,"ssid":"Nhà","password":"12345678","channel":1});
        assert!(parse(ok.to_string().as_bytes()).is_ok());
        for bad in [
            json!({"action":"apply","id":"../oswg","enabled":true,"ssid":"x","channel":1}),
            json!({"action":"apply","id":"wifi-1","enabled":true,"ssid":" x","channel":1}),
            json!({"action":"apply","id":"wifi-1","enabled":true,"ssid":"x","password":"short","channel":1}),
            json!({"action":"apply","id":"wifi-1","enabled":true,"ssid":"x","channel":1,"extra":true}),
        ] {
            assert!(parse(bad.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn disabled_module_accepts_empty_credentials() {
        let off = json!({"action":"apply","id":"wifi-001122334455","enabled":false,"ssid":"","channel":1});
        assert!(parse(off.to_string().as_bytes()).is_ok());
    }

    #[test]
    fn station_parser_handles_missing_fields() {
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
