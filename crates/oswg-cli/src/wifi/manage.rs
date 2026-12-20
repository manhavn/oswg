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
    secondary_channel: Option<u16>,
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
    secondary_channel: Option<u16>,
    secondary_frequency: Option<u32>,
    concurrent: bool,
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
        if update.enabled || !update.ssid.is_empty() {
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
    iface: &str,
    channel: u16,
    bridge: &str,
    country: &str,
) -> String {
    let hw_mode = if channel > 14 { "a" } else { "g" };
    format!(
        "# id={}\n# mac={}\ninterface={}\ndriver=nl80211\nbridge={}\nctrl_interface=/run/oswg-wifi\nssid={}\ncountry_code={}\nieee80211d=1\nhw_mode={}\nchannel={}\nieee80211n=1\nwmm_enabled=1\nauth_algs=1\nwpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase={}\n",
        profiles::id_for(radio),
        radio.mac,
        iface,
        bridge,
        profile.ssid,
        country,
        hw_mode,
        channel,
        profile.password
    )
}

fn configure_bands(
    profile: &mut WifiProfile,
    radio: &Radio,
    enabled: bool,
    channel: u16,
    secondary: Option<u16>,
) -> Result<()> {
    if enabled {
        ensure!(
            radio.channels.is_ap_supported(),
            "Module Wi-Fi không hỗ trợ chế độ AP."
        );
        ensure!(
            profiles::channel_allowed(radio, channel),
            "Kênh không được phép phát trên module này."
        );
        if let Some(other) = secondary {
            ensure!(
                radio.channels.supports_pair(channel, other),
                "Module không thể phát đồng thời trên hai kênh này. Hãy chọn một kênh hợp lệ cho mỗi băng tần được hỗ trợ."
            );
        }
        profile.channel = channel;
        profile.secondary_channel = secondary;
    }
    // No selected band means off. Keep both channel choices for re-enabling.
    profile.enabled = enabled;
    Ok(())
}

fn module_configs(out: &mut AuxConfigs, cfg: &Config, radio: &Radio, profile: &WifiProfile) {
    if !profile.enabled {
        return;
    }
    let render = |iface: &str, channel| {
        render_profile(
            profile,
            radio,
            iface,
            channel,
            &cfg.network.bridge,
            &cfg.wifi.country,
        )
    };
    if profiles::channel_allowed(radio, profile.channel) {
        out.insert(radio.iface.clone(), render(&radio.iface, profile.channel));
        if let Some(other) = profile.secondary_channel
            && radio.channels.supports_pair(profile.channel, other)
        {
            let iface = radio::secondary_name(&radio.mac);
            let mut conf = render(&iface, other);
            conf.push_str(&format!("# parent={}\n", radio.iface));
            out.insert(iface, conf);
        }
    }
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
        module_configs(&mut out, cfg, radio, profile);
    }
    out
}

