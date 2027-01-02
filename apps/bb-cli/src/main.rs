mod app;
mod cli;
mod output;
mod terminal;
mod ui;

use bb_core::{
    changes, config, domain, error, findings, fix, git, host, providers, review, reviewers, status,
    store, worktree,
};

use clap::{CommandFactory, Parser};
use std::process::ExitCode;

fn main() -> ExitCode {
    clap_complete::CompleteEnv::with_factory(cli::Cli::command)
        .var("BB_COMPLETE")
        .complete();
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
