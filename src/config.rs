use crate::{
    cli::{Config, Overrides},
    domain::{Agent, Role, Runner},
    providers,
    store::Db,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::env;

fn saved(data: &Value, role: Role) -> Result<Agent> {
    let profile = &data[role.key()];
    if profile.is_null() {
        Ok(Agent::default())
    } else {
        Ok(serde_json::from_value(profile.clone())?)
    }
}

fn defaults(old: Agent, flags: &Overrides, role: Option<Role>) -> Result<Agent> {
    let env_runner = role.and_then(|r| {
        env::var(match r {
            Role::Review => "BB_RUNNER",
            Role::Fix => "BB_FIX_RUNNER",
        })
        .ok()
    });
    let path = env::var_os("PATH").unwrap_or_default();
    defaults_with(old, flags, env_runner, &path)
}

fn defaults_with(
    old: Agent,
    flags: &Overrides,
    env_runner: Option<String>,
    path: &std::ffi::OsStr,
) -> Result<Agent> {
    let runner = flags
        .runner
        .clone()
        .or_else(|| env_runner.filter(|s| !s.is_empty()))
        .or_else(|| (!old.runner.is_empty()).then(|| old.runner.clone()))
        .unwrap_or_else(|| {
            Runner::ALL
                .into_iter()
                .map(Runner::as_str)
                .find(|r| {
                    env::split_paths(path).any(|p| !p.as_os_str().is_empty() && p.join(r).is_file())
                })
                .unwrap_or(Runner::Claude.as_str())
                .into()
        });
    ensure!(Runner::parse(&runner).is_some(), "Unknown runner");
    let field = |flag: &Option<String>, keep: bool, prev: &String| match flag.as_deref() {
        Some("default") => String::new(),
        Some(v) => v.into(),
        None if keep => prev.clone(),
        _ => String::new(),
    };
    let model = field(&flags.model, runner == old.runner, &old.model);
    let effort = field(
        &flags.effort,
        runner == old.runner && model == old.model,
        &old.effort,
    );
    let agent = Agent {
        runner,
        model,
        effort,
    };
    providers::model_args(&agent)?;
    Ok(agent)
}
pub fn resolve(db: &Db, role: Role, flags: &Overrides) -> Result<Agent> {
    let base = defaults(saved(&db.profiles()?, role)?, &Overrides::default(), None)?;
    defaults(base, flags, Some(role))
}
pub fn config(db: &Db, cmd: &Config) -> Result<Value> {
    match cmd {
        Config::Set { role, profile } => {
            ensure!(
                profile.runner.is_some() || profile.model.is_some() || profile.effort.is_some(),
                "Specify --runner, --model or --effort"
            );
            let key = role.key();
            db.update_profile(key, |data| {
                let profile = defaults(saved(data, *role)?, profile, None)?;
                Ok(json!(profile))
            })
        }
        Config::Get {
            role,
            resolved,
            options,
        } => {
            let data = db.profiles()?;
            let get = |r: Role| -> Result<Agent> {
                let a = defaults(saved(&data, r)?, &Overrides::default(), None)?;
                if *resolved {
                    defaults(a, &Overrides::default(), Some(r))
                } else {
                    Ok(a)
                }
            };
            if let Some(r) = role {
                Ok(json!(get(*r)?))
            } else {
                let mut profiles = json!({"review":get(Role::Review)?,"fix":get(Role::Fix)?});
                if *options {
                    for runner in Runner::ALL {
                        let key = runner.as_str();
                        profiles["efforts"][key] = json!(providers::efforts(key));
                    }
                }
                Ok(profiles)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::fs;

    #[test]
    fn set_with_no_flags_errors() -> Result<()> {
        let db = Db::in_memory()?;
        let err = config(
            &db,
            &Config::Set {
                role: Role::Review,
                profile: Overrides::default(),
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Specify --runner, --model or --effort");
        Ok(())
    }

    #[test]
    fn env_runner_precedence_empty_fallthrough_and_invalid_runner() -> Result<()> {
        let old = Agent {
            runner: "agy".into(),
            model: "m1".into(),
            effort: "low".into(),
        };
        // Flag beats env and old
        let by_flag = defaults_with(
            old.clone(),
            &Overrides {
                runner: Some("codex".into()),
                ..Default::default()
            },
            Some("claude".into()),
            OsStr::new(""),
        )?;
        assert_eq!(by_flag.runner, "codex");

        // Env beats old
        let by_env = defaults_with(
            old.clone(),
            &Overrides::default(),
            Some("claude".into()),
            OsStr::new(""),
        )?;
        assert_eq!(by_env.runner, "claude");

        // Empty env falls through to old
        let by_old = defaults_with(
            old,
            &Overrides::default(),
            Some(String::new()),
            OsStr::new(""),
        )?;
        assert_eq!(by_old.runner, "agy");

        // Invalid runner errors
        let err = defaults_with(
            Agent::default(),
            &Overrides::default(),
            Some("bogus".into()),
            OsStr::new(""),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Unknown runner");
        Ok(())
    }

    #[test]
    fn path_detection_prefers_claude_then_codex_then_agy_then_fallback_and_ignores_dirs()
    -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let bin = dir.path();

        // Empty PATH -> fallback "claude"
        let fallback = defaults_with(
            Agent::default(),
            &Overrides::default(),
            None,
            OsStr::new(""),
        )?;
        assert_eq!(fallback.runner, "claude");

        // Directory named "claude" is ignored, falls through to "agy" file
        fs::create_dir(bin.join("claude"))?;
        fs::write(bin.join("agy"), b"")?;
        let agy = defaults_with(
            Agent::default(),
            &Overrides::default(),
            None,
            bin.as_os_str(),
        )?;
        assert_eq!(agy.runner, "agy");

        // Adding "codex" file beats "agy"
        fs::write(bin.join("codex"), b"")?;
        let codex = defaults_with(
            Agent::default(),
            &Overrides::default(),
            None,
            bin.as_os_str(),
        )?;
        assert_eq!(codex.runner, "codex");

        // Replacing "claude" dir with file beats "codex"
        fs::remove_dir(bin.join("claude"))?;
        fs::write(bin.join("claude"), b"")?;
        let claude = defaults_with(
            Agent::default(),
            &Overrides::default(),
            None,
            bin.as_os_str(),
        )?;
        assert_eq!(claude.runner, "claude");
        Ok(())
    }

    #[test]
    fn reset_cascade_for_runner_model_effort_and_default() -> Result<()> {
        let base = Agent {
            runner: "claude".into(),
            model: "sonnet".into(),
            effort: "high".into(),
        };

        // Changing runner resets model and effort
        let changed_runner = defaults_with(
            base.clone(),
            &Overrides {
                runner: Some("codex".into()),
                ..Default::default()
            },
            None,
            OsStr::new(""),
        )?;
        assert_eq!(
            changed_runner,
            Agent {
                runner: "codex".into(),
                model: String::new(),
                effort: String::new(),
            }
        );

        // Changing model resets effort
        let changed_model = defaults_with(
            base.clone(),
            &Overrides {
                model: Some("opus".into()),
                ..Default::default()
            },
            None,
            OsStr::new(""),
        )?;
        assert_eq!(
            changed_model,
            Agent {
                runner: "claude".into(),
                model: "opus".into(),
                effort: String::new(),
            }
        );

        // --effort default clears effort while keeping model
        let cleared_effort = defaults_with(
            base.clone(),
            &Overrides {
                effort: Some("default".into()),
                ..Default::default()
            },
            None,
            OsStr::new(""),
        )?;
        assert_eq!(
            cleared_effort,
            Agent {
                runner: "claude".into(),
                model: "sonnet".into(),
                effort: String::new(),
            }
        );

        // Same runner and model preserves effort
        let preserved = defaults_with(
            base.clone(),
            &Overrides {
                runner: Some("claude".into()),
                model: Some("sonnet".into()),
                effort: None,
            },
            None,
            OsStr::new(""),
        )?;
        assert_eq!(preserved, base);
        Ok(())
    }

    #[test]
    fn get_all_resolved_and_options_returns_profiles_and_efforts() -> Result<()> {
        let db = Db::in_memory()?;
        config(
            &db,
            &Config::Set {
                role: Role::Review,
                profile: Overrides {
                    runner: Some("codex".into()),
                    model: Some("o3".into()),
                    effort: Some("high".into()),
                },
            },
        )?;
        let out = config(
            &db,
            &Config::Get {
                role: None,
                resolved: true,
                options: true,
            },
        )?;
        assert_eq!(out["review"]["runner"], "codex");
        assert_eq!(out["review"]["model"], "o3");
        assert_eq!(out["review"]["effort"], "high");
        assert!(out["fix"]["runner"].is_string());
        assert!(out["efforts"]["claude"].is_array());
        assert!(out["efforts"]["codex"].is_array());
        assert!(out["efforts"]["agy"].is_array());
        Ok(())
    }
}
