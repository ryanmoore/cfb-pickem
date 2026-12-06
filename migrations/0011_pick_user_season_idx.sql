-- A save checks and rewrites one player's rows in one season, and the version
-- guard reads `updated_at` ranges. These indexes answer all of that without
-- touching the table or other players' rows; D1 bills rows scanned.
CREATE INDEX pick_user_season_idx ON pick(user_id, season_id, updated_at);
CREATE INDEX playoff_rank_user_season_idx ON playoff_rank(user_id, season_id, updated_at);
