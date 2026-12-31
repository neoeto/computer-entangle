#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod annotation;
mod app;
mod autostart;
mod glow_overlay;
mod keymap;
mod message;
mod native_gestures;
mod path_complete;
mod renderer;
mod terminal_keys;
mod tray;
mod ui;
mod updater;
mod window_refresh;

use app::{EntangleApp, LaunchArgs};

fn parse_launch_args() -> LaunchArgs {
    let mut profile = None;
    let mut port_override = None;
    let mut minimized = false;
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--profile" => {
                profile = iter.next();
            }
            "--port" => {
                port_override = iter.next().and_then(|s| s.parse::<u16>().ok());
            }
            "--minimized" => {
                minimized = true;
            }
            _ => {}
        }
    }
    LaunchArgs {
        profile,
        port_override,
        minimized,
    }
}

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let launch_args = parse_launch_args();

    // Iced 0.14 multi-window daemon with Tokio async executor & wgpu GPU renderer.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    let _guard = rt.enter();

    iced::daemon(
        move || EntangleApp::boot(launch_args.clone()),
        EntangleApp::update,
        EntangleApp::view,
    )
    .subscription(EntangleApp::subscription)
    .title(EntangleApp::title)
    .theme(EntangleApp::theme)
    .run()
}
