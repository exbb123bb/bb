use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use crate::common::{BB, ROOT, output, review_fixture};

fn scenario(name: &str) {
    let repo = review_fixture();
    let review = repo.bb(["review", "run", "one", "--runner", "codex"]);
    assert_eq!(review["findings"].as_array().unwrap().len(), 1);
    let binary = std::env::var_os("BB_UI_TEST_BINARY").unwrap_or_else(|| BB.into());
    let transcript = repo.dir().join("pty.log");
    let mut child = repo
        .command("python3")
        .args([
            Path::new(ROOT).join("test/ui.py").as_os_str(),
            binary.as_os_str(),
            name.as_ref(),
        ])
        .env("TERM", "xterm-256color")
        .env("BB_RUNNER", "codex")
        .stdout(fs::File::create(&transcript).unwrap())
        .stderr(
            fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .unwrap(),
        )
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!(
                "{name} timed out:\n{}",
                fs::read_to_string(&transcript).unwrap()
            );
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(
        status.success(),
        "{name}: {status}\n{}",
        fs::read_to_string(transcript).unwrap()
    );
}

macro_rules! scenarios {
    ($($name:ident),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                scenario(stringify!($name));
            }
        )+
    };
}

scenarios!(
    review_notes_fix_settings,
    stale_draft_and_herdr_fix,
    worktrees_tab,
    worktrees_dashboard,
    changes_commit_and_lines,
    detached_review_and_delete,
    tabs_and_files,
    settings_usage,
    review_coverage,
);

#[test]
fn rejects_noninteractive_stdin_and_extra_arguments() {
    let repo = review_fixture();
    let binary = std::env::var_os("BB_UI_TEST_BINARY").unwrap_or_else(|| BB.into());
    for (args, expected) in [
        (&["ui"][..], "interactive input"),
        (&["ui", "extra"][..], "unexpected argument"),
    ] {
        let out = output(repo.command(&binary).args(args).stdin(Stdio::null()));
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{out:?}"
        );
    }
}
