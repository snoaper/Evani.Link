//! `evani-link-access`: the relay's access check (BUILD-PLAN M11a). See the library
//! documentation and `link/hints/deploy.md`.

use std::process::ExitCode;

use link_access::{
    AccessServer, Command, Config,
    allow_file::read_allow_file,
    config::{HELP, env},
    rule::Rule,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let command = match link_access::parse_args(std::env::args().skip(1), |k| std::env::var(k).ok())
    {
        Ok(c) => c,
        Err(err) => {
            eprintln!("evani-link-access: {err}");
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Help => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("evani-link-access {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::CheckAllowFile(path) => match read_allow_file(&path) {
            Ok(keys) => {
                println!(
                    "The allow file {} is fine: {} device keys.",
                    path.display(),
                    keys.len()
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("evani-link-access: {err}");
                ExitCode::from(2)
            }
        },
        Command::Run(config) => run(config).await,
    }
}

async fn run(config: Config) -> ExitCode {
    init_logging();
    let server = match AccessServer::start(&config).await {
        Ok(s) => s,
        Err(err) => {
            tracing::error!("{err}");
            eprintln!("evani-link-access: {err}");
            return ExitCode::from(1);
        }
    };
    let token = if config.token.is_some() {
        "a shared token is required"
    } else {
        "no token is required"
    };
    match server.service().rule() {
        Rule::Everyone => tracing::warn!(
            "Test mode: every computer is let in. Never use this on the real introductions server."
        ),
        Rule::AllowFile(file) => tracing::info!(
            keys = file.len(),
            "Only computers on the allow file {} are let in.",
            file.path().display()
        ),
        Rule::AccountService(svc) => tracing::warn!(
            "The account-service check is a stub until the account service can answer (BUILD-PLAN D8): every computer is turned away. Address: {}",
            svc.url()
        ),
    }
    tracing::info!(
        "Listening on {} ({token}). The relay's access.http.url is {}",
        server.local_addr(),
        server.check_url()
    );

    wait_for_stop().await;
    tracing::info!("Stopping.");
    let counts = server.shutdown().await;
    tracing::info!(
        "Stopped after {} checks: {} let in, {} turned away, {} refused as malformed.",
        counts.allowed + counts.denied + counts.rejected,
        counts.allowed,
        counts.denied,
        counts.rejected
    );
    ExitCode::SUCCESS
}

fn init_logging() {
    let filter = std::env::var(env::LOG)
        .ok()
        .and_then(|f| EnvFilter::try_new(f).ok())
        .unwrap_or_else(|| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

/// Ctrl+C everywhere; also SIGTERM on Unix (what `docker stop` and systemd send).
async fn wait_for_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
