mod bluetooth;
mod wifi;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use oswg_core::{Config, diagnostics};
use std::{env, fs, path::Path, process::Command};

#[derive(Parser)]
#[command(name = "oswg", version, about = "OS-WiFi Gateway management CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}
#[derive(Subcommand)]
enum Commands {
    Version,
    Info,
    Doctor,
    /// Inspect radios or reconcile auxiliary access points.
    Wifi {
        #[command(subcommand)]
        command: wifi::Action,
    },
    /// Inspect Bluetooth adapters or reconcile saved module profiles.
    Bluetooth {
        #[command(subcommand)]
        command: bluetooth::Action,
    },
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
}
#[derive(Subcommand)]
enum ConfigCommand {
    Show,
    Path,
}
#[derive(Subcommand)]
enum ServiceCommand {
    Install {
        #[arg(long, value_enum, default_value_t=InstallMode::Auto)]
        mode: InstallMode,
        /// Address passed to `oswg serve` (default: 127.0.0.1).
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Port passed to `oswg serve` (default: 8080).
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
    Start,
    Stop,
    Restart,
    Status,
    Uninstall,
}
#[derive(Clone, Copy, ValueEnum)]
enum InstallMode {
    Auto,
    Mise,
    Standalone,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    match Cli::parse().command {
        Commands::Version => println!("oswg {}", env!("CARGO_PKG_VERSION")),
        Commands::Info => {
            let c = Config::load()?;
            println!("OS-WiFi Gateway {}", env!("CARGO_PKG_VERSION"));
            println!("Architecture: {}", env::consts::ARCH);
            println!("Network mode: {}", c.network.mode);
            println!("Uplink: {}", c.network.uplink);
            println!("Bridge: {}", c.network.bridge);
            println!("Config: {}", oswg_core::config_path().display());
        }
        Commands::Doctor => {
            for c in diagnostics() {
                println!(
                    "[{:<11}] {:<28} {}",
                    c.status,
                    c.name,
                    c.detail.replace('\n', " | ")
                );
            }
        }
        Commands::Wifi { command } => wifi::run(command)?,
        Commands::Bluetooth { command } => bluetooth::run(command)?,
        Commands::Serve { host, port } => oswg_api::serve(&host, port).await?,
        Commands::Config {
            command: ConfigCommand::Show,
        } => print!("{}", Config::load()?.to_pretty_toml()?),
        Commands::Config {
            command: ConfigCommand::Path,
        } => println!("{}", oswg_core::config_path().display()),
        Commands::Service { command } => service_command(command)?,
    }
    Ok(())
}

fn service_command(command: ServiceCommand) -> Result<()> {
    match command {
        ServiceCommand::Install { mode, host, port } => install_service(mode, &host, port)?,
        ServiceCommand::Uninstall => {
            require_root()?;
            let _ = Command::new("systemctl")
                .args(["disable", "--now", "oswg.service"])
                .status();
            fs::remove_file("/etc/systemd/system/oswg.service").context("remove systemd unit")?;
            systemctl(&["daemon-reload"])?;
            println!("OSWG systemd service removed.");
        }
        ServiceCommand::Start => systemctl(&["start", "oswg.service"])?,
        ServiceCommand::Stop => systemctl(&["stop", "oswg.service"])?,
        ServiceCommand::Restart => systemctl(&["restart", "oswg.service"])?,
        ServiceCommand::Status => systemctl(&["status", "oswg.service", "--no-pager"])?,
    }
    Ok(())
}

const SYSTEM_SHIM: &str = "/usr/local/share/mise/shims/oswg";

fn install_service(mode: InstallMode, host: &str, port: u16) -> Result<()> {
    require_root()?;
    validate_bind_host(host)?;
    let current = env::current_exe().context("resolve current executable")?;
    use std::os::unix::fs::PermissionsExt;
    let has_shim =
        fs::metadata(SYSTEM_SHIM).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let exe = service_executable(mode, &current, has_shim)?;
    let unit = service_unit(
        include_str!("../../../packaging/systemd/oswg.service"),
        exe,
        host,
        port,
    );
    fs::create_dir_all("/var/lib/oswg")?;
    fs::create_dir_all("/etc/oswg")?;
    fs::write("/etc/systemd/system/oswg.service", unit)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "oswg.service"])?;
    println!("Installed oswg.service using {exe}");
    println!("Start with: sudo systemctl start oswg");
    Ok(())
}

