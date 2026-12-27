use crate::domain::{Agent, Context, Target, now};
use crate::jobs::JobLease;
use crate::{adr, git, reviewers::Reviewer};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TIMEOUT: u64 = 540_000;
const CACHE_WINDOW: u64 = 50 * 60 * 1000;

pub(super) struct Job {
    pub(super) reviewer: Reviewer,
    pub(super) lease: JobLease,
    pub(super) previous: Value,
    pub(super) config: String,
    pub(super) exclude: Vec<String>,
    pub(super) since: Option<String>,
    pub(super) delta: String,
    pub(super) resume: Option<String>,
}

impl Job {
    pub(super) fn name(&self) -> &str {
        &self.reviewer.name
    }

    pub(super) fn check(&self, ctx: &Context) -> Result<()> {
        ensure!(
            ctx.store.any_review_active(&[&self.lease])?,
            "Cancelled or timed out"
        );
        Ok(())
    }
}

pub(super) fn signature_for_adr(
    agent: &Agent,
    reviewer: &Reviewer,
    adr_fingerprint: &str,
) -> String {
    let inputs = if adr_fingerprint.is_empty() {
        json!([
            agent.runner,
            agent.model,
            agent.effort,
            reviewer.prompt,
            reviewer.sections,
            reviewer.ignore_paths
        ])
    } else {
        json!([
            agent.runner,
            agent.model,
            agent.effort,
            reviewer.prompt,
            reviewer.sections,
            reviewer.ignore_paths,
            adr_fingerprint
        ])
    };
    crate::hex::encode(&Sha256::digest(inputs.to_string()))
}

pub(super) fn signature_with_cache(
    ctx: &Context,
    reviewer: &Reviewer,
    diff_paths: &[String],
    adr_cache: &adr::AdrCache,
) -> String {
    let adr_fp = if reviewer.ignore_paths.is_empty() {
        adr_cache.fingerprint(diff_paths)
    } else {
        let exclude = crate::glob::GlobSet::compile(&reviewer.ignore_paths);
        let filtered: Vec<String> = diff_paths
            .iter()
            .filter(|p| !exclude.is_match(p))
            .cloned()
            .collect();
        adr_cache.fingerprint(&filtered)
    };
    signature_for_adr(&ctx.agent, reviewer, &adr_fp)
}

pub(crate) fn is_reviewer_eligible(reviewer_name: &str, has_adr_dir: bool) -> bool {
    reviewer_name != "reviewer-adr" || has_adr_dir
}

pub(super) fn should_skip_reviewer(ctx: &Context, reviewer_name: &str, exclude: &[String]) -> bool {
    if git::paths(&ctx.diff, exclude).is_empty() {
        return true;
    }
    !is_reviewer_eligible(reviewer_name, adr::has_adr_dir(&ctx.target.repo))
}

pub(super) fn reserve(
    ctx: &Context,
    reviewers: Vec<Reviewer>,
    force: bool,
    batch: &str,
    started_at: u64,
) -> Result<Vec<Job>> {
    let diff_paths = git::paths(&ctx.diff, &[]);
    let adr_cache = adr::AdrCache::load(&ctx.target.repo);
    let candidates: Vec<_> = reviewers
        .iter()
        .map(|reviewer| {
            (
                reviewer.name.clone(),
                signature_with_cache(ctx, reviewer, &diff_paths, &adr_cache),
            )
        })
        .collect();
    let reserved = ctx.store.reserve_reviews(
        &candidates,
        &ctx.hash,
        force,
        batch,
        TIMEOUT,
        crate::store::RunInfo {
            started_at,
            agent: ctx.agent.clone(),
        },
    )?;
    Ok(reserved
        .into_iter()
        .map(|(index, lease, previous)| {
            let reviewer = reviewers[index].clone();
            let config = candidates[index].1.clone();
            let exclude = reviewer.ignore_paths.clone();
            Job {
                reviewer,
                lease,
                previous,
                config,
                exclude,
                since: None,
                delta: String::new(),
                resume: None,
            }
        })
        .collect())
}

pub(super) fn prepare(ctx: &Context, job: &mut Job) {
    prepare_for(&ctx.target, &ctx.hash, job, git::diff);
}

