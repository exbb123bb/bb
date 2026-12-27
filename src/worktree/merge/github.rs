use super::{Path, Result, git_trimmed, list, recheck_merge};
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullRequest {
    repo: String,
    pub number: u64,
    head: String,
    base: String,
}

fn github_repo(path: &Path) -> Result<Option<String>> {
    if !git_trimmed(path, &["remote"])?
        .lines()
        .any(|r| r == "origin")
    {
        return Ok(None);
    }
    let url = git_trimmed(path, &["remote", "get-url", "origin"])?;
    let Some(rest) = url.strip_prefix("git@github.com:").or_else(|| {
        let (scheme, address) = url.split_once("://")?;
        if !matches!(scheme, "https" | "http" | "ssh" | "git") {
            return None;
        }
        let (host, rest) = address.split_once('/')?;
        let host = host.rsplit('@').next()?.split(':').next()?;
        host.eq_ignore_ascii_case("github.com").then_some(rest)
    }) else {
        return Ok(None);
    };
    let rest = rest.trim_end_matches('/');
    let repo = rest.strip_suffix(".git").unwrap_or(rest);
    ensure!(
        repo.split('/').count() == 2
            && repo.split('/').all(|part| !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))),
        "Invalid GitHub origin"
    );
    Ok(Some(repo.to_owned()))
}

fn api<T: serde::de::DeserializeOwned>(path: &Path, endpoint: &str, args: &[&str]) -> Result<T> {
    let mut gh = Command::new("gh");
    // GUI-launched terminals can omit Homebrew from PATH.
    #[cfg(target_os = "macos")]
    {
        let mut path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        path.push(":/opt/homebrew/bin:/usr/local/bin");
        gh.env("PATH", path);
    }
    let output = gh
        .current_dir(path)
        .env("GH_PROMPT_DISABLED", "1")
        .args(["api", "--hostname", "github.com", endpoint])
        .args(args)
        .output()
        .context("Cannot run GitHub CLI (gh). Check that gh is installed and on PATH")?;
    ensure!(
        output.status.success(),
        "GitHub request failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("Invalid GitHub response")
}

pub(crate) fn lookup(
    path: &Path,
    branch: &str,
    head: &str,
    base: &str,
) -> Result<Option<PullRequest>> {
    let Some(repo) = github_repo(path)? else {
        return Ok(None);
    };
    let owner = repo.split_once('/').unwrap().0;
    #[derive(Deserialize)]
    struct Ref {
        #[serde(rename = "ref")]
        name: String,
    }
    #[derive(Deserialize)]
    struct Head {
        sha: String,
        #[serde(rename = "ref")]
        name: String,
        repo: Repository,
    }
    #[derive(Deserialize)]
    struct Repository {
        full_name: String,
    }
    #[derive(Deserialize)]
    struct Pr {
        number: u64,
        base: Ref,
        head: Head,
    }
    let prs: Vec<Pr> = api(
        path,
        &format!("repos/{repo}/pulls"),
        &[
            "-X",
            "GET",
            "-f",
            "state=open",
            "-f",
            &format!("head={owner}:{branch}"),
        ],
    )?;
    let mut matches = prs
        .into_iter()
        .filter(|pr| pr.head.name == branch && pr.head.repo.full_name.eq_ignore_ascii_case(&repo));
    let Some(pr) = matches.next() else {
        return Ok(None);
    };
    ensure!(
        matches.next().is_none(),
        "Multiple open GitHub PRs for '{branch}'"
    );
    ensure!(
        pr.base.name == base,
        "GitHub PR #{} targets '{}', expected '{base}'",
        pr.number,
        pr.base.name
    );
    ensure!(
        pr.head.sha == head,
        "GitHub PR #{} does not match local HEAD for '{branch}'",
        pr.number
    );
    Ok(Some(PullRequest {
        repo,
        number: pr.number,
        head: pr.head.sha,
        base: pr.base.name,
    }))
}

impl PullRequest {
    pub(super) fn merge(&self, path: &Path) -> Result<()> {
        #[derive(Deserialize)]
        struct Response {
            merged: bool,
            message: String,
        }
        let response: Response = api(
            path,
            &format!("repos/{}/pulls/{}/merge", self.repo, self.number),
            &[
                "-X",
                "PUT",
                "-f",
                &format!("sha={}", self.head),
                "-f",
                "merge_method=merge",
            ],
        )?;
        ensure!(
            response.merged,
            "GitHub did not merge PR #{}: {}",
            self.number,
            response.message
        );
        Ok(())
    }

    pub(super) fn sync(&self, path: &Path, wt: &list::WorktreeInfo) -> Result<()> {
        git_trimmed(
            path,
            &[
                "fetch",
                "--no-tags",
                "origin",
                &format!("refs/heads/{}", self.base),
            ],
        )?;
        let fetched = git_trimmed(path, &["rev-parse", "FETCH_HEAD"])?;
        git_trimmed(path, &["merge-base", "--is-ancestor", &self.head, &fetched])
            .context("Fetched base does not contain the PR head")?;
        recheck_merge(path, wt, &self.base)?;
        git_trimmed(path, &["merge", "--ff-only", &fetched])?;
        Ok(())
    }
}
