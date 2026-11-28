# Feature requests

Known players send ideas from the initials menu in the header (`/suggest`). A
player may have at most 100 requests in all, ingested ones included; a request
is trimmed and holds 1 to 2,000 characters.

| Route | Who | Does |
|---|---|---|
| `GET /api/requests` | player | the caller's requests, newest first, each with `ingested_at` (shown as "Seen") |
| `POST /api/requests` `{"body": text}` | player | store one; 422 when empty or too long, 429 at the limit |
| `GET /api/admin/requests` | admin or automation | everyone's requests with the player's name, not-yet-ingested first |
| `GET /api/admin/requests/new` | admin or automation | only those not yet ingested |
| `POST /api/admin/requests/{id}/ingest` | admin or automation | mark one ingested; repeating keeps the first time |

Ingested means an admin or the automation has marked the request handled.

## Changing a name

`PUT /api/me` `{"display_name": text}` renames the caller (`/name`): trimmed, 1 to 30 characters, no control characters (422); 409 when another player's name matches ignoring case and spaces (migration 0010's unique index decides). A rename relabels past seasons too; list responses carry `id` for keys and matching.
