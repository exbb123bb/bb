use super::{
    Panel, WorktreeManager, shorten_home,
    summary::{self, IncludeDetails},
};
use crate::{
    ui::{
        Ui,
        view::{BLUE, Frame, MUTED, TEXT},
    },
    worktree::{self, hook::HookState},
};
use anyhow::{Context, Result, bail};
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct IncludesState {
    details: IncludeDetails,
    scroll: usize,
    confirm_large: bool,
}

impl IncludesState {
    pub(super) fn move_by(&mut self, delta: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.details.copied.len().saturating_sub(1));
    }
}

impl WorktreeManager {
    pub(super) fn open_includes(&mut self) -> Result<()> {
        let wt = self
            .selected_worktree()
            .context("Select a worktree to inspect includes")?
            .clone();
        if wt.prunable {
            bail!("Worktree directory is missing");
        }
        let details =
            summary::inspect_includes(&wt.path).context("Could not inspect worktree includes")?;
        self.includes_cache.insert(wt.path.clone(), details.clone());
        self.panel = Panel::Includes(IncludesState {
            details,
            scroll: 0,
            confirm_large: false,
        });
        Ok(())
    }

    pub(super) fn copy_includes(&mut self, allow_large: bool) -> Result<String> {
        let Panel::Includes(state) = &mut self.panel else {
            bail!("No includes panel open");
        };
        let repo = worktree::resolve_repo(Path::new(&state.details.path))?;
        let (report, ok) = worktree::include::execute(&repo, false, allow_large)?;
        if report.requires_confirmation {
            state.confirm_large = true;
            return Ok(format!(
                "{} files match .worktreeinclude · press Y to copy anyway",
                report.matched
            ));
        }
        state.confirm_large = false;
        let path = state.details.path.clone();
        if let Some(fresh) = summary::inspect_includes(&path) {
            state.details = fresh.clone();
            self.invalidate_detail_requests();
            self.includes_cache.insert(path, fresh);
        }
        if !ok {
            let err = report.errors.first().map_or("copy error", String::as_str);
            bail!("Copied {} · failed: {err}", report.copied.len());
        }
        if report.copied.is_empty() {
            Ok("All include files already present".into())
        } else {
            Ok(format!("Copied {} include file(s)", report.copied.len()))
        }
    }

    pub(super) fn toggle_hook(&mut self) -> Result<String> {
        let repo = self.repo.as_ref().context("No repository context")?;
        let main_path = Path::new(&repo.main);
        let insp = worktree::hook::inspect(main_path)?;
        let msg = match insp.status.state {
            HookState::On => {
                worktree::hook::disable(main_path)?;
                "Repository hook disabled".to_owned()
            }
            HookState::Off => {
                let res = worktree::hook::enable(main_path)?;
                if res.state == HookState::On {
                    "Repository hook enabled".to_owned()
                } else {
                    res.note.unwrap_or_else(|| "Hook unchanged".into())
                }
            }
            HookState::Managed | HookState::Other => insp
                .status
                .note
                .unwrap_or_else(|| "Hook is externally managed".into()),
        };
        if let Panel::Includes(st) = &mut self.panel
            && let Some(fresh) = summary::inspect_includes(&st.details.path)
        {
            st.details = fresh;
        }
        self.includes_cache.clear();
        self.invalidate_detail_requests();
        self.request_selected_detail();
        Ok(msg)
    }
}

impl Ui {
    pub(super) fn includes_action(&mut self, c: char) -> Result<bool> {
        match c {
            'c' => {
                self.message = self.worktrees.copy_includes(false)?;
            }
            'Y' if matches!(
                &self.worktrees.panel,
                Panel::Includes(st) if st.confirm_large
            ) =>
            {
                self.message = self.worktrees.copy_includes(true)?;
            }
            'h' => {
                self.message = self.worktrees.toggle_hook()?;
            }
            'u' => {
                self.worktrees.open_includes()?;
                self.message = "Refreshed".into();
            }
            _ => {}
        }
        Ok(false)
    }
}

