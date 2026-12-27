mod adr;
mod app;
mod changes;
mod cli;
mod config;
mod domain;
mod error;
mod findings;
mod fix;
mod git;
mod glob;
mod hex;
mod host;
mod jobs;
mod output;
mod providers;
mod review;
mod reviewers;
mod status;
mod store;
mod ui;
mod worktree;

use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args = cli::Cli::parse();
    let result = app::dispatch(&args);
    if let Some(token) = &args.ui_launch {
        let message = match &result {
            Ok((_, true)) => "Completed".into(),
            Ok(_) => "Failed · inspect jobs or terminal".into(),
            Err(e) => format!("Child failed · {e}"),
        };
        let _ = store::launches::finish(token, &message);
    }
    match result {
        Ok((value, success)) => {
            output::print(&args.command, &value, args.json);
            if success {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            if args.json {
                if let Some(coded) = err.downcast_ref::<error::CodedError>() {
                    println!(
                        "{}",
                        serde_json::json!({"error": coded.message, "code": coded.code_str()})
                    );
                } else {
                    println!("{}", serde_json::json!({"error": err.to_string()}));
                }
            }
            eprintln!("{err:#}");
            ExitCode::FAILURE
        }
    }
}
