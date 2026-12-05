#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::env;
use std::net::TcpListener as StdTcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use pst2md::api::{self, AppState};
use pst2md::config::{Cli, Settings, load_dotenv};
use pst2md::db;
use pst2md::events::EventBroker;
use pst2md::jobs::JobManager;
use pst2md::relocate;
use pst2md::uploads::UploadService;
use tracing_subscriber::EnvFilter;

fn main() {
    load_dotenv();
    let headless = wants_headless();
    if let Err(error) = run() {
        let message = format!("{error:#}");
        if headless {
            eprintln!("pst2md could not start: {message}");
        } else {
            #[cfg(windows)]
            pst2md::desktop::show_error_dialog("pst2md could not start", &message);
            #[cfg(not(windows))]
            eprintln!("pst2md could not start: {message}");
        }
        std::process::exit(1);
    }
}

fn wants_headless() -> bool {
    env::args_os().any(|arg| arg == "--headless")
        || env::var("PST2MD_HEADLESS")
            .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false)
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let mut settings = Settings::from_cli(cli)?;
    init_logging();

    // Bind first. If another pst2md/Python process owns the port, we must not
    // touch the import queue in the shared database.
    let std_listener = StdTcpListener::bind((settings.host, settings.port)).with_context(|| {
        format!(
            "could not bind http://{}:{} (is pst2md already running?)",
            settings.host, settings.port
        )
    })?;
    std_listener.set_nonblocking(true)?;

    // Also after the bind: this may move the database a running instance uses.
    relocate::prepare(&mut settings)?;
    settings.ensure_directories()?;
    let settings = Arc::new(settings);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("pst2md-service")
        .build()
        .context("could not start the local service runtime")?;

    let (url, jobs) = runtime.block_on(async {
        let listener = tokio::net::TcpListener::from_std(std_listener)
            .context("could not adopt the local listening socket")?;
        let address = listener.local_addr()?;
        db::init_db(&settings.db_path)?;
        db::reconcile_data_paths(&settings.db_path, settings.effective_storage_dir())?;
        let pool = db::ReadPool::new(settings.db_path.clone(), 6);
        let broker = EventBroker::new();
        let jobs = JobManager::start(settings.clone(), broker.clone())?;
        let uploads = UploadService::new(settings.clone());
        let state = AppState {
            settings: settings.clone(),
            pool,
            broker,
            jobs: jobs.clone(),
            uploads,
            started_at: Instant::now(),
        };
        let app = api::router(state);
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                tracing::error!("local HTTP service stopped: {error:#}");
            }
        });

        let display_host = if settings.host.is_unspecified() {
            if settings.host.is_ipv6() {
                "::1".to_string()
            } else {
                "127.0.0.1".to_string()
            }
        } else {
            settings.host.to_string()
        };
        let display_host = if display_host.contains(':') {
            format!("[{display_host}]")
        } else {
            display_host
        };
        Ok::<(String, Arc<JobManager>), anyhow::Error>((
            format!("http://{display_host}:{}", address.port()),
            jobs,
        ))
    })?;

    if settings.headless {
        println!("pst2md {}", env!("CARGO_PKG_VERSION"));
        println!("  data:     {}", settings.data_dir.display());
        println!("  database: {}", settings.db_path.display());
        if let Some(storage) = &settings.storage_dir {
            println!("  storage:  {}", storage.display());
        }
        println!("  api:      {url}");
        println!("  mode:     headless");
        println!("Press Ctrl+C to stop.");
        runtime.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        jobs.shutdown();
        runtime.shutdown_timeout(Duration::from_secs(5));
        return Ok(());
    }

    #[cfg(windows)]
    {
        pst2md::desktop::run_window(url, &settings)?;
        jobs.shutdown();
        runtime.shutdown_timeout(Duration::from_secs(5));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("the desktop window is currently available on Windows only; use --headless to run the local service")
    }
}

fn init_logging() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("pst2md=info,tower_http=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .try_init();
}
