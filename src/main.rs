use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use modeltorrent::cli::{run, Cli};
use modeltorrent::error::report_error;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let as_json = cli.json;

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let code = report_error(&err, as_json);
            ExitCode::from(code.clamp(0, 255) as u8)
        }
    }
}
