-- A player's own pick deadline for a season, later than the season's lock.
CREATE TABLE pick_deadline (
    season_id   INTEGER NOT NULL REFERENCES season(id) ON DELETE CASCADE,
    user_id     INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
    deadline_at TEXT    NOT NULL,
    PRIMARY KEY (season_id, user_id)
);
CREATE INDEX pick_deadline_user_idx ON pick_deadline(user_id);
