-- A name identifies a player on screen, so no two may match once case and
-- surrounding spaces are ignored.
CREATE UNIQUE INDEX app_user_display_name ON app_user(lower(trim(display_name)));
