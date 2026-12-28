#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_sas;

use std::error::Error;
use std::io;

use entangle_core::system_service::{SystemService, SystemServiceDirectory, decode_device_key};
use entangle_identity::DeviceId;
use entangle_proto::DEFAULT_SYSTEM_SERVICE_PORT;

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
        ["run"] => run_foreground(directory)?,
        #[cfg(windows)]
        ["service"] => windows::dispatch(directory)?,
        [] | ["--help"] => {
            println!(
                "entangle-service init <name> | allow <public-key> | revoke <public-key> | list | info | run"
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
    println!(
        "{name} · {} · UDP {DEFAULT_SYSTEM_SERVICE_PORT}",
        id.as_str()
    );
    Ok(())
}

fn run_foreground(directory: SystemServiceDirectory) -> Result<(), Box<dyn Error>> {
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
        tracing::info!(port = service.port(), "System service listening");
        service.run(stop, true).await;
        Ok(())
    })
}
