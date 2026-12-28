#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_sas;

use std::error::Error;
use std::io;
use std::path::PathBuf;

use entangle_core::system_service::{
    ServiceWanConfig, SystemService, SystemServiceDirectory, decode_device_key,
};
use entangle_identity::DeviceId;
use entangle_proto::DEFAULT_SYSTEM_SERVICE_PORT;

const DEFAULT_STUN_SERVER: &str = "stun:stun.l.google.com:19302";

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let executable = std::env::current_exe()?;
    let directory = SystemServiceDirectory::new(
        executable
            .parent()
            .ok_or_else(|| io::Error::other("Service executable directory unavailable"))?
            .join("state"),
    );
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    match args.as_slice() {
        ["init", name] => {
            directory.initialize(name)?;
            print_info(&directory)?;
        }
        ["allow", key] => {
            let key = decode_device_key(key)?;
            directory.set_approved(&key, true)?;
            println!("Approved {}", DeviceId::from_public_key(&key).as_str());
        }
        ["revoke", key] => {
            let key = decode_device_key(key)?;
            directory.set_approved(&key, false)?;
            println!("Revoked {}", DeviceId::from_public_key(&key).as_str());
        }
        ["list"] => {
            for key in directory.approved_devices()? {
                println!(
                    "{}  {}",
                    DeviceId::from_public_key(&key).as_str(),
                    hex::encode(key)
                );
            }
        }
        ["info"] => print_info(&directory)?,
        ["wan", "status"] => print_wan_status(&directory)?,
        ["wan", "disable"] => {
            directory.set_wan(None)?;
            println!("System service WAN disabled");
        }
        ["wan", "set", url] => {
            directory.set_wan(Some(ServiceWanConfig {
                enabled: true,
                signaling_url: (*url).to_owned(),
                auth_token: String::new(),
                stun_servers: vec![DEFAULT_STUN_SERVER.into()],
            }))?;
            print_wan_status(&directory)?;
        }
        ["wan", "set", url, token] => {
            directory.set_wan(Some(ServiceWanConfig {
                enabled: true,
                signaling_url: (*url).to_owned(),
                auth_token: (*token).to_owned(),
                stun_servers: vec![DEFAULT_STUN_SERVER.into()],
            }))?;
            print_wan_status(&directory)?;
        }
        ["wan", "set", url, token, stun] => {
            let stun_servers = stun
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            directory.set_wan(Some(ServiceWanConfig {
                enabled: true,
                signaling_url: (*url).to_owned(),
                auth_token: (*token).to_owned(),
                stun_servers,
            }))?;
            print_wan_status(&directory)?;
        }
        ["policy", "uac", "status"] => {
            let allowed = directory.allow_uac_desktop()?;
            println!(
                "Windows UAC secure desktop remote interaction: {}",
                if allowed { "enabled" } else { "disabled" }
            );
        }
        ["policy", "uac", "enable"] => {
            directory.set_allow_uac_desktop(true)?;
            println!("Windows UAC secure desktop remote interaction: enabled");
        }
        ["policy", "uac", "disable"] => {
            directory.set_allow_uac_desktop(false)?;
            println!("Windows UAC secure desktop remote interaction: disabled");
        }
        ["run"] => run_foreground(directory, executable)?,
        #[cfg(target_os = "macos")]
        ["agent", "--session", session] => run_macos_agent_cli(session)?,
        #[cfg(windows)]
        ["service"] => windows::dispatch(directory)?,
        #[cfg(windows)]
        ["worker", "--pipe", pipe, "--desktop", desktop] => run_windows_worker_cli(pipe, desktop)?,
        [] | ["--help"] => {
            println!(
                "entangle-service init <name> | allow <public-key> | revoke <public-key> | list | info | wan <set <url> [token] [stun] | disable | status> | policy uac <enable|disable|status> | run"
            );
        }
        _ => {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "See entangle-service --help").into(),
            );
        }
    }
    Ok(())
}

fn print_info(directory: &SystemServiceDirectory) -> io::Result<()> {
    let (name, id) = directory.info()?;
    let wan_note = match directory.wan_config()? {
        Some(w) if w.enabled && !w.signaling_url.trim().is_empty() => {
            format!(" · WAN {}", w.signaling_url)
        }
        _ => String::new(),
    };
    println!(
        "{name} · {} · UDP {DEFAULT_SYSTEM_SERVICE_PORT}{wan_note}",
        id.as_str()
    );
    Ok(())
}

fn print_wan_status(directory: &SystemServiceDirectory) -> io::Result<()> {
    match directory.wan_config()? {
        Some(w) if w.enabled => {
            println!(
                "WAN enabled · signaling={} · stun={}",
                w.signaling_url,
                if w.stun_servers.is_empty() {
                    "(none)".to_string()
                } else {
                    w.stun_servers.join(",")
                }
            );
        }
        _ => println!("WAN disabled (LAN only)"),
    }
    Ok(())
}

fn run_foreground(
    directory: SystemServiceDirectory,
    executable: PathBuf,
) -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let stop = async {
            #[cfg(unix)]
            tokio::select! {
                _ = sigterm.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
        };
        let service = SystemService::bind_default(directory)?;
        #[cfg(target_os = "macos")]
        let service = {
            let console =
                entangle_core::system_console_macos::MacOsConsoleBackend::start(executable);
            service.with_console(console)
        };
        #[cfg(not(target_os = "macos"))]
        let _ = executable;
        tracing::info!(port = service.port(), "System service listening");
        service.run(stop, true).await;
        Ok(())
    })
}

#[cfg(target_os = "macos")]
fn run_macos_agent_cli(session: &str) -> Result<(), Box<dyn Error>> {
    use entangle_core::system_console_macos::{MacAgentSession, run_macos_agent};

    let kind = match session {
        "aqua" => MacAgentSession::Aqua,
        "loginwindow" => MacAgentSession::LoginWindow,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected --session aqua or --session loginwindow",
            )
            .into());
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let stop = async {
            tokio::select! {
                _ = sigterm.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
        };
        run_macos_agent(kind, stop).await;
        Ok(())
    })
}

#[cfg(windows)]
fn run_windows_worker_cli(pipe: &str, desktop: &str) -> Result<(), Box<dyn Error>> {
    use entangle_core::system_console_windows::{WindowsWorkerDesktop, run_windows_worker};

    let desk = match desktop {
        "winlogon" => WindowsWorkerDesktop::Winlogon,
        "default" => WindowsWorkerDesktop::Default,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected --desktop default or --desktop winlogon",
            )
            .into());
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async { run_windows_worker(pipe, desk).await.map_err(io::Error::other) })?;
    Ok(())
}
