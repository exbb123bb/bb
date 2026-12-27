use super::*;

pub(super) struct HeaderActions<'a> {
    hints: [(char, &'a str, crossterm::style::Color); 4],
    fix: String,
    queued: bool,
}

impl<'a> HeaderActions<'a> {
    pub(super) fn new(ui: &'a Ui) -> Self {
        let filtered = !ui.review.filter.is_empty();
        let queued = MODES
            .iter()
            .map(|m| crate::fix::queued(items(&ui.snapshot.comparison(*m)["findings"])).len())
            .sum::<usize>();
        Self {
            hints: [
                ('?', "Actions", MUTED),
                (
                    'V',
                    if filtered {
                        &ui.review.filter
                    } else {
                        "Filter"
                    },
                    if filtered { TEXT } else { MUTED },
                ),
                ('J', "Jobs", MUTED),
                ('r', if filtered { "Re-run" } else { "Run all" }, TEXT),
            ],
            fix: if queued > 0 {
                format!("Fix queued ({queued})")
            } else {
                "Fix".into()
            },
            queued: queued > 0,
        }
    }

    pub(super) fn draw(&self, f: &mut Frame, y: usize, mut x: usize, max_x: usize) {
        f.surface(Plain);
        for &(key, label, color) in &self.hints {
            if let Some(next_x) = f.key_hint((x, y), max_x, key, label, color) {
                x = next_x + 2;
            } else {
                break;
            }
        }
        if self.queued {
            f.accent_pill((x, y), max_x, 'v', &self.fix);
        } else {
            f.key_hint((x, y), max_x, 'v', &self.fix, MUTED);
        }
    }
}
