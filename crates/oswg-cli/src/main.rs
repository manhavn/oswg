use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use oswg_core::{Config, diagnostics};
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
};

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
        ServiceCommand::Install { mode } => install_service(mode)?,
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

fn install_service(mode: InstallMode) -> Result<()> {
    require_root()?;
    let exe = resolve_executable(mode)?;
    let home = env::var("SUDO_USER")
        .ok()
        .and_then(|u| lookup_home(&u))
        .or_else(|| env::var("HOME").ok())
        .unwrap_or_else(|| "/root".into());
    let path = env::var("PATH")
        .unwrap_or_else(|_| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    let unit = format!(
        "[Unit]
Description=OS-WiFi Gateway
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={} serve --host 127.0.0.1 --port 8080
Restart=on-failure
RestartSec=3
Environment=HOME={}
Environment=PATH={}
Environment=RUST_LOG=info
WorkingDirectory=/var/lib/oswg

[Install]
WantedBy=multi-user.target
",
        systemd_escape(exe.to_string_lossy().as_ref()),
        systemd_escape(&home),
        systemd_escape(&path)
    );
    fs::create_dir_all("/var/lib/oswg")?;
    fs::create_dir_all("/etc/oswg")?;
    fs::write("/etc/systemd/system/oswg.service", unit)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "oswg.service"])?;
    println!("Installed oswg.service using {}", exe.display());
    println!("Start with: sudo systemctl start oswg");
    Ok(())
}

fn resolve_executable(mode: InstallMode) -> Result<PathBuf> {
    let current = env::current_exe().context("resolve current executable")?;
    let home = env::var("SUDO_USER")
        .ok()
        .and_then(|u| lookup_home(&u))
        .or_else(|| env::var("HOME").ok())
        .unwrap_or_default();
    let mise_shim = if home.is_empty() {
        None
    } else {
        let candidate = PathBuf::from(&home).join(".local/share/mise/shims/oswg");
        candidate.is_file().then_some(candidate)
    };
    let path_oswg = find_in_path("oswg");
    let shim =
        mise_shim.or_else(|| path_oswg.filter(|p| p.to_string_lossy().contains("mise/shims")));
    match mode {
        InstallMode::Standalone => Ok(current),
        InstallMode::Mise => shim.ok_or_else(|| {
            anyhow::anyhow!(
                "mise shim not found; install oswg through mise or use --mode standalone"
            )
        }),
        InstallMode::Auto => Ok(shim.unwrap_or(current)),
    }
}
fn find_in_path(name: &str) -> Option<PathBuf> {
    let output = Command::new("which")
        .arg(name)
        .stdout(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}
fn lookup_home(user: &str) -> Option<String> {
    let out = Command::new("getent")
        .args(["passwd", user])
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    line.split(':').nth(5).map(str::to_string)
}
fn systemd_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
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
