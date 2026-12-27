CREATE TABLE review_failures (
    comparison_id INTEGER NOT NULL REFERENCES comparisons ON DELETE CASCADE,
    reviewer TEXT NOT NULL,
    job TEXT NOT NULL,
    message TEXT NOT NULL,
    PRIMARY KEY(comparison_id, reviewer)
) STRICT;

CREATE TABLE ui_launches (
    scope TEXT NOT NULL,
    kind TEXT NOT NULL,
    token TEXT NOT NULL UNIQUE,
    message TEXT NOT NULL,
    expires INTEGER NOT NULL,
    PRIMARY KEY(scope, kind)
) STRICT;
PRAGMA user_version=2;
