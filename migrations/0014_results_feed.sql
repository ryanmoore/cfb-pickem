-- Results from an outside feed. A result may carry both sides' final scores,
-- indexed by `game_slot.slot_index`, and the feed's source value is renamed
-- from the provider's name to 'feed'. The CHECK on `source` cannot be edited
-- in place, hence the rebuild. Nothing references `game_result`, so it runs
-- with foreign keys on throughout; dropping the table drops its index,
-- recreated below as 0012 defined it.
CREATE TABLE game_result_new (
    game_id        INTEGER PRIMARY KEY REFERENCES game(id) ON DELETE CASCADE,
    winner_slot_id INTEGER NOT NULL REFERENCES game_slot(id),
    source         TEXT    NOT NULL CHECK (source IN ('manual', 'feed', 'import')),
    recorded_at    TEXT    NOT NULL,
    slot0_score    INTEGER CHECK (slot0_score >= 0),
    slot1_score    INTEGER CHECK (slot1_score >= 0),
    CHECK ((slot0_score IS NULL) = (slot1_score IS NULL))
);

INSERT INTO game_result_new (game_id, winner_slot_id, source, recorded_at)
    SELECT game_id, winner_slot_id, CASE source WHEN 'cfbd' THEN 'feed' ELSE source END, recorded_at
    FROM game_result;

DROP TABLE game_result;
ALTER TABLE game_result_new RENAME TO game_result;

CREATE INDEX game_result_winner_slot_idx ON game_result(winner_slot_id);

-- Where the feed has got with a game: polls made since kickoff, when the last
-- was, and what it found that needs a person ('unmapped': a finished game
-- whose teams are not this game's; 'disagrees': its winner differs from a
-- manual result; 'ambiguous': no single feed game fits its teams and kickoff).
ALTER TABLE game ADD COLUMN feed_polls INTEGER NOT NULL DEFAULT 0;
ALTER TABLE game ADD COLUMN feed_polled_at TEXT;
ALTER TABLE game ADD COLUMN feed_flag TEXT CHECK (feed_flag IN ('unmapped', 'disagrees', 'ambiguous'));

-- Outbound calls to the feed by calendar month (UTC, 'YYYY-MM'), and the time
-- of the month's latest.
CREATE TABLE feed_call (
    month        TEXT    PRIMARY KEY,
    calls        INTEGER NOT NULL,
    last_call_at TEXT    NOT NULL
);
