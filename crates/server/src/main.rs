use std::process::ExitCode;
use std::sync::Arc;

use llm::config::{Provider, ProviderKeys};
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
    for provider in Provider::ALL {
        match keys.key(provider) {
            Ok(_) => log.info(format!(
                "{} key found in {}",
                provider.name(),
                provider.env_var()
            )),
            Err(missing) => log.warn(missing),
        }
    }
    let listener = server::bind(server::DEFAULT_ADDR).await?;
    log.info(format!(
        "SRE Workbench listening on http://{}",
        listener.local_addr()?
    ));
    axum::serve(listener, server::build_app(keys)).await?;
    Ok(())
}
