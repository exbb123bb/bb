CREATE TABLE IF NOT EXISTS background_jobs (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('review','check','fix','agent')),
    scope_key TEXT NOT NULL,
    target_key TEXT NOT NULL,
    comparison_id INTEGER REFERENCES comparisons ON DELETE CASCADE,
    state TEXT NOT NULL CHECK(state IN ('queued','running','succeeded','failed','cancelled','timed-out')),
    owns_slot INTEGER NOT NULL CHECK(owns_slot IN (0, 1)),
    phase TEXT NOT NULL,
    lease_token TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    started_at INTEGER,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER,
    lease_expires_at INTEGER NOT NULL,
    cancel_requested_at INTEGER,
    cancel_confirmed_at INTEGER,
    error TEXT,
    log_path TEXT,
    log_label TEXT,
    CHECK(owns_slot = 0 OR (state IN ('queued', 'running') AND cancel_requested_at IS NULL))
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS background_jobs_active_slot
    ON background_jobs(kind, scope_key, target_key)
    WHERE owns_slot = 1;

CREATE INDEX IF NOT EXISTS background_jobs_by_comparison
    ON background_jobs(comparison_id, kind, owns_slot);

CREATE INDEX IF NOT EXISTS background_jobs_by_scope
    ON background_jobs(kind, scope_key, target_key, queued_at);

CREATE INDEX IF NOT EXISTS background_jobs_open_expiry
    ON background_jobs(lease_expires_at, kind, scope_key, target_key)
    WHERE state IN ('queued', 'running');

CREATE TABLE IF NOT EXISTS background_job_events (
    seq INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES background_jobs(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN (
        'queued',
        'started',
        'phase',
        'progress',
        'lease-renewed',
        'cancel-requested',
        'cancel-confirmed',
        'succeeded',
        'failed',
        'timed-out'
    )),
    timestamp INTEGER NOT NULL,
    phase TEXT,
    message TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS background_job_events_by_job
    ON background_job_events(job_id, seq);

PRAGMA user_version=4;
