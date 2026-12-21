-- How the nightly backup last went: a single row, absent until the first run
-- after this migration. `last_success_at` survives later failures; `last_error`
-- is the latest run's error, null after a success.
CREATE TABLE backup_status (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    last_attempt_at TEXT NOT NULL,
    last_success_at TEXT,
    last_error      TEXT
);
