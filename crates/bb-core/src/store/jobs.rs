use super::{Db, Store, result, truncate_message};
use crate::domain::now;
use crate::jobs::{
    CancelResult, JobEvent, JobId, JobKind, JobLease, JobRecord, JobSpec, JobState, JobTimestamps,
    LeaseStatus, LeaseToken, LogRef, ProgressEventKind,
};
use anyhow::{Result, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::Value;

const JOB_SELECT_COLUMNS: &str =
    "id, kind, scope_key, target_key, comparison_id, state, owns_slot, phase,
    lease_token, queued_at, started_at, updated_at, finished_at, lease_expires_at,
    cancel_requested_at, cancel_confirmed_at, error, log_path, log_label";

// Shared background job storage primitives for reviews, checks, fixes and agent runners
// (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn decode_job(row: &Row<'_>) -> rusqlite::Result<JobRecord> {
    let kind_str: String = row.get(1)?;
    let state_str: String = row.get(5)?;
    let kind = JobKind::parse(&kind_str).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            1,
            rusqlite::types::Type::Text,
            format!("Invalid job kind: {kind_str}").into(),
        )
    })?;
    let state = JobState::parse(&state_str).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            format!("Invalid job state: {state_str}").into(),
        )
    })?;
    let log_path: Option<String> = row.get(17)?;
    let log_label: Option<String> = row.get(18)?;
    let log = log_path.map(|path| LogRef {
        path,
        label: log_label,
    });
    Ok(JobRecord {
        id: JobId::from_raw(row.get::<_, String>(0)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into())
        })?,
        kind,
        scope_key: row.get(2)?,
        target_key: row.get(3)?,
        comparison_id: row.get(4)?,
        state,
        owns_slot: row.get::<_, i64>(6)? != 0,
        phase: row.get(7)?,
        lease_token: LeaseToken::from_raw(row.get::<_, String>(8)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, e.into())
        })?,
        timestamps: JobTimestamps {
            queued_at: super::get_unsigned(row, 9)?,
            started_at: super::get_optional_unsigned(row, 10)?,
            updated_at: super::get_unsigned(row, 11)?,
            finished_at: super::get_optional_unsigned(row, 12)?,
            lease_expires_at: super::get_unsigned(row, 13)?,
            cancel_requested_at: super::get_optional_unsigned(row, 14)?,
            cancel_confirmed_at: super::get_optional_unsigned(row, 15)?,
        },
        error: row.get(16)?,
        log,
    })
}

// Shared event decoder for background job progress history (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn decode_event(row: &Row<'_>) -> rusqlite::Result<JobEvent> {
    let kind_str: String = row.get(2)?;
    let kind = ProgressEventKind::parse(&kind_str).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("Invalid job event kind: {kind_str}").into(),
        )
    })?;
    Ok(JobEvent {
        seq: row.get(0)?,
        job_id: JobId::from_raw(row.get::<_, String>(1)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, e.into())
        })?,
        kind,
        timestamp: super::get_unsigned(row, 3)?,
        phase: row.get(4)?,
        message: row.get(5)?,
    })
}

pub(super) fn insert_event_on(
    conn: &Connection,
    job_id: &str,
    kind: ProgressEventKind,
    timestamp: u64,
    phase: Option<&str>,
    message: Option<&str>,
) -> Result<()> {
    let truncated = message.map(truncate_message);
    conn.prepare_cached(
        "INSERT INTO background_job_events(job_id, kind, timestamp, phase, message)
         VALUES(?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        job_id,
        kind.as_str(),
        i64::try_from(timestamp)?,
        phase,
        truncated.as_deref()
    ])?;
    Ok(())
}

pub(super) fn expire_jobs_on(
    conn: &Connection,
    kind: Option<JobKind>,
    scope_key: Option<&str>,
    target_key: Option<&str>,
    time: u64,
) -> Result<Vec<JobId>> {
    let kind_str = kind.map(JobKind::as_str);
    let mut stmt = conn.prepare_cached(
        "UPDATE background_jobs
         SET state = 'timed-out', owns_slot = 0, finished_at = ?1, updated_at = ?1
         WHERE state IN ('queued', 'running')
           AND lease_expires_at < ?1
           AND (?2 IS NULL OR kind = ?2)
           AND (?3 IS NULL OR scope_key = ?3)
           AND (?4 IS NULL OR target_key = ?4)
         RETURNING id",
    )?;
    let expired: Vec<String> = stmt
        .query_map(
            params![i64::try_from(time)?, kind_str, scope_key, target_key],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(expired.len());
    for id in expired {
        insert_event_on(conn, &id, ProgressEventKind::TimedOut, time, None, None)?;
        out.push(JobId::from_raw(id)?);
    }
    Ok(out)
}

pub(super) fn has_expired_open_jobs_on(conn: &Connection, time: u64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM background_jobs
                WHERE state IN ('queued', 'running')
                  AND lease_expires_at < ?1
            )",
        )?
        .query_row([i64::try_from(time)?], |r| r.get(0))?)
}

pub(super) fn enqueue_job_on(
    conn: &Connection,
    spec: &JobSpec,
    time: u64,
) -> Result<Option<JobLease>> {
    expire_jobs_on(
        conn,
        Some(spec.kind),
        Some(&spec.scope_key),
        Some(&spec.target_key),
        time,
    )?;
    enqueue_job_without_expire_on(conn, spec, time)
}

fn enqueue_job_without_expire_on(
    conn: &Connection,
    spec: &JobSpec,
    time: u64,
) -> Result<Option<JobLease>> {
    let active: bool = conn
        .prepare_cached(
            "SELECT EXISTS(
            SELECT 1 FROM background_jobs
            WHERE kind = ?1 AND scope_key = ?2 AND target_key = ?3
              AND owns_slot = 1
              AND state IN ('queued', 'running')
              AND cancel_requested_at IS NULL
              AND lease_expires_at >= ?4
        )",
        )?
        .query_row(
            params![
                spec.kind.as_str(),
                &spec.scope_key,
                &spec.target_key,
                i64::try_from(time)?
            ],
            |row| row.get(0),
        )?;
    if active {
        return Ok(None);
    }
    let job_id = JobId::new();
    let lease_token = LeaseToken::new();
    let lease_expires_at = time.saturating_add(spec.lease_ttl_ms);
    let (log_path, log_label) = match &spec.log {
        Some(log) => (Some(log.path.as_str()), log.label.as_deref()),
        None => (None, None),
    };
    conn.prepare_cached(
        "INSERT INTO background_jobs(
            id, kind, scope_key, target_key, comparison_id, state, owns_slot, phase,
            lease_token, queued_at, started_at, updated_at, finished_at, lease_expires_at,
            cancel_requested_at, cancel_confirmed_at, error, log_path, log_label
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'queued', 1, ?6, ?7, ?8, NULL, ?8, NULL, ?9, NULL, NULL, NULL, ?10, ?11)",
    )?
    .execute(params![
        job_id.as_str(),
        spec.kind.as_str(),
        &spec.scope_key,
        &spec.target_key,
        spec.comparison_id,
        &spec.initial_phase,
        lease_token.as_str(),
        i64::try_from(time)?,
        i64::try_from(lease_expires_at)?,
        log_path,
        log_label,
    ])?;
    insert_event_on(
        conn,
        job_id.as_str(),
        ProgressEventKind::Queued,
        time,
        Some(&spec.initial_phase),
        None,
    )?;
    Ok(Some(JobLease {
        job_id,
        lease_token,
        lease_expires_at,
    }))
}

pub(super) fn start_job_on(
    conn: &Connection,
    lease: &JobLease,
    phase: &str,
    comparison_filter: Option<i64>,
    time: u64,
) -> Result<bool> {
    let previous_state: Option<String> = conn
        .prepare_cached(
            "SELECT state FROM background_jobs
             WHERE id = ?1 AND lease_token = ?2
               AND (?3 IS NULL OR comparison_id = ?3)
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?4",
        )?
        .query_row(
            params![
                lease.job_id.as_str(),
                lease.lease_token.as_str(),
                comparison_filter,
                i64::try_from(time)?
            ],
            |r| r.get(0),
        )
        .optional()?;
    let Some(previous_state) = previous_state else {
        return Ok(false);
    };
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET state = 'running',
                 started_at = coalesce(started_at, ?1),
                 updated_at = ?1,
                 phase = ?2
             WHERE id = ?3 AND lease_token = ?4
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?1",
        )?
        .execute(params![
            i64::try_from(time)?,
            phase,
            lease.job_id.as_str(),
            lease.lease_token.as_str()
        ])?;
    if updated == 0 {
        return Ok(false);
    }
    let event_kind = if previous_state == "queued" {
        ProgressEventKind::Started
    } else {
        ProgressEventKind::Phase
    };
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        event_kind,
        time,
        Some(phase),
        None,
    )?;
    Ok(true)
}

