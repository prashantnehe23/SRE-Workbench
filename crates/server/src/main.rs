use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let listener = server::bind(server::DEFAULT_ADDR).await?;
    println!(
        "SRE Workbench listening on http://{}",
        listener.local_addr()?
    );
    axum::serve(listener, server::app()).await?;
    Ok(())
}
