use super::{INCLUDE_FILE, git_output};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

pub const LEGACY_MARK: &str = "herdr-worktreeinclude";
pub const MARK: &str = "bb-worktreeinclude";
pub const HOOK_HEADER: &str = "# bb-worktreeinclude v1";

pub const HOOK_SCRIPT: &str = r#"#!/bin/sh
# bb-worktreeinclude v1
# Copies gitignored files listed in the main checkout's .worktreeinclude into
# each new worktree (git worktree add). Never overwrites existing files.
# Managed by bb worktree hook; run `bb worktree hook disable` to turn it off.

[ "${BB_WORKTREE_SKIP_HOOK:-}" = 1 ] && exit 0
case "$1" in *[!0]*) exit 0 ;; esac
unset $(git rev-parse --local-env-vars)
[ "$(git config --bool --get worktreeinclude.off 2>/dev/null)" = true ] && exit 0
bb_bin=$(command -v bb 2>/dev/null || true)
if [ -z "$bb_bin" ] && [ -x "$HOME/.local/bin/bb" ]; then
  bb_bin="$HOME/.local/bin/bb"
fi
if [ -z "$bb_bin" ]; then
  echo "bb worktree: bb not found; skipping .worktreeinclude copy" >&2
  exit 0
fi
"$bb_bin" worktree include --allow-large >/dev/null || echo "bb worktree: failed to copy .worktreeinclude files" >&2
exit 0
"#;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HookState {
    On,
    Managed,
    Other,
    Off,
}

