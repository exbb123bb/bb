use super::process::{ProcessGroup, command};
use anyhow::{Context, Result};
use serde_json::Value;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

/// Write one newline-delimited JSON message to an async writer.
pub(super) async fn write_json_line(
    stdin: &mut (impl AsyncWrite + Unpin),
    message: &Value,
) -> std::io::Result<()> {
    stdin.write_all(message.to_string().as_bytes()).await?;
    stdin.write_all(b"\n").await
}

/// Newline-delimited JSON stdio transport bound to a child process group.
pub(super) struct JsonLineTransport {
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    _group: ProcessGroup,
    _child: Child,
}

impl JsonLineTransport {
    pub(super) fn spawn(tool: &str, cwd: &str, args: &[&str]) -> Result<Self> {
        let mut child = command(tool, cwd)
            .args(args)
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            stdin: child.stdin.take().context("Missing protocol input")?,
            stdout: BufReader::new(child.stdout.take().context("Missing protocol output")?).lines(),
            _group: ProcessGroup(child.id()),
            _child: child,
        })
    }

    pub(super) async fn send(&mut self, message: Value) -> Result<()> {
        write_json_line(&mut self.stdin, &message).await?;
        Ok(())
    }

    pub(super) async fn receive(&mut self, matching: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let line = self
                .stdout
                .next_line()
                .await?
                .context("Quota stream ended")?;
            let message = serde_json::from_str(&line)?;
            if matching(&message) {
                return Ok(message);
            }
        }
    }
}
