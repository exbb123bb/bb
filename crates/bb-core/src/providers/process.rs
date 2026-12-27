use anyhow::{Context, Result};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use std::process::ExitStatus;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub(super) fn command(runner: &str, repo: &str) -> Command {
    let mut command = Command::new(runner);
    command
        .current_dir(repo)
        .process_group(0)
        .kill_on_drop(true);
    command
}

pub(super) struct ProcessGroup(pub(super) Option<u32>);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
        }
    }
}

pub(super) async fn supports(runner: &str, repo: &str, args: &[&str], flag: &str) -> bool {
    let mut cmd = command(runner, repo);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Ok(child) = cmd.spawn() {
        let mut group = ProcessGroup(child.id());
        match tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await {
            Ok(Ok(out)) => {
                group.0 = None;
                String::from_utf8_lossy(&out.stdout).contains(flag)
            }
            _ => false,
        }
    } else {
        false
    }
}

pub(super) struct Output {
    pub status: std::io::Result<ExitStatus>,
    pub out: Vec<u8>,
    pub err: String,
}

pub(super) async fn run(
    runner: &str,
    repo: &str,
    args: Vec<String>,
    input: String,
    cancel: &CancellationToken,
) -> Result<Output> {
    let mut child = command(runner, repo)
        .args(args)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Could not launch {runner}"))?;
    let mut group = ProcessGroup(child.id());
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = {
        let mut wait = std::pin::pin!(async {
            let (_, out, err, status) = tokio::join!(
                async move {
                    let _ = stdin.write_all(input.as_bytes()).await;
                },
                stdout.read_to_end(&mut out),
                async {
                    let mut chunk = [0; 4096];
                    loop {
                        let read = stderr.read(&mut chunk).await?;
                        if read == 0 {
                            return Ok::<(), std::io::Error>(());
                        }
                        err.extend_from_slice(&chunk[..read]);
                        if err.len() > 8000 {
                            err.drain(..err.len() - 8000);
                        }
                    }
                },
                child.wait()
            );
            out?;
            err?;
            status
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(ProcessGroup(group.0.take()));
                wait.await
            }
            status = &mut wait => {
                group.0 = None;
                status
            }
        }
    };
    let stderr = String::from_utf8_lossy(&err);
    let err = stderr
        .chars()
        .rev()
        .take(2000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    Ok(Output { status, out, err })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_removes_claudecode_env_and_truncates_large_stderr_to_2000_chars() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        let cancel = CancellationToken::new();

        // Verify CLAUDECODE is absent from child environment
        let env_out = run(
            "sh",
            repo,
            vec!["-c".into(), "printf '%s' \"${CLAUDECODE-unset}\"".into()],
            String::new(),
            &cancel,
        )
        .await
        .unwrap();
        assert!(env_out.status.unwrap().success());
        assert_eq!(String::from_utf8_lossy(&env_out.out), "unset");

        // Write >8000 bytes to stderr ending in a known marker, verify tail is capped at 2000 chars
        let err_out = run(
            "sh",
            repo,
            vec![
                "-c".into(),
                "head -c 9000 /dev/zero | tr '\\0' 'x' >&2; printf 'END_MARKER' >&2".into(),
            ],
            String::new(),
            &cancel,
        )
        .await
        .unwrap();
        assert!(err_out.status.unwrap().success());
        assert_eq!(err_out.err.chars().count(), 2000);
        assert!(err_out.err.ends_with("END_MARKER"));
    }

    #[tokio::test]
    async fn run_errors_on_nonexistent_binary() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        let err = run(
            "bb-nonexistent-binary-for-test",
            repo,
            vec![],
            String::new(),
            &CancellationToken::new(),
        )
        .await
        .err()
        .unwrap();
        assert!(
            err.to_string()
                .contains("Could not launch bb-nonexistent-binary-for-test")
        );
    }

    #[tokio::test]
    async fn supports_checks_stdout_flag_and_handles_missing_binary() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        assert!(supports("sh", repo, &["-c", "echo --fork-session"], "--fork-session").await);
        assert!(!supports("sh", repo, &["-c", "echo other"], "--fork-session").await);
        assert!(
            !supports(
                "bb-nonexistent-binary-for-test",
                repo,
                &["--help"],
                "--help"
            )
            .await
        );
    }

    #[tokio::test]
    async fn cancellation_kills_child_and_grandchild_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let cancel = CancellationToken::new();

        let pid_file_str = pid_file.to_str().unwrap().to_owned();
        let cancel_clone = cancel.clone();
        let handle = tokio::spawn(async move {
            run(
                "sh",
                &dir.path().to_string_lossy(),
                vec![
                    "-c".into(),
                    "sleep 60 & echo $! > \"$1\"; wait".into(),
                    "_".into(),
                    pid_file_str,
                ],
                String::new(),
                &cancel_clone,
            )
            .await
        });

        // Wait for grandchild PID file to be written (fast poll, no fixed sleep)
        let grandchild_pid: i32 = loop {
            if let Ok(content) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = content.trim().parse::<i32>()
            {
                break pid;
            }
            tokio::task::yield_now().await;
        };

        cancel.cancel();
        let _ = handle.await.unwrap().unwrap();

        // Grandchild should be dead (ESRCH) or already a zombie awaiting subreaper cleanup.
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        let dead = loop {
            if nix::sys::signal::kill(Pid::from_raw(grandchild_pid), None).is_err() {
                break true;
            }
            if is_zombie(grandchild_pid) {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(dead, "grandchild process {grandchild_pid} should be killed");
    }

    fn is_zombie(pid: i32) -> bool {
        #[cfg(target_os = "linux")]
        {
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                && let Some(idx) = stat.rfind(')')
                && let Some(state) = stat.get(idx + 2..idx + 3)
            {
                return state == "Z" || state == "X";
            }
            false
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            false
        }
    }
}
