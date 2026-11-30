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
    // One redactor for the logger and the responses; Settings keeps it current as keys are typed.
    let shared = server::redaction::SharedRedactor::new(keys.redactor());
    let log = Arc::new(Logger::stderr_shared(shared.clone()));
    install_panic_hook(log.clone());
    match run(&log, &keys, shared).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log.error(err);
            ExitCode::FAILURE
        }
    }
}

async fn run(
    log: &Arc<Logger>,
    keys: &ProviderKeys,
    shared: server::redaction::SharedRedactor,
) -> Result<(), Box<dyn std::error::Error>> {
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
    match llm::secrets::Vault::from_env(|n| std::env::var(n).ok()) {
        Ok(vault) if vault.storage() == llm::secrets::Storage::Encrypted => {
            log.info("keys typed in Settings are stored encrypted");
        }
        Ok(_) => log.warn(
            "WORKBENCH_SECRET_KEY is not set: keys typed in Settings are stored as typed. Fine for a \
             local trial; for anything else run `cargo run -p server --bin generate-secret-key` and set it",
        ),
        Err(e) => return Err(e.to_string().into()),
    }
    let data_dir = std::env::var_os("WORKBENCH_DATA_DIR")
        .map_or_else(|| PathBuf::from("workbench-data"), PathBuf::from);
    log.info(format!("data directory: {}", data_dir.display()));
    // Before anything can be read or served: finish what a crash left half done.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let (app, recovered) = server::startup_shared(&data_dir, shared, now)?;
    for (project, stage) in recovered {
        log.warn(format!(
            "project {project}: stage {:?} of run {} was interrupted and is now failed",
            stage.stage, stage.run_id
        ));
    }
    start_otlp_receiver(log, &data_dir);
    let listener = server::bind(server::DEFAULT_ADDR).await?;
    log.info(format!(
        "SRE Workbench listening on http://{}",
        listener.local_addr()?
    ));
    axum::serve(listener, app).await?;
    Ok(())
}

/// Start the OTLP/HTTP receiver beside the API (S3.3). `WORKBENCH_OTLP_ADDR` changes the address
/// (it must be loopback) and `off` disables it. A receiver that cannot start (the port is often
/// taken by a collector on the same machine) is a warning, not a reason to stop the workbench.
fn start_otlp_receiver(log: &Arc<Logger>, data_dir: &std::path::Path) {
    let setting = std::env::var("WORKBENCH_OTLP_ADDR").ok();
    let addr = match setting.as_deref().map(str::trim) {
        Some("off") => {
            log.info("OTLP receiver is off (WORKBENCH_OTLP_ADDR=off)");
            return;
        }
        Some(text) if !text.is_empty() => match text.parse() {
            Ok(addr) => addr,
            Err(e) => {
                log.warn(format!("WORKBENCH_OTLP_ADDR `{text}` is not an address ({e}); OTLP receiver not started"));
                return;
            }
        },
        _ => server::otlp::DEFAULT_OTLP_ADDR,
    };
    let sink = match server::otlp::DbSpanSink::open(data_dir) {
        Ok(sink) => Arc::new(sink),
        Err(e) => {
            log.warn(format!("OTLP receiver not started: {e}"));
            return;
        }
    };
    let log = log.clone();
    tokio::spawn(async move {
        // Say it is listening only once it is.
        match server::bind(addr).await {
            Ok(listener) => {
                log.info(format!(
                    "OTLP/HTTP (JSON) receiver on http://{addr}/v1/traces"
                ));
                if let Err(e) = axum::serve(listener, server::otlp::otlp_app(sink)).await {
                    log.warn(format!("OTLP receiver stopped: {e}"));
                }
            }
            Err(e) => log.warn(format!("OTLP receiver not started: {e}")),
        }
    });
}
