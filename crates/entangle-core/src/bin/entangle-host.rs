//! Standalone zero-GUI Host daemon & CLI (`entangle-host`) for Linux desktops and headless servers.
//!
//! Shares the exact same `ConfigStore` and `HostServiceHandle` as the GUI app (`entangle-app`),
//! without pulling in `iced`, `wgpu`, or Vulkan/OpenGL dependencies.

use std::error::Error;
use std::io;
use std::sync::Arc;

use entangle_core::{HostEvent, HostServiceHandle};
use entangle_identity::{ConfigStore, DeviceId};
use entangle_media::{CapturedFrame, MediaError, ScreenCapturer};
use entangle_proto::{DEFAULT_PORT, DisplayInfo};
use entangle_transport::{LanDiscovery, QuicTransport, WanSettings};

const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun.cloudflare.com:3478",
];

/// Minimal capturer used with `--headless` on display-less Linux servers so file transfers and
/// remote PTY terminals work without initializing any X11/Wayland backend.
struct HeadlessNoDisplayCapturer;

impl ScreenCapturer for HeadlessNoDisplayCapturer {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, MediaError> {
        Ok(Vec::new())
    }

    fn capture_frame(&self, display_id: u32, _pts_us: u64) -> Result<CapturedFrame, MediaError> {
        Err(MediaError::DisplayNotFound(display_id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunOptions {
    profile: Option<String>,
    port: Option<u16>,
    headless: bool,
    no_input: bool,
    device_name: Option<String>,
    password: Option<String>,
    wan_url: Option<String>,
    wan_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliCommand {
    Run(RunOptions),
    Info {
        profile: Option<String>,
    },
    SetPassword {
        profile: Option<String>,
        password: Option<String>,
    },
    WanStatus {
        profile: Option<String>,
    },
    WanDisable {
        profile: Option<String>,
    },
    WanSet {
        profile: Option<String>,
        url: String,
        token: String,
        stun_servers: Vec<String>,
    },
    WebStatus {
        profile: Option<String>,
    },
    WebEnable {
        profile: Option<String>,
        port: Option<u16>,
    },
    WebDisable {
        profile: Option<String>,
    },
    TrustList {
        profile: Option<String>,
    },
    TrustRevoke {
        profile: Option<String>,
        device_id: String,
    },
    Help,
}

fn parse_cli_args(raw: &[String]) -> Result<CliCommand, String> {
    let mut profile: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();

    // Extract global `--profile <name>` anywhere in argv for convenience, preserving other flags
    // for `run`.
    let mut idx = 0;
    while idx < raw.len() {
        if raw[idx] == "--profile" {
            let val = raw
                .get(idx + 1)
                .ok_or_else(|| "missing value after --profile".to_string())?;
            profile = Some(val.clone());
            idx += 2;
        } else {
            positional.push(raw[idx].clone());
            idx += 1;
        }
    }

    let args: Vec<&str> = positional.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["-h"] | ["--help"] | ["help"] => Ok(CliCommand::Help),
        ["info"] => Ok(CliCommand::Info { profile }),
        ["set-password", "--clear"] => Ok(CliCommand::SetPassword {
            profile,
            password: None,
        }),
        ["set-password", pwd] => Ok(CliCommand::SetPassword {
            profile,
            password: Some((*pwd).to_string()),
        }),
        ["wan", "status"] => Ok(CliCommand::WanStatus { profile }),
        ["wan", "disable"] => Ok(CliCommand::WanDisable { profile }),
        ["wan", "set", url] => Ok(CliCommand::WanSet {
            profile,
            url: (*url).to_string(),
            token: String::new(),
            stun_servers: DEFAULT_STUN_SERVERS.iter().map(|s| (*s).to_string()).collect(),
        }),
        ["wan", "set", url, token] => Ok(CliCommand::WanSet {
            profile,
            url: (*url).to_string(),
            token: (*token).to_string(),
            stun_servers: DEFAULT_STUN_SERVERS.iter().map(|s| (*s).to_string()).collect(),
        }),
        ["wan", "set", url, token, stun] => {
            let stun_servers = stun
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            Ok(CliCommand::WanSet {
                profile,
                url: (*url).to_string(),
                token: (*token).to_string(),
                stun_servers,
            })
        }
        ["web", "status"] => Ok(CliCommand::WebStatus { profile }),
        ["web", "disable"] => Ok(CliCommand::WebDisable { profile }),
        ["web", "enable"] => Ok(CliCommand::WebEnable {
            profile,
            port: None,
        }),
        ["web", "enable", port_str] => {
            let port = port_str
                .parse::<u16>()
                .map_err(|_| format!("invalid web port: {port_str}"))?;
            Ok(CliCommand::WebEnable {
                profile,
                port: Some(port),
            })
        }
        ["trust", "list"] => Ok(CliCommand::TrustList { profile }),
        ["trust", "revoke", dev_id] => Ok(CliCommand::TrustRevoke {
            profile,
            device_id: (*dev_id).to_string(),
        }),
        ["run", rest @ ..] => {
            let mut opts = RunOptions {
                profile,
                port: None,
                headless: false,
                no_input: false,
                device_name: None,
                password: None,
                wan_url: None,
                wan_token: None,
            };
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--headless" => {
                        opts.headless = true;
                        i += 1;
                    }
                    "--no-input" => {
                        opts.no_input = true;
                        i += 1;
                    }
                    "--port" => {
                        let p = rest
                            .get(i + 1)
                            .ok_or_else(|| "missing value after --port".to_string())?
                            .parse::<u16>()
                            .map_err(|_| "invalid port number".to_string())?;
                        opts.port = Some(p);
                        i += 2;
                    }
                    "--name" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| "missing value after --name".to_string())?;
                        opts.device_name = Some((*v).to_string());
                        i += 2;
                    }
                    "--password" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| "missing value after --password".to_string())?;
                        opts.password = Some((*v).to_string());
                        i += 2;
                    }
                    "--wan-url" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| "missing value after --wan-url".to_string())?;
                        opts.wan_url = Some((*v).to_string());
                        i += 2;
                    }
                    "--wan-token" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| "missing value after --wan-token".to_string())?;
                        opts.wan_token = Some((*v).to_string());
                        i += 2;
                    }
                    other => return Err(format!("unknown flag for `run`: {other}")),
                }
            }
            Ok(CliCommand::Run(opts))
        }
        _ => Err("unrecognized command; run `entangle-host --help`".to_string()),
    }
}