pub(super) fn draw(f: &mut Frame, st: &IncludesState) -> &'static str {
    let w = f.w;
    let h = f.h;
    let d = &st.details;
    f.dialog_title("Worktree includes", BLUE);

    let source = shorten_home(&format!("{}/.worktreeinclude", d.main));
    let hook_text = match d.hook.state {
        HookState::On => "Enabled (repository-wide)",
        HookState::Off => "Disabled (repository-wide)",
        HookState::Managed => "Managed by core.hooksPath",
        HookState::Other => "Custom post-checkout hook",
    };
    let rows = [
        (
            "Source",
            if d.exists {
                source
            } else {
                format!("{source} (missing)")
            },
        ),
        ("Hook", hook_text.to_owned()),
        ("Matched", format!("{} files", d.matched)),
        ("Copied", format!("{} files", d.copied.len())),
    ];
    for (i, (label, val)) in rows.iter().enumerate() {
        let y = 4 + i;
        if y >= h.saturating_sub(3) {
            break;
        }
        f.line(2, y, 10, label, MUTED, None);
        f.line_ellipsis(13, y, w.saturating_sub(15), val, TEXT, None);
    }

    let list_top = 9;
    if list_top < h.saturating_sub(2) {
        f.bold(true);
        f.line(
            2,
            list_top,
            w.saturating_sub(4),
            "COPIED FILES",
            MUTED,
            None,
        );
        f.bold(false);
        let avail = h.saturating_sub(list_top + 3);
        if d.copied.is_empty() {
            f.line(
                4,
                list_top + 1,
                w.saturating_sub(6),
                "No files copied yet",
                MUTED,
                None,
            );
        } else {
            for (i, path) in d.copied.iter().skip(st.scroll).take(avail).enumerate() {
                f.line_ellipsis(4, list_top + 1 + i, w.saturating_sub(6), path, TEXT, None);
            }
        }
    }

    if st.confirm_large {
        "Y copy anyway · Esc cancel"
    } else {
        "c copy missing · h toggle repo hook · u refresh · Esc back"
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample_wt;
    use super::*;
    use crate::worktree::{
        hook::{HookState, HookStatus},
        list::{BranchCandidate, BranchKind},
    };

    #[test]
    fn open_includes_rejects_branch_rows_and_prunable_worktrees() {
        let mut mgr = WorktreeManager {
            branches: vec![BranchCandidate {
                name: "feat/x".into(),
                kind: BranchKind::Local,
                r#ref: None,
            }],
            ..WorktreeManager::default()
        };
        assert_eq!(
            mgr.open_includes().unwrap_err().to_string(),
            "Select a worktree to inspect includes"
        );

        let mut stale = sample_wt("/wt/stale", Some("feat/stale"), false);
        stale.prunable = true;
        mgr.worktrees = vec![stale];
        mgr.pos = 0;
        assert_eq!(
            mgr.open_includes().unwrap_err().to_string(),
            "Worktree directory is missing"
        );
    }

    #[test]
    fn includes_state_move_by_clamps_scroll_bounds() {
        let mut state = IncludesState {
            details: IncludeDetails {
                path: "/wt".into(),
                main: "/repo".into(),
                exists: true,
                matched: 3,
                copied: vec!["a".into(), "b".into(), "c".into()],
                hook: HookStatus {
                    state: HookState::On,
                    note: None,
                    needs_update: false,
                },
            },
            scroll: 0,
            confirm_large: false,
        };
        state.move_by(-5);
        assert_eq!(state.scroll, 0);
        state.move_by(10);
        assert_eq!(state.scroll, 2);
        state.move_by(-1);
        assert_eq!(state.scroll, 1);

        state.details.copied.clear();
        state.move_by(1);
        assert_eq!(state.scroll, 0);
    }

    #[test]
    fn includes_action_gates_uppercase_y_on_confirm_large() {
        let mut ui = Ui::default();
        ui.worktrees.panel = Panel::Includes(IncludesState {
            details: IncludeDetails {
                path: "/nonexistent/wt".into(),
                main: "/nonexistent/repo".into(),
                exists: true,
                matched: 50,
                copied: Vec::new(),
                hook: HookStatus {
                    state: HookState::Off,
                    note: None,
                    needs_update: false,
                },
            },
            scroll: 0,
            confirm_large: false,
        });
        // When confirm_large is false, 'Y' is ignored and does not attempt to copy.
        assert!(!ui.includes_action('Y').unwrap());
        assert!(ui.message.is_empty());

        // When confirm_large is true, 'Y' attempts copy_includes (which fails on nonexistent path).
        if let Panel::Includes(st) = &mut ui.worktrees.panel {
            st.confirm_large = true;
        }
        assert!(ui.includes_action('Y').is_err());
    }
}
