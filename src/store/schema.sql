CREATE TABLE profiles (
    role TEXT PRIMARY KEY CHECK(role IN ('review','fix')),
    runner TEXT, model TEXT, effort TEXT
) STRICT;

CREATE TABLE comparisons (
    id INTEGER PRIMARY KEY,
    repo TEXT NOT NULL,
    branch TEXT NOT NULL,
    mode TEXT NOT NULL CHECK(mode IN ('branch','last-commit','uncommitted')),
    latest_batch TEXT,
    UNIQUE(repo,branch,mode)
) STRICT;

CREATE TABLE reviews (
    comparison_id INTEGER NOT NULL REFERENCES comparisons ON DELETE CASCADE,
    reviewer TEXT NOT NULL,
    base TEXT NOT NULL,
    tree TEXT,
    hash TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    session_id TEXT,
    reviewed_at INTEGER NOT NULL,
    PRIMARY KEY(comparison_id,reviewer)
) STRICT;

CREATE TABLE findings (
    comparison_id INTEGER NOT NULL,
    reviewer TEXT NOT NULL,
    id TEXT NOT NULL,
    file TEXT, line INTEGER,
    severity TEXT NOT NULL CHECK(severity IN ('info','minor','major','critical')),
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    sections TEXT NOT NULL CHECK(json_valid(sections)),
    suggestion TEXT,
    mark TEXT NOT NULL CHECK(mark IN ('clear','queued','fixing','fixed','dismissed')),
    note TEXT NOT NULL,
    revision INTEGER NOT NULL,
    content_version INTEGER NOT NULL,
    decision_version INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(comparison_id,reviewer,id),
    FOREIGN KEY(comparison_id,reviewer) REFERENCES reviews ON DELETE CASCADE
) STRICT;

CREATE TABLE review_jobs (
    id TEXT PRIMARY KEY,
    comparison_id INTEGER NOT NULL REFERENCES comparisons ON DELETE CASCADE,
    reviewer TEXT NOT NULL,
    phase TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    UNIQUE(comparison_id,reviewer)
) STRICT;

CREATE TABLE usage (
    id INTEGER PRIMARY KEY,
    comparison_id INTEGER NOT NULL REFERENCES comparisons ON DELETE CASCADE,
    batch_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    name TEXT NOT NULL,
    runner TEXT NOT NULL,
    model TEXT,
    strategy TEXT NOT NULL,
    time INTEGER NOT NULL,
    session_id TEXT,
    input_tokens INTEGER, cached_tokens INTEGER, output_tokens INTEGER, cost REAL
) STRICT;
CREATE INDEX usage_by_batch ON usage(comparison_id,batch_id,id);

CREATE TABLE fix_claims (
    id TEXT PRIMARY KEY,
    comparison_id INTEGER NOT NULL UNIQUE REFERENCES comparisons ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
) STRICT;

-- Keep the original versions even if a review replaces a finding mid-fix.
CREATE TABLE fix_items (
    claim_id TEXT NOT NULL REFERENCES fix_claims ON DELETE CASCADE,
    reviewer TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    content_version INTEGER NOT NULL,
    decision_version INTEGER NOT NULL,
    PRIMARY KEY(claim_id,reviewer,finding_id)
) STRICT;
PRAGMA user_version=1;
