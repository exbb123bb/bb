use super::*;
pub(in crate::ui) struct Draft {
    pub(super) row: Finding,
    pub(super) snap: Value,
    pub(super) text: String,
    pub(super) due: Option<Instant>,
    pub(super) cursor: usize,
}
impl Ui {
    pub(in crate::ui) fn flush(&mut self) -> Result<()> {
        let Some(d) = &self.review.draft else {
            return Ok(());
        };
        if d.row.note() == d.text {
            return Ok(());
        }
        let updated = data::update(
            self.repo(),
            &d.snap,
            std::slice::from_ref(&d.row.guard),
            None,
            Some(&d.text),
            false,
        )?;
        let d = self.review.draft.as_mut().unwrap();
        d.row.set_note(&d.text);
        let mode = d.row.mode;
        self.apply_rows(mode, updated);
        self.message = "Saved".into();
        Ok(())
    }
    pub(super) fn edit(&mut self, key: K, paste: Option<String>) -> Result<()> {
        if paste.is_none() && matches!(key, K::Esc | K::Tab) {
            self.flush()?;
            self.review.draft = None;
            return Ok(());
        }
        let d = self.review.draft.as_mut().unwrap();
        let paste = paste.or_else(|| (key == K::Enter).then(|| "\n".into()));
        if super::super::components::edit_text(&mut d.text, &mut d.cursor, key, paste) {
            d.due = Some(Instant::now() + Duration::from_millis(600));
            self.message = "Saving…".into();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_with_draft(text: &str) -> Ui {
        let mut ui = Ui::default();
        let scope = json!("s1");
        let row = Finding::new(Mode::Branch, &scope, json!({"key": "k1", "note": text}));
        ui.review.draft = Some(Draft {
            row,
            snap: json!({"scope": "s1"}),
            cursor: text.len(),
            text: text.into(),
            due: None,
        });
        ui
    }

    #[test]
    fn edit_cursor_movement_does_not_arm_due_while_text_edit_and_enter_do() {
        let mut ui = ui_with_draft("abc");
        for key in [K::Left, K::Home, K::End, K::Right] {
            ui.edit(key, None).unwrap();
            assert!(ui.review.draft.as_ref().unwrap().due.is_none());
            assert!(ui.message.is_empty());
        }

        ui.edit(K::Char('!'), None).unwrap();
        assert_eq!(ui.review.draft.as_ref().unwrap().text, "abc!");
        assert!(ui.review.draft.as_ref().unwrap().due.is_some());
        assert_eq!(ui.message, "Saving…");

        ui.review.draft.as_mut().unwrap().due = None;
        ui.edit(K::Enter, None).unwrap();
        assert_eq!(ui.review.draft.as_ref().unwrap().text, "abc!\n");
        assert!(ui.review.draft.as_ref().unwrap().due.is_some());
    }

    #[test]
    fn poll_review_ignores_stale_generation_wrong_repo_and_mismatched_excerpt_key() {
        let mut ui = Ui {
            active_repo: "/repo-a".into(),
            generation: 5,
            ..Ui::default()
        };
        ui.review.excerpt = Some(("expected-key".into(), "Loading…".into()));

        // Stale generation
        let (tx, rx) = mpsc::channel();
        tx.send((4, "/repo-a".into(), "expected-key".into(), "diff".into()))
            .unwrap();
        ui.review.pending = Some(rx);
        assert!(!ui.poll_review());
        assert!(ui.review.cached.is_none());

        // Wrong repo
        let (tx, rx) = mpsc::channel();
        tx.send((5, "/repo-b".into(), "expected-key".into(), "diff".into()))
            .unwrap();
        ui.review.pending = Some(rx);
        assert!(!ui.poll_review());
        assert!(ui.review.cached.is_none());

        // Mismatched excerpt key
        let (tx, rx) = mpsc::channel();
        tx.send((5, "/repo-a".into(), "other-key".into(), "diff".into()))
            .unwrap();
        ui.review.pending = Some(rx);
        assert!(!ui.poll_review());
        assert!(ui.review.cached.is_none());

        // Matching generation, repo, and key updates cache and excerpt
        let (tx, rx) = mpsc::channel();
        tx.send((
            5,
            "/repo-a".into(),
            "expected-key".into(),
            "real diff".into(),
        ))
        .unwrap();
        ui.review.pending = Some(rx);
        assert!(ui.poll_review());
        assert_eq!(
            ui.review.excerpt,
            Some(("expected-key".into(), "real diff".into()))
        );
        assert_eq!(
            ui.review.cached,
            Some(("expected-key".into(), "real diff".into()))
        );
    }
}