pub(super) fn prepare_for(
    target: &Target,
    hash: &str,
    job: &mut Job,
    diff_fn: impl Fn(&str, &str, Option<&str>) -> Result<String>,
) {
    let Some(tree) = job.previous["tree"]
        .as_str()
        .filter(|tree| !tree.is_empty())
    else {
        return;
    };
    if job.previous["base"] == target.base
        && job.previous["config"] == job.config
        && job.previous["hash"] != hash
        && let Ok(delta) = diff_fn(&target.repo, tree, target.tree.as_deref())
    {
        job.delta = delta;
        job.since = Some(tree.to_owned());
        if now().saturating_sub(job.previous["reviewedAt"].as_u64().unwrap_or_default())
            < CACHE_WINDOW
        {
            job.resume = job.previous["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_reviewer() -> Reviewer {
        Reviewer {
            name: "bugs".into(),
            display_name: "Bugs".into(),
            description: "Find bugs".into(),
            ignore_paths: vec!["*.md".into()],
            prompt: "Check for bugs".into(),
            sections: Some(vec!["Problem".into()]),
            sections_error: None,
        }
    }

    fn sample_job(previous: Value) -> Job {
        Job {
            reviewer: sample_reviewer(),
            lease: JobLease {
                job_id: crate::jobs::JobId::from_raw("job-1").unwrap(),
                lease_token: crate::jobs::LeaseToken::from_raw("lease-1").unwrap(),
                lease_expires_at: u64::MAX,
            },
            previous,
            config: "cfg-1".into(),
            exclude: vec!["*.md".into()],
            since: None,
            delta: String::new(),
            resume: None,
        }
    }

    fn signature_for(agent: &Agent, reviewer: &Reviewer) -> String {
        signature_for_adr(agent, reviewer, "")
    }

    fn current_for(
        agent: &Agent,
        expected_hash: &str,
        reviewer: &Reviewer,
        hash: &str,
        config: &str,
    ) -> bool {
        hash == expected_hash && config == signature_for(agent, reviewer)
    }

    #[test]
    fn signature_and_current_track_config_inputs_and_ignore_display_metadata() {
        let agent = Agent {
            runner: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
        };
        let base_rev = sample_reviewer();
        let sig = signature_for(&agent, &base_rev);

        let mut cosmetic = base_rev.clone();
        cosmetic.display_name = "Different".into();
        cosmetic.description = "Other desc".into();
        assert_eq!(signature_for(&agent, &cosmetic), sig);

        let mut changed_agent = agent.clone();
        changed_agent.runner = "codex".into();
        assert_ne!(signature_for(&changed_agent, &base_rev), sig);

        let mut changed_model = agent.clone();
        changed_model.model = "sonnet".into();
        assert_ne!(signature_for(&changed_model, &base_rev), sig);

        let mut changed_effort = agent.clone();
        changed_effort.effort = "low".into();
        assert_ne!(signature_for(&changed_effort, &base_rev), sig);

        let mut changed_prompt = base_rev.clone();
        changed_prompt.prompt = "Other prompt".into();
        assert_ne!(signature_for(&agent, &changed_prompt), sig);

        let mut changed_sections = base_rev.clone();
        changed_sections.sections = Some(vec!["Impact".into()]);
        assert_ne!(signature_for(&agent, &changed_sections), sig);

        let mut changed_ignore = base_rev.clone();
        changed_ignore.ignore_paths = vec![];
        assert_ne!(signature_for(&agent, &changed_ignore), sig);

        assert!(current_for(&agent, "h1", &base_rev, "h1", &sig));
        assert!(!current_for(&agent, "h1", &base_rev, "h2", &sig));
        assert!(!current_for(&agent, "h1", &base_rev, "h1", "other"));

        assert_eq!(signature_for_adr(&agent, &base_rev, ""), sig);
        assert_ne!(signature_for_adr(&agent, &base_rev, "adr-hash-1"), sig);
    }

    #[test]
    fn prepare_checks_base_config_hash_cache_window_and_session_id() {
        let target = Target {
            repo: "/repo".into(),
            branch: "main".into(),
            mode: crate::domain::Mode::Branch,
            base: "base-1".into(),
            tree: Some("tree-2".into()),
        };
        let fresh_ts = now();

        let mut job = sample_job(json!({
            "tree": "tree-1",
            "base": "base-1",
            "config": "cfg-1",
            "hash": "old-hash",
            "reviewedAt": fresh_ts,
            "sessionId": "sess-1"
        }));
        prepare_for(&target, "new-hash", &mut job, |_, _, _| Ok("delta".into()));
        assert_eq!(job.since.as_deref(), Some("tree-1"));
        assert_eq!(job.delta, "delta");
        assert_eq!(job.resume.as_deref(), Some("sess-1"));

        let mut expired = sample_job(json!({
            "tree": "tree-1",
            "base": "base-1",
            "config": "cfg-1",
            "hash": "old-hash",
            "reviewedAt": fresh_ts.saturating_sub(CACHE_WINDOW + 1000),
            "sessionId": "sess-1"
        }));
        prepare_for(&target, "new-hash", &mut expired, |_, _, _| {
            Ok("delta".into())
        });
        assert_eq!(expired.since.as_deref(), Some("tree-1"));
        assert_eq!(expired.resume, None);

        let mut empty_sess = sample_job(json!({
            "tree": "tree-1",
            "base": "base-1",
            "config": "cfg-1",
            "hash": "old-hash",
            "reviewedAt": fresh_ts,
            "sessionId": ""
        }));
        prepare_for(&target, "new-hash", &mut empty_sess, |_, _, _| {
            Ok("delta".into())
        });
        assert_eq!(empty_sess.since.as_deref(), Some("tree-1"));
        assert_eq!(empty_sess.resume, None);

        for prev in [
            json!({"tree": "tree-1", "base": "other", "config": "cfg-1", "hash": "old-hash"}),
            json!({"tree": "tree-1", "base": "base-1", "config": "other", "hash": "old-hash"}),
            json!({"tree": "tree-1", "base": "base-1", "config": "cfg-1", "hash": "new-hash"}),
        ] {
            let mut mismatch = sample_job(prev);
            prepare_for(&target, "new-hash", &mut mismatch, |_, _, _| {
                Ok("delta".into())
            });
            assert_eq!(mismatch.since, None);
            assert_eq!(mismatch.resume, None);
        }
    }
}
