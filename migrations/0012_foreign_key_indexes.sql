-- Deleting a parent row checks every column that references it; without an
-- index each check scans the whole child table, so deleting a season with games
-- read every pick once per slot. D1 bills rows scanned.
CREATE INDEX pick_slot_idx ON pick(slot_id);
CREATE INDEX game_result_winner_slot_idx ON game_result(winner_slot_id);
CREATE INDEX game_slot_team_season_idx ON game_slot(team_season_id);
CREATE INDEX playoff_rank_team_season_idx ON playoff_rank(team_season_id);