fn service_unit(template: &str, exe: &str, host: &str, port: u16) -> String {
    template.replace(
        "ExecStart=/usr/local/share/mise/shims/oswg serve --host 127.0.0.1 --port 8080",
        &format!(
            "ExecStart={} serve --host {} --port {}",
            systemd_escape(exe),
            systemd_escape(host),
            port
        ),
    )
}

fn validate_bind_host(host: &str) -> Result<()> {
    if host.trim().is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!(
            "host must be a non-empty address or hostname without whitespace or control characters"
        );
    }
    Ok(())
}

// Privileged helpers must not resolve executables through the invoking user's PATH.
// Pin the system shim explicitly so the unit cannot drift to a different binary
// merely because PATH or a stale shim directory changes.
fn service_executable(mode: InstallMode, current: &Path, has_shim: bool) -> Result<&str> {
    match mode {
        InstallMode::Mise if has_shim => Ok(SYSTEM_SHIM),
        InstallMode::Mise => {
            bail!("missing system mise shim; run mise install --system and mise reshim --system")
        }
        InstallMode::Auto if has_shim => Ok(SYSTEM_SHIM),
        InstallMode::Auto | InstallMode::Standalone => {
            current.to_str().context("non-UTF-8 executable path")
        }
    }
}

#[test]
fn service_unit_uses_requested_bind_address() {
    let template = include_str!("../../../packaging/systemd/oswg.service");
    let unit = service_unit(
        template,
        "/usr/local/share/mise/shims/oswg",
        "0.0.0.0",
        28473,
    );
    assert!(
        unit.contains(
            "ExecStart=/usr/local/share/mise/shims/oswg serve --host 0.0.0.0 --port 28473"
        )
    );
    assert!(!unit.contains("ExecStart=oswg serve --host 127.0.0.1 --port 8080"));
}

#[test]
fn service_bind_host_rejects_empty_or_control_input() {
    assert!(validate_bind_host("0.0.0.0").is_ok());
    assert!(validate_bind_host("localhost").is_ok());
    assert!(validate_bind_host("").is_err());
    assert!(validate_bind_host("127.0.0.1\n").is_err());
    assert!(validate_bind_host("bad host").is_err());
}

#[test]
fn service_selection_respects_explicit_mode_and_missing_shims() {
    let binary = Path::new("/opt/oswg/bin/oswg");
    assert_eq!(
        service_executable(InstallMode::Auto, binary, true).unwrap(),
        SYSTEM_SHIM
    );
    assert_eq!(
        service_executable(InstallMode::Mise, binary, true).unwrap(),
        SYSTEM_SHIM
    );
    assert!(service_executable(InstallMode::Mise, binary, false).is_err());
    for (mode, shim) in [(InstallMode::Standalone, true), (InstallMode::Auto, false)] {
        assert_eq!(
            service_executable(mode, binary, shim).unwrap(),
            "/opt/oswg/bin/oswg"
        );
    }
}

fn systemd_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "%%")
        .replace(' ', "\\x20")
        .replace(['\r', '\n'], "")
}
fn require_root() -> Result<()> {
    if libc_geteuid() != 0 {
        bail!("this operation requires root; run with sudo");
    }
    Ok(())
}
#[cfg(unix)]
fn libc_geteuid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}
#[cfg(not(unix))]
fn libc_geteuid() -> u32 {
    1
}
fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .args(args)
        .status()
        .context("run systemctl")?;
    if !status.success() {
        bail!("systemctl {:?} failed with {}", args, status);
    }
    Ok(())
}