pub(super) fn record_progress_on(
    conn: &Connection,
    lease: &JobLease,
    phase: Option<&str>,
    message: Option<&str>,
    time: u64,
) -> Result<bool> {
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET phase = coalesce(?1, phase),
                 updated_at = ?2
             WHERE id = ?3 AND lease_token = ?4
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?2",
        )?
        .execute(params![
            phase,
            i64::try_from(time)?,
            lease.job_id.as_str(),
            lease.lease_token.as_str()
        ])?;
    if updated == 0 {
        return Ok(false);
    }
    let event_kind = if message.is_none() && phase.is_some() {
        ProgressEventKind::Phase
    } else {
        ProgressEventKind::Progress
    };
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        event_kind,
        time,
        phase,
        message,
    )?;
    Ok(true)
}

// Shared log attachment helper reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
pub(super) fn attach_log_on(
    conn: &Connection,
    lease: &JobLease,
    log: &LogRef,
    time: u64,
) -> Result<bool> {
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET log_path = ?1, log_label = ?2, updated_at = ?3
             WHERE id = ?4 AND lease_token = ?5
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?3",
        )?
        .execute(params![
            &log.path,
            log.label.as_deref(),
            i64::try_from(time)?,
            lease.job_id.as_str(),
            lease.lease_token.as_str(),
        ])?;
    Ok(updated == 1)
}

// Shared lease renewal helper reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
pub(super) fn renew_lease_on(
    conn: &Connection,
    lease: &JobLease,
    lease_ttl_ms: u64,
    time: u64,
) -> Result<Option<JobLease>> {
    let new_expires = time.saturating_add(lease_ttl_ms);
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET lease_expires_at = ?1, updated_at = ?2
             WHERE id = ?3 AND lease_token = ?4
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?2",
        )?
        .execute(params![
            i64::try_from(new_expires)?,
            i64::try_from(time)?,
            lease.job_id.as_str(),
            lease.lease_token.as_str(),
        ])?;
    if updated == 0 {
        return Ok(None);
    }
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        ProgressEventKind::LeaseRenewed,
        time,
        None,
        None,
    )?;
    Ok(Some(JobLease {
        job_id: lease.job_id.clone(),
        lease_token: lease.lease_token.clone(),
        lease_expires_at: new_expires,
    }))
}

pub(super) fn check_lease_on(
    conn: &Connection,
    lease: &JobLease,
    comparison_filter: Option<i64>,
    time: u64,
) -> Result<LeaseStatus> {
    type RowData = (String, i64, String, u64, Option<u64>, Option<i64>);
    let row: Option<RowData> = conn
        .prepare_cached(
            "SELECT state, owns_slot, lease_token, lease_expires_at, cancel_requested_at, comparison_id
             FROM background_jobs WHERE id = ?1",
        )?
        .query_row([lease.job_id.as_str()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                super::get_unsigned(r, 3)?,
                super::get_optional_unsigned(r, 4)?,
                r.get(5)?,
            ))
        })
        .optional()?;
    let Some((state_str, owns_slot, token, expires_at, cancel_requested_at, cid)) = row else {
        return Ok(LeaseStatus::Lost(None));
    };
    let state = JobState::parse(&state_str);
    if token != lease.lease_token.as_str()
        || comparison_filter.is_some_and(|expected| cid != Some(expected))
    {
        return Ok(LeaseStatus::Lost(state));
    }
    let Some(state) = state else {
        return Ok(LeaseStatus::Lost(None));
    };
    if state.is_terminal() {
        return Ok(LeaseStatus::Lost(Some(state)));
    }
    if cancel_requested_at.is_some() {
        return Ok(LeaseStatus::CancelRequested);
    }
    if expires_at < time {
        return Ok(LeaseStatus::TimedOut);
    }
    if owns_slot != 0 {
        Ok(LeaseStatus::Active)
    } else {
        Ok(LeaseStatus::Lost(Some(state)))
    }
}

pub(super) fn request_cancel_job_on(
    conn: &Connection,
    job_id: &str,
    kind_filter: Option<JobKind>,
    comparison_filter: Option<i64>,
    time: u64,
) -> Result<Option<CancelResult>> {
    let kind_str = kind_filter.map(JobKind::as_str);
    let target_key: Option<String> = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET cancel_requested_at = ?1, owns_slot = 0, updated_at = ?1
             WHERE id = ?2
               AND (?3 IS NULL OR kind = ?3)
               AND (?4 IS NULL OR comparison_id = ?4)
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?1
             RETURNING target_key",
        )?
        .query_row(
            params![i64::try_from(time)?, job_id, kind_str, comparison_filter],
            |row| row.get(0),
        )
        .optional()?;
    let Some(target_key) = target_key else {
        return Ok(None);
    };
    insert_event_on(
        conn,
        job_id,
        ProgressEventKind::CancelRequested,
        time,
        None,
        None,
    )?;
    Ok(Some(CancelResult {
        job_id: JobId::from_raw(job_id)?,
        target_key,
        requested_at: time,
    }))
}

pub(super) fn request_cancel_slot_on(
    conn: &Connection,
    kind: JobKind,
    scope_key: &str,
    target_key: Option<&str>,
    time: u64,
) -> Result<Vec<CancelResult>> {
    let mut stmt = conn.prepare_cached(
        "UPDATE background_jobs
         SET cancel_requested_at = ?1, owns_slot = 0, updated_at = ?1
         WHERE kind = ?2
           AND scope_key = ?3
           AND (?4 IS NULL OR target_key = ?4)
           AND owns_slot = 1
           AND state IN ('queued', 'running')
           AND cancel_requested_at IS NULL
           AND lease_expires_at >= ?1
         RETURNING id, target_key",
    )?;
    let cancelled: Vec<(String, String)> = stmt
        .query_map(
            params![i64::try_from(time)?, kind.as_str(), scope_key, target_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let mut results = Vec::with_capacity(cancelled.len());
    for (id, target) in cancelled {
        insert_event_on(
            conn,
            &id,
            ProgressEventKind::CancelRequested,
            time,
            None,
            None,
        )?;
        results.push(CancelResult {
            job_id: JobId::from_raw(id)?,
            target_key: target,
            requested_at: time,
        });
    }
    Ok(results)
}

pub(super) fn confirm_cancelled_on(conn: &Connection, lease: &JobLease, time: u64) -> Result<bool> {
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET state = 'cancelled',
                 owns_slot = 0,
                 cancel_confirmed_at = ?1,
                 finished_at = ?1,
                 updated_at = ?1
             WHERE id = ?2 AND lease_token = ?3
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NOT NULL",
        )?
        .execute(params![
            i64::try_from(time)?,
            lease.job_id.as_str(),
            lease.lease_token.as_str()
        ])?;
    if updated == 0 {
        return Ok(false);
    }
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        ProgressEventKind::CancelConfirmed,
        time,
        None,
        None,
    )?;
    Ok(true)
}

pub(super) fn complete_succeeded_on(
    conn: &Connection,
    lease: &JobLease,
    expected_review: Option<(i64, &str)>,
    time: u64,
) -> Result<bool> {
    let (cid, reviewer) = match expected_review {
        Some((cid, reviewer)) => (Some(cid), Some(reviewer)),
        None => (None, None),
    };
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET state = 'succeeded',
                 owns_slot = 0,
                 started_at = coalesce(started_at, ?1),
                 finished_at = ?1,
                 updated_at = ?1
             WHERE id = ?2 AND lease_token = ?3
               AND (?4 IS NULL OR (kind = 'review' AND comparison_id = ?4 AND target_key = ?5))
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?1",
        )?
        .execute(params![
            i64::try_from(time)?,
            lease.job_id.as_str(),
            lease.lease_token.as_str(),
            cid,
            reviewer
        ])?;
    if updated == 0 {
        return Ok(false);
    }
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        ProgressEventKind::Succeeded,
        time,
        None,
        None,
    )?;
    Ok(true)
}

