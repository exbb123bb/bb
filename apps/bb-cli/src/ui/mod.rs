mod changes;
mod components;
mod data;
mod files;
mod frame;
mod launch;
mod navigation;
mod review;
mod session;
mod settings;
mod theme;
mod view;
mod worktrees;

use crate::{
    domain::{Agent, Mark, Mode},
    findings::{self, items},
    git,
    store::Db,
};
use anyhow::{Context, Result, ensure};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode as K, KeyModifiers, MouseEventKind as Mouse},
    execute, terminal,
};
use data::MODES;
use navigation::Tab;
use serde_json::{Value, json};
use session::{Terminal, suspend_and_run_shell};
use std::{
    collections::HashMap,
    io::{self, IsTerminal},
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::signal::unix::{SignalKind, signal};

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
#[derive(Clone, Debug, Default)]
struct NavState {
    mode: usize,
    excluded: std::collections::HashSet<String>,
    finding: Option<(String, String)>,
    offset: usize,
    detail: bool,
}

#[derive(Default)]
struct Ui {
    tab: Tab,
    snapshot: data::Snapshot,
    active_repo: String,
    initial_repo: String,
    prev_repo: Option<String>,
    nav: HashMap<String, NavState>,
    pending_restore: Option<NavState>,
    changes: changes::Changes,
    worktrees: worktrees::WorktreeManager,
    files: files::Files,
    settings: settings::Settings,
    review: review::Review,
    message: String,
    generation: u64,
    full: bool,
    review_stale: bool,
    reset_screen: bool,
}

impl Ui {
    pub(crate) fn repo(&self) -> &str {
        if !self.active_repo.is_empty() {
            &self.active_repo
        } else {
            &self.snapshot.repo
        }
    }

    fn editing(&self) -> bool {
        match self.tab {
            Tab::Changes => self.changes.editing(),
            Tab::Files => self.files.editing,
            Tab::Review => self.review.editing(),
            Tab::Settings => self.settings.editing(),
            Tab::Worktrees => self.worktrees.editing(),
        }
    }

    fn switch_tab(&mut self, tab: Tab) -> Result<()> {
        if self.tab == tab || self.editing() {
            return Ok(());
        }
        if self.tab == Tab::Changes {
            self.review.invalidate_diff();
            self.review_stale = true;
        }
        match tab {
            Tab::Changes => self.changes.open(&self.active_repo)?,
            Tab::Files => self.files.open(&self.active_repo),
            Tab::Worktrees => self.worktrees.open(&self.active_repo)?,
            Tab::Settings => self.settings.open()?,
            Tab::Review => {
                self.review.show_list();
                if self.review_stale {
                    self.review_stale = false;
                    self.refresh();
                }
            }
        }
        self.tab = tab;
        self.message.clear();
        Ok(())
    }

    fn transition_worktree(&mut self, dest: &str, follow: bool) -> Result<bool> {
        let dest = if follow { dest.trim() } else { dest };
        if dest.is_empty() {
            return Ok(false);
        }
        if !follow {
            self.flush()?;
        }
        if dest == self.repo() {
            if !follow {
                self.tab = Tab::Review;
                self.review.show_list();
            }
            return Ok(false);
        }

        let resolved = crate::worktree::resolve_repo(std::path::Path::new(dest))
            .context("Worktree is no longer available")?;
        let dest_path = resolved.current;
        if follow && dest_path == self.repo() {
            return Ok(false);
        }
        if follow {
            self.flush()?;
        }
        let fresh = data::Source::load(dest_path.clone(), &Db::open()?)?.snapshot()?;
        self.save_nav();

        let old = self.repo().to_owned();
        if !old.is_empty() && old != dest_path {
            self.prev_repo = Some(old);
        }
        self.active_repo = dest_path.clone();
        if follow {
            self.initial_repo = dest_path.clone();
            let _ = std::env::set_current_dir(&dest_path);
        }
        self.generation += 1;

        self.changes = changes::Changes::default();
        self.review = review::Review::default();
        self.pending_restore = self.nav.get(&dest_path).cloned();

        self.accept(fresh);
        self.full = true;

        if follow {
            self.message.clear();
            match self.tab {
                Tab::Changes => self.changes.open(&self.active_repo)?,
                Tab::Files => self.files.open(&self.active_repo),
                Tab::Worktrees => self.worktrees.open(&self.active_repo)?,
                Tab::Review => self.review.show_list(),
                Tab::Settings => {}
            }
        } else {
            self.tab = Tab::Review;
            self.message = format!("Switched to {}", self.snapshot.branch);
        }
        Ok(true)
    }

    fn switch_worktree(&mut self, dest: &str) -> Result<()> {
        self.transition_worktree(dest, false)?;
        Ok(())
    }

    fn follow_worktree(&mut self, dest: &str) -> Result<bool> {
        self.transition_worktree(dest, true)
    }
    fn refresh(&mut self) {
        self.generation += 1;
        self.full = true;
    }

    fn input(&mut self, ev: Event, frame: &view::Frame) -> Result<bool> {
        if !self.editing()
            && let Some(tab) = Tab::target(&ev, frame)
        {
            self.switch_tab(tab)?;
            return Ok(false);
        }
        if let Event::Key(k) = ev {
            if k.kind == event::KeyEventKind::Release {
                return Ok(false);
            }
            // Files uses Ctrl-C to copy a selection.
            if self.tab != Tab::Files
                && k.modifiers.contains(KeyModifiers::CONTROL)
                && k.code == K::Char('c')
            {
                self.flush()?;
                return Ok(true);
            }
        }
        if ev == Event::FocusGained {
            self.refresh();
            if self.tab == Tab::Worktrees {
                self.worktrees.request_refresh(&self.active_repo);
            }
        }
        match self.tab {
            Tab::Files => self.files_input(ev, frame),
            Tab::Changes => self.changes_input(ev, frame),
            Tab::Review => self.review_input(ev, frame),
            Tab::Settings => self.settings_input(ev, frame),
            Tab::Worktrees => self.worktrees_input(ev, frame),
        }
    }
}

pub async fn run(repo: String, follow_worktree: Option<std::path::PathBuf>) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "bb ui requires interactive input and output"
    );
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    let mut usr1 = signal(SignalKind::user_defined1())?;
    Terminal::enter()?;
    let _guard = Terminal;
    let (tx, requests) = mpsc::channel::<(u64, String, bool, bool)>();
    let (results, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut source: Option<data::Source> = None;
        let mut last = Instant::now();
        while let Ok((generation, req_repo, full, on_review_tab)) = requests.recv() {
            let result = (|| {
                let repo_changed = source.as_ref().is_none_or(|src| src.repo != req_repo);
                if repo_changed
                    || full
                    || (on_review_tab && last.elapsed() >= Duration::from_secs(8))
                    || match &source {
                        None => true,
                        Some(src) => src.changed()?,
                    }
                {
                    source = Some(data::Source::load(req_repo.clone(), &Db::open()?)?);
                    last = Instant::now();
                }
                source.as_ref().unwrap().snapshot()
            })();
            if results.send((generation, req_repo, result)).is_err() {
                break;
            }
        }
    });
    let mut ui = Ui {
        active_repo: repo.clone(),
        initial_repo: repo,
        full: true,
        ..Ui::default()
    };
    ui.worktrees.open_async(&ui.active_repo);
    let mut frame = view::Frame::default();
    let mut screen = view::Screen::default();
    let mut animation_tick = Instant::now();
    let mut dirty = true;
    let mut busy = false;
    let mut next = Instant::now();
    let mut check_follow = follow_worktree.is_some();
    let mut next_follow = Instant::now();
    let mut last_follow_target: Option<String> = None;
    let mut last_input = Instant::now();

    loop {
        if let Some(follow_path) = &follow_worktree
            && (check_follow || Instant::now() >= next_follow)
        {
            let forced = check_follow;
            check_follow = false;
            next_follow = Instant::now() + Duration::from_millis(250);
            if let Ok(raw) = std::fs::read_to_string(follow_path) {
                let target = raw.trim().to_owned();
                if !target.is_empty()
                    && (forced || last_follow_target.as_deref() != Some(target.as_str()))
                {
                    last_follow_target = Some(target.clone());
                    if let Ok(true) = ui.follow_worktree(&target) {
                        dirty = true;
                    }
                }
            }
        }
        dirty |= ui.settings.poll(ui.tab == Tab::Settings);
        dirty |= ui.worktrees.poll(ui.tab == Tab::Worktrees, &ui.active_repo);
        dirty |= ui.poll_review();
        if animation_tick.elapsed() >= Duration::from_millis(100) {
            dirty |= ui.animate_review();
            animation_tick = Instant::now();
        }
        dirty |= match ui.tab {
            Tab::Changes => ui.changes.poll(),
            Tab::Files => ui.files.poll(),
            _ => false,
        };
        if let Ok((generation, resp_repo, result)) = rx.try_recv() {
            busy = false;
            let active_review = ui.tab == Tab::Review || ui.snapshot.has_active_work();
            next = Instant::now()
                + if active_review {
                    Duration::from_millis(950)
                } else {
                    Duration::from_secs(10)
                };
            if generation == ui.generation && resp_repo == ui.repo() {
                match result {
                    Ok(data) => {
                        let cleared = ui.tab == Tab::Review
                            && (ui.message.starts_with("Refreshing")
                                || ui.message.starts_with("Refresh failed"));
                        if cleared {
                            ui.message.clear();
                        }
                        if ui.accept(data) || cleared {
                            dirty = true;
                        }
                    }
                    Err(e) if ui.tab == Tab::Review => {
                        let msg = format!("Refresh failed · u retry · {e}");
                        if ui.message != msg {
                            ui.message = msg;
                            dirty = true;
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        if !busy && (ui.full || Instant::now() >= next) {
            tx.send((
                ui.generation,
                ui.repo().to_owned(),
                ui.full,
                ui.tab == Tab::Review,
            ))?;
            ui.full = false;
            busy = true;
        }
        if dirty {
            frame = view::draw(&mut ui, &mut screen)?;
            dirty = false;
        }
        // Drain any already-queued input immediately before waiting.
        let mut had_input = false;
        while event::poll(Duration::ZERO)? {
            let ev = event::read()?;
            if is_noop_event(&ev, &ui) {
                continue;
            }
            had_input = true;
            last_input = Instant::now();
            match ui.input(ev, &frame) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(e) => ui.message = format!("Failed · {e:#}"),
            }
            dirty = true;
            if !ui.message.is_empty() {
                break;
            }
        }
        if had_input {
            continue;
        }
        let async_pending = ui.worktrees.is_loading()
            || ui.changes.is_loading()
            || ui.settings.is_loading()
            || (ui.tab == Tab::Review && busy)
            || last_input.elapsed() < Duration::from_millis(200);
        let wait = if async_pending {
            Duration::from_millis(4)
        } else {
            Duration::from_millis(40)
        };
        // Poll stdin/resize on a blocking worker thread so Tokio's single-threaded
        // reactor stays responsive for Unix signals and async tasks (e.g., usage),
        // while keypresses still wake up immediately (~0.02ms) instead of sleeping.
        let mut poll_stdin = tokio::task::spawn_blocking(move || event::poll(wait));
        tokio::select! {
            biased;
            _ = term.recv() => break,
            _ = interrupt.recv() => break,
            _ = hup.recv() => break,
            _ = usr1.recv() => { check_follow = true; continue; },
            res = &mut poll_stdin => {
                if let Ok(Err(err)) = res {
                    return Err(err.into());
                }
            }
        }
    }
    ui.flush()
}

fn is_noop_event(ev: &Event, ui: &Ui) -> bool {
    match ev {
        Event::FocusLost => true,
        Event::Key(k) => k.kind == event::KeyEventKind::Release,
        Event::Mouse(m) => match m.kind {
            Mouse::Moved | Mouse::Down(event::MouseButton::Middle) => true,
            Mouse::Down(event::MouseButton::Left)
            | Mouse::ScrollDown
            | Mouse::ScrollUp
            | Mouse::ScrollLeft
            | Mouse::ScrollRight => false,
            other => !(ui.tab == Tab::Files && ui.files.wants_mouse(other)),
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse_ev(kind: Mouse) -> Event {
        Event::Mouse(event::MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn noop_event_filter_skips_mouse_releases_except_when_resizing_files() {
        let mut ui = Ui::default();
        assert!(is_noop_event(&mouse_ev(Mouse::Moved), &ui));
        assert!(is_noop_event(
            &mouse_ev(Mouse::Up(event::MouseButton::Left)),
            &ui
        ));
        assert!(is_noop_event(&Event::FocusLost, &ui));
        assert!(is_noop_event(
            &Event::Key(event::KeyEvent::new_with_kind(
                K::Char('a'),
                KeyModifiers::NONE,
                event::KeyEventKind::Release,
            )),
            &ui
        ));
        assert!(!is_noop_event(
            &mouse_ev(Mouse::Down(event::MouseButton::Left)),
            &ui
        ));
        assert!(!is_noop_event(&Event::Resize(80, 24), &ui));

        ui.tab = Tab::Files;
        assert!(is_noop_event(
            &mouse_ev(Mouse::Up(event::MouseButton::Left)),
            &ui
        ));
        ui.files.resizing = true;
        assert!(!is_noop_event(
            &mouse_ev(Mouse::Up(event::MouseButton::Left)),
            &ui
        ));
    }

    #[test]
    fn noop_event_filter_handles_drag_right_middle_and_scroll() {
        let mut ui = Ui::default();
        // On Review tab: Drag(Left) and Down(Right) are no-ops; Middle is always no-op; Scroll is allowed.
        assert!(is_noop_event(
            &mouse_ev(Mouse::Drag(event::MouseButton::Left)),
            &ui
        ));
        assert!(is_noop_event(
            &mouse_ev(Mouse::Down(event::MouseButton::Right)),
            &ui
        ));
        assert!(is_noop_event(
            &mouse_ev(Mouse::Down(event::MouseButton::Middle)),
            &ui
        ));
        assert!(!is_noop_event(&mouse_ev(Mouse::ScrollDown), &ui));
        assert!(!is_noop_event(&mouse_ev(Mouse::ScrollUp), &ui));

        // On Files tab: Drag(Left) and Down(Right) are allowed; Middle stays no-op.
        ui.tab = Tab::Files;
        assert!(!is_noop_event(
            &mouse_ev(Mouse::Drag(event::MouseButton::Left)),
            &ui
        ));
        assert!(!is_noop_event(
            &mouse_ev(Mouse::Down(event::MouseButton::Right)),
            &ui
        ));
        assert!(is_noop_event(
            &mouse_ev(Mouse::Down(event::MouseButton::Middle)),
            &ui
        ));
    }

    #[test]
    fn switch_tab_and_input_block_tab_switches_while_editing() {
        let mut ui = Ui {
            tab: Tab::Files,
            ..Ui::default()
        };
        ui.files.editing = true;

        ui.switch_tab(Tab::Review).unwrap();
        assert_eq!(ui.tab, Tab::Files);

        let frame = view::Frame::default();
        let ev = Event::Key(event::KeyEvent::new(K::Char('R'), KeyModifiers::NONE));
        assert!(!ui.input(ev, &frame).unwrap());
        assert_eq!(ui.tab, Tab::Files);
    }
}