impl HookState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Managed => "managed",
            Self::Other => "other",
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HookAction {
    Installed,
    Updated,
    Unchanged,
    Skipped,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HookClassification {
    pub status: HookStatus,
    pub is_legacy: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HookStatus {
    pub state: HookState,
    pub needs_update: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HookActionResult {
    pub state: HookState,
    pub action: HookAction,
    pub needs_update: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HookInspection {
    pub status: HookStatus,
    pub hook_path: PathBuf,
    pub has_include: bool,
    pub off_in_config: bool,
    pub is_legacy: bool,
}

fn parse_git_bool(raw: &str) -> bool {
    let val = raw.trim();
    if val.is_empty()
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
        || val.eq_ignore_ascii_case("on")
    {
        return true;
    }
    if val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
        || val.eq_ignore_ascii_case("off")
    {
        return false;
    }
    val.parse::<i64>().is_ok_and(|n| n != 0)
}

fn read_hook_config(main: &Path) -> (Option<String>, bool) {
    let Ok(output) = git_output(
        main,
        &[
            "config",
            "--null",
            "--get-regexp",
            "^(core\\.hookspath|worktreeinclude\\.off)$",
        ],
    ) else {
        return (None, false);
    };
    if !output.status.success() {
        return (None, false);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut hooks_path: Option<String> = None;
    let mut off_in_config = false;
    for record in stdout.split('\0') {
        if record.is_empty() {
            continue;
        }
        let (key, val) = record.split_once('\n').unwrap_or((record, ""));
        if key == "core.hookspath" {
            let trimmed = val.trim();
            hooks_path = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        } else if key == "worktreeinclude.off" {
            off_in_config = parse_git_bool(val);
        }
    }
    (hooks_path, off_in_config)
}

pub(crate) fn classify_hook(content: Option<&str>, hooks_path: Option<&str>) -> HookClassification {
    let text = content.unwrap_or_default();
    let is_bb_managed = text.contains(MARK);
    let is_legacy = !is_bb_managed && text.contains(LEGACY_MARK);
    let is_managed = is_bb_managed || is_legacy;

    let status = if is_managed {
        HookStatus {
            state: HookState::On,
            needs_update: !text.contains(HOOK_HEADER),
            note: None,
        }
    } else if let Some(hp) = hooks_path {
        HookStatus {
            state: HookState::Managed,
            needs_update: false,
            note: Some(format!("Hooks are managed by core.hooksPath ({hp}).")),
        }
    } else if !text.trim().is_empty() {
        HookStatus {
            state: HookState::Other,
            needs_update: false,
            note: Some("This repository has its own post-checkout hook.".to_owned()),
        }
    } else {
        HookStatus {
            state: HookState::Off,
            needs_update: false,
            note: None,
        }
    };

    HookClassification { status, is_legacy }
}

pub fn inspect(main: &Path) -> Result<HookInspection> {
    let has_include = main.join(INCLUDE_FILE).is_file();
    let (hooks_path, off_in_config) = read_hook_config(main);
    let hook_path = match hooks_path.as_deref() {
        Some(hp) if !hp.starts_with('~') => {
            let p = Path::new(hp);
            if p.is_absolute() {
                p.join("post-checkout")
            } else {
                main.join(p).join("post-checkout")
            }
        }
        None if main.join(".git").is_dir() => main.join(".git").join("hooks").join("post-checkout"),
        _ => crate::git::git_path(main, "hooks/post-checkout")
            .unwrap_or_else(|_| main.join(".git").join("hooks").join("post-checkout")),
    };
    let content = fs::read_to_string(&hook_path).ok();
    let classified = classify_hook(content.as_deref(), hooks_path.as_deref());

    Ok(HookInspection {
        status: classified.status,
        hook_path,
        has_include,
        off_in_config,
        is_legacy: classified.is_legacy,
    })
}

fn write_hook(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create '{}'", parent.display()))?;
    }
    fs::write(path, HOOK_SCRIPT)
        .with_context(|| format!("Failed to write hook '{}'", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

pub fn install(main: &Path) -> Result<HookActionResult> {
    let insp = inspect(main)?;
    if !insp.has_include && insp.status.state != HookState::On {
        return Ok(HookActionResult {
            state: insp.status.state,
            action: HookAction::Skipped,
            needs_update: false,
            note: Some(format!("No {INCLUDE_FILE} in {}", main.display())),
        });
    }

    match insp.status.state {
        HookState::On => {
            if insp.status.needs_update {
                write_hook(&insp.hook_path)?;
                Ok(HookActionResult {
                    state: HookState::On,
                    action: HookAction::Updated,
                    needs_update: false,
                    note: None,
                })
            } else {
                Ok(HookActionResult {
                    state: HookState::On,
                    action: HookAction::Unchanged,
                    needs_update: false,
                    note: None,
                })
            }
        }
        HookState::Managed | HookState::Other => Ok(HookActionResult {
            state: insp.status.state,
            action: HookAction::Skipped,
            needs_update: false,
            note: insp.status.note,
        }),
        HookState::Off => {
            if insp.off_in_config {
                Ok(HookActionResult {
                    state: HookState::Off,
                    action: HookAction::Skipped,
                    needs_update: false,
                    note: Some("Hook is disabled (worktreeinclude.off=true).".into()),
                })
            } else {
                write_hook(&insp.hook_path)?;
                Ok(HookActionResult {
                    state: HookState::On,
                    action: HookAction::Installed,
                    needs_update: false,
                    note: None,
                })
            }
        }
    }
}

pub fn enable(main: &Path) -> Result<HookActionResult> {
    let out = git_output(main, &["config", "--unset", "worktreeinclude.off"])?;
    // Exit code 5 means the key was not present.
    if !out.status.success() && out.status.code() != Some(5) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("Failed to unset worktreeinclude.off: {}", stderr.trim());
    }
    install(main)
}

pub fn disable(main: &Path) -> Result<HookActionResult> {
    let insp = inspect(main)?;
    let mut removed = false;
    if insp.status.state == HookState::On && insp.hook_path.exists() {
        fs::remove_file(&insp.hook_path)
            .with_context(|| format!("Failed to remove hook '{}'", insp.hook_path.display()))?;
        removed = true;
    }
    let out = git_output(main, &["config", "worktreeinclude.off", "true"])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("Failed to set worktreeinclude.off: {}", stderr.trim());
    }
    let next_state = if insp.status.state == HookState::On {
        HookState::Off
    } else {
        insp.status.state
    };
    Ok(HookActionResult {
        state: next_state,
        action: if removed {
            HookAction::Disabled
        } else {
            HookAction::Unchanged
        },
        needs_update: false,
        note: insp.status.note,
    })
}

#[cfg(test)]
mod tests {
    use super::super::SKIP_HOOK_ENV;
    use super::super::git_stdout;
    use super::super::test_helpers::init_git_repo;
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn hook_script_checks_skip_env_and_fresh_checkout() {
        assert!(HOOK_SCRIPT.contains(HOOK_HEADER));
        assert!(HOOK_SCRIPT.contains(SKIP_HOOK_ENV));
        assert!(HOOK_SCRIPT.contains("worktreeinclude.off"));
        assert!(HOOK_SCRIPT.contains("worktree include --allow-large"));
    }

    #[test]
    fn classify_hook_covers_all_states_and_precedence() {
        assert_eq!(
            classify_hook(Some(HOOK_SCRIPT), None),
            HookClassification {
                status: HookStatus {
                    state: HookState::On,
                    needs_update: false,
                    note: None,
                },
                is_legacy: false,
            }
        );

        assert_eq!(
            classify_hook(Some("#!/bin/sh\n# bb-worktreeinclude v0\n"), None),
            HookClassification {
                status: HookStatus {
                    state: HookState::On,
                    needs_update: true,
                    note: None,
                },
                is_legacy: false,
            }
        );

        assert_eq!(
            classify_hook(Some("#!/bin/sh\n# herdr-worktreeinclude\n"), None),
            HookClassification {
                status: HookStatus {
                    state: HookState::On,
                    needs_update: true,
                    note: None,
                },
                is_legacy: true,
            }
        );

        assert_eq!(
            classify_hook(Some(HOOK_SCRIPT), Some(".githooks")),
            HookClassification {
                status: HookStatus {
                    state: HookState::On,
                    needs_update: false,
                    note: None,
                },
                is_legacy: false,
            }
        );

        assert_eq!(
            classify_hook(None, Some(".githooks")),
            HookClassification {
                status: HookStatus {
                    state: HookState::Managed,
                    needs_update: false,
                    note: Some("Hooks are managed by core.hooksPath (.githooks).".into()),
                },
                is_legacy: false,
            }
        );

        assert_eq!(
            classify_hook(Some("#!/bin/sh\necho custom\n"), None),
            HookClassification {
                status: HookStatus {
                    state: HookState::Other,
                    needs_update: false,
                    note: Some("This repository has its own post-checkout hook.".into()),
                },
                is_legacy: false,
            }
        );

        assert_eq!(
            classify_hook(Some("   \n\t  "), None),
            HookClassification {
                status: HookStatus {
                    state: HookState::Off,
                    needs_update: false,
                    note: None,
                },
                is_legacy: false,
            }
        );
    }

    #[test]
    fn disable_never_deletes_other_or_managed_hooks() {
        let tmp = tempdir().unwrap();
        init_git_repo(tmp.path());

        let hook_path = tmp.path().join(".git/hooks/post-checkout");
        fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
        fs::write(&hook_path, "#!/bin/sh\necho custom\n").unwrap();

        let val = disable(tmp.path()).unwrap();
        assert_eq!(val.state, HookState::Other);
        assert_eq!(val.action, HookAction::Unchanged);
        assert!(hook_path.exists());
        assert_eq!(
            git_stdout(
                tmp.path(),
                &["config", "--bool", "--get", "worktreeinclude.off"]
            )
            .unwrap()
            .trim(),
            "true"
        );

        let custom_hooks = tmp.path().join(".githooks");
        fs::create_dir(&custom_hooks).unwrap();
        let managed_hook = custom_hooks.join("post-checkout");
        fs::write(&managed_hook, "#!/bin/sh\necho managed\n").unwrap();
        git_stdout(tmp.path(), &["config", "core.hooksPath", ".githooks"]).unwrap();

        let val2 = disable(tmp.path()).unwrap();
        assert_eq!(val2.state, HookState::Managed);
        assert_eq!(val2.action, HookAction::Unchanged);
        assert!(managed_hook.exists());
    }

    #[test]
    fn install_without_include_skips_when_off_and_upgrades_when_outdated() {
        let tmp = tempdir().unwrap();
        init_git_repo(tmp.path());

        let skipped = install(tmp.path()).unwrap();
        assert_eq!(skipped.state, HookState::Off);
        assert_eq!(skipped.action, HookAction::Skipped);

        let hook_path = tmp.path().join(".git/hooks/post-checkout");
        fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
        fs::write(&hook_path, "#!/bin/sh\n# herdr-worktreeinclude\n").unwrap();

        let updated = install(tmp.path()).unwrap();
        assert_eq!(updated.state, HookState::On);
        assert_eq!(updated.action, HookAction::Updated);
        assert!(
            fs::read_to_string(&hook_path)
                .unwrap()
                .contains(HOOK_HEADER)
        );

        let unchanged = install(tmp.path()).unwrap();
        assert_eq!(unchanged.state, HookState::On);
        assert_eq!(unchanged.action, HookAction::Unchanged);
    }

    #[test]
    fn enable_succeeds_when_config_unset() {
        let tmp = tempdir().unwrap();
        init_git_repo(tmp.path());
        fs::write(tmp.path().join(INCLUDE_FILE), ".env\n").unwrap();

        let val = enable(tmp.path()).unwrap();
        assert_eq!(val.state, HookState::On);
        assert_eq!(val.action, HookAction::Installed);
    }
}