pub(super) fn complete_failed_on(
    conn: &Connection,
    lease: &JobLease,
    message: &str,
    time: u64,
) -> Result<bool> {
    let truncated = truncate_message(message);
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET state = 'failed',
                 owns_slot = 0,
                 started_at = coalesce(started_at, ?1),
                 finished_at = ?1,
                 updated_at = ?1,
                 error = ?2
             WHERE id = ?3 AND lease_token = ?4
               AND owns_slot = 1
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at >= ?1",
        )?
        .execute(params![
            i64::try_from(time)?,
            &truncated,
            lease.job_id.as_str(),
            lease.lease_token.as_str()
        ])?;
    if updated == 0 {
        return Ok(false);
    }
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        ProgressEventKind::Failed,
        time,
        None,
        Some(&truncated),
    )?;
    Ok(true)
}

pub(super) fn complete_timed_out_on(
    conn: &Connection,
    lease: &JobLease,
    time: u64,
) -> Result<bool> {
    let updated = conn
        .prepare_cached(
            "UPDATE background_jobs
             SET state = 'timed-out',
                 owns_slot = 0,
                 finished_at = ?1,
                 updated_at = ?1
             WHERE id = ?2 AND lease_token = ?3
               AND state IN ('queued', 'running')
               AND cancel_requested_at IS NULL
               AND lease_expires_at < ?1",
        )?
        .execute(params![
            i64::try_from(time)?,
            lease.job_id.as_str(),
            lease.lease_token.as_str()
        ])?;
    if updated == 0 {
        return Ok(false);
    }
    insert_event_on(
        conn,
        lease.job_id.as_str(),
        ProgressEventKind::TimedOut,
        time,
        None,
        None,
    )?;
    Ok(true)
}

pub(super) fn finalize_error_on(
    conn: &Connection,
    lease: &JobLease,
    comparison_filter: Option<i64>,
    message: &str,
    time: u64,
) -> Result<Option<(JobState, String)>> {
    let target_key: Option<String> = conn
        .prepare_cached(
            "SELECT target_key FROM background_jobs
             WHERE id = ?1 AND lease_token = ?2
               AND (?3 IS NULL OR comparison_id = ?3)
               AND state IN ('queued', 'running')",
        )?
        .query_row(
            params![
                lease.job_id.as_str(),
                lease.lease_token.as_str(),
                comparison_filter
            ],
            |r| r.get(0),
        )
        .optional()?;
    let Some(target_key) = target_key else {
        return Ok(None);
    };
    if confirm_cancelled_on(conn, lease, time)? {
        return Ok(Some((JobState::Cancelled, target_key)));
    }
    if complete_timed_out_on(conn, lease, time)? {
        return Ok(Some((JobState::TimedOut, target_key)));
    }
    if complete_failed_on(conn, lease, message, time)? {
        return Ok(Some((JobState::Failed, target_key)));
    }
    Ok(None)
}

pub(super) fn active_review_jobs_on(
    conn: &Connection,
    cid: i64,
    time: u64,
) -> Result<Vec<(String, String, String)>> {
    let mut query = conn.prepare_cached(
        "SELECT target_key, phase, id
         FROM background_jobs
         WHERE comparison_id = ?1
           AND kind = 'review'
           AND owns_slot = 1
           AND state IN ('queued', 'running')
           AND cancel_requested_at IS NULL
           AND lease_expires_at >= ?2",
    )?;
    let rows = query.query_map(params![cid, i64::try_from(time)?], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Shared inspection queries reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn read_job_on(conn: &Connection, id: &JobId) -> Result<Option<JobRecord>> {
    let sql = format!("SELECT {JOB_SELECT_COLUMNS} FROM background_jobs WHERE id = ?1");
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([id.as_str()], decode_job)
        .optional()?)
}

// Shared slot query reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn active_job_for_slot_on(
    conn: &Connection,
    kind: JobKind,
    scope_key: &str,
    target_key: &str,
    time: u64,
) -> Result<Option<JobRecord>> {
    let sql = format!(
        "SELECT {JOB_SELECT_COLUMNS} FROM background_jobs
         WHERE kind = ?1 AND scope_key = ?2 AND target_key = ?3
           AND owns_slot = 1
           AND state IN ('queued', 'running')
           AND cancel_requested_at IS NULL
           AND lease_expires_at >= ?4"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(
            params![kind.as_str(), scope_key, target_key, i64::try_from(time)?],
            decode_job,
        )
        .optional()?)
}

