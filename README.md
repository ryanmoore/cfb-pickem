# Pickem

A confidence pool for college football bowl games. Players pick a winner for
each game and stake a different number of points on each pick; a correct pick
scores its points. The app is a React frontend and a Rust API on Cloudflare
Workers with a D1 (SQLite) database.

| Path | Holds |
| --- | --- |
| `crates/core` | scoring rules, API routes and SQL, independent of platform |
| `crates/worker` | the deployed Worker: D1, sign-in, cron jobs |
| `crates/devserver` | the same API over a local SQLite file |
| `frontend` | the React app |
| `migrations` | database schema |

## Run locally

Needs Rust, Node 22 or later and the `sqlite3` command line tool. From the
repository root, build the frontend and create a database with one admin
player:

```sh
(cd frontend && npm ci --ignore-scripts && npm run build)
for f in migrations/*.sql; do sqlite3 pickem.sqlite3 < "$f"; done
sqlite3 pickem.sqlite3 "INSERT INTO app_user (display_name, is_admin, legacy_username, created_at) VALUES ('Dev', 1, 'dev', '2026-01-01T00:00:00Z')"
cargo run -p pickem-devserver -- attach-email pickem.sqlite3 dev dev@example.com
PICKEM_DEV_EMAIL=dev@example.com cargo run -p pickem-devserver -- serve pickem.sqlite3
```

The site is at `http://127.0.0.1:8787`, signed in as that player. The database
has no seasons; see [loading a season](docs/season-loading.md). For frontend
hot reload, leave the server running and run `npm run dev` in `frontend`.

## Test

```sh
cargo test --locked
(cd frontend && npm test)
```

The Worker builds only for `wasm32`, so `cargo test` leaves it out; the deploy
workflow builds it.

## Docs

- [Deploying](docs/deploy.md)
- [Loading a season](docs/season-loading.md)
- [Feature requests and name changes](docs/feature-requests.md)
- [Schema decisions](adr/0001-schema-remodel.md)
