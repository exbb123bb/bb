use super::*;
impl Ui {
    pub(super) fn preview(&mut self, mode: Mode) -> Result<()> {
        let snap = self.snapshot.comparison(mode);
        data::target(self.repo(), snap)?;
        self.review.preview = snap.clone();
        self.review.preview_mode = Some(mode);
        self.review.profile = self.snapshot.profiles.fix.clone();
        self.review.hosts = launch::hosts();
        self.review.host = initial_host_index(&self.review.hosts);
        self.message.clear();
        self.review.panel = Panel::Preview;
        self.review.pos = 0;
        Ok(())
    }

    pub(super) fn fix_action(&mut self, c: char) -> Result<bool> {
        if c == 'h' {
            self.review.host = if self.review.host + 1 >= self.review.hosts.len() {
                0
            } else {
                self.review.host + 1
            };
        }
        if c == 'Y' && !crate::fix::queued(items(&self.review.preview["findings"])).is_empty() {
            let host = self
                .review
                .hosts
                .get(self.review.host)
                .context("Choose a local host with h")?;
            let mode = self.review.preview_mode.context("No fix preview")?;
            let fresh = data::Source::load(self.repo().into(), &Db::open()?)?.snapshot()?;
            if fresh.comparison(mode)["scope"] != self.review.preview["scope"]
                || fresh.comparison(mode)["hash"] != self.review.preview["hash"]
                || crate::fix::queued(items(&fresh.comparison(mode)["findings"]))
                    != crate::fix::queued(items(&self.review.preview["findings"]))
            {
                self.review.panel = Panel::List;
                self.accept(fresh);
                anyhow::bail!("Queue or diff changed. Press v to preview again.");
            }
            let result = launch::launch(
                self.repo(),
                &self.review.preview,
                &self.review.profile,
                host,
            );
            self.review.panel = Panel::Receipt;
            self.review.pos = 0;
            self.review.fallback = result.is_err();
            self.review.receipt = result.unwrap_or_else(|e| format!("{e:#}"));
            self.message.clear();
            self.refresh();
        }
        Ok(false)
    }
}

fn initial_host_index(hosts: &[launch::Host]) -> usize {
    if hosts.len() > 1 && hosts[0] == launch::Host::Rex(None) {
        hosts.len() // No enclosing host. Require an explicit selection.
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_host_index_requires_explicit_selection_when_multiple_hosts_start_with_rex_none() {
        assert_eq!(initial_host_index(&[]), 0);
        assert_eq!(initial_host_index(&[launch::Host::Rex(None)]), 0);
        assert_eq!(
            initial_host_index(&[launch::Host::Rex(None), launch::Host::Herdr]),
            2
        );
        assert_eq!(
            initial_host_index(&[launch::Host::Herdr, launch::Host::Rex(None)]),
            0
        );
    }

    #[test]
    fn fix_action_h_cycles_and_wraps_from_unselected_sentinel_to_zero() {
        let mut ui = Ui::default();
        ui.review.hosts = vec![launch::Host::Rex(None), launch::Host::Herdr];
        ui.review.host = ui.review.hosts.len(); // unselected sentinel (2)

        ui.fix_action('h').unwrap();
        assert_eq!(ui.review.host, 0);

        ui.fix_action('h').unwrap();
        assert_eq!(ui.review.host, 1);

        ui.fix_action('h').unwrap();
        assert_eq!(ui.review.host, 0);
    }
}
