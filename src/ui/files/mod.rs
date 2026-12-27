mod highlight;
mod icons;
mod input;
mod prefs;
mod preview;
mod tree;
pub(super) mod view;

use super::{Mouse, execute, io, mpsc};
use anyhow::{Context, Result};
use crossterm::{clipboard::CopyToClipboard, event::MouseButton};
use prefs::Preferences;
use preview::Preview;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use tree::{Row, Tree};

const PREVIEW_FAST_WAIT: Duration = Duration::from_millis(8);
const PREVIEW_LOADING_DELAY: Duration = Duration::from_millis(80);

#[derive(Default)]
pub(super) struct Files {
    repo: String,
    tree: Tree,
    rows: Vec<Row>,
    expanded: HashSet<String>,
    query: String,
    pub(super) editing: bool,
    pos: usize,
    top: usize,
    width: usize,
    plain_icons: bool,
    pub(super) resizing: bool,
    focus: bool,
    preview: Option<Preview>,
    line: usize,
    anchor: Option<usize>,
    offset: usize,
    horizontal: usize,
    error: Option<String>,
    pending: Option<mpsc::Receiver<Result<Tree>>>,
    reading: Option<mpsc::Receiver<Preview>>,
    loading_since: Option<Instant>,
    loading_shown: bool,
    refresh_again: bool,
    next: Option<Instant>,
}

impl Files {
    pub(super) fn open(&mut self, repo: &str) {
        if self.repo != repo {
            let mut prefs = Preferences::read();
            *self = Self {
                repo: repo.into(),
                expanded: prefs.expanded.remove(repo).unwrap_or_default(),
                width: prefs.width,
                plain_icons: prefs.plain_icons,
                ..Self::default()
            };
        }
        self.resizing = false;
        self.refresh();
    }

    pub(super) fn wants_mouse(&self, kind: Mouse) -> bool {
        match kind {
            Mouse::Up(MouseButton::Left) => self.resizing,
            Mouse::Drag(MouseButton::Left) | Mouse::Down(MouseButton::Right) => true,
            _ => false,
        }
    }

    fn save(&self) -> Result<()> {
        Preferences::save(&self.repo, self.width, self.plain_icons, &self.expanded)
    }

