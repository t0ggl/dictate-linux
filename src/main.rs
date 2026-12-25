use std::time::Duration;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use dictate_linux::asr::models::{
    DownloadProgress, download_model_with_progress, final_model_spec, live_model_spec,
};
use dictate_linux::config::{AppPaths, Config};
use dictate_linux::daemon::run_daemon;
use dictate_linux::ipc::{IpcRequest, send_request, spawn_daemon_and_wait};

#[derive(Debug, Parser)]
#[command(
    name = "dictate",
    version,
    about = "Local push-to-talk dictation for Linux Wayland"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the background dictation daemon (keeps models warm, listens on evdev + Unix socket).
    Daemon,
    /// Start a hands-free recording session.
    Start,
    /// Stop the current recording, transcribe, and insert text.
    Stop,
    /// Toggle recording (start hands-free if idle, finish if recording).
    Toggle,
    /// Cancel the current recording and discard audio.
    Cancel,
    /// Re-insert the most recent transcript.
    PasteLast,
    /// Print daemon status.
    Status,
    /// Reload ~/.config/dictate/config.toml in the running daemon.
    ReloadConfig,
    /// Reload ~/.config/dictate/vocabulary.txt in the running daemon.
    ReloadVocab,
    /// Stop the running daemon cleanly.
    Quit,
    /// Download configured ONNX models into ~/.local/share/dictate/models/.
    DownloadModels,
    /// Print the default example config.toml.
    ExampleConfig,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let paths = AppPaths::from_env();
    let config = Config::load_from(&paths.config_file)?;

    match cli.command {
        Commands::Daemon => run_daemon(paths, config).await,
        Commands::DownloadModels => {
            let models_root = config.effective_models_dir(&paths);
            let live = live_model_spec(config.live_model);
            let final_m = final_model_spec(config.final_model);
            println!("Downloading models to {} ...", models_root.display());
            tokio::task::spawn_blocking(move || {
                download_model_with_progress(&models_root, live, DownloadProgress::Terminal)?;
                download_model_with_progress(&models_root, final_m, DownloadProgress::Terminal)?;
                Ok::<(), anyhow::Error>(())
            })
            .await??;
            println!("Done.");
            Ok(())
        }
        Commands::ExampleConfig => {
            print!("{}", Config::example_toml());
            Ok(())
        }
        cmd => {
            let req = match cmd {
                Commands::Start => IpcRequest::Start,
                Commands::Stop => IpcRequest::Stop,
                Commands::Toggle => IpcRequest::Toggle,
                Commands::Cancel => IpcRequest::Cancel,
                Commands::PasteLast => IpcRequest::PasteLast,
                Commands::Status => IpcRequest::Status,
                Commands::ReloadConfig => IpcRequest::ReloadConfig,
                Commands::ReloadVocab => IpcRequest::ReloadVocab,
                Commands::Quit => IpcRequest::Quit,
                Commands::Daemon | Commands::DownloadModels | Commands::ExampleConfig => {
                    unreachable!()
                }
            };

            let socket = config.effective_socket_path(&paths);
            let resp = match send_request(&socket, &req).await {
                Ok(r) => r,
                Err(_) if req.should_auto_spawn() => {
                    spawn_daemon_and_wait(&socket, Duration::from_secs(10)).await?;
                    send_request(&socket, &req).await?
                }
                Err(err) => {
                    if matches!(req, IpcRequest::Status) {
                        println!(r#"{{"ok":false,"message":"daemon not running"}}"#);
                        return Ok(());
                    }
                    if matches!(req, IpcRequest::Quit) {
                        println!("daemon not running");
                        return Ok(());
                    }
                    return Err(err);
                }
            };

            if let Some(status) = resp.status {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else if let Some(text) = resp.text {
                println!("{text}");
            } else if let Some(msg) = resp.message {
                if resp.ok {
                    println!("{msg}");
                } else {
                    eprintln!("error: {msg}");
                    std::process::exit(1);
                }
            }
            Ok(())
        }
    }
}
