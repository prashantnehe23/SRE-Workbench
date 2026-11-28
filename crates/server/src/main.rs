use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use llm::config::{ProviderId, ProviderKeys};
use server::logging::{Logger, install_panic_hook};

#[tokio::main]
async fn main() -> ExitCode {
    // Keys come from the environment only (R12). `.env` is never read.
    let keys = ProviderKeys::from_env(|name| std::env::var(name).ok());
    let log = Arc::new(Logger::stderr(Arc::new(keys.redactor())));
    install_panic_hook(log.clone());
    match run(&log, &keys).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log.error(err);
            ExitCode::FAILURE
        }
    }
}

async fn run(log: &Logger, keys: &ProviderKeys) -> Result<(), Box<dyn std::error::Error>> {
    for provider in ProviderId::ALL {
        match keys.key(provider) {
            Ok(_) => log.info(format!(
                "{} key found in {}",
                provider.name(),
                provider.env_var()
            )),
            Err(missing) => log.warn(missing),
        }
    }
    let data_dir = std::env::var_os("WORKBENCH_DATA_DIR")
        .map_or_else(|| PathBuf::from("workbench-data"), PathBuf::from);
    log.info(format!("data directory: {}", data_dir.display()));
    // Before anything can be read or served: finish what a crash left half done.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let (app, recovered) = server::startup(&data_dir, keys, now)?;
    for (project, stage) in recovered {
        log.warn(format!(
            "project {project}: stage {:?} of run {} was interrupted and is now failed",
            stage.stage, stage.run_id
        ));
    }
    let listener = server::bind(server::DEFAULT_ADDR).await?;
    log.info(format!(
        "SRE Workbench listening on http://{}",
        listener.local_addr()?
    ));
    axum::serve(listener, app).await?;
    Ok(())
}
