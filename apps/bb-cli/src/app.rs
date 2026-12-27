mod adr;
mod worktree;

use crate::{
    cli::*,
    config,
    domain::{Agent, Filter, Mode, Overrides, Role},
    findings, fix, git, review, reviewers, status,
    store::Db,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("Failed to initialize async runtime")
        .block_on(future)
}

pub fn dispatch(args: &Cli) -> Result<(Value, bool)> {
    let cmd = &args.command;
    let ok = |v| Ok((v, true));
    if let Command::Worktree(w) = cmd {
        return worktree::dispatch(w, args.json);
    }
    if let Command::Adr(a) = cmd {
        return adr::dispatch(a, args.mode.map(Into::into));
    }
    if let Command::Config(c) = cmd {
        let db = Db::open()?;
        return ok(match c {
            Config::Get {
                role,
                resolved,
                options,
            } => config::get(&db, role.map(Into::into), *resolved, *options)?,
            Config::Set { role, profile } => config::set(&db, (*role).into(), &profile.into())?,
        });
    }
    if matches!(
        cmd,
        Command::Fix(Fix::Run {
            headless: false,
            ..
        })
    ) {
        ensure!(!args.json, "--json requires --headless for bb fix run");
    }
    let repo = git::repo()?;
    if let Command::Init = cmd {
        let id = crate::store::initialize_worktree(&repo)?;
        return ok(json!({"path":std::path::Path::new(&repo).join(".bb"),"id":id}));
    }
    if let Command::Ui { follow_worktree } = cmd {
        ensure!(
            !args.json && args.mode.is_none() && args.scope.is_none() && args.ui_launch.is_none(),
            "bb ui takes no options"
        );
        block_on(crate::ui::run(repo, follow_worktree.clone()))?;
        return ok(Value::Null);
    }
    let (branch, head) = git::branch_and_head(&repo)?;
    if let Command::Status { files } = cmd {
        let db = Db::open()?;
        let agent = config::resolve(&db, Role::Review, &Overrides::default())?;
        let reviewers = reviewers::list(&repo, &agent.runner)?;
        return ok(status::worktree_at(
            &db,
            status::WorktreeRef {
                repo: &repo,
                branch: &branch,
                head,
            },
            args.mode.map(Into::into),
            agent,
            &reviewers,
            *files,
        )?);
    }
    let target = match args.mode.map(Into::into) {
        Some(mode) => git::target_at_head(&repo, &branch, mode, head.as_deref()),
        None => git::target_at_head(&repo, &branch, Mode::Branch, head.as_deref())
            .or_else(|_| git::target_at_head(&repo, &branch, Mode::Uncommitted, head.as_deref())),
    };
    if let Command::Diff {
        base,
        since,
        tree,
        exclude,
        paths,
    } = cmd
    {
        let t = if base.is_some() || since.is_some() {
            target.ok()
        } else {
            Some(target?)
        };
        let output = git::render_diff(
            &repo,
            t.as_ref(),
            base.as_deref(),
            since.as_deref(),
            tree.as_deref(),
            exclude,
            paths,
        )?;
        if !output.is_empty() {
            println!("{output}");
        }
        return ok(Value::Null);
    }
    let target = target?;
    let scope = target.scope();
    ensure!(
        args.scope.as_ref().is_none_or(|s| s == &scope),
        "Branch changed"
    );
    let db = Db::open()?;
    let store = db.scoped(&target);
    match cmd {
        Command::Review(Review::Usage) => {
            return ok(json!(store.usage(false)?));
        }
        Command::Review(Review::Cancel { reviewers, all }) => {
            return ok(json!({"cancelled":store.cancel_reviewers(reviewers, *all)?}));
        }
        Command::Findings(Findings::Update {
            ids,
            mark,
            note,
            if_clear,
        }) => {
            return ok(findings::update(
                &store,
                ids,
                mark.map(Into::into),
                note.as_deref(),
                *if_clear,
            )?);
        }
        Command::Findings(Findings::Delete { ids }) => {
            return ok(findings::delete(&store, ids)?);
        }
        Command::Fix(Fix::Finish { id, sent, .. }) => return ok(fix::finish(&store, id, *sent)?),
        Command::Fix(Fix::Claim(choice)) => {
            return ok(fix::claim(
                &status::context_summary(&db, target, Agent::default())?,
                &choice.into(),
            )?);
        }
        Command::Fix(Fix::Run {
            choose,
            headless,
            profile,
            timeout,
        }) => {
            let agent = config::resolve(&db, Role::Fix, &profile.into())?;
            return block_on(fix::run(
                &status::context_summary(&db, target, agent)?,
                &choose.into(),
                *headless,
                timeout.unwrap_or(1800),
                args.ui_launch.as_deref(),
            ));
        }
        _ => {}
    }
    let profile = match cmd {
        Command::Review(Review::Run { profile, .. }) => profile.into(),
        _ => Overrides::default(),
    };
    let agent = config::resolve(&db, Role::Review, &profile)?;
    let needs_files = !matches!(cmd, Command::Review(Review::Reviewers));
    let is_review_run = matches!(cmd, Command::Review(Review::Run { .. }));
    if matches!(cmd, Command::Findings(Findings::List(_))) {
        let Command::Findings(Findings::List(filter)) = cmd else {
            unreachable!();
        };
        // Overlap git diff, reviewers loading, ADR cache, review records, and untracked checks.
        let need_untracked = target.mode.includes_working_tree();
        let (ctx_res, agents_res, adr_cache, untracked_files_res, records_res) =
            std::thread::scope(|s| {
                let h_ctx = s.spawn(|| status::context(&db, target.clone(), agent.clone(), false));
                let h_agents = s.spawn(|| reviewers::list(&repo, &agent.runner));
                let h_adr = s.spawn(|| crate::adr::AdrCache::load(&repo));
                let h_untracked = need_untracked.then(|| s.spawn(|| git::untracked_files(&repo)));
                let recs = store.comparison_records(false);
                (
                    h_ctx.join().unwrap(),
                    h_agents.join().unwrap(),
                    h_adr.join().unwrap(),
                    h_untracked.map_or_else(|| Ok(Vec::new()), |h| h.join().unwrap()),
                    recs,
                )
            });
        let ctx = ctx_res?;
        let agents = agents_res?;
        let untracked_files = untracked_files_res?;
        let records = records_res?;
        let paths: Vec<String> = records
            .findings
            .iter()
            .filter_map(|item| item.file.clone())
            .collect();
        let unavailable = git::untracked(&ctx.target.repo, &paths)?;
        let data = status::snapshot_with_cache(
            &ctx,
            &agents,
            status::SnapshotInputs {
                filter: &filter.into(),
                errors: &[],
                files: true,
                ui: false,
                records,
                unavailable: &unavailable,
                untracked_files: &untracked_files,
                adr_cache: &adr_cache,
            },
        )?;
        return Ok((data, true));
    }
    let agents = reviewers::list(&repo, &agent.runner)?;
    let ctx = if needs_files {
        status::context(&db, target, agent, is_review_run)?
    } else {
        status::context_summary(&db, target, agent)?
    };
    let (filter, errors) = match cmd {
        Command::Review(Review::Run {
            reviewers,
            force,
            filter,
            ..
        }) => {
            ensure!(
                reviewers
                    .iter()
                    .all(|n| agents.iter().any(|a| a.name == *n)),
                "Unknown reviewer"
            );
            ensure!(
                !agents.is_empty(),
                "No reviewers installed. Add a Markdown file with `ai-review: reviewer` frontmatter to a project directory (.claude/agents/, .codex/agents/, .agents/agents/) or a user directory (~/.claude/agents/, ~/.codex/agents/, ~/.gemini/config/agents/)."
            );
            let selected = agents
                .iter()
                .filter(|a| reviewers.is_empty() || reviewers.contains(&a.name))
                .cloned()
                .collect();
            if let Some(token) = &args.ui_launch {
                crate::store::launches::start_review(&db, token, &scope)?;
            }
            (
                filter.into(),
                block_on(review::run(&ctx, selected, *force))?,
            )
        }
        Command::Findings(Findings::List(f)) => (f.into(), vec![]),
        _ => (Filter::default(), vec![]),
    };
    let mut data = status::snapshot(&ctx, &agents, &filter, &errors, needs_files, false)?;
    if matches!(cmd, Command::Review(Review::Reviewers)) {
        return ok(data["reviewers"].take());
    }
    Ok((data, errors.is_empty()))
}