fn print_help() {
    println!(
        "Computer Entangle — Standalone Host Daemon (zero-GUI)\n\n\
USAGE:\n  \
  entangle-host run [--profile <name>] [--port <u16>] [--headless] [--no-input]\n                    [--name <name>] [--password <pass>] [--wan-url <url>] [--wan-token <token>]\n  \
  entangle-host info [--profile <name>]\n  \
  entangle-host set-password <password | --clear> [--profile <name>]\n  \
  entangle-host wan <set <url> [token] [stun1,stun2] | disable | status> [--profile <name>]\n  \
  entangle-host web <enable [port] | disable | status> [--profile <name>]\n  \
  entangle-host trust <list | revoke <device-id>> [--profile <name>]\n\n\
NOTES:\n  \
  - Use `--headless` on display-less Linux servers for file transfer & remote PTY terminal.\n  \
  - Shares identity and configuration with `entangle-app` (`~/.config/entangle/`)."
    );
}

fn load_store(profile: Option<&str>) -> Result<ConfigStore, Box<dyn Error>> {
    Ok(ConfigStore::default_for_profile(profile)?)
}

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let raw: Vec<String> = std::env::args().skip(1).collect();
    let cmd = parse_cli_args(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    match cmd {
        CliCommand::Help => {
            print_help();
            Ok(())
        }
        CliCommand::Info { profile } => {
            let store = load_store(profile.as_deref())?;
            let cfg = store.load_or_create()?;
            let id = cfg.identity()?;
            println!("Device Name : {}", cfg.device_name);
            println!("Device ID   : {}", id.device_id().as_str());
            println!("Public Key  : {}", hex::encode(id.public_key_bytes()));
            println!("Listen Port : UDP {}", cfg.listen_port);
            println!(
                "LAN Web     : {}",
                if cfg.lan_web_enabled {
                    format!("enabled (HTTPS/WSS port {})", cfg.lan_web_port)
                } else {
                    "disabled".to_string()
                }
            );
            println!(
                "WAN         : {}",
                if cfg.wan.enabled && !cfg.wan.signaling_url.trim().is_empty() {
                    format!("enabled ({})", cfg.wan.signaling_url)
                } else {
                    "disabled".to_string()
                }
            );
            println!("Trusted     : {} device(s)", cfg.trusted_devices.len());
            println!("Config Path : {}", store.path().display());
            Ok(())
        }
        CliCommand::SetPassword { profile, password } => {
            let store = load_store(profile.as_deref())?;
            let mut cfg = store.load_or_create()?;
            cfg.fixed_password = password.filter(|p| !p.trim().is_empty());
            store.save(&cfg)?;
            if cfg.fixed_password.is_some() {
                println!("Fixed host password updated.");
            } else {
                println!("Fixed host password cleared (using dynamic 6-digit PIN).");
            }
            Ok(())
        }
        CliCommand::WanStatus { profile } => {
            let store = load_store(profile.as_deref())?;
            let cfg = store.load_or_create()?;
            if cfg.wan.enabled {
                println!(
                    "WAN enabled · signaling={} · stun={}",
                    cfg.wan.signaling_url,
                    cfg.wan.stun_servers.join(",")
                );
            } else {
                println!("WAN disabled");
            }
            Ok(())
        }
        CliCommand::WanDisable { profile } => {
            let store = load_store(profile.as_deref())?;
            let mut cfg = store.load_or_create()?;
            cfg.wan.enabled = false;
            store.save(&cfg)?;
            println!("WAN disabled.");
            Ok(())
        }
        CliCommand::WanSet {
            profile,
            url,
            token,
            stun_servers,
        } => {
            let store = load_store(profile.as_deref())?;
            let mut cfg = store.load_or_create()?;
            cfg.wan.enabled = true;
            cfg.wan.signaling_url = url;
            cfg.wan.auth_token = token;
            if !stun_servers.is_empty() {
                cfg.wan.stun_servers = stun_servers;
            }
            store.save(&cfg)?;
            println!("WAN signaling saved: {}", cfg.wan.signaling_url);
            Ok(())
        }
        CliCommand::WebStatus { profile } => {
            let store = load_store(profile.as_deref())?;
            let cfg = store.load_or_create()?;
            if cfg.lan_web_enabled {
                println!("LAN Web enabled on HTTPS/WSS port {}", cfg.lan_web_port);
            } else {
                println!("LAN Web disabled");
            }
            Ok(())
        }
        CliCommand::WebEnable { profile, port } => {
            let store = load_store(profile.as_deref())?;
            let mut cfg = store.load_or_create()?;
            cfg.lan_web_enabled = true;
            if let Some(p) = port {
                cfg.lan_web_port = p;
            }
            store.save(&cfg)?;
            println!("LAN Web enabled on HTTPS/WSS port {}", cfg.lan_web_port);
            Ok(())
        }
        CliCommand::WebDisable { profile } => {
            let store = load_store(profile.as_deref())?;
            let mut cfg = store.load_or_create()?;
            cfg.lan_web_enabled = false;
            store.save(&cfg)?;
            println!("LAN Web disabled.");
            Ok(())
        }
        CliCommand::TrustList { profile } => {
            let store = load_store(profile.as_deref())?;
            let cfg = store.load_or_create()?;
            if cfg.trusted_devices.is_empty() {
                println!("(no trusted devices)");
            } else {
                for dev in &cfg.trusted_devices {
                    println!(
                        "{}  {}  ({:?})  [{}]",
                        dev.device_id.as_str(),
                        dev.name,
                        dev.os,
                        dev.permissions.summary_label()
                    );
                }
            }
            Ok(())
        }
        CliCommand::TrustRevoke { profile, device_id } => {
            let store = load_store(profile.as_deref())?;
            let mut cfg = store.load_or_create()?;
            let target = DeviceId(device_id.clone());
            let before = cfg.trusted_devices.len();
            cfg.revoke_trusted_device(&target);
            store.save(&cfg)?;
            if cfg.trusted_devices.len() < before {
                println!("Revoked trusted device {device_id}");
            } else {
                println!("Trusted device not found: {device_id}");
            }
            Ok(())
        }
        CliCommand::Run(opts) => run_host_daemon(opts),
    }
}

