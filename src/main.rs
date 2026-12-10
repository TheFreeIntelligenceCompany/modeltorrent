use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use modeltorrent::cli::{run, Cli};
use modeltorrent::error::{report_error, AppError};

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    // Detect output mode before parsing so even Clap usage errors emit valid JSON/NDJSON.
    let raw_args: Vec<String> = std::env::args().collect();
    let wants_json = raw_args.iter().any(|a| a == "--json");
    let wants_ndjson = raw_args.iter().any(|a| a == "--ndjson");

    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(clap_err) => {
            // Let `--help` and `--version` exit 0 with normal Clap output.
            if matches!(
                clap_err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = clap_err.print();
                return ExitCode::SUCCESS;
            }
            if wants_json || wants_ndjson {
                let app_err: anyhow::Error = AppError::usage(clap_err.to_string().trim()).into();
                let code = report_error(&app_err, wants_json, wants_ndjson);
                return ExitCode::from(code.clamp(0, 255) as u8);
            }
            let _ = clap_err.print();
            return ExitCode::from(2);
        }
    };

    let as_json = cli.json;
    let as_ndjson = cli.is_ndjson();

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let code = report_error(&err, as_json, as_ndjson);
            ExitCode::from(code.clamp(0, 255) as u8)
        }
    }
}
