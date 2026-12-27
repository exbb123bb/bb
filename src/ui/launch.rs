use super::*;
pub use crate::host::{Host, hosts};
use crate::{
    fix, host,
    store::launches::{finish, ticket},
};
use std::{
    env,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

pub fn review(repo: &str, snap: &Value, name: Option<&str>) -> Result<()> {
    let target = data::target(repo, snap)?;
    let exe = env::current_exe()?;
    let path = std::path::absolute(Db::path())?;
    let token = ticket(&target.scope(), "review")?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(repo).env("BB_DB", path).args([
        "--ui-launch",
        &token,
        "review",
        "run",
        "--mode",
        target.mode.as_str(),
        "--scope",
        &target.scope(),
    ]);
    if let Some(name) = name {
        cmd.args(["--force", "--", name]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no Rust state after fork.
    unsafe {
        cmd.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(Into::into));
    }
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            Ok(())
        }
        Err(e) => {
            finish(&token, &format!("Spawn failed · {e}"))?;
            Err(e.into())
        }
    }
}

fn arguments(snap: &Value, profile: &Agent) -> Vec<String> {
    let mut args = vec![
        "fix".into(),
        "run".into(),
        "--mode".into(),
        s(&snap["mode"]).into(),
        "--scope".into(),
        s(&snap["scope"]).into(),
    ];
    for (field, value) in [
        ("runner", &profile.runner),
        ("model", &profile.model),
        ("effort", &profile.effort),
    ] {
        args.push(format!("--{field}"));
        args.push(if value.is_empty() {
            "default".into()
        } else {
            value.clone()
        });
    }
    args.push("--".into());
    args.extend(fix::queued(items(&snap["findings"])));
    args
}

pub fn fallback(snap: &Value, profile: &Agent) -> String {
    let quoted = arguments(snap, profile)
        .iter()
        .map(|a| host::shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    format!("bb {quoted}")
}

pub fn launch(repo: &str, snap: &Value, profile: &Agent, host: &Host) -> Result<String> {
    let target = data::target(repo, snap)?;
    ensure!(hosts().contains(host), "Host changed or unavailable");
    let mut cmd = match host {
        Host::Rex(block) => {
            let mut c = Command::new("rex");
            if let Some(id) = block {
                c.args(["run", "--block", id, "--split", "right"]);
            } else {
                c.arg("new");
            }
            c.args(["--autostart=false", "--shell=none"]);
            c
        }
        Host::Herdr => {
            let mut c = Command::new("hc");
            c.args(["run", "--bg", "--outlive-parent", "--no-notify"]);
            c
        }
    };
    let exe = env::current_exe()?;
    let db = std::path::absolute(Db::path())?;
    let token = ticket(&target.scope(), "fix")?;
    let result = cmd
        .current_dir(repo)
        .args(["--cwd", repo, "--json", "--", "/usr/bin/env"])
        .arg(format!("BB_DB={}", db.display()))
        .arg(exe)
        .args(["--ui-launch", &token])
        .args(arguments(snap, profile))
        .stdin(Stdio::null())
        .output();
    let out = match result {
        Ok(out) => out,
        Err(e) => {
            finish(&token, "Host spawn failed")?;
            return Err(e.into());
        }
    };
    ensure!(
        out.status.success(),
        "Host failure · check before retrying · {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout)
        .context("Uncertain receipt · check host and claim before retrying")?;
    let address = host::parse_launch_receipt(&v)?;
    Ok(format!("{} · {address} · awaiting child", host.label()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_defaults_empty_profile_fields_and_appends_queued_keys_after_separator() {
        let snap = json!({
            "mode": "branch",
            "scope": "s1",
            "findings": [
                {"key": "a/1", "mark": "queued", "revision": "r1"},
                {"key": "b/2", "mark": "clear", "revision": "r2"},
                {"key": "c/3", "mark": "queued", "revision": "r3", "unavailable": true}
            ]
        });
        let profile = Agent {
            runner: String::new(),
            model: "gpt-5".into(),
            effort: String::new(),
        };
        assert_eq!(
            arguments(&snap, &profile),
            [
                "fix", "run", "--mode", "branch", "--scope", "s1", "--runner", "default",
                "--model", "gpt-5", "--effort", "default", "--", "a/1@r1",
            ]
        );
    }

    #[test]
    fn fallback_escapes_single_quotes_for_posix_shells() {
        let snap = json!({
            "mode": "branch",
            "scope": "it's",
            "findings": []
        });
        let profile = Agent {
            runner: "codex".into(),
            model: "m".into(),
            effort: "high".into(),
        };
        assert_eq!(
            fallback(&snap, &profile),
            "bb 'fix' 'run' '--mode' 'branch' '--scope' 'it'\"'\"'s' '--runner' 'codex' '--model' 'm' '--effort' 'high' '--'"
        );
    }
}