fn run_host_daemon(opts: RunOptions) -> Result<(), Box<dyn Error>> {
    let store = load_store(opts.profile.as_deref())?;
    let mut config = store.load_or_create()?;
    config.host_enabled = true;
    if let Some(port) = opts.port {
        config.listen_port = port;
    }
    if let Some(name) = opts.device_name {
        config.device_name = name;
    }
    if let Some(pwd) = opts.password {
        config.fixed_password = Some(pwd);
    }
    if let Some(url) = opts.wan_url {
        config.wan.enabled = true;
        config.wan.signaling_url = url;
    }
    if let Some(token) = opts.wan_token {
        config.wan.auth_token = token;
    }

    let identity = config.identity()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async move {
        let listen_port = if config.listen_port == 0 {
            DEFAULT_PORT
        } else {
            config.listen_port
        };
        let transport = QuicTransport::bind(identity.clone(), listen_port)?;
        let actual_port = transport.local_addr().port();

        if config.wan.enabled
            && !config.wan.signaling_url.trim().is_empty()
            && let Err(e) = transport.enable_wan(WanSettings {
                signaling_url: config.wan.signaling_url.clone(),
                auth_token: config.wan.auth_token.clone(),
                stun_servers: config.wan.stun_servers.clone(),
            })
        {
            tracing::warn!("failed to start WAN signaling: {e}");
        }

        let _discovery = LanDiscovery::start(
            identity.device_id().clone(),
            config.device_name.clone(),
            actual_port,
            true,
        )
        .ok();

        let capturer: Option<Arc<dyn ScreenCapturer>> = if opts.headless {
            Some(Arc::new(HeadlessNoDisplayCapturer))
        } else {
            None
        };
        let enable_input = !opts.headless && !opts.no_input;

        let host = HostServiceHandle::start(
            transport.clone(),
            store,
            config.clone(),
            capturer,
            enable_input,
        );
        let mut events_rx = host.subscribe();

        println!("=======================================================");
        println!(" Computer Entangle Host ({})", config.device_name);
        println!(" Device ID   : {}", identity.device_id().as_str());
        println!(" Dynamic PIN : {}", host.current_pin());
        if config.fixed_password.is_some() {
            println!(" Fixed Pass  : configured");
        }
        println!(" LAN QUIC    : UDP :{actual_port}");
        if let Some(web_port) = host.lan_web_port() {
            println!(" LAN Web     : https://<LAN-IP>:{web_port}");
        }
        if config.wan.enabled && !config.wan.signaling_url.trim().is_empty() {
            println!(" WAN Server  : {}", config.wan.signaling_url);
        }
        println!(
            " Mode        : {}",
            if opts.headless {
                "Headless (file transfer & remote PTY only)"
            } else if opts.no_input {
                "Desktop (view-only, input disabled)"
            } else {
                "Desktop (full remote control)"
            }
        );
        println!("=======================================================");

        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

        loop {
            #[cfg(unix)]
            let event = tokio::select! {
                _ = sigterm.recv() => {
                    tracing::info!("received SIGTERM, shutting down entangle-host");
                    break;
                }
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("received Ctrl+C, shutting down entangle-host");
                    break;
                }
                ev = events_rx.recv() => ev,
            };

            #[cfg(not(unix))]
            let event = tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("received Ctrl+C, shutting down entangle-host");
                    break;
                }
                ev = events_rx.recv() => ev,
            };

            match event {
                Ok(HostEvent::PinChanged(pin)) => {
                    println!("[PIN] New 6-digit connection PIN: {pin}");
                }
                Ok(HostEvent::ControllerConnected(info)) => {
                    tracing::info!(
                        session_id = info.session_id,
                        device_id = info.device_id.as_str(),
                        device_name = info.device_name,
                        addr = %info.remote_addr,
                        mode = ?info.session_mode,
                        "controller connected"
                    );
                }
                Ok(HostEvent::ControllerDisconnected { session_id, reason }) => {
                    tracing::info!(session_id, reason, "controller disconnected");
                }
                Ok(HostEvent::ApprovalRequested(req)) => {
                    tracing::warn!(
                        request_id = req.request_id,
                        device_id = req.device_id.as_str(),
                        "manual approval is enabled in config, but entangle-host runs non-interactively; rejecting connection"
                    );
                    host.respond_approval(req.request_id, false);
                }
                Ok(HostEvent::SecurityAlert(msg)) => {
                    tracing::warn!("security alert: {msg}");
                }
                Ok(HostEvent::Error(err)) => {
                    tracing::error!("host error: {err}");
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::debug!("host event stream lagged by {n} messages");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }

        host.disconnect_active_controller("Host daemon shutting down");
        Ok::<(), Box<dyn Error>>(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_run_and_management_subcommands() {
        assert_eq!(
            parse_cli_args(&to_args(&[
                "run",
                "--profile",
                "srv",
                "--port",
                "29500",
                "--headless",
                "--no-input",
                "--name",
                "ubuntu-box",
            ]))
            .unwrap(),
            CliCommand::Run(RunOptions {
                profile: Some("srv".into()),
                port: Some(29500),
                headless: true,
                no_input: true,
                device_name: Some("ubuntu-box".into()),
                password: None,
                wan_url: None,
                wan_token: None,
            })
        );

        assert_eq!(
            parse_cli_args(&to_args(&["wan", "set", "https://sig.example.com", "tok"])).unwrap(),
            CliCommand::WanSet {
                profile: None,
                url: "https://sig.example.com".into(),
                token: "tok".into(),
                stun_servers: DEFAULT_STUN_SERVERS.iter().map(|s| (*s).to_string()).collect(),
            }
        );

        assert_eq!(
            parse_cli_args(&to_args(&["web", "enable", "29485"])).unwrap(),
            CliCommand::WebEnable {
                profile: None,
                port: Some(29485),
            }
        );

        assert_eq!(
            parse_cli_args(&to_args(&["trust", "revoke", "ENT-111-222-333"])).unwrap(),
            CliCommand::TrustRevoke {
                profile: None,
                device_id: "ENT-111-222-333".into(),
            }
        );
    }

    #[test]
    fn headless_capturer_reports_no_displays_cleanly() {
        let cap = HeadlessNoDisplayCapturer;
        assert!(cap.list_displays().unwrap().is_empty());
        assert!(matches!(
            cap.capture_frame(1, 0),
            Err(MediaError::DisplayNotFound(1))
        ));
    }
}
