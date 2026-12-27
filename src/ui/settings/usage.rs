use crate::providers::usage::{Limit, Provider};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;

#[derive(Default)]
pub(super) struct Usage {
    pub limits: [Vec<Limit>; 3],
    pub offset: usize,
    next: Option<Instant>,
    requests: JoinSet<(usize, Vec<Limit>)>,
}

impl Usage {
    pub fn refresh(&mut self) {
        if self.loading() {
            return;
        }
        self.next = Some(Instant::now() + Duration::from_secs(30));
        for (index, provider) in Provider::ALL.into_iter().enumerate() {
            self.requests
                .spawn(async move { (index, provider.limits().await) });
        }
    }

    pub fn poll(&mut self, visible: bool) -> bool {
        let mut changed = false;
        while let Some(result) = self.requests.try_join_next() {
            if let Ok((index, limits)) = result {
                self.limits[index] = limits;
            }
            changed = true;
        }
        if visible && self.next.is_none_or(|next| Instant::now() >= next) && !self.loading() {
            self.refresh();
            changed = true;
        }
        visible && changed
    }

    pub fn loading(&self) -> bool {
        !self.requests.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refresh_is_noop_while_loading_and_poll_auto_refreshes_only_when_visible_and_due() {
        let mut usage = Usage {
            next: Some(Instant::now() + Duration::from_secs(60)),
            ..Usage::default()
        };

        // Not visible and not due -> does not refresh
        assert!(!usage.poll(false));
        assert!(!usage.loading());

        // Visible but timer not expired -> does not refresh
        assert!(!usage.poll(true));
        assert!(!usage.loading());

        // Timer expired but not visible -> does not refresh
        usage.next = Some(Instant::now() - Duration::from_secs(1));
        assert!(!usage.poll(false));
        assert!(!usage.loading());

        // Visible and timer expired -> triggers refresh
        assert!(usage.poll(true));
        assert!(usage.loading());
        let scheduled = usage.next;

        // refresh() while already loading is a no-op
        usage.refresh();
        assert_eq!(usage.next, scheduled);
        usage.requests.abort_all();
    }
}
