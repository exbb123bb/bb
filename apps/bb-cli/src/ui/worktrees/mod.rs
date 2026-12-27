mod confirm;
mod create;
mod includes;
mod input;
mod merge;
mod remove;
mod view;

use crate::{
    config,
    domain::Agent,
    domain::{Overrides, Role},
    store::{Db, ReviewSummary},
    worktree::{
        self, RepoContext,
        list::{BranchCandidate, BranchKind, WorktreeInfo},
        summary,
    },
};
use anyhow::Result;
use create::NewForm;
use includes::IncludesState;
use merge::MergeState;
use remove::{DeleteBranchState, RemoveState};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    time::{Duration, Instant, SystemTime},
};
use summary::{
    BaseRef, IncludeDetails, MainCheckoutStatus, Metric, WorktreeDetail, WorktreeSummary,
};

const WORKTREE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const RELATIVE_AGE_REDRAW_INTERVAL: Duration = Duration::from_secs(30);
const SUMMARY_WORKERS: usize = 8;

const WORKTREE_ACTIONS: &[(char, &str)] = &[
    ('n', "New worktree"),
    ('M', "Merge worktree into main"),
    ('i', "Includes & hook"),
    ('h', "Toggle repository hook"),
    ('D', "Remove worktree"),
    ('P', "Prune stale worktrees"),
    ('p', "Previous worktree"),
    ('R', "Toggle remote branches"),
    ('u', "Refresh"),
    ('/', "Search worktrees & branches"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum RowItem {
    Worktree(usize),
    LocalBranch(usize),
    RemoteToggle(usize),
    RemoteBranch(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RowKey {
    Worktree(String),
    LocalBranch(String),
    RemoteToggle,
    RemoteBranch(String),
}

type RefsStamp = Vec<(PathBuf, u64, Option<SystemTime>)>;

fn refs_stamp(main: &str) -> Option<RefsStamp> {
    let common = Path::new(main).join(".git");
    if !common.is_dir() || common.join("reftable").exists() {
        return None;
    }
    let mut stamp = Vec::new();
    let packed = common.join("packed-refs");
    if let Ok(m) = std::fs::metadata(&packed) {
        stamp.push((packed, m.len(), m.modified().ok()));
    }
    let mut stack = vec![common.join("refs/heads"), common.join("refs/remotes")];
    while let Some(dir) = stack.pop() {
        let Ok(meta) = std::fs::metadata(&dir) else {
            continue;
        };
        stamp.push((dir.clone(), meta.len(), meta.modified().ok()));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let p = entry.path();
            if ft.is_dir() {
                stack.push(p);
            } else if let Ok(m) = entry.metadata() {
                stamp.push((p, m.len(), m.modified().ok()));
            }
        }
    }
    stamp.sort_by(|a, b| a.0.cmp(&b.0));
    Some(stamp)
}

struct WorktreeSnapshot {
    repo: RepoContext,
    worktrees: Vec<WorktreeInfo>,
    branches: Vec<BranchCandidate>,
    refs_stamp: Option<RefsStamp>,
    merge_target: Option<BaseRef>,
}

fn load_snapshot(
    active_repo: &str,
    cached_refs: Option<(RefsStamp, Vec<Option<String>>, Vec<BranchCandidate>)>,
) -> Result<WorktreeSnapshot> {
    let repo = worktree::resolve_repo(Path::new(active_repo))?;
    let main_path = Path::new(&repo.main);
    let current_stamp = refs_stamp(&repo.main);
    let merge_target = summary::resolve_merge_target_ref(main_path);
    if let (Some(stamp), Some((prev_stamp, prev_wt_branches, prev_branches))) =
        (&current_stamp, cached_refs)
        && *stamp == prev_stamp
    {
        let worktrees = worktree::list::list_worktrees(&repo)?;
        let cur_wt_branches: Vec<Option<String>> =
            worktrees.iter().map(|wt| wt.branch.clone()).collect();
        if cur_wt_branches == prev_wt_branches {
            return Ok(WorktreeSnapshot {
                repo,
                worktrees,
                branches: prev_branches,
                refs_stamp: current_stamp,
                merge_target,
            });
        }
    }
    let (worktrees, branches) = worktree::list::list_worktrees_and_branches(&repo)?;
    Ok(WorktreeSnapshot {
        repo,
        worktrees,
        branches,
        refs_stamp: current_stamp,
        merge_target,
    })
}

fn shorten_home(path: &str) -> String {
    crate::host::shorten_home(path)
}

fn run_summary_pool<F>(
    generation: u64,
    worktrees: Vec<WorktreeInfo>,
    tx: &mpsc::Sender<SummaryMessage>,
    summarize: F,
) where
    F: Fn(&WorktreeInfo) -> WorktreeSummary + Sync,
{
    let worker_count = worktrees.len().clamp(1, SUMMARY_WORKERS);
    let queue = Mutex::new(VecDeque::from(worktrees));
    std::thread::scope(|s| {
        for _ in 0..worker_count {
            let queue = &queue;
            let summarize = &summarize;
            s.spawn(move || {
                loop {
                    let wt = {
                        let mut guard = queue.lock().unwrap();
                        guard.pop_front()
                    };
                    let Some(wt) = wt else {
                        break;
                    };
                    let summary = summarize(&wt);
                    if tx
                        .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                            generation,
                            path: wt.path,
                            head: wt.head,
                            branch: wt.branch,
                            summary,
                        })))
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
}

type DbReviewLoad = Result<(HashMap<String, ReviewSummary>, Option<Agent>)>;

fn load_summaries_with_db(
    generation: u64,
    repo: RepoContext,
    worktrees: Vec<WorktreeInfo>,
    merge_target: Option<BaseRef>,
    db_loader: impl FnOnce(&[(String, Option<String>)]) -> DbReviewLoad + Send,
    tx: mpsc::Sender<SummaryMessage>,
) {
    let main_path = PathBuf::from(&repo.main);
    let db_keys: Vec<(String, Option<String>)> = worktrees
        .iter()
        .map(|wt| {
            let branch_key = wt.branch.clone().unwrap_or_else(|| "HEAD".to_owned());
            (wt.path.clone(), Some(branch_key))
        })
        .collect();
    // Run main checkout status concurrently with row workers so a slow main status check
    // never blocks faster worktree rows from streaming in.
    std::thread::scope(|s| {
        let tx_main = tx.clone();
        let repo_ref = &repo;
        let wts_ref = &worktrees;
        s.spawn(move || {
            let status = summary::check_main_checkout_status(repo_ref, wts_ref);
            let _ = tx_main.send(SummaryMessage::MainCheckout { generation, status });
        });

        let (reviews_res, commits, base_ref) = std::thread::scope(|inner| {
            let h_db = inner.spawn(|| db_loader(&db_keys));
            let h_commits = inner.spawn(|| summary::load_commit_info(&main_path, wts_ref));
            let h_base = inner.spawn(|| summary::resolve_base_ref(&main_path));
            (
                h_db.join().unwrap(),
                h_commits.join().unwrap(),
                h_base.join().unwrap(),
            )
        });

        run_summary_pool(generation, worktrees.clone(), &tx, |wt| {
            let (review, agent) = match &reviews_res {
                Ok((map, agent)) => (
                    Metric::Available(map.get(&wt.path).cloned().unwrap_or_default()),
                    agent.as_ref(),
                ),
                Err(err) => (
                    Metric::Unavailable(err.to_string().chars().take(60).collect()),
                    None,
                ),
            };
            let commit = wt.head.as_deref().and_then(|h| commits.get(h));
            summary::summarize_worktree_dashboard(
                &main_path,
                wt,
                base_ref.as_ref(),
                merge_target.as_ref(),
                commit,
                review,
                agent,
            )
        });
    });
}

#[derive(Default)]
enum Panel {
    #[default]
    Worktrees,
    New(NewForm),
    Merge(MergeState),
    Remove(RemoveState),
    DeleteBranch(DeleteBranchState),
    Includes(IncludesState),
    Actions(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SummaryEntry {
    pub(super) head: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) summary: WorktreeSummary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SummaryUpdate {
    pub(super) generation: u64,
    pub(super) path: String,
    pub(super) head: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) summary: WorktreeSummary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SummaryMessage {
    MainCheckout {
        generation: u64,
        status: MainCheckoutStatus,
    },
    Row(Box<SummaryUpdate>),
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct DetailKey {
    pub(super) path: String,
    pub(super) head: Option<String>,
    pub(super) target: Option<BaseRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DetailUpdate {
    pub(super) detail_generation: u64,
    pub(super) key: DetailKey,
    pub(super) detail: WorktreeDetail,
    pub(super) includes: Option<IncludeDetails>,
}

struct DetailRequest {
    detail_generation: u64,
    key: DetailKey,
    repo: RepoContext,
    wt: WorktreeInfo,
}

#[derive(Default)]
struct DetailSlotState {
    pending: Option<DetailRequest>,
    closed: bool,
}

/// Bounded single-worker coalescing queue for selected-worktree detail inspections.
struct DetailWorker {
    slot: Arc<(Mutex<DetailSlotState>, Condvar)>,
}

impl DetailWorker {
    fn spawn(tx: mpsc::Sender<DetailUpdate>) -> Self {
        let slot = Arc::new((Mutex::new(DetailSlotState::default()), Condvar::new()));
        let worker_slot = Arc::clone(&slot);
        std::thread::spawn(move || {
            let (lock, cvar) = &*worker_slot;
            loop {
                let req = {
                    let mut guard = lock.lock().unwrap();
                    loop {
                        if let Some(req) = guard.pending.take() {
                            break req;
                        }
                        if guard.closed {
                            return;
                        }
                        guard = cvar.wait(guard).unwrap();
                    }
                };
                let (detail, includes) =
                    summary::inspect_worktree_detail(&req.repo, &req.wt, req.key.target.as_ref());
                if tx
                    .send(DetailUpdate {
                        detail_generation: req.detail_generation,
                        key: req.key,
                        detail,
                        includes,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Self { slot }
    }

    fn enqueue(&self, req: DetailRequest) {
        let (lock, cvar) = &*self.slot;
        let mut guard = lock.lock().unwrap();
        guard.pending = Some(req);
        cvar.notify_one();
    }
}

impl Drop for DetailWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.slot;
        let mut guard = lock.lock().unwrap();
        guard.closed = true;
        guard.pending = None;
        cvar.notify_one();
    }
}

#[derive(Default)]
pub(super) struct WorktreeManager {
    panel: Panel,
    repo: Option<RepoContext>,
    worktrees: Vec<WorktreeInfo>,
    branches: Vec<BranchCandidate>,
    refs_stamp: Option<RefsStamp>,
    merge_target: Option<BaseRef>,
    summaries: HashMap<String, SummaryEntry>,
    main_checkout_status: Option<MainCheckoutStatus>,
    details: HashMap<DetailKey, WorktreeDetail>,
    includes_cache: HashMap<String, IncludeDetails>,
    search_active: bool,
    query: String,
    query_cursor: usize,
    remotes_expanded: bool,
    pos: usize,
    generation: u64,
    detail_generation: u64,
    refresh_rx: Option<mpsc::Receiver<(u64, Result<WorktreeSnapshot>)>>,
    next_refresh: Option<Instant>,
    next_age_redraw: Option<Instant>,
    summary_rx: Option<mpsc::Receiver<SummaryMessage>>,
    detail_worker: Option<DetailWorker>,
    detail_rx: Option<mpsc::Receiver<DetailUpdate>>,
    detail_in_flight: Option<DetailKey>,
}

impl WorktreeManager {
    pub(super) fn open(&mut self, repo: &str) -> Result<()> {
        self.open_async(repo);
        Ok(())
    }

    pub(super) fn open_async(&mut self, repo: &str) {
        self.panel = Panel::Worktrees;
        self.generation += 1;
        self.refresh_rx = None;
        self.summary_rx = None;
        self.invalidate_detail_requests();
        if self.repo.is_some()
            && !repo.is_empty()
            && !self.worktrees.iter().any(|wt| wt.path == repo)
        {
            self.repo = None;
            self.worktrees.clear();
            self.branches.clear();
            self.refs_stamp = None;
            self.merge_target = None;
            self.summaries.clear();
            self.main_checkout_status = None;
            self.details.clear();
            self.includes_cache.clear();
            self.pos = 0;
        }
        self.request_refresh(repo);
    }

    pub(super) fn invalidate_detail_requests(&mut self) {
        self.detail_generation += 1;
        self.detail_worker = None;
        self.detail_rx = None;
        self.detail_in_flight = None;
    }

    pub(super) fn is_loading(&self) -> bool {
        self.refresh_rx.is_some() || self.summary_rx.is_some() || self.detail_in_flight.is_some()
    }

    pub(super) fn editing(&self) -> bool {
        matches!(self.panel, Panel::New(_))
            || (matches!(self.panel, Panel::Worktrees) && self.search_active)
    }

    pub(super) fn summary_for(&self, wt: &WorktreeInfo) -> Option<&WorktreeSummary> {
        self.summaries
            .get(&wt.path)
            .filter(|e| e.head == wt.head && e.branch == wt.branch)
            .map(|e| &e.summary)
    }

    fn move_panel(&mut self, delta: isize) {
        match &mut self.panel {
            Panel::Worktrees => self.move_by(delta),
            Panel::Includes(state) => state.move_by(delta),
            Panel::Actions(action_pos) => {
                *action_pos = action_pos
                    .saturating_add_signed(delta)
                    .min(WORKTREE_ACTIONS.len().saturating_sub(1));
            }
            Panel::New(_) | Panel::Merge(_) | Panel::Remove(_) | Panel::DeleteBranch(_) => {}
        }
    }

    fn refresh(&mut self, active_repo: &str) -> Result<()> {
        let snap = load_snapshot(active_repo, None)?;
        self.apply_snapshot(snap, active_repo, true);
        Ok(())
    }

    pub(super) fn request_refresh(&mut self, active_repo: &str) {
        if active_repo.is_empty()
            || self.refresh_rx.is_some()
            || !matches!(self.panel, Panel::Worktrees)
            || self.search_active
        {
            return;
        }
        let repo_path = active_repo.to_owned();
        let generation = self.generation;
        let cached_refs = self.refs_stamp.clone().map(|stamp| {
            let wt_branches = self.worktrees.iter().map(|wt| wt.branch.clone()).collect();
            (stamp, wt_branches, self.branches.clone())
        });
        let (tx, rx) = mpsc::channel();
        self.refresh_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send((generation, load_snapshot(&repo_path, cached_refs)));
        });
    }

    fn apply_snapshot(
        &mut self,
        snap: WorktreeSnapshot,
        active_repo: &str,
        force_details: bool,
    ) -> bool {
        let first_load = self.repo.is_none() && self.worktrees.is_empty();
        let prev_key = (!first_load).then(|| self.selected_key()).flatten();
        let repo_changed = self
            .repo
            .as_ref()
            .is_some_and(|prev| prev.main != snap.repo.main);
        let target_changed = self.merge_target != snap.merge_target;
        let list_changed = self.repo.as_ref() != Some(&snap.repo)
            || self.worktrees != snap.worktrees
            || self.branches != snap.branches
            || target_changed;

        self.generation += 1;
        let generation = self.generation;
        self.refresh_rx = None;
        self.invalidate_detail_requests();
        self.next_refresh = Some(Instant::now() + WORKTREE_REFRESH_INTERVAL);
        self.next_age_redraw = Some(Instant::now() + RELATIVE_AGE_REDRAW_INTERVAL);
        let repo_for_bg = snap.repo.clone();
        let target_for_bg = snap.merge_target.clone();
        let prev_identities: HashMap<String, (Option<String>, Option<String>, bool)> = self
            .worktrees
            .iter()
            .map(|w| {
                (
                    w.path.clone(),
                    (w.head.clone(), w.branch.clone(), w.prunable),
                )
            })
            .collect();
        self.repo = Some(snap.repo);
        self.worktrees = snap.worktrees.clone();
        self.branches = snap.branches;
        self.refs_stamp = snap.refs_stamp;
        self.merge_target = snap.merge_target;

        let valid_identities: HashMap<&str, (&Option<String>, &Option<String>, bool)> = self
            .worktrees
            .iter()
            .map(|w| (w.path.as_str(), (&w.head, &w.branch, w.prunable)))
            .collect();
        let prev_summaries = self.summaries.len();
        if repo_changed {
            self.summaries.clear();
            self.main_checkout_status = None;
            self.details.clear();
            self.includes_cache.clear();
        } else {
            self.summaries.retain(|path, entry| {
                valid_identities
                    .get(path.as_str())
                    .is_some_and(|(head, branch, _)| {
                        **head == entry.head && **branch == entry.branch
                    })
            });
            if force_details {
                self.details.clear();
                self.includes_cache.clear();
                self.main_checkout_status = None;
            } else if list_changed {
                let current_target = &self.merge_target;
                self.details.retain(|k, _| {
                    k.target == *current_target
                        && valid_identities
                            .get(k.path.as_str())
                            .is_some_and(|(head, _, prunable)| !prunable && **head == k.head)
                });
                self.includes_cache.retain(|path, _| {
                    let Some((head, branch, prunable)) = valid_identities.get(path.as_str()) else {
                        return false;
                    };
                    if *prunable {
                        return false;
                    }
                    prev_identities
                        .get(path.as_str())
                        .is_none_or(|(ph, pb, pp)| !pp && ph == *head && pb == *branch)
                });
            }
        }
        let summaries_pruned = self.summaries.len() != prev_summaries;

        let prev_pos = self.pos;
        let rows = self.filtered_rows();
        if first_load || repo_changed {
            if let Some(idx) = rows.iter().position(
                |item| matches!(item, RowItem::Worktree(i) if self.worktrees[*i].path == active_repo),
            ) {
                self.pos = idx;
            } else {
                self.pos = self.pos.min(rows.len().saturating_sub(1));
            }
        } else if let Some(key) = prev_key
            && let Some(idx) = rows
                .iter()
                .position(|item| self.row_key(item) == Some(key.clone()))
        {
            self.pos = idx;
        } else {
            self.pos = self.pos.min(rows.len().saturating_sub(1));
        }

        let (tx, rx) = mpsc::channel();
        self.summary_rx = Some(rx);
        let worktrees = snap.worktrees;
        std::thread::spawn(move || {
            load_summaries_with_db(
                generation,
                repo_for_bg,
                worktrees,
                target_for_bg,
                |keys| {
                    let db = Db::open()?;
                    let summaries = db.review_summaries(keys)?;
                    let agent = config::resolve(&db, Role::Review, &Overrides::default()).ok();
                    Ok((summaries, agent))
                },
                tx,
            );
        });

        self.request_selected_detail();
        list_changed || summaries_pruned || self.pos != prev_pos
    }

    pub(super) fn poll(&mut self, active: bool, active_repo: &str) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.refresh_rx {
            match rx.try_recv() {
                Ok((generation, result)) => {
                    self.refresh_rx = None;
                    self.next_refresh = Some(Instant::now() + WORKTREE_REFRESH_INTERVAL);
                    if generation == self.generation
                        && let Ok(snap) = result
                    {
                        changed |= self.apply_snapshot(snap, active_repo, false);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.refresh_rx = None;
                    self.next_refresh = Some(Instant::now() + WORKTREE_REFRESH_INTERVAL);
                }
            }
        }
        if let Some(rx) = &self.summary_rx {
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok(SummaryMessage::MainCheckout { generation, status }) => {
                        if generation == self.generation
                            && self.main_checkout_status.as_ref() != Some(&status)
                        {
                            self.main_checkout_status = Some(status);
                            changed = true;
                        }
                    }
                    Ok(SummaryMessage::Row(update)) => {
                        let update = *update;
                        if update.generation == self.generation
                            && self.worktrees.iter().any(|wt| {
                                wt.path == update.path
                                    && wt.head == update.head
                                    && wt.branch == update.branch
                            })
                        {
                            let entry = SummaryEntry {
                                head: update.head,
                                branch: update.branch,
                                summary: update.summary,
                            };
                            if self.summaries.get(&update.path) != Some(&entry) {
                                self.summaries.insert(update.path, entry);
                                changed = true;
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                self.summary_rx = None;
            }
        }
        if let Some(rx) = &self.detail_rx {
            let mut disconnected = false;
            let current_target = &self.merge_target;
            loop {
                match rx.try_recv() {
                    Ok(update) => {
                        if update.detail_generation == self.detail_generation {
                            if self.detail_in_flight.as_ref() == Some(&update.key) {
                                self.detail_in_flight = None;
                            }
                            if update.key.target == *current_target
                                && self.worktrees.iter().any(|wt| {
                                    !wt.prunable
                                        && wt.path == update.key.path
                                        && wt.head == update.key.head
                                })
                            {
                                if let Some(inc) = update.includes
                                    && self.includes_cache.get(&update.key.path) != Some(&inc)
                                {
                                    self.includes_cache.insert(update.key.path.clone(), inc);
                                    changed = true;
                                }
                                if self.details.get(&update.key) != Some(&update.detail) {
                                    self.details.insert(update.key, update.detail);
                                    changed = true;
                                }
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                self.detail_rx = None;
                self.detail_worker = None;
                self.detail_in_flight = None;
            }
        }
        if active && matches!(self.panel, Panel::Worktrees) && !self.summaries.is_empty() {
            let now_inst = Instant::now();
            if self.next_age_redraw.is_some_and(|t| now_inst >= t) {
                self.next_age_redraw = Some(now_inst + RELATIVE_AGE_REDRAW_INTERVAL);
                changed = true;
            }
        }
        if active
            && matches!(self.panel, Panel::Worktrees)
            && !self.search_active
            && self.refresh_rx.is_none()
            && self.summary_rx.is_none()
            && self.next_refresh.is_none_or(|t| Instant::now() >= t)
        {
            self.request_refresh(active_repo);
        }
        changed
    }

    fn filtered_rows(&self) -> Vec<RowItem> {
        let q = self.query.trim().to_lowercase();
        let matches = |text: &str| q.is_empty() || text.to_lowercase().contains(&q);
        let mut out = Vec::new();
        for (i, wt) in self.worktrees.iter().enumerate() {
            let label = wt.branch.as_deref().unwrap_or("(detached)");
            if matches(label) || matches(&wt.path) {
                out.push(RowItem::Worktree(i));
            }
        }
        for (i, b) in self.branches.iter().enumerate() {
            if b.kind == BranchKind::Local && matches(&b.name) {
                out.push(RowItem::LocalBranch(i));
            }
        }
        let mut remote_matches = Vec::new();
        for (i, b) in self.branches.iter().enumerate() {
            if b.kind == BranchKind::Remote {
                let full = b.r#ref.as_deref().unwrap_or(&b.name);
                if matches(&b.name) || matches(full) {
                    remote_matches.push(i);
                }
            }
        }
        if q.is_empty() && !self.remotes_expanded {
            if !remote_matches.is_empty() {
                out.push(RowItem::RemoteToggle(remote_matches.len()));
            }
        } else {
            for i in remote_matches {
                out.push(RowItem::RemoteBranch(i));
            }
        }
        out
    }

    fn toggle_remotes(&mut self) {
        self.remotes_expanded = !self.remotes_expanded;
        let n = self.filtered_rows().len();
        self.pos = self.pos.min(n.saturating_sub(1));
        self.request_selected_detail();
    }

    fn selected_item(&self) -> Option<RowItem> {
        let rows = self.filtered_rows();
        rows.get(self.pos).cloned()
    }

    fn row_key(&self, item: &RowItem) -> Option<RowKey> {
        match item {
            RowItem::Worktree(i) => self
                .worktrees
                .get(*i)
                .map(|w| RowKey::Worktree(w.path.clone())),
            RowItem::LocalBranch(i) => self
                .branches
                .get(*i)
                .map(|b| RowKey::LocalBranch(b.name.clone())),
            RowItem::RemoteToggle(_) => Some(RowKey::RemoteToggle),
            RowItem::RemoteBranch(i) => self
                .branches
                .get(*i)
                .map(|b| RowKey::RemoteBranch(b.r#ref.clone().unwrap_or_else(|| b.name.clone()))),
        }
    }

    fn selected_key(&self) -> Option<RowKey> {
        let item = self.selected_item()?;
        self.row_key(&item)
    }

    fn selected_worktree(&self) -> Option<&WorktreeInfo> {
        match self.selected_item()? {
            RowItem::Worktree(i) => self.worktrees.get(i),
            _ => None,
        }
    }

    fn selected_local_branch(&self) -> Option<&BranchCandidate> {
        match self.selected_item()? {
            RowItem::LocalBranch(i) => self.branches.get(i),
            _ => None,
        }
    }

    pub(super) fn detail_key(&self, wt: &WorktreeInfo) -> DetailKey {
        DetailKey {
            path: wt.path.clone(),
            head: wt.head.clone(),
            target: self.merge_target.clone(),
        }
    }

    pub(super) fn detail_for(&self, wt: &WorktreeInfo) -> Option<&WorktreeDetail> {
        self.details.get(&self.detail_key(wt))
    }

    pub(super) fn request_selected_detail(&mut self) {
        let Some(wt) = self.selected_worktree().cloned() else {
            return;
        };
        if wt.prunable {
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let key = self.detail_key(&wt);
        if self.details.contains_key(&key) && self.includes_cache.contains_key(&wt.path) {
            return;
        }
        if self.detail_in_flight.as_ref() == Some(&key) {
            return;
        }
        self.detail_in_flight = Some(key.clone());
        let worker = self.detail_worker.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            self.detail_rx = Some(rx);
            DetailWorker::spawn(tx)
        });
        worker.enqueue(DetailRequest {
            detail_generation: self.detail_generation,
            key,
            repo,
            wt,
        });
    }

    fn move_by(&mut self, delta: isize) {
        let n = self.filtered_rows().len();
        if n == 0 {
            self.pos = 0;
            return;
        }
        self.pos = self
            .pos
            .saturating_add_signed(delta)
            .min(n.saturating_sub(1));
        self.request_selected_detail();
    }

    fn repo_name(&self) -> &str {
        self.repo.as_ref().map_or("", |r| r.repo.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(super) fn sample_wt(path: &str, branch: Option<&str>, main: bool) -> WorktreeInfo {
        WorktreeInfo {
            id: None,
            path: path.into(),
            branch: branch.map(str::to_owned),
            head: Some("a18f621".into()),
            main,
            current: false,
            locked: false,
            prunable: false,
        }
    }

    fn summary_entry(wt: &WorktreeInfo, summary: WorktreeSummary) -> SummaryEntry {
        SummaryEntry {
            head: wt.head.clone(),
            branch: wt.branch.clone(),
            summary,
        }
    }

    fn sample_detail() -> WorktreeDetail {
        WorktreeDetail {
            target_branch: Some("main".into()),
            merge_prediction: Metric::Available(summary::MergePrediction::Clean),
            target_untracked_collisions: Metric::Available(Vec::new()),
            policy_issue: Metric::Available(None),
        }
    }

    fn sample_includes(path: &str, copied: Vec<String>) -> IncludeDetails {
        IncludeDetails {
            path: path.into(),
            main: "/repo".into(),
            exists: true,
            matched: copied.len(),
            copied,
            hook: worktree::hook::HookStatus {
                state: worktree::hook::HookState::On,
                note: None,
                needs_update: false,
            },
        }
    }

    #[test]
    fn filtered_rows_matches_worktrees_and_branches_case_insensitively() {
        let mut mgr = WorktreeManager {
            worktrees: vec![
                sample_wt("/repo", Some("main"), true),
                sample_wt("/wt/auth", Some("feat/auth"), false),
            ],
            branches: vec![
                BranchCandidate {
                    name: "feat/settings".into(),
                    kind: BranchKind::Local,
                    r#ref: None,
                },
                BranchCandidate {
                    name: "fix/sidebar".into(),
                    kind: BranchKind::Remote,
                    r#ref: Some("origin/fix/sidebar".into()),
                },
            ],
            ..WorktreeManager::default()
        };
        assert_eq!(
            mgr.filtered_rows(),
            vec![
                RowItem::Worktree(0),
                RowItem::Worktree(1),
                RowItem::LocalBranch(0),
                RowItem::RemoteToggle(1),
            ]
        );
        mgr.toggle_remotes();
        assert!(mgr.remotes_expanded);
        assert_eq!(
            mgr.filtered_rows(),
            vec![
                RowItem::Worktree(0),
                RowItem::Worktree(1),
                RowItem::LocalBranch(0),
                RowItem::RemoteBranch(1),
            ]
        );
        mgr.toggle_remotes();
        assert!(!mgr.remotes_expanded);

        mgr.query = "FEAT".into();
        assert_eq!(
            mgr.filtered_rows(),
            vec![RowItem::Worktree(1), RowItem::LocalBranch(0)]
        );
        mgr.query = "origin/".into();
        assert_eq!(mgr.filtered_rows(), vec![RowItem::RemoteBranch(1)]);

        mgr.worktrees
            .push(sample_wt("/wt/detached-dir", None, false));
        mgr.query = "detached".into();
        assert_eq!(mgr.filtered_rows(), vec![RowItem::Worktree(2)]);
        mgr.query = "/wt/auth".into();
        assert_eq!(mgr.filtered_rows(), vec![RowItem::Worktree(1)]);
    }

    #[test]
    fn poll_ignores_stale_generation_mismatched_head_and_clears_disconnected_receivers() {
        let (sum_tx, sum_rx) = mpsc::channel();
        let (det_tx, det_rx) = mpsc::channel();
        let wt_new = sample_wt("/wt/new", Some("feat/new"), false);
        let det_key = DetailKey {
            path: "/wt/new".into(),
            head: wt_new.head.clone(),
            target: None,
        };
        let mut mgr = WorktreeManager {
            generation: 2,
            detail_generation: 2,
            worktrees: vec![wt_new.clone()],
            summary_rx: Some(sum_rx),
            detail_rx: Some(det_rx),
            detail_in_flight: Some(det_key.clone()),
            ..WorktreeManager::default()
        };

        sum_tx
            .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                generation: 1,
                path: "/wt/new".into(),
                head: wt_new.head.clone(),
                branch: wt_new.branch.clone(),
                summary: WorktreeSummary::default(),
            })))
            .unwrap();
        det_tx
            .send(DetailUpdate {
                detail_generation: 1,
                key: det_key.clone(),
                detail: sample_detail(),
                includes: None,
            })
            .unwrap();
        assert!(!mgr.poll(false, ""));
        assert!(mgr.summaries.is_empty());
        assert!(mgr.details.is_empty());

        sum_tx
            .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                generation: 2,
                path: "/wt/new".into(),
                head: Some("deadbeef".into()),
                branch: wt_new.branch.clone(),
                summary: WorktreeSummary::default(),
            })))
            .unwrap();
        det_tx
            .send(DetailUpdate {
                detail_generation: 2,
                key: DetailKey {
                    path: "/wt/new".into(),
                    head: Some("obsolete".into()),
                    target: None,
                },
                detail: sample_detail(),
                includes: Some(sample_includes("/wt/new", vec!["env".into()])),
            })
            .unwrap();
        assert!(!mgr.poll(false, ""));
        assert!(mgr.summaries.is_empty());
        assert!(mgr.details.is_empty());
        assert!(mgr.includes_cache.is_empty());

        sum_tx
            .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                generation: 2,
                path: "/wt/new".into(),
                head: wt_new.head.clone(),
                branch: wt_new.branch.clone(),
                summary: WorktreeSummary::default(),
            })))
            .unwrap();
        det_tx
            .send(DetailUpdate {
                detail_generation: 2,
                key: det_key.clone(),
                detail: sample_detail(),
                includes: None,
            })
            .unwrap();
        assert!(mgr.poll(false, ""));
        assert!(mgr.summary_for(&wt_new).is_some());
        assert!(mgr.details.contains_key(&det_key));
        assert!(mgr.detail_in_flight.is_none());

        sum_tx
            .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                generation: 2,
                path: "/wt/new".into(),
                head: wt_new.head.clone(),
                branch: wt_new.branch,
                summary: WorktreeSummary::default(),
            })))
            .unwrap();
        assert!(!mgr.poll(false, ""));

        drop(sum_tx);
        drop(det_tx);
        assert!(!mgr.poll(false, ""));
        assert!(mgr.summary_rx.is_none());
        assert!(mgr.detail_rx.is_none());
    }

    #[test]
    fn late_summary_in_twenty_worktrees_lands_only_on_original_row_and_discards_after_switch() {
        let mut worktrees = vec![sample_wt("/repo", Some("main"), true)];
        for i in 1..20 {
            let mut wt = sample_wt(
                &format!("/wt/w{i:02}"),
                Some(&format!("feat/w{i:02}")),
                false,
            );
            wt.head = Some(format!("{i:040x}"));
            worktrees.push(wt);
        }
        let (sum_tx, sum_rx) = mpsc::channel();
        let mut mgr = WorktreeManager {
            generation: 5,
            repo: Some(RepoContext {
                repo: "repo".into(),
                main: "/repo".into(),
                current: "/repo".into(),
                git_dir: "/repo/.git".into(),
                is_main: true,
            }),
            worktrees: worktrees.clone(),
            summary_rx: Some(sum_rx),
            ..WorktreeManager::default()
        };

        for (idx, wt) in worktrees.iter().enumerate() {
            if idx == 5 {
                continue;
            }
            sum_tx
                .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                    generation: 5,
                    path: wt.path.clone(),
                    head: wt.head.clone(),
                    branch: wt.branch.clone(),
                    summary: WorktreeSummary::default(),
                })))
                .unwrap();
        }
        assert!(mgr.poll(false, "/repo"));
        assert_eq!(mgr.summaries.len(), 19);
        assert!(mgr.summary_for(&worktrees[5]).is_none());

        mgr.move_by(14);
        assert_eq!(mgr.pos, 14);
        assert_eq!(
            mgr.selected_worktree().map(|w| w.path.as_str()),
            Some("/wt/w14")
        );

        let slow_summary = WorktreeSummary {
            changes: Metric::Available(summary::GitChanges {
                modified: 3,
                additions: 42,
                removals: 12,
                ..summary::GitChanges::default()
            }),
            ..WorktreeSummary::default()
        };
        sum_tx
            .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                generation: 5,
                path: "/wt/w05".into(),
                head: worktrees[5].head.clone(),
                branch: worktrees[5].branch.clone(),
                summary: slow_summary.clone(),
            })))
            .unwrap();
        assert!(mgr.poll(false, "/repo"));
        assert_eq!(mgr.summary_for(&worktrees[5]), Some(&slow_summary));
        assert_eq!(
            mgr.summary_for(&worktrees[14]),
            Some(&WorktreeSummary::default())
        );
        assert_eq!(mgr.pos, 14);

        let (late_tx, late_rx) = mpsc::channel();
        mgr.open_async("/other-repo");
        assert!(mgr.summaries.is_empty());
        assert!(mgr.worktrees.is_empty());
        mgr.summary_rx = Some(late_rx);
        late_tx
            .send(SummaryMessage::Row(Box::new(SummaryUpdate {
                generation: 5,
                path: "/wt/w05".into(),
                head: worktrees[5].head.clone(),
                branch: worktrees[5].branch.clone(),
                summary: slow_summary,
            })))
            .unwrap();
        assert!(!mgr.poll(false, "/other-repo"));
        assert!(mgr.summaries.is_empty());
    }

    #[test]
    fn summary_worker_pool_deterministically_bounds_concurrency_and_streams_fast_rows() {
        let mut worktrees = Vec::new();
        for i in 0..(SUMMARY_WORKERS + 3) {
            worktrees.push(sample_wt(
                &format!("/wt/w{i:02}"),
                Some(&format!("feat/w{i:02}")),
                i == 0,
            ));
        }

        // Part 1: Deterministic saturation check — hold the first SUMMARY_WORKERS slots open
        // and verify no (SUMMARY_WORKERS + 1)-th job can enter until released.
        let (tx, rx) = mpsc::channel();
        let entered = Arc::new((Mutex::new(0usize), Condvar::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let release = Arc::new((Mutex::new(false), Condvar::new()));

        let entered_c = Arc::clone(&entered);
        let active_c = Arc::clone(&active);
        let max_c = Arc::clone(&max_active);
        let release_c = Arc::clone(&release);
        let wts_sat = worktrees.clone();

        let handle = std::thread::spawn(move || {
            run_summary_pool(1, wts_sat, &tx, |_| {
                let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                max_c.fetch_max(cur, Ordering::SeqCst);
                {
                    let (elock, ecvar) = &*entered_c;
                    let mut n = elock.lock().unwrap();
                    *n += 1;
                    ecvar.notify_all();
                }
                {
                    let (rlock, rcvar) = &*release_c;
                    let mut go = rlock.lock().unwrap();
                    while !*go {
                        go = rcvar.wait(go).unwrap();
                    }
                }
                active_c.fetch_sub(1, Ordering::SeqCst);
                WorktreeSummary::default()
            });
        });

        // Wait until all SUMMARY_WORKERS threads are inside the closure simultaneously.
        {
            let (elock, ecvar) = &*entered;
            let mut n = elock.lock().unwrap();
            while *n < SUMMARY_WORKERS {
                n = ecvar.wait(n).unwrap();
            }
        }
        // Give any rogue extra worker a brief chance to enter, then capture counts and release.
        std::thread::sleep(Duration::from_millis(15));
        let entered_while_held = *entered.0.lock().unwrap();
        let peak_while_held = max_active.load(Ordering::SeqCst);
        {
            let (rlock, rcvar) = &*release;
            *rlock.lock().unwrap() = true;
            rcvar.notify_all();
        }
        handle.join().unwrap();

        assert_eq!(entered_while_held, SUMMARY_WORKERS);
        assert_eq!(peak_while_held, SUMMARY_WORKERS);
        assert_eq!(max_active.load(Ordering::SeqCst), SUMMARY_WORKERS);
        let all_paths: HashSet<String> = rx
            .into_iter()
            .filter_map(|m| match m {
                SummaryMessage::Row(up) => Some(up.path),
                SummaryMessage::MainCheckout { .. } => None,
            })
            .collect();
        assert_eq!(all_paths.len(), SUMMARY_WORKERS + 3);

        // Part 2: Fast rows stream immediately while a single slow row blocks.
        let (tx2, rx2) = mpsc::channel();
        let slow_entered = Arc::new((Mutex::new(false), Condvar::new()));
        let slow_release = Arc::new((Mutex::new(false), Condvar::new()));
        let se_c = Arc::clone(&slow_entered);
        let sr_c = Arc::clone(&slow_release);
        let handle2 = std::thread::spawn(move || {
            run_summary_pool(2, worktrees, &tx2, |wt| {
                if wt.path == "/wt/w03" {
                    let (elock, ecvar) = &*se_c;
                    *elock.lock().unwrap() = true;
                    ecvar.notify_one();
                    let (rlock, rcvar) = &*sr_c;
                    let mut go = rlock.lock().unwrap();
                    while !*go {
                        go = rcvar.wait(go).unwrap();
                    }
                }
                WorktreeSummary::default()
            });
        });

        {
            let (elock, ecvar) = &*slow_entered;
            let mut go = elock.lock().unwrap();
            while !*go {
                go = ecvar.wait(go).unwrap();
            }
        }
        let mut fast = HashSet::new();
        while fast.len() < SUMMARY_WORKERS + 2 {
            let SummaryMessage::Row(up) = rx2.recv_timeout(Duration::from_secs(3)).unwrap() else {
                continue;
            };
            assert_ne!(up.path, "/wt/w03");
            fast.insert(up.path);
        }
        {
            let (rlock, rcvar) = &*slow_release;
            *rlock.lock().unwrap() = true;
            rcvar.notify_one();
        }
        let SummaryMessage::Row(last) = rx2.recv_timeout(Duration::from_secs(3)).unwrap() else {
            panic!("expected slow row");
        };
        assert_eq!(last.path, "/wt/w03");
        handle2.join().unwrap();
    }

    #[test]
    fn db_failure_marks_review_unavailable_while_git_metrics_still_populate() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        worktree::test_helpers::init_git_repo(&repo_dir);

        let ctx = worktree::resolve_repo(&repo_dir).unwrap();
        let wts = worktree::list::list_worktrees(&ctx).unwrap();
        let target = summary::resolve_merge_target_ref(Path::new(&ctx.main));
        let (tx, rx) = mpsc::channel();

        load_summaries_with_db(
            7,
            ctx,
            wts,
            target,
            |_| Err(anyhow::anyhow!("review state unavailable")),
            tx,
        );

        let mut saw_main = false;
        let mut row_update = None;
        for msg in rx {
            match msg {
                SummaryMessage::MainCheckout { generation, status } => {
                    assert_eq!(generation, 7);
                    assert_eq!(status, MainCheckoutStatus::Clean);
                    saw_main = true;
                }
                SummaryMessage::Row(up) => {
                    row_update = Some(*up);
                }
            }
        }
        assert!(saw_main);
        let up = row_update.expect("row summary");
        assert_eq!(
            up.summary.changes,
            Metric::Available(summary::GitChanges::default())
        );
        assert!(up.summary.activity.available().is_some());
        assert_eq!(
            up.summary.review.unavailable_reason(),
            Some("review state unavailable")
        );
    }

    #[test]
    fn load_snapshot_invalidates_branch_cache_when_new_unchecked_branch_is_created() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        worktree::test_helpers::init_git_repo(&repo_dir);
        let repo_str = repo_dir
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let first = load_snapshot(&repo_str, None).unwrap();
        assert!(first.branches.is_empty());
        let stamp = first.refs_stamp.expect("loose refs stamp");
        let cached_branches: Vec<Option<String>> =
            first.worktrees.iter().map(|w| w.branch.clone()).collect();

        // Create a new unchecked local branch outside bb.
        let status = std::process::Command::new("git")
            .current_dir(&repo_dir)
            .args(["branch", "feat/external"])
            .status()
            .unwrap();
        assert!(status.success());

        let second =
            load_snapshot(&repo_str, Some((stamp, cached_branches, first.branches))).unwrap();
        assert!(
            second
                .branches
                .iter()
                .any(|b| b.name == "feat/external" && b.kind == BranchKind::Local),
            "{:?}",
            second.branches
        );
    }

    #[test]
    fn apply_snapshot_invalidates_summary_and_pruned_includes_when_checkout_changes() {
        let repo = RepoContext {
            repo: "repo".into(),
            main: "/repo".into(),
            current: "/repo".into(),
            git_dir: "/repo/.git".into(),
            is_main: true,
        };
        let wt_main = sample_wt("/repo", Some("main"), true);
        let wt_feat_old = sample_wt("/wt/feat", Some("feat/a"), false);
        let mut mgr = WorktreeManager {
            repo: Some(repo.clone()),
            worktrees: vec![wt_main.clone(), wt_feat_old.clone()],
            ..WorktreeManager::default()
        };
        mgr.summaries.insert(
            "/repo".into(),
            summary_entry(&wt_main, WorktreeSummary::default()),
        );
        mgr.summaries.insert(
            "/wt/feat".into(),
            summary_entry(&wt_feat_old, WorktreeSummary::default()),
        );
        mgr.includes_cache.insert(
            "/wt/feat".into(),
            sample_includes("/wt/feat", vec![".env".into()]),
        );

        // New commit advances wt_feat's HEAD -> invalidates both summary and cached includes.
        let mut wt_feat_new = wt_feat_old.clone();
        wt_feat_new.head = Some("9999999".into());
        mgr.apply_snapshot(
            WorktreeSnapshot {
                repo: repo.clone(),
                worktrees: vec![wt_main.clone(), wt_feat_new.clone()],
                branches: Vec::new(),
                refs_stamp: None,
                merge_target: None,
            },
            "/repo",
            false,
        );
        assert!(mgr.summary_for(&wt_main).is_some());
        assert!(mgr.summary_for(&wt_feat_new).is_none());
        assert!(!mgr.includes_cache.contains_key("/wt/feat"));

        // Worktree becoming prunable also evicts cached includes.
        mgr.includes_cache.insert(
            "/wt/feat".into(),
            sample_includes("/wt/feat", vec![".env".into()]),
        );
        let mut wt_prunable = wt_feat_new;
        wt_prunable.prunable = true;
        mgr.apply_snapshot(
            WorktreeSnapshot {
                repo,
                worktrees: vec![wt_main, wt_prunable],
                branches: Vec::new(),
                refs_stamp: None,
                merge_target: None,
            },
            "/repo",
            false,
        );
        assert!(!mgr.includes_cache.contains_key("/wt/feat"));
    }

    #[test]
    fn late_detail_response_rejects_old_detail_generation_and_target_changes() {
        let target_v1 = BaseRef {
            label: "main".into(),
            oid: "1111111".into(),
        };
        let target_v2 = BaseRef {
            label: "trunk".into(),
            oid: "2222222".into(),
        };
        let wt_main = sample_wt("/repo", Some("main"), true);
        let mut wt_a = sample_wt("/wt/a", Some("feat/a"), false);
        wt_a.head = Some("aaaaaaa".into());
        let mut wt_b = sample_wt("/wt/b", Some("feat/b"), false);
        wt_b.head = Some("bbbbbbb".into());

        let (det_tx, det_rx) = mpsc::channel();
        let key_a = DetailKey {
            path: "/wt/a".into(),
            head: wt_a.head.clone(),
            target: Some(target_v1.clone()),
        };
        let mut mgr = WorktreeManager {
            generation: 3,
            detail_generation: 3,
            merge_target: Some(target_v1.clone()),
            worktrees: vec![wt_main, wt_a.clone(), wt_b.clone()],
            pos: 2,
            detail_rx: Some(det_rx),
            detail_in_flight: Some(key_a.clone()),
            ..WorktreeManager::default()
        };

        let detail_a = WorktreeDetail {
            merge_prediction: Metric::Available(summary::MergePrediction::Conflicts(vec![
                "a.rs".into(),
            ])),
            ..sample_detail()
        };
        det_tx
            .send(DetailUpdate {
                detail_generation: 3,
                key: key_a.clone(),
                detail: detail_a.clone(),
                includes: Some(sample_includes("/wt/a", vec![".env".into()])),
            })
            .unwrap();
        assert!(mgr.poll(false, "/repo"));
        assert_eq!(mgr.detail_for(&wt_a), Some(&detail_a));
        assert_eq!(mgr.detail_for(&wt_b), None);

        // After copying includes and invalidating detail requests, an older-generation update
        // with the exact same Git heads MUST NOT restore the old copied-file count.
        let (post_tx, post_rx) = mpsc::channel();
        mgr.invalidate_detail_requests();
        let refreshed = sample_includes("/wt/a", vec![".env".into(), ".env.local".into()]);
        mgr.includes_cache.insert("/wt/a".into(), refreshed.clone());
        mgr.detail_rx = Some(post_rx);
        post_tx
            .send(DetailUpdate {
                detail_generation: 3, // stale detail_generation (manager is now at 4)
                key: key_a,
                detail: detail_a.clone(),
                includes: Some(sample_includes("/wt/a", vec![".env".into()])),
            })
            .unwrap();
        assert!(!mgr.poll(false, "/repo"));
        assert_eq!(mgr.includes_cache.get("/wt/a"), Some(&refreshed));

        // If the resolved merge target changes (e.g. origin/HEAD changed) without changing
        // either checkout's HEAD, a late detail for the old target is discarded.
        mgr.merge_target = Some(target_v2);
        let stale_target_b = DetailKey {
            path: "/wt/b".into(),
            head: wt_b.head.clone(),
            target: Some(target_v1),
        };
        post_tx
            .send(DetailUpdate {
                detail_generation: mgr.detail_generation,
                key: stale_target_b.clone(),
                detail: detail_a,
                includes: None,
            })
            .unwrap();
        assert!(!mgr.poll(false, "/repo"));
        assert!(!mgr.details.contains_key(&stale_target_b));
        assert_eq!(mgr.detail_for(&wt_b), None);
    }

    #[test]
    fn poll_triggers_relative_age_redraw_once_when_deadline_expires_and_advances_deadline() {
        let wt = sample_wt("/repo", Some("main"), true);
        let expired = Instant::now() - Duration::from_secs(1);
        let mut mgr = WorktreeManager {
            worktrees: vec![wt.clone()],
            next_refresh: Some(Instant::now() + Duration::from_secs(60)),
            next_age_redraw: Some(expired),
            ..WorktreeManager::default()
        };
        mgr.summaries.insert(
            "/repo".into(),
            summary_entry(&wt, WorktreeSummary::default()),
        );

        assert!(mgr.poll(true, "/repo"));
        assert!(mgr.refresh_rx.is_none());
        assert!(mgr.next_age_redraw.is_some_and(|t| t > Instant::now()));
        // Immediate second poll does not redraw again.
        assert!(!mgr.poll(true, "/repo"));
    }

    #[test]
    fn periodic_auto_refresh_does_not_abort_in_flight_slow_summary() {
        let (_sum_tx, sum_rx) = mpsc::channel();
        let mut mgr = WorktreeManager {
            generation: 1,
            summary_rx: Some(sum_rx),
            next_refresh: Some(Instant::now() - Duration::from_secs(10)),
            ..WorktreeManager::default()
        };
        assert!(!mgr.poll(true, "/repo"));
        assert!(mgr.refresh_rx.is_none());
        assert!(mgr.is_loading());
    }

    #[test]
    fn background_refresh_preserves_selection_and_prunes_removed_summaries() {
        let (ref_tx, ref_rx) = mpsc::channel();
        let wt_main = sample_wt("/repo", Some("main"), true);
        let wt_gone = sample_wt("/wt/gone", Some("gone"), false);
        let wt_keep = sample_wt("/wt/keep", Some("keep"), false);
        let mut mgr = WorktreeManager {
            generation: 1,
            worktrees: vec![wt_main.clone(), wt_gone.clone(), wt_keep.clone()],
            pos: 2,
            refresh_rx: Some(ref_rx),
            ..WorktreeManager::default()
        };
        mgr.summaries.insert(
            "/wt/gone".into(),
            summary_entry(&wt_gone, WorktreeSummary::default()),
        );
        mgr.summaries.insert(
            "/wt/keep".into(),
            summary_entry(&wt_keep, WorktreeSummary::default()),
        );

        let snap = WorktreeSnapshot {
            repo: RepoContext {
                repo: "repo".into(),
                main: "/repo".into(),
                current: "/repo".into(),
                git_dir: "/repo/.git".into(),
                is_main: true,
            },
            worktrees: vec![wt_main, wt_keep.clone()],
            branches: Vec::new(),
            refs_stamp: None,
            merge_target: None,
        };
        ref_tx.send((1, Ok(snap))).unwrap();
        assert!(mgr.poll(false, "/repo"));
        assert_eq!(mgr.pos, 1);
        assert_eq!(
            mgr.selected_worktree().map(|w| w.path.as_str()),
            Some("/wt/keep")
        );
        assert!(!mgr.summaries.contains_key("/wt/gone"));
        assert!(mgr.summary_for(&wt_keep).is_some());
    }

    #[test]
    fn foreground_refresh_keeps_visual_index_when_selected_branch_or_worktree_is_removed() {
        let repo = RepoContext {
            repo: "repo".into(),
            main: "/repo".into(),
            current: "/repo".into(),
            git_dir: "/repo/.git".into(),
            is_main: true,
        };
        let local = |name: &str| BranchCandidate {
            name: name.into(),
            kind: BranchKind::Local,
            r#ref: None,
        };
        let mut mgr = WorktreeManager {
            repo: Some(repo.clone()),
            worktrees: vec![
                sample_wt("/repo", Some("main"), true),
                sample_wt("/wt/one", Some("wt-1"), false),
                sample_wt("/wt/two", Some("wt-2"), false),
            ],
            branches: vec![local("br-a"), local("br-b"), local("br-c")],
            pos: 3,
            ..WorktreeManager::default()
        };

        mgr.apply_snapshot(
            WorktreeSnapshot {
                repo: repo.clone(),
                worktrees: mgr.worktrees.clone(),
                branches: vec![local("br-b"), local("br-c")],
                refs_stamp: None,
                merge_target: None,
            },
            "/repo",
            true,
        );
        assert_eq!(mgr.pos, 3);
        assert_eq!(
            mgr.selected_local_branch().map(|b| b.name.as_str()),
            Some("br-b")
        );

        mgr.apply_snapshot(
            WorktreeSnapshot {
                repo: repo.clone(),
                worktrees: mgr.worktrees.clone(),
                branches: vec![local("br-c")],
                refs_stamp: None,
                merge_target: None,
            },
            "/repo",
            true,
        );
        assert_eq!(mgr.pos, 3);
        assert_eq!(
            mgr.selected_local_branch().map(|b| b.name.as_str()),
            Some("br-c")
        );

        mgr.apply_snapshot(
            WorktreeSnapshot {
                repo: repo.clone(),
                worktrees: mgr.worktrees.clone(),
                branches: Vec::new(),
                refs_stamp: None,
                merge_target: None,
            },
            "/repo",
            true,
        );
        assert_eq!(mgr.pos, 2);
        assert_eq!(
            mgr.selected_worktree().map(|w| w.path.as_str()),
            Some("/wt/two")
        );

        mgr.pos = 1;
        mgr.apply_snapshot(
            WorktreeSnapshot {
                repo,
                worktrees: vec![
                    sample_wt("/repo", Some("main"), true),
                    sample_wt("/wt/two", Some("wt-2"), false),
                ],
                branches: Vec::new(),
                refs_stamp: None,
                merge_target: None,
            },
            "/repo",
            true,
        );
        assert_eq!(mgr.pos, 1);
        assert_eq!(
            mgr.selected_worktree().map(|w| w.path.as_str()),
            Some("/wt/two")
        );
    }
}