// Shared active-jobs query reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn list_active_jobs_on(
    conn: &Connection,
    kind: JobKind,
    scope_key: &str,
    time: u64,
) -> Result<Vec<JobRecord>> {
    let sql = format!(
        "SELECT {JOB_SELECT_COLUMNS} FROM background_jobs
         WHERE kind = ?1 AND scope_key = ?2
           AND owns_slot = 1
           AND state IN ('queued', 'running')
           AND cancel_requested_at IS NULL
           AND lease_expires_at >= ?3
         ORDER BY queued_at ASC, id ASC"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(
        params![kind.as_str(), scope_key, i64::try_from(time)?],
        decode_job,
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Shared history query reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn list_jobs_on(
    conn: &Connection,
    kind: JobKind,
    scope_key: &str,
    target_key: Option<&str>,
) -> Result<Vec<JobRecord>> {
    let sql = format!(
        "SELECT {JOB_SELECT_COLUMNS} FROM background_jobs
         WHERE kind = ?1 AND scope_key = ?2
           AND (?3 IS NULL OR target_key = ?3)
         ORDER BY queued_at DESC, rowid DESC"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![kind.as_str(), scope_key, target_key], decode_job)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Shared event-log query reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
fn read_events_on(conn: &Connection, id: &JobId) -> Result<Vec<JobEvent>> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, job_id, kind, timestamp, phase, message
         FROM background_job_events
         WHERE job_id = ?1
         ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map([id.as_str()], decode_event)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Shared lifecycle API on Db for reviews, checks, fixes and agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
impl Db {
    fn write_tx<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    fn read_tx<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn enqueue_job(&self, spec: &JobSpec) -> Result<Option<JobLease>> {
        self.write_tx(|conn| enqueue_job_on(conn, spec, now()))
    }

    pub fn start_job(&self, lease: &JobLease, phase: &str) -> Result<bool> {
        self.write_tx(|conn| start_job_on(conn, lease, phase, None, now()))
    }

    pub fn record_job_progress(
        &self,
        lease: &JobLease,
        phase: Option<&str>,
        message: Option<&str>,
    ) -> Result<bool> {
        self.write_tx(|conn| record_progress_on(conn, lease, phase, message, now()))
    }

    pub fn attach_job_log(&self, lease: &JobLease, log: &LogRef) -> Result<bool> {
        self.write_tx(|conn| attach_log_on(conn, lease, log, now()))
    }

    pub fn renew_job_lease(&self, lease: &JobLease, lease_ttl_ms: u64) -> Result<Option<JobLease>> {
        self.write_tx(|conn| renew_lease_on(conn, lease, lease_ttl_ms, now()))
    }

    pub fn check_job_lease(&self, lease: &JobLease) -> Result<LeaseStatus> {
        self.read_tx(|conn| check_lease_on(conn, lease, None, now()))
    }

    pub fn request_cancel_job(&self, id: &JobId) -> Result<Option<CancelResult>> {
        self.write_tx(|conn| request_cancel_job_on(conn, id.as_str(), None, None, now()))
    }

    pub fn confirm_job_cancelled(&self, lease: &JobLease) -> Result<bool> {
        self.write_tx(|conn| confirm_cancelled_on(conn, lease, now()))
    }

    pub fn complete_job_succeeded(&self, lease: &JobLease) -> Result<bool> {
        self.write_tx(|conn| complete_succeeded_on(conn, lease, None, now()))
    }

    pub fn complete_job_succeeded_with<T>(
        &self,
        lease: &JobLease,
        on_commit: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.write_tx(|conn| {
            ensure!(
                complete_succeeded_on(conn, lease, None, now())?,
                "Cancelled or timed out"
            );
            on_commit(conn)
        })
    }

    pub fn complete_job_failed(&self, lease: &JobLease, message: &str) -> Result<bool> {
        self.write_tx(|conn| complete_failed_on(conn, lease, message, now()))
    }

    pub fn expire_stale_jobs(
        &self,
        kind: Option<JobKind>,
        scope_key: Option<&str>,
    ) -> Result<Vec<JobId>> {
        self.write_tx(|conn| expire_jobs_on(conn, kind, scope_key, None, now()))
    }

    pub fn get_job(&self, id: &JobId) -> Result<Option<JobRecord>> {
        self.read_tx(|conn| read_job_on(conn, id))
    }

    pub fn active_job_for_slot(
        &self,
        kind: JobKind,
        scope_key: &str,
        target_key: &str,
    ) -> Result<Option<JobRecord>> {
        self.read_tx(|conn| active_job_for_slot_on(conn, kind, scope_key, target_key, now()))
    }

    pub fn list_active_jobs(&self, kind: JobKind, scope_key: &str) -> Result<Vec<JobRecord>> {
        self.read_tx(|conn| list_active_jobs_on(conn, kind, scope_key, now()))
    }

    pub fn list_jobs(
        &self,
        kind: JobKind,
        scope_key: &str,
        target_key: Option<&str>,
    ) -> Result<Vec<JobRecord>> {
        self.read_tx(|conn| list_jobs_on(conn, kind, scope_key, target_key))
    }

    pub fn job_events(&self, id: &JobId) -> Result<Vec<JobEvent>> {
        self.read_tx(|conn| read_events_on(conn, id))
    }
}

#[cfg(test)]
impl Db {
    fn enqueue_job_at(&self, spec: &JobSpec, time: u64) -> Result<Option<JobLease>> {
        self.write_tx(|conn| enqueue_job_on(conn, spec, time))
    }

    fn start_job_at(&self, lease: &JobLease, phase: &str, time: u64) -> Result<bool> {
        self.write_tx(|conn| start_job_on(conn, lease, phase, None, time))
    }

    fn record_job_progress_at(
        &self,
        lease: &JobLease,
        phase: Option<&str>,
        message: Option<&str>,
        time: u64,
    ) -> Result<bool> {
        self.write_tx(|conn| record_progress_on(conn, lease, phase, message, time))
    }

    fn attach_job_log_at(&self, lease: &JobLease, log: &LogRef, time: u64) -> Result<bool> {
        self.write_tx(|conn| attach_log_on(conn, lease, log, time))
    }

    fn renew_job_lease_at(
        &self,
        lease: &JobLease,
        lease_ttl_ms: u64,
        time: u64,
    ) -> Result<Option<JobLease>> {
        self.write_tx(|conn| renew_lease_on(conn, lease, lease_ttl_ms, time))
    }

    fn check_job_lease_at(&self, lease: &JobLease, time: u64) -> Result<LeaseStatus> {
        self.read_tx(|conn| check_lease_on(conn, lease, None, time))
    }

    fn request_cancel_job_at(&self, id: &JobId, time: u64) -> Result<Option<CancelResult>> {
        self.write_tx(|conn| request_cancel_job_on(conn, id.as_str(), None, None, time))
    }

    fn confirm_job_cancelled_at(&self, lease: &JobLease, time: u64) -> Result<bool> {
        self.write_tx(|conn| confirm_cancelled_on(conn, lease, time))
    }

    fn complete_job_succeeded_at(&self, lease: &JobLease, time: u64) -> Result<bool> {
        self.write_tx(|conn| complete_succeeded_on(conn, lease, None, time))
    }

    fn complete_job_succeeded_with_at<T>(
        &self,
        lease: &JobLease,
        time: u64,
        on_commit: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.write_tx(|conn| {
            ensure!(
                complete_succeeded_on(conn, lease, None, time)?,
                "Cancelled or timed out"
            );
            on_commit(conn)
        })
    }

    fn complete_job_failed_at(&self, lease: &JobLease, message: &str, time: u64) -> Result<bool> {
        self.write_tx(|conn| complete_failed_on(conn, lease, message, time))
    }

    fn active_job_for_slot_at(
        &self,
        kind: JobKind,
        scope_key: &str,
        target_key: &str,
        time: u64,
    ) -> Result<Option<JobRecord>> {
        self.read_tx(|conn| active_job_for_slot_on(conn, kind, scope_key, target_key, time))
    }
}

impl Store {
    pub fn reserve_reviews(
        &self,
        candidates: &[(String, String)],
        hash: &str,
        force: bool,
        batch: &str,
        lease_ttl_ms: u64,
    ) -> Result<Vec<(usize, JobLease, Value)>> {
        let scope = self.target.scope();
        self.write(|conn, cid| {
            let time = now();
            expire_jobs_on(conn, Some(JobKind::Review), Some(&scope), None, time)?;
            let mut current = conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM reviews WHERE comparison_id=?1 AND reviewer=?2
                 AND hash=?3 AND config_hash=?4)",
            )?;
            let mut jobs = Vec::new();
            for (index, (name, config)) in candidates.iter().enumerate() {
                if !force
                    && current.query_row(params![cid, name, hash, config], |row| {
                        row.get::<_, bool>(0)
                    })?
                {
                    continue;
                }
                let spec = JobSpec::review(&scope, cid, name, lease_ttl_ms);
                let Some(lease) = enqueue_job_without_expire_on(conn, &spec, time)? else {
                    continue;
                };
                let previous = result(conn, cid, name)?;
                conn.execute(
                    "DELETE FROM review_failures WHERE comparison_id=? AND reviewer=?",
                    params![cid, name],
                )?;
                jobs.push((index, lease, previous));
            }
            if !jobs.is_empty() {
                conn.execute(
                    "UPDATE comparisons SET latest_batch=?1 WHERE id=?2",
                    params![batch, cid],
                )?;
            }
            Ok(jobs)
        })
    }

    pub fn check_review_lease(&self, lease: &JobLease) -> Result<LeaseStatus> {
        self.read(|conn, cid| {
            if cid == 0 {
                return Ok(LeaseStatus::Lost(None));
            }
            check_lease_on(conn, lease, Some(cid), now())
        })
    }

    pub fn any_review_active(&self, leases: &[&JobLease]) -> Result<bool> {
        self.read(|conn, cid| {
            if cid == 0 {
                return Ok(false);
            }
            let time = now();
            for lease in leases {
                if check_lease_on(conn, lease, Some(cid), time)? == LeaseStatus::Active {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    pub fn review_phase(&self, leases: &[&JobLease], phase: &str) -> Result<bool> {
        self.write(|conn, cid| {
            let time = now();
            let mut updated = false;
            for lease in leases {
                updated |= start_job_on(conn, lease, phase, Some(cid), time)?;
            }
            Ok(updated)
        })
    }

    pub fn record_review_progress(
        &self,
        lease: &JobLease,
        phase: Option<&str>,
        message: Option<&str>,
    ) -> Result<bool> {
        self.write(|conn, _cid| record_progress_on(conn, lease, phase, message, now()))
    }

    pub fn fail_review(&self, lease: &JobLease, message: &str) -> Result<Option<JobState>> {
        self.write(|conn, cid| {
            let time = now();
            let outcome = finalize_error_on(conn, lease, Some(cid), message, time)?;
            if let Some((JobState::Failed, reviewer)) = &outcome {
                conn.execute(
                    "INSERT OR REPLACE INTO review_failures(comparison_id, reviewer, job, message)
                     VALUES(?1, ?2, ?3, ?4)",
                    params![
                        cid,
                        reviewer,
                        lease.job_id.as_str(),
                        truncate_message(message)
                    ],
                )?;
            }
            Ok(outcome.map(|(state, _)| state))
        })
    }

    pub fn finalize_review_jobs(&self, leases: &[JobLease]) -> Result<()> {
        self.write(|conn, cid| {
            let time = now();
            for lease in leases {
                let _ = finalize_error_on(
                    conn,
                    lease,
                    Some(cid),
                    "Review worker exited unexpectedly",
                    time,
                )?;
            }
            Ok(())
        })
    }

    pub fn cancel_reviewers(&self, reviewers: &[String], all: bool) -> Result<Vec<String>> {
        let scope = self.target.scope();
        self.write(|conn, _cid| {
            let time = now();
            let mut cancelled = Vec::new();
            let names: Vec<Option<&str>> = if all {
                vec![None]
            } else {
                reviewers.iter().map(String::as_str).map(Some).collect()
            };
            for name in names {
                for item in request_cancel_slot_on(conn, JobKind::Review, &scope, name, time)? {
                    cancelled.push(item.target_key);
                }
            }
            Ok(cancelled)
        })
    }

    pub fn cancel_job(&self, job: &str) -> Result<()> {
        self.write(|conn, cid| {
            request_cancel_job_on(conn, job, Some(JobKind::Review), Some(cid), now())?
                .ok_or_else(|| anyhow!("Job changed"))?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Mode, Target};
    use serde_json::json;

    fn target(branch: &str) -> Target {
        Target {
            repo: "/repo".into(),
            branch: branch.into(),
            mode: Mode::Branch,
            base: "base".into(),
            tree: None,
        }
    }

    fn sample_review(hash: &str) -> Value {
        json!({
            "base": "base",
            "tree": null,
            "hash": hash,
            "config": "c",
            "sessionId": null
        })
    }

    fn sample_finding(id: &str, title: &str) -> Value {
        json!({
            "id": id,
            "file": "src/lib.rs",
            "line": 10,
            "severity": "major",
            "kind": "bug",
            "title": title,
            "sections": {"problem": "p"},
            "suggestion": null,
            "mark": "clear",
            "note": ""
        })
    }

    #[test]
    fn reserve_reviews_handles_active_expired_config_mismatch_failures_and_latest_batch()
    -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target("main"));

        store.write(|conn, cid| {
            conn.execute(
                "INSERT INTO reviews VALUES
                    (?1,'a','base',NULL,'h1','cfg1',NULL,100),
                    (?1,'b','base',NULL,'h1','cfg_old',NULL,100)",
                [cid],
            )?;
            conn.execute(
                "INSERT INTO review_failures VALUES
                    (?1,'a','old-a','err-a'),
                    (?1,'b','old-b','err-b')",
                [cid],
            )?;
            conn.execute(
                "UPDATE comparisons SET latest_batch='b0' WHERE id=?1",
                [cid],
            )?;
            Ok(())
        })?;

        let jobs = store.reserve_reviews(
            &[("a".into(), "cfg1".into()), ("b".into(), "cfg_new".into())],
            "h1",
            false,
            "b1",
            60_000,
        )?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].0, 1);
        let first_lease = jobs[0].1.clone();
        let first_record = db.get_job(&first_lease.job_id)?.unwrap();
        assert_eq!(first_record.state, JobState::Queued);
        assert!(first_record.owns_slot);

        let recs = store.comparison_records(true)?;
        assert_eq!(recs.failures.get("a").map(String::as_str), Some("err-a"));
        assert!(!recs.failures.contains_key("b"));

        let none =
            store.reserve_reviews(&[("b".into(), "cfg_new".into())], "h1", true, "b2", 60_000)?;
        assert!(none.is_empty());
        let batch: String = store.read(|conn, cid| {
            Ok(conn.query_row(
                "SELECT latest_batch FROM comparisons WHERE id=?",
                [cid],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(batch, "b1");

        store.write(|conn, cid| {
            conn.execute(
                "UPDATE background_jobs SET lease_expires_at=1 WHERE comparison_id=? AND target_key='b'",
                [cid],
            )?;
            Ok(())
        })?;
        let replaced =
            store.reserve_reviews(&[("b".into(), "cfg_new".into())], "h1", false, "b3", 60_000)?;
        assert_eq!(replaced.len(), 1);
        assert_ne!(replaced[0].1.job_id, first_lease.job_id);
        assert_ne!(replaced[0].1.lease_token, first_lease.lease_token);

        let expired_record = db.get_job(&first_lease.job_id)?.unwrap();
        assert_eq!(expired_record.state, JobState::TimedOut);
        assert!(!expired_record.owns_slot);
        assert!(expired_record.timestamps.finished_at.is_some());
        Ok(())
    }

    #[test]
    fn job_lifecycle_active_phase_cancel_and_finalize() -> Result<()> {
        let db = Db::in_memory()?;
        let s1 = db.scoped(&target("main"));
        let s2 = db.scoped(&target("other"));

        let jobs = s1.reserve_reviews(
            &[("a".into(), "c".into()), ("b".into(), "c".into())],
            "h1",
            true,
            "b1",
            60_000,
        )?;
        let lease_a = &jobs[0].1;
        let lease_b = &jobs[1].1;

        assert!(s1.any_review_active(&[lease_a])?);
        assert!(!s2.any_review_active(&[lease_a])?);
        assert!(s1.review_phase(&[lease_a], "Synthesizing")?);
        assert_eq!(
            s1.comparison_records(false)?
                .jobs
                .get("a")
                .map(|j| j.phase.as_str()),
            Some("Synthesizing")
        );

        let rec_a = db.get_job(&lease_a.job_id)?.unwrap();
        assert_eq!(rec_a.state, JobState::Running);
        assert!(rec_a.timestamps.started_at.is_some());

        assert_eq!(
            s2.cancel_job(lease_a.job_id.as_str())
                .unwrap_err()
                .to_string(),
            "Job changed"
        );
        assert_eq!(
            s1.cancel_job("missing").unwrap_err().to_string(),
            "Job changed"
        );
        s1.cancel_job(lease_a.job_id.as_str())?;
        assert!(!s1.any_review_active(&[lease_a])?);
        assert_eq!(
            s1.check_review_lease(lease_a)?,
            LeaseStatus::CancelRequested
        );

        // Requested cancellation is distinct from confirmed cancellation until worker confirms.
        let cancelling_a = db.get_job(&lease_a.job_id)?.unwrap();
        assert!(cancelling_a.is_cancelling());
        assert!(cancelling_a.is_cancel_requested());
        assert!(!cancelling_a.is_cancel_confirmed());
        assert_eq!(cancelling_a.state, JobState::Running);
        assert!(!cancelling_a.owns_slot);

        let cancelled = s1.cancel_reviewers(&[], true)?;
        assert_eq!(cancelled, vec!["b".to_string()]);
        assert_eq!(
            s1.check_review_lease(lease_b)?,
            LeaseStatus::CancelRequested
        );

        s1.finalize_review_jobs(&[lease_a.clone(), lease_b.clone()])?;
        assert!(db.get_job(&lease_a.job_id)?.unwrap().is_cancel_confirmed());
        assert!(db.get_job(&lease_b.job_id)?.unwrap().is_cancel_confirmed());
        Ok(())
    }

    #[test]
    fn fail_review_ignores_expired_and_truncates_utf8_over_500_chars() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target("main"));

        let jobs = store.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        let lease1 = &jobs[0].1;
        assert_eq!(
            store.fail_review(lease1, &"é".repeat(520))?,
            Some(JobState::Failed)
        );
        let msg = store
            .comparison_records(true)?
            .failures
            .remove("a")
            .unwrap();
        assert_eq!(msg.chars().count(), 500);
        assert_eq!(msg, "é".repeat(500));

        // Second job expires before worker reports an error -> marks timed-out, preserves failure table
        let jobs2 = store.reserve_reviews(&[("b".into(), "c".into())], "h1", true, "b2", 60_000)?;
        let lease2 = &jobs2[0].1;
        store.write(|conn, _| {
            conn.execute(
                "UPDATE background_jobs SET lease_expires_at=1 WHERE id=?",
                [lease2.job_id.as_str()],
            )?;
            Ok(())
        })?;
        assert_eq!(
            store.fail_review(lease2, "should not overwrite")?,
            Some(JobState::TimedOut)
        );
        assert!(!store.comparison_records(true)?.failures.contains_key("b"));
        assert_eq!(
            db.get_job(&lease2.job_id)?.unwrap().state,
            JobState::TimedOut
        );
        let timeout_events: Vec<_> = db
            .job_events(&lease2.job_id)?
            .into_iter()
            .filter(|e| e.kind == ProgressEventKind::TimedOut)
            .collect();
        assert_eq!(timeout_events.len(), 1);
        Ok(())
    }

    #[test]
    fn review_acceptance_cancel_replace_and_late_result_preserves_replacement_ownership()
    -> Result<()> {
        let db = Db::in_memory()?;
        let t = target("main");
        let store = db.scoped(&t);
        let scope = t.scope();

        // 1. Reserve and start Job 1
        let first =
            store.reserve_reviews(&[("one".into(), "c".into())], "h1", true, "b1", 60_000)?;
        let lease1 = first[0].1.clone();
        assert!(store.review_phase(&[&lease1], "Reviewing")?);

        // 2. Request cancellation on Job 1 (requested, not yet confirmed)
        let cancelled = store.cancel_reviewers(&["one".into()], false)?;
        assert_eq!(cancelled, vec!["one".to_string()]);
        let job1_after_req = db.get_job(&lease1.job_id)?.unwrap();
        assert!(job1_after_req.is_cancel_requested());
        assert!(!job1_after_req.is_cancel_confirmed());
        assert!(job1_after_req.is_cancelling());
        assert!(!job1_after_req.owns_slot);
        assert_eq!(
            store.check_review_lease(&lease1)?,
            LeaseStatus::CancelRequested
        );

        // 3. Start Replacement Job 2 BEFORE Job 1 confirms cancellation
        let second =
            store.reserve_reviews(&[("one".into(), "c".into())], "h1", true, "b2", 60_000)?;
        assert_eq!(second.len(), 1);
        let lease2 = second[0].1.clone();
        assert_ne!(lease1.job_id, lease2.job_id);
        assert_ne!(lease1.lease_token, lease2.lease_token);
        assert!(store.review_phase(&[&lease2], "Reviewing")?);
        assert_eq!(store.check_review_lease(&lease2)?, LeaseStatus::Active);

        // 4. Deliver Job 1's result LATE -> rejected, reconcile not called, replacement keeps ownership
        let mut stale_reconcile_called = false;
        let err = store
            .save_review(&lease1, "one", &sample_review("h-stale"), |_| {
                stale_reconcile_called = true;
                vec![sample_finding("old11111", "Stale finding")]
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        assert!(!stale_reconcile_called);
        assert!(store.comparison_records(true)?.findings.is_empty());

        // Old worker cannot mutate phase, progress, log, lease, or failure state
        assert!(!store.review_phase(&[&lease1], "Stale phase")?);
        assert!(!db.record_job_progress(&lease1, Some("Stale"), Some("late"))?);
        assert!(!db.attach_job_log(&lease1, &LogRef::new("/tmp/stale.log", None)?)?);
        assert!(db.renew_job_lease(&lease1, 60_000)?.is_none());

        // Replacement still owns the slot undisturbed
        let active = db
            .active_job_for_slot(JobKind::Review, &scope, "one")?
            .expect("replacement should still own slot");
        assert_eq!(active.id, lease2.job_id);
        assert_eq!(active.lease_token, lease2.lease_token);
        assert_eq!(active.phase, "Reviewing");

        // 5. Old worker observes cancellation and confirms via fail_review -> confirms cancel without touching failures or replacement
        assert_eq!(
            store.fail_review(&lease1, "Cancelled or timed out")?,
            Some(JobState::Cancelled)
        );
        let job1_confirmed = db.get_job(&lease1.job_id)?.unwrap();
        assert!(job1_confirmed.is_cancel_confirmed());
        assert!(job1_confirmed.timestamps.cancel_confirmed_at.is_some());
        assert!(job1_confirmed.timestamps.finished_at.is_some());
        assert!(store.comparison_records(true)?.failures.is_empty());
        assert_eq!(store.check_review_lease(&lease2)?, LeaseStatus::Active);

        // 6. Replacement Job 2 saves its result -> succeeds
        store.save_review(&lease2, "one", &sample_review("h-new"), |_| {
            vec![sample_finding("new22222", "Replacement finding")]
        })?;
        let recs = store.comparison_records(true)?;
        assert_eq!(recs.findings.len(), 1);
        assert_eq!(
            serde_json::to_value(&recs.findings[0])?["title"],
            "Replacement finding"
        );
        assert_eq!(
            db.get_job(&lease2.job_id)?.unwrap().state,
            JobState::Succeeded
        );

        // 7. Even after Job 2 completes, old worker STILL cannot overwrite saved results
        let err = store
            .save_review(&lease1, "one", &sample_review("h-stale2"), |_| {
                vec![sample_finding("old99999", "Late overwrite")]
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        let final_findings = store.comparison_records(true)?.findings;
        assert_eq!(final_findings.len(), 1);
        assert_eq!(
            serde_json::to_value(&final_findings[0])?["title"],
            "Replacement finding"
        );

        // Verify complete event sequences for both jobs
        let events1: Vec<ProgressEventKind> = db
            .job_events(&lease1.job_id)?
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            events1,
            vec![
                ProgressEventKind::Queued,
                ProgressEventKind::Started,
                ProgressEventKind::CancelRequested,
                ProgressEventKind::CancelConfirmed,
            ]
        );
        let events2: Vec<ProgressEventKind> = db
            .job_events(&lease2.job_id)?
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            events2,
            vec![
                ProgressEventKind::Queued,
                ProgressEventKind::Started,
                ProgressEventKind::Succeeded,
            ]
        );
        Ok(())
    }

    #[test]
    fn check_job_full_lifecycle_timestamps_progress_events_lease_renewal_and_logs() -> Result<()> {
        let db = Db::in_memory()?;
        let initial_log = LogRef::new("/state/logs/check/init.log", Some("stdout".into()))?;
        let spec = JobSpec::check("/repo/wt-a", "unit-tests", 10_000).with_log(initial_log.clone());

        let lease = db
            .enqueue_job_at(&spec, 1_000)?
            .expect("initial check enqueue should succeed");
        // Duplicate active slot is rejected
        assert!(db.enqueue_job_at(&spec, 1_050)?.is_none());
        // Different check target in same scope succeeds independently
        let lint_spec = JobSpec::check("/repo/wt-a", "lint", 10_000);
        let lint_lease = db
            .enqueue_job_at(&lint_spec, 1_050)?
            .expect("distinct target should enqueue");
        assert_eq!(db.list_active_jobs(JobKind::Check, "/repo/wt-a")?.len(), 0); // past real-time now vs t=1000
        let active_at_1100 =
            db.read_tx(|conn| list_active_jobs_on(conn, JobKind::Check, "/repo/wt-a", 1_100))?;
        assert_eq!(active_at_1100.len(), 2);

        let queued = db.get_job(&lease.job_id)?.unwrap();
        assert_eq!(queued.kind, JobKind::Check);
        assert_eq!(queued.state, JobState::Queued);
        assert_eq!(queued.timestamps.queued_at, 1_000);
        assert_eq!(queued.timestamps.started_at, None);
        assert_eq!(queued.timestamps.lease_expires_at, 11_000);
        assert_eq!(queued.log, Some(initial_log));

        // Transition queued -> running
        assert!(db.start_job_at(&lease, "Compiling", 1_200)?);
        assert!(db.record_job_progress_at(&lease, Some("Testing"), Some("12/40 passed"), 1_500)?);
        let combined_log = LogRef::new("/state/logs/check/combined.log", Some("combined".into()))?;
        assert!(db.attach_job_log_at(&lease, &combined_log, 1_600)?);

        // Renew lease before original 11_000 expiry
        let renewed = db
            .renew_job_lease_at(&lease, 10_000, 9_000)?
            .expect("active lease renewal should succeed");
        assert_eq!(renewed.lease_expires_at, 19_000);

        // Complete AFTER original 11_000 expiry -> succeeds because lease was renewed
        assert!(db.complete_job_succeeded_at(&renewed, 12_500)?);
        let finished = db.get_job(&lease.job_id)?.unwrap();
        assert_eq!(finished.state, JobState::Succeeded);
        assert!(!finished.owns_slot);
        assert_eq!(finished.phase, "Testing");
        assert_eq!(finished.timestamps.queued_at, 1_000);
        assert_eq!(finished.timestamps.started_at, Some(1_200));
        assert_eq!(finished.timestamps.updated_at, 12_500);
        assert_eq!(finished.timestamps.finished_at, Some(12_500));
        assert_eq!(finished.timestamps.duration_ms(), Some(11_300));
        assert_eq!(finished.log, Some(combined_log));

        let events = db.job_events(&lease.job_id)?;
        let kinds: Vec<_> = events.iter().map(|e| (e.kind, e.timestamp)).collect();
        assert_eq!(
            kinds,
            vec![
                (ProgressEventKind::Queued, 1_000),
                (ProgressEventKind::Started, 1_200),
                (ProgressEventKind::Progress, 1_500),
                (ProgressEventKind::LeaseRenewed, 9_000),
                (ProgressEventKind::Succeeded, 12_500),
            ]
        );
        assert_eq!(events[2].phase.as_deref(), Some("Testing"));
        assert_eq!(events[2].message.as_deref(), Some("12/40 passed"));

        // Lint job is unaffected
        assert_eq!(
            db.check_job_lease_at(&lint_lease, 11_000)?,
            LeaseStatus::Active
        );
        Ok(())
    }

    #[test]
    fn check_job_cancel_requested_vs_confirmed_and_late_result_with_replacement() -> Result<()> {
        let db = Db::in_memory()?;
        let spec = JobSpec::check("/repo/wt-b", "cargo-test", 10_000);

        let lease1 = db.enqueue_job_at(&spec, 1_000)?.unwrap();
        assert!(db.start_job_at(&lease1, "Running", 1_100)?);

        // Request cancel -> distinct from confirmed, releases slot immediately
        let cancel = db
            .request_cancel_job_at(&lease1.job_id, 2_000)?
            .expect("cancel should succeed");
        assert_eq!(cancel.target_key, "cargo-test");
        assert_eq!(cancel.requested_at, 2_000);
        // Repeating request_cancel is idempotent (returns None)
        assert!(db.request_cancel_job_at(&lease1.job_id, 2_050)?.is_none());

        let rec1 = db.get_job(&lease1.job_id)?.unwrap();
        assert_eq!(rec1.state, JobState::Running);
        assert!(!rec1.owns_slot);
        assert!(rec1.is_cancelling());
        assert_eq!(rec1.timestamps.cancel_requested_at, Some(2_000));
        assert_eq!(rec1.timestamps.cancel_confirmed_at, None);
        assert_eq!(rec1.timestamps.finished_at, None);

        // Replacement starts while Worker 1 has not yet confirmed cancellation
        let lease2 = db
            .enqueue_job_at(&spec, 2_100)?
            .expect("replacement should acquire slot");
        assert!(db.start_job_at(&lease2, "Running", 2_150)?);

        // Late result and late failure from Worker 1 are both rejected
        let mut committed = false;
        let err = db
            .complete_job_succeeded_with_at(&lease1, 2_200, |_| {
                committed = true;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Cancelled or timed out");
        assert!(!committed);
        assert!(!db.complete_job_failed_at(&lease1, "late error", 2_200)?);

        // Worker 1 confirms cancellation -> only Job 1 transitions, idempotent on repeat
        assert!(db.confirm_job_cancelled_at(&lease1, 2_300)?);
        assert!(!db.confirm_job_cancelled_at(&lease1, 2_350)?);
        let rec1_done = db.get_job(&lease1.job_id)?.unwrap();
        assert!(rec1_done.is_cancel_confirmed());
        assert_eq!(rec1_done.timestamps.cancel_confirmed_at, Some(2_300));
        assert_eq!(rec1_done.timestamps.finished_at, Some(2_300));

        // Replacement keeps ownership and commits its result
        let active = db
            .active_job_for_slot_at(JobKind::Check, "/repo/wt-b", "cargo-test", 2_400)?
            .expect("replacement should remain active");
        assert_eq!(active.id, lease2.job_id);
        let value = db.complete_job_succeeded_with_at(&lease2, 2_500, |_| Ok("pass"))?;
        assert_eq!(value, "pass");
        assert_eq!(
            db.get_job(&lease2.job_id)?.unwrap().state,
            JobState::Succeeded
        );
        assert_eq!(
            db.list_jobs(JobKind::Check, "/repo/wt-b", Some("cargo-test"))?
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn expired_job_transitions_to_timed_out_and_rejects_late_completion_and_renewal() -> Result<()>
    {
        let db = Db::in_memory()?;
        let spec = JobSpec::check("/repo/wt-c", "clippy", 5_000);
        let lease1 = db.enqueue_job_at(&spec, 1_000)?.unwrap();
        assert!(db.start_job_at(&lease1, "Running", 1_100)?);

        // Exact expiry boundary (lease_expires_at == 6_000) is still active
        assert_eq!(db.check_job_lease_at(&lease1, 6_000)?, LeaseStatus::Active);
        // Past expiry boundary (6_001) is timed out
        assert_eq!(
            db.check_job_lease_at(&lease1, 6_001)?,
            LeaseStatus::TimedOut
        );
        assert!(db.renew_job_lease_at(&lease1, 5_000, 6_001)?.is_none());
        assert!(!db.complete_job_succeeded_at(&lease1, 6_001)?);
        assert!(!db.complete_job_failed_at(&lease1, "late", 6_001)?);
        assert!(!db.record_job_progress_at(&lease1, Some("Late"), None, 6_001)?);
        assert!(!db.attach_job_log_at(&lease1, &LogRef::new("/tmp/x.log", None)?, 6_001)?);
        // Cannot confirm cancel when cancel was never requested
        assert!(!db.confirm_job_cancelled_at(&lease1, 6_001)?);

        // Enqueuing replacement sweeps expired Job 1 to TimedOut and claims slot for Job 2
        let lease2 = db
            .enqueue_job_at(&spec, 6_002)?
            .expect("replacement should replace expired job");
        let rec1 = db.get_job(&lease1.job_id)?.unwrap();
        assert_eq!(rec1.state, JobState::TimedOut);
        assert!(!rec1.owns_slot);
        assert_eq!(rec1.timestamps.finished_at, Some(6_002));
        let rec1_events: Vec<_> = db
            .job_events(&lease1.job_id)?
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            rec1_events,
            vec![
                ProgressEventKind::Queued,
                ProgressEventKind::Started,
                ProgressEventKind::TimedOut,
            ]
        );
        assert_eq!(db.check_job_lease_at(&lease2, 6_002)?, LeaseStatus::Active);
        Ok(())
    }

    #[test]
    fn expired_abandoned_cancel_request_recovers_as_timed_out_preserving_request_without_confirmation()
    -> Result<()> {
        let db = Db::in_memory()?;
        let spec = JobSpec::check("/repo/wt-cancel-crash", "test", 5_000);
        let lease1 = db.enqueue_job_at(&spec, 1_000)?.unwrap();
        assert!(db.start_job_at(&lease1, "Running", 1_100)?);

        // User requests cancellation, releasing slot; worker dies before confirming.
        assert!(db.request_cancel_job_at(&lease1.job_id, 2_000)?.is_some());
        let lease2 = db.enqueue_job_at(&spec, 2_100)?.unwrap();
        assert!(db.complete_job_succeeded_at(&lease2, 2_500)?);

        // Before lease1 expires (including exact expiry boundary 6_000), sweeping does not time it out.
        let before_expiry = db.write_tx(|conn| {
            expire_jobs_on(
                conn,
                Some(JobKind::Check),
                Some("/repo/wt-cancel-crash"),
                None,
                6_000,
            )
        })?;
        assert!(before_expiry.is_empty());
        let still_open = db.get_job(&lease1.job_id)?.unwrap();
        assert!(still_open.is_cancelling());
        assert_eq!(still_open.state, JobState::Running);

        // After lease1 expires (6_001), stale recovery settles it without claiming worker confirmation.
        let expired_ids = db.write_tx(|conn| {
            expire_jobs_on(
                conn,
                Some(JobKind::Check),
                Some("/repo/wt-cancel-crash"),
                None,
                6_001,
            )
        })?;
        assert_eq!(expired_ids, vec![lease1.job_id.clone()]);

        let settled = db.get_job(&lease1.job_id)?.unwrap();
        assert_eq!(settled.state, JobState::TimedOut);
        assert!(!settled.owns_slot);
        assert_eq!(settled.timestamps.cancel_requested_at, Some(2_000));
        assert_eq!(settled.timestamps.cancel_confirmed_at, None);
        assert_eq!(settled.timestamps.finished_at, Some(6_001));
        assert!(!settled.is_cancel_confirmed());

        let events: Vec<_> = db
            .job_events(&lease1.job_id)?
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            events,
            vec![
                ProgressEventKind::Queued,
                ProgressEventKind::Started,
                ProgressEventKind::CancelRequested,
                ProgressEventKind::TimedOut,
            ]
        );
        Ok(())
    }

    #[test]
    fn mismatched_lease_token_is_rejected_across_status_and_all_mutations() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target("main"));
        let jobs = store.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        let real = jobs[0].1.clone();
        assert!(store.review_phase(&[&real], "Reviewing")?);

        let before = db.get_job(&real.job_id)?.unwrap();
        let before_events = db.job_events(&real.job_id)?;

        let forged = JobLease {
            lease_token: LeaseToken::new(),
            ..real.clone()
        };

        assert_eq!(
            store.check_review_lease(&forged)?,
            LeaseStatus::Lost(Some(JobState::Running))
        );
        assert_eq!(
            db.check_job_lease(&forged)?,
            LeaseStatus::Lost(Some(JobState::Running))
        );
        assert!(!store.any_review_active(&[&forged])?);
        assert!(!store.review_phase(&[&forged], "Hijacked")?);
        assert!(!db.start_job(&forged, "Hijacked")?);
        assert!(!db.record_job_progress(&forged, Some("Hijacked"), Some("bad"))?);
        assert!(!db.attach_job_log(&forged, &LogRef::new("/tmp/hijack.log", None)?)?);
        assert!(db.renew_job_lease(&forged, 60_000)?.is_none());
        assert!(!db.complete_job_succeeded(&forged)?);
        assert!(!db.complete_job_failed(&forged, "bad")?);
        assert_eq!(store.fail_review(&forged, "bad")?, None);

        assert_eq!(db.get_job(&real.job_id)?.unwrap(), before);
        assert_eq!(db.job_events(&real.job_id)?, before_events);

        // Even after cancel is requested, a mismatched token cannot confirm cancellation.
        store.cancel_job(real.job_id.as_str())?;
        assert!(!db.confirm_job_cancelled(&forged)?);
        assert!(db.get_job(&real.job_id)?.unwrap().is_cancelling());
        assert!(db.confirm_job_cancelled(&real)?);
        Ok(())
    }

    #[test]
    fn finalize_review_jobs_marks_abandoned_open_job_failed_and_releases_slot() -> Result<()> {
        let db = Db::in_memory()?;
        let store = db.scoped(&target("main"));
        let jobs = store.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        let lease = jobs[0].1.clone();
        assert!(store.review_phase(&[&lease], "Reviewing")?);

        // Simulate a panicked/abandoned worker finalized at batch cleanup without cancel or result.
        store.finalize_review_jobs(std::slice::from_ref(&lease))?;

        let finalized = db.get_job(&lease.job_id)?.unwrap();
        assert_eq!(finalized.state, JobState::Failed);
        assert!(!finalized.owns_slot);
        assert!(finalized.timestamps.finished_at.is_some());
        assert_eq!(
            finalized.error.as_deref(),
            Some("Review worker exited unexpectedly")
        );
        let events: Vec<_> = db
            .job_events(&lease.job_id)?
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            events,
            vec![
                ProgressEventKind::Queued,
                ProgressEventKind::Started,
                ProgressEventKind::Failed,
            ]
        );

        // Slot is immediately available for a replacement review.
        let next = store.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b2", 60_000)?;
        assert_eq!(next.len(), 1);
        assert_ne!(next[0].1.job_id, lease.job_id);
        Ok(())
    }

    #[test]
    fn review_phase_records_started_once_then_phase_without_changing_started_at() -> Result<()> {
        let db = Db::in_memory()?;
        let spec = JobSpec::check("/repo/wt-phase", "suite", 60_000);
        let lease = db.enqueue_job_at(&spec, 1_000)?.unwrap();

        assert!(db.start_job_at(&lease, "Warming up", 1_100)?);
        assert!(db.start_job_at(&lease, "Reviewing", 1_500)?);

        let rec = db.get_job(&lease.job_id)?.unwrap();
        assert_eq!(rec.state, JobState::Running);
        assert_eq!(rec.phase, "Reviewing");
        assert_eq!(rec.timestamps.started_at, Some(1_100));
        assert_eq!(rec.timestamps.updated_at, 1_500);

        let events = db.job_events(&lease.job_id)?;
        let summary: Vec<_> = events
            .iter()
            .map(|e| (e.kind, e.phase.as_deref(), e.timestamp))
            .collect();
        assert_eq!(
            summary,
            vec![
                (ProgressEventKind::Queued, Some("Queued"), 1_000),
                (ProgressEventKind::Started, Some("Warming up"), 1_100),
                (ProgressEventKind::Phase, Some("Reviewing"), 1_500),
            ]
        );
        Ok(())
    }

    #[test]
    fn deleting_comparison_cascades_jobs_and_events_without_affecting_siblings() -> Result<()> {
        let db = Db::in_memory()?;
        let s1 = db.scoped(&target("main"));
        let s2 = db.scoped(&target("other"));

        let j1 = s1.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        s1.review_phase(&[&j1[0].1], "Reviewing")?;
        s1.save_review(&j1[0].1, "a", &sample_review("h1"), |_| {
            vec![sample_finding("f1111111", "Main finding")]
        })?;

        let j2 = s2.reserve_reviews(&[("a".into(), "c".into())], "h2", true, "b2", 60_000)?;
        s2.review_phase(&[&j2[0].1], "Reviewing")?;
        s2.save_review(&j2[0].1, "a", &sample_review("h2"), |_| {
            vec![sample_finding("f2222222", "Other finding")]
        })?;

        s1.write(|conn, cid| {
            conn.execute("DELETE FROM comparisons WHERE id = ?1", [cid])?;
            Ok(())
        })?;

        assert!(db.get_job(&j1[0].1.job_id)?.is_none());
        assert!(db.job_events(&j1[0].1.job_id)?.is_empty());

        assert_eq!(
            db.get_job(&j2[0].1.job_id)?.unwrap().state,
            JobState::Succeeded
        );
        assert_eq!(db.job_events(&j2[0].1.job_id)?.len(), 3);
        Ok(())
    }

    #[test]
    fn reserve_reviews_and_status_reads_recover_expired_abandoned_cancellations() -> Result<()> {
        let db = Db::in_memory()?;
        let t = target("main");
        let store = db.scoped(&t);

        // 1. Reserve & cancel reviewer 'a', expire its lease, then reserve only reviewer 'b'.
        let jobs_a =
            store.reserve_reviews(&[("a".into(), "c".into())], "h1", true, "b1", 60_000)?;
        let lease_a = jobs_a[0].1.clone();
        store.review_phase(&[&lease_a], "Reviewing")?;
        store.cancel_reviewers(&["a".into()], false)?;
        store.write(|conn, _| {
            conn.execute(
                "UPDATE background_jobs SET lease_expires_at = 1 WHERE id = ?1",
                [lease_a.job_id.as_str()],
            )?;
            Ok(())
        })?;

        let jobs_b =
            store.reserve_reviews(&[("b".into(), "c".into())], "h1", true, "b2", 60_000)?;
        assert_eq!(jobs_b.len(), 1);
        let settled_a = db.get_job(&lease_a.job_id)?.unwrap();
        assert_eq!(settled_a.state, JobState::TimedOut);
        assert!(settled_a.timestamps.cancel_requested_at.is_some());
        assert_eq!(settled_a.timestamps.cancel_confirmed_at, None);
        assert_eq!(
            db.job_events(&lease_a.job_id)?
                .into_iter()
                .filter(|e| e.kind == ProgressEventKind::TimedOut)
                .count(),
            1
        );

        // 2. Cancel reviewer 'b', expire its lease, and only read status (comparison_records).
        let lease_b = jobs_b[0].1.clone();
        store.review_phase(&[&lease_b], "Reviewing")?;
        store.cancel_reviewers(&["b".into()], false)?;
        store.write(|conn, _| {
            conn.execute(
                "UPDATE background_jobs SET lease_expires_at = 1 WHERE id = ?1",
                [lease_b.job_id.as_str()],
            )?;
            Ok(())
        })?;

        let records = store.comparison_records(false)?;
        assert!(records.jobs.is_empty());
        let settled_b = db.get_job(&lease_b.job_id)?.unwrap();
        assert_eq!(settled_b.state, JobState::TimedOut);
        assert!(settled_b.timestamps.cancel_requested_at.is_some());
        assert_eq!(settled_b.timestamps.cancel_confirmed_at, None);
        assert_eq!(
            db.job_events(&lease_b.job_id)?
                .into_iter()
                .filter(|e| e.kind == ProgressEventKind::TimedOut)
                .count(),
            1
        );

        // 3. Summary read also settles an expired abandoned cancellation without another review run.
        let jobs_c =
            store.reserve_reviews(&[("c".into(), "c".into())], "h1", true, "b3", 60_000)?;
        let lease_c = jobs_c[0].1.clone();
        store.cancel_reviewers(&["c".into()], false)?;
        store.write(|conn, _| {
            conn.execute(
                "UPDATE background_jobs SET lease_expires_at = 1 WHERE id = ?1",
                [lease_c.job_id.as_str()],
            )?;
            Ok(())
        })?;
        let summary = db.review_summary(&t.repo, Some(&t.branch))?;
        assert_eq!(summary.running_jobs, 0);
        let settled_c = db.get_job(&lease_c.job_id)?.unwrap();
        assert_eq!(settled_c.state, JobState::TimedOut);
        assert!(settled_c.timestamps.cancel_requested_at.is_some());
        assert_eq!(settled_c.timestamps.cancel_confirmed_at, None);
        Ok(())
    }

    #[test]
    fn complete_job_succeeded_with_rolls_back_job_state_on_commit_error() -> Result<()> {
        let db = Db::in_memory()?;
        let spec = JobSpec::check("/repo/wt-d", "fmt", 10_000);
        let lease = db.enqueue_job_at(&spec, 1_000)?.unwrap();
        assert!(db.start_job_at(&lease, "Checking", 1_100)?);

        let err = db
            .complete_job_succeeded_with_at(&lease, 1_200, |_| Err::<(), _>(anyhow!("disk full")))
            .unwrap_err();
        assert_eq!(err.to_string(), "disk full");

        let rec = db.get_job(&lease.job_id)?.unwrap();
        assert_eq!(rec.state, JobState::Running);
        assert!(rec.owns_slot);
        assert_eq!(rec.timestamps.finished_at, None);
        let events: Vec<_> = db
            .job_events(&lease.job_id)?
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            events,
            vec![ProgressEventKind::Queued, ProgressEventKind::Started]
        );
        Ok(())
    }
}