    fn refresh(&mut self) {
        if self.pending.is_some() {
            self.refresh_again = true;
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let repo = self.repo.clone();
        let expanded = self.expanded.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Tree::load(&repo, &expanded));
        });
    }

    pub(super) fn show_loading_placeholder(&self) -> bool {
        self.loading_shown
    }

    fn current_preview(&self) -> Option<&Preview> {
        let path = self
            .rows
            .get(self.pos)
            .filter(|r| !r.dir)
            .map(|r| r.path.as_str())?;
        self.preview.as_ref().filter(|p| p.path == path)
    }

    fn apply_preview(&mut self, preview: Preview) -> bool {
        self.loading_since = None;
        self.loading_shown = false;
        let same_path = self
            .preview
            .as_ref()
            .is_some_and(|p| p.path == preview.path);
        if same_path {
            if self.preview.as_ref() == Some(&preview) {
                return false;
            }
            let last = preview.line_count().saturating_sub(1);
            self.line = self.line.min(last);
            self.anchor = self.anchor.map(|i| i.min(last));
        } else {
            self.line = 0;
            self.offset = 0;
            self.horizontal = 0;
            self.anchor = None;
        }
        self.preview = Some(preview);
        true
    }

    pub(super) fn poll(&mut self) -> bool {
        let (tree_done, tree_changed) = self.poll_tree();
        self.follow_selection_at(tree_done, Instant::now(), PREVIEW_FAST_WAIT) || tree_changed
    }

    // Only one read at a time. When the cursor moves during a read, skip
    // intermediate rows and never display the completed file under another name.
    fn follow_selection_at(&mut self, refreshed: bool, now: Instant, wait: Duration) -> bool {
        let selected = self
            .rows
            .get(self.pos)
            .filter(|r| !r.dir)
            .map(|r| (r.path.clone(), r.code == Some('D')));
        let mut changed = false;
        if let Some(rx) = &self.reading {
            match rx.try_recv() {
                Ok(preview) => {
                    self.reading = None;
                    if selected
                        .as_ref()
                        .is_some_and(|(path, _)| *path == preview.path)
                    {
                        changed |= self.apply_preview(preview);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.reading = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some((path, deleted)) = selected else {
            let had_state = self.preview.is_some()
                || self.loading_since.is_some()
                || self.loading_shown
                || self.focus;
            self.preview = None;
            self.loading_since = None;
            self.loading_shown = false;
            self.line = 0;
            self.offset = 0;
            self.horizontal = 0;
            self.anchor = None;
            self.focus = false;
            return changed || had_state;
        };
        let stale = self.preview.as_ref().map(|p| p.path.as_str()) != Some(path.as_str());
        if !stale {
            self.loading_since = None;
            self.loading_shown = false;
        }
        let needs_reload = stale
            || (refreshed
                && self
                    .preview
                    .as_ref()
                    .is_none_or(|p| !p.is_unchanged(&self.repo, deleted)));
        if self.reading.is_none() && needs_reload {
            let (tx, rx) = mpsc::channel();
            let repo = self.repo.clone();
            let read_path = path.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Preview::load(&repo, &read_path, deleted));
            });
            if stale && !wait.is_zero() {
                match rx.recv_timeout(wait) {
                    Ok(preview) => {
                        changed |= self.apply_preview(preview);
                        return changed;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return changed,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            self.reading = Some(rx);
        }
        if self.preview.as_ref().map(|p| p.path.as_str()) != Some(path.as_str()) {
            let started = *self.loading_since.get_or_insert(now);
            if now.duration_since(started) >= PREVIEW_LOADING_DELAY && !self.loading_shown {
                self.loading_shown = true;
                self.preview = None;
                self.line = 0;
                self.offset = 0;
                self.horizontal = 0;
                self.anchor = None;
                changed = true;
            }
        }
        changed
    }

    fn select_preserved_pos(&self, next_rows: &[Row]) -> usize {
        self.rows
            .get(self.pos)
            .and_then(|old| next_rows.iter().position(|r| r.path == old.path))
            .or_else(|| {
                (!self.query.is_empty())
                    .then(|| next_rows.iter().position(|row| !row.dir))
                    .flatten()
            })
            .unwrap_or_else(|| self.pos.min(next_rows.len().saturating_sub(1)))
    }

    fn poll_tree(&mut self) -> (bool, bool) {
        let Some(rx) = &self.pending else {
            if self.next.is_none_or(|t| Instant::now() >= t) {
                self.refresh();
            }
            return (false, false);
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return (false, false),
            Err(_) => Err(anyhow::anyhow!("Files refresh interrupted")),
        };
        self.pending = None;
        if std::mem::take(&mut self.refresh_again) {
            self.refresh();
            return (false, false);
        }
        self.next = Some(Instant::now() + Duration::from_secs(3));
        let old_error = self.error.clone();
        let old_pos = self.pos;
        match result {
            Err(e) => {
                self.error = Some(e.to_string());
                (true, self.error != old_error)
            }
            Ok(tree) => {
                self.error = None;
                self.tree = tree;
                let next_rows = self.tree.rows(&self.expanded, &self.query);
                let next_pos = self.select_preserved_pos(&next_rows);
                let changed =
                    next_rows != self.rows || next_pos != old_pos || self.error != old_error;
                self.pos = next_pos;
                self.rows = next_rows;
                (true, changed)
            }
        }
    }

    fn rebuild(&mut self) {
        let rows = self.tree.rows(&self.expanded, &self.query);
        self.pos = self.select_preserved_pos(&rows);
        self.rows = rows;
    }

    fn split(&self, w: usize) -> usize {
        if w < 72 {
            if self.focus { 0 } else { w }
        } else {
            (if self.width == 0 { w / 3 } else { self.width }).clamp(20, w - 32)
        }
    }

    fn stacked_header(&self, w: usize, h: usize) -> Option<usize> {
        (self.split(w) == w && self.rows.get(self.pos).is_some_and(|r| !r.dir)).then_some(h / 2)
    }

    fn last_line(&self) -> usize {
        self.preview
            .as_ref()
            .map_or(0, |p| p.line_count().saturating_sub(1))
    }

    fn activate(&mut self) -> Result<()> {
        let Some(row) = self.rows.get(self.pos) else {
            return Ok(());
        };
        if row.dir {
            if !self.query.trim().is_empty() {
                self.pos = (self.pos + 1).min(self.rows.len() - 1);
                return Ok(());
            }
            if !self.expanded.remove(&row.path) {
                if row.ignored {
                    self.tree.expand(&self.repo, &row.path)?;
                }
                self.expanded.insert(row.path.clone());
            }
            self.rebuild();
            if self.pending.is_some() {
                self.refresh();
            }
            self.save()?;
        } else {
            self.focus = true;
        }
        Ok(())
    }

    fn move_by(&mut self, delta: isize) {
        if self.focus {
            self.line = self.line.saturating_add_signed(delta).min(self.last_line());
        } else {
            self.pos = self
                .pos
                .saturating_add_signed(delta)
                .min(self.rows.len().saturating_sub(1));
        }
    }

    fn filter(&mut self) {
        self.rows = self.tree.rows(&self.expanded, &self.query);
        self.pos = self
            .rows
            .iter()
            .position(|row| !row.dir)
            .unwrap_or_default();
    }

    fn selected_text(&self) -> Result<String> {
        let preview = self.current_preview().context("Open a file first")?;
        let a = self.anchor.unwrap_or(self.line);
        preview
            .join_range(a.min(self.line), a.max(self.line))
            .context("No text to copy")
    }

    fn copy(&self) -> Result<()> {
        let text = self.selected_text()?;
        execute!(io::stdout(), CopyToClipboard::to_clipboard_from(text))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    pub(super) fn file_row(path: &str) -> Row {
        Row {
            path: path.into(),
            name: path.into(),
            depth: 0,
            dir: false,
            ignored: false,
            code: None,
            open: false,
        }
    }

    pub(super) fn dir_row(path: &str, open: bool) -> Row {
        Row {
            path: path.into(),
            name: path.rsplit('/').next().unwrap_or(path).into(),
            depth: path.matches('/').count(),
            dir: true,
            ignored: false,
            code: None,
            open,
        }
    }

    #[test]
    fn switching_files_keeps_previous_preview_until_loading_delay_elapses() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
        fs::write(dir.path().join("b.txt"), "beta\n").unwrap();

        let mut files = Files {
            repo: repo.into(),
            rows: vec![file_row("a.txt"), file_row("b.txt")],
            preview: Some(Preview::load(repo, "a.txt", false)),
            pos: 1,
            ..Files::default()
        };
        let (tx, rx) = mpsc::channel();
        files.reading = Some(rx);

        let start = Instant::now();
        // Before the delay, keep showing the previous preview with no loading flash.
        assert!(!files.follow_selection_at(false, start, Duration::ZERO));
        assert_eq!(
            files.preview.as_ref().map(|p| p.path.as_str()),
            Some("a.txt")
        );
        assert!(!files.show_loading_placeholder());
        assert!(files.current_preview().is_none());

        assert!(!files.follow_selection_at(
            false,
            start + PREVIEW_LOADING_DELAY - Duration::from_millis(1),
            Duration::ZERO,
        ));
        assert_eq!(
            files.preview.as_ref().map(|p| p.path.as_str()),
            Some("a.txt")
        );
        assert!(!files.show_loading_placeholder());

        // Once the delay elapses, switch to the loading placeholder and mark dirty.
        assert!(files.follow_selection_at(false, start + PREVIEW_LOADING_DELAY, Duration::ZERO));
        assert!(files.preview.is_none());
        assert!(files.show_loading_placeholder());

        // Subsequent polls while still loading do not re-mark dirty.
        assert!(!files.follow_selection_at(
            false,
            start + PREVIEW_LOADING_DELAY + Duration::from_millis(50),
            Duration::ZERO,
        ));

        // When the read completes, display the new preview and clear the placeholder.
        tx.send(Preview::load(repo, "b.txt", false)).unwrap();
        assert!(files.follow_selection_at(
            false,
            start + PREVIEW_LOADING_DELAY + Duration::from_millis(60),
            Duration::ZERO,
        ));
        assert_eq!(
            files.preview.as_ref().map(|p| p.path.as_str()),
            Some("b.txt")
        );
        assert!(!files.show_loading_placeholder());
        assert!(files.current_preview().is_some());
    }

    #[test]
    fn fast_file_selection_loads_preview_immediately_without_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
        fs::write(dir.path().join("b.txt"), "beta\n").unwrap();

        let mut files = Files {
            repo: repo.into(),
            rows: vec![file_row("a.txt"), file_row("b.txt")],
            preview: Some(Preview::load(repo, "a.txt", false)),
            pos: 1,
            line: 5,
            offset: 2,
            ..Files::default()
        };

        assert!(files.follow_selection_at(false, Instant::now(), Duration::from_millis(500)));
        assert_eq!(
            files.preview.as_ref().map(|p| p.path.as_str()),
            Some("b.txt")
        );
        assert!(!files.show_loading_placeholder());
        assert_eq!(files.line, 0);
        assert_eq!(files.offset, 0);
    }

    #[test]
    fn unchanged_preview_refresh_does_not_mark_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();

        let mut files = Files {
            repo: repo.into(),
            rows: vec![file_row("a.txt")],
            preview: Some(Preview::load(repo, "a.txt", false)),
            pos: 0,
            ..Files::default()
        };
        let (tx, rx) = mpsc::channel();
        tx.send(Preview::load(repo, "a.txt", false)).unwrap();
        files.reading = Some(rx);

        assert!(!files.follow_selection_at(false, Instant::now(), Duration::ZERO));
    }

    #[test]
    fn selected_text_returns_single_line_range_or_errors() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();

        let mut files = Files {
            repo: repo.into(),
            rows: vec![file_row("a.txt")],
            ..Files::default()
        };
        assert_eq!(
            files.selected_text().unwrap_err().to_string(),
            "Open a file first"
        );

        files.preview = Some(Preview::load(repo, "a.txt", false));
        files.line = 1;
        assert_eq!(files.selected_text().unwrap(), "two");

        files.anchor = Some(2);
        files.line = 0;
        assert_eq!(files.selected_text().unwrap(), "one\ntwo\nthree");
    }

    #[test]
    fn split_and_stacked_header_adapt_to_width_and_focus() {
        let mut files = Files {
            rows: vec![file_row("a.txt")],
            ..Files::default()
        };
        assert_eq!(files.split(100), 33);
        assert_eq!(files.stacked_header(100, 20), None);

        files.width = 5;
        assert_eq!(files.split(100), 20);
        files.width = 90;
        assert_eq!(files.split(100), 68);

        assert_eq!(files.split(71), 71);
        assert_eq!(files.stacked_header(71, 20), Some(10));

        files.focus = true;
        assert_eq!(files.split(71), 0);
        assert_eq!(files.stacked_header(71, 20), None);
    }

    #[test]
    fn activate_in_filtered_mode_advances_cursor_and_on_file_focuses_viewer() {
        let mut files = Files {
            rows: vec![dir_row("src", true), file_row("src/main.rs")],
            query: "main".into(),
            pos: 0,
            ..Files::default()
        };
        files.activate().unwrap();
        assert_eq!(files.pos, 1);
        assert!(!files.focus);

        files.activate().unwrap();
        assert!(files.focus);
    }
}
