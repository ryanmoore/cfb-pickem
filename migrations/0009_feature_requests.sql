-- Suggestions players submit; `ingested_at` is null until an admin or the automation marks it handled.
CREATE TABLE feature_request (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
    body        TEXT    NOT NULL,
    created_at  TEXT    NOT NULL,
    ingested_at TEXT
);
CREATE INDEX feature_request_user ON feature_request(user_id);
