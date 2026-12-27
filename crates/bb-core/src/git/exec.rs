use anyhow::{Result, bail};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Unified Git subprocess builder shared across all `bb` subsystems.
///
/// Always configures `-c core.quotePath=false`, `LC_ALL=C`, and `Stdin::null()`
/// (unless overridden via [`GitCmd::into_command`]), and applies isolated test
/// gitconfig automatically under `#[cfg(test)]`.
pub struct GitCmd {
    cwd: PathBuf,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    no_optional_locks: bool,
    literal_pathspecs: bool,
    allow_hooks: bool,
    fallback_error: Option<&'static str>,
}

impl GitCmd {
    pub fn new(cwd: impl AsRef<Path>) -> Self {
        Self {
            cwd: cwd.as_ref().to_path_buf(),
            args: Vec::new(),
            envs: Vec::new(),
            no_optional_locks: false,
            literal_pathspecs: false,
            allow_hooks: false,
            fallback_error: None,
        }
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|s| s.as_ref().to_os_string()));
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    pub fn no_optional_locks(mut self) -> Self {
        self.no_optional_locks = true;
        self
    }

    pub fn literal_pathspecs(mut self) -> Self {
        self.literal_pathspecs = true;
        self
    }

    pub fn allow_hooks(mut self) -> Self {
        self.allow_hooks = true;
        self
    }

    pub fn fallback_error(mut self, msg: &'static str) -> Self {
        self.fallback_error = Some(msg);
        self
    }

    pub fn into_command(self) -> Command {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.cwd)
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        if self.no_optional_locks {
            cmd.arg("--no-optional-locks");
        }
        if self.literal_pathspecs {
            cmd.arg("--literal-pathspecs");
        }
        cmd.args(["-c", "core.quotePath=false"]).args(&self.args);
        for (k, v) in self.envs {
            cmd.env(k, v);
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            let config = if self.allow_hooks {
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig-worktree")
            } else {
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/gitconfig")
            };
            cmd.env("GIT_CONFIG_GLOBAL", config)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0");
            if self.allow_hooks {
                cmd.env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
                    .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
            }
        }
        cmd
    }

    pub fn output(self) -> Result<Output> {
        Ok(self.into_command().output()?)
    }

    pub fn stdout(self) -> Result<String> {
        let fallback = self.fallback_error;
        let subcommand = self
            .args
            .first()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        let out = self.into_command().output()?;
        checked_lossy(out, fallback, &subcommand)
    }

    pub fn stdout_utf8(self) -> Result<String> {
        let fallback = self.fallback_error;
        let subcommand = self
            .args
            .first()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        let out = self.into_command().output()?;
        checked_strict_utf8(out, fallback, &subcommand)
    }

    pub fn trimmed(self) -> Result<String> {
        Ok(self.stdout()?.trim().to_owned())
    }

    pub fn succeeds(self) -> bool {
        self.into_command()
            .output()
            .is_ok_and(|out| out.status.success())
    }
}

pub(super) fn format_failure(output: &Output, fallback: Option<&str>, subcommand: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stdout = stdout.trim();
    if !stdout.is_empty() && fallback.is_none() {
        return stdout.to_owned();
    }
    if let Some(msg) = fallback {
        msg.to_owned()
    } else if !subcommand.is_empty() {
        format!("git {subcommand} failed")
    } else {
        "Git command failed".to_owned()
    }
}

fn checked_lossy(output: Output, fallback: Option<&str>, subcommand: &str) -> Result<String> {
    if !output.status.success() {
        bail!("{}", format_failure(&output, fallback, subcommand));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn checked_strict_utf8(output: Output, fallback: Option<&str>, subcommand: &str) -> Result<String> {
    if !output.status.success() {
        bail!("{}", format_failure(&output, fallback, subcommand));
    }
    String::from_utf8(output.stdout).map_err(|_| anyhow::anyhow!("Non-UTF-8 Git output"))
}

pub(crate) fn git(repo: &str, args: &[&str]) -> Result<String> {
    GitCmd::new(repo)
        .args(args)
        .fallback_error("Git comparison failed")
        .stdout()
}

pub(crate) fn succeeds(repo: &str, args: &[&str]) -> bool {
    GitCmd::new(repo).args(args).succeeds()
}