fn ap_status(
    iface: &str,
    channel: u16,
    id: &str,
    radio: &Radio,
    cfg: &Config,
    configs: &AuxConfigs,
    stations: &mut Vec<Client>,
) -> Result<Option<u32>> {
    let Some(conf) = configs.get(iface) else {
        return Ok(None);
    };
    if setting(conf, "# id") != Some(id)
        || setting(conf, "# mac") != Some(&radio.mac)
        || channel_of_ap(conf) != Some(channel)
        || !fs::read_link(Path::new("/sys/class/net").join(iface).join("master"))
            .is_ok_and(|p| p.file_name() == Some(cfg.network.bridge.as_ref()))
    {
        return Ok(None);
    }
    let Some((ch, freq)) = operating(&hostapd(iface, "status")?) else {
        return Ok(None);
    };
    if ch != channel {
        return Ok(None);
    }
    stations.extend(clients(&hostapd(iface, "all_sta")?));
    Ok(Some(freq))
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
        let mut clients = Vec::new();
        let mut status = |iface: &str, channel| {
            ap_status(iface, channel, &id, radio, cfg, current_aux, &mut clients)
        };
        let mut primary = None;
        let mut secondary = None;
        if profile.enabled {
            primary = status(&radio.iface, profile.channel)?;
            if let Some(ch) = profile.secondary_channel {
                secondary = status(&radio::secondary_name(&radio.mac), ch)?;
            }
        }
        let active =
            primary.is_some() && (profile.secondary_channel.is_none() || secondary.is_some());
        let (two, five) = radio.channels.bands();
        let error = if !profile.enabled || active {
            None
        } else if !radio.channels.is_ap_supported() {
            Some("Thiết bị không hỗ trợ chế độ AP.".to_owned())
        } else if profile
            .secondary_channel
            .is_some_and(|ch| !radio.channels.supports_pair(profile.channel, ch))
        {
            Some("Driver hiện tại không hỗ trợ cấu hình đã lưu. Hãy chọn lại băng tần.".into())
        } else {
            let missing = if primary.is_none() {
                profile.channel
            } else {
                profile.secondary_channel.unwrap_or(profile.channel)
            };
            Some(format!(
                "Kênh {missing} chưa phát hoặc chưa tham gia cầu mạng."
            ))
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
            channel: profile.channel,
            frequency: primary.unwrap_or(0),
            secondary_channel: profile.secondary_channel,
            secondary_frequency: secondary,
            concurrent: radio.channels.concurrent(),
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
    let Some(next) = profiles.modules.get_mut(&id) else {
        return Ok(Reply::Error {
            error: "Không tìm thấy hồ sơ Wi-Fi của module.".into(),
        });
    };
    if let Err(err) = configure_bands(
        next,
        radio,
        update.enabled,
        update.channel,
        update.secondary_channel,
    ) {
        return Ok(Reply::Error {
            error: err.to_string(),
        });
    }
    if !update.ssid.is_empty() {
        next.ssid = update.ssid;
    }
    if let Some(password) = update.password.filter(|p| !p.is_empty()) {
        next.password = password;
    }
    if next.enabled
        && let Err(err) = profiles::validate_ssid(&next.ssid)
            .and_then(|_| profiles::validate_password(&next.password))
    {
        return Ok(Reply::Error {
            error: err.to_string(),
        });
    }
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
    fn band_selection_persists_and_generates_one_ap_per_selected_band() {
        let mut cfg = Config::default();
        cfg.network.bridge = "br0".into();
        let mut radio = Radio {
            iface: "wlan0".into(),
            phy: "phy0".into(),
            mac: "00:11:22:33:44:55".into(),
            idle: true,
            device: "usb".into(),
            driver: "test".into(),
            hardware: "test".into(),
            channels: radio::Channels::parse(
                "Supported interface modes:\n * AP\nBand 1:\n * 2412 MHz [1]\n * 2437 MHz [6]\n * 5180 MHz [36]\nvalid interface combinations:\n * #{ AP } <= 2, total <= 2, #channels <= 2",
            ),
        };
        let mut profiles = WifiProfiles::default();
        profiles::ensure(&mut profiles, std::slice::from_ref(&radio), &cfg).unwrap();
        let id = profiles::id_for(&radio);
        let profile = profiles.modules.get_mut(&id).unwrap();
        assert!(configure_bands(profile, &radio, true, 1, Some(6)).is_err());
        assert!(configure_bands(profile, &radio, true, 1, Some(40)).is_err());
        configure_bands(profile, &radio, true, 36, Some(1)).unwrap();
        let mut saved: WifiProfiles =
            toml::from_str(&profiles::serialize(&profiles).unwrap()).unwrap();
        profiles::ensure(&mut saved, std::slice::from_ref(&radio), &cfg).unwrap();
        let profile = saved.modules.get_mut(&id).unwrap();
        let mut configs = AuxConfigs::new();
        module_configs(&mut configs, &cfg, &radio, profile);
        assert_eq!(configs.len(), 2);
        assert_eq!(channel_of_ap(&configs["wlan0"]), Some(36));
        let other = &configs["owg001122334455"];
        assert_eq!(channel_of_ap(other), Some(1));
        assert_eq!(setting(other, "# parent"), Some("wlan0"));
        assert_eq!(setting(other, "interface"), Some("owg001122334455"));
        assert_eq!(setting(other, "ssid"), setting(&configs["wlan0"], "ssid"));
        assert_eq!(
            setting(other, "wpa_passphrase"),
            setting(&configs["wlan0"], "wpa_passphrase")
        );
        configs.clear();
        configure_bands(profile, &radio, false, 0, None).unwrap();
        module_configs(&mut configs, &cfg, &radio, profile);
        assert!(configs.is_empty());
        assert_eq!(profile.secondary_channel, Some(1));
        radio.channels = radio::Channels::parse(
            "Supported interface modes:\n * AP\nBand 1:\n * 2412 MHz [1]\n * 5180 MHz [36]",
        );
        assert!(configure_bands(profile, &radio, true, 1, Some(36)).is_err());
        assert!(!profile.enabled);
        for ch in [1, 36] {
            configs.clear();
            configure_bands(profile, &radio, true, ch, None).unwrap();
            module_configs(&mut configs, &cfg, &radio, profile);
            assert_eq!(configs.len(), 1);
            assert_eq!(channel_of_ap(&configs["wlan0"]), Some(ch));
        }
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
