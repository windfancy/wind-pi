//! wind-pi entry point: parse the command line, then run the agent.

use std::process::ExitCode;

use anyhow::Result;

use wind_pi::config::{HELP, Invocation, parse};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wind-pi: error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(index) = args.iter().position(|arg| arg == "--list-models") {
        let search = args
            .get(index + 1)
            .filter(|value| !value.starts_with('-'))
            .map(|value| value.to_ascii_lowercase());
        for model in wind_pi::models::ModelCatalog::global().models() {
            if let Some(search) = &search
                && !model.id.to_ascii_lowercase().contains(search)
                && !model.provider.to_ascii_lowercase().contains(search)
            {
                continue;
            }
            println!(
                "{:<28} {:<12} ctx {:>9}{}",
                model.id,
                model.provider,
                model.context_window,
                if model.reasoning { "  reasoning" } else { "" }
            );
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("auth") {
        let command = wind_pi::auth::parse_args(&args[1..])?;
        let code = wind_pi::auth::run(command)?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }

    match parse(args)? {
        Invocation::Help => {
            print!("{HELP}");
            Ok(())
        }
        Invocation::Version => {
            println!("wind-pi {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Invocation::Run(config) => wind_pi::cli::run(*config).await,
    }
}
