# Family Tree

A self-hosted web app for viewing and editing your family tree. It loads a
GEDCOM file, stores users and sessions in SQLite, and serves a server-rendered
UI (Askama templates) with an interactive tree view — no JavaScript framework
required.

## Contents

- [Features](#features)
- [Static asset caching](#static-asset-caching)
- [Audit log](#audit-log)
- [Invite links](#invite-links)
- [Tech stack](#tech-stack)
- [Getting started](#getting-started)
  - [Starter account](#starter-account)
  - [Docker](#docker)
  - [From source](#from-source)
  - [Configuration](#configuration)

## Features

- **GEDCOM support** — import/export via `family_tree.ged` (parsed with [`ged_io`](https://crates.io/crates/ged_io))
- **Interactive tree browser** — roots view listing all family lines, plus a lazy-loading node graph (`/roots`, `/tree/node/{id}`, `/tree/full`)
- **Person & family editing** — add/edit people and families directly in the browser; relations (parents, spouses, children) are updated in the GEDCOM data
- **User accounts with roles** — `admin`, `editor`, and `viewer`; viewers are read-only, admins manage users at `/admin`
- **Invite links** — admins mint shareable editor/viewer signup links that can be revoked; sign-ups choose their own username, password, and base person
- **Audit log** — who did what (tree edits, user creations, password changes) with success/failure, paginated for admins at `/admin/audit`, retained for a configurable window
- **Session auth** — Argon2-hashed passwords, cookie sessions, and a forced password change on first login
- **Small JSON API** — `/api/people` for programmatic access

## Static asset caching

Assets in `static/` are served from content-hashed URLs generated at compile
time by `build.rs` (e.g. `/static/style.4912d2f3be85.css`). The hash changes
whenever a file's bytes change, so:

- **Unchanged files keep the same URL** — Cloudflare cache stays valid across
  deploys, no purge needed.
- **Changed files get a new URL** — automatic cache busting; old cached copies
  become unreachable garbage that expires on their own.

Served headers:

| Response | Cache-Control |
| -------- | ------------- |
| `/static/{name}.{hash}.{ext}` | `public, max-age=31536000, immutable` |
| SSR HTML pages & API endpoints | `no-cache, no-store, must-revalidate` (+ `Pragma: no-cache`) |

Recommended Cloudflare cache rules to pair with this:

| Resource     | Policy                 |
| ------------ | ---------------------- |
| `/static/*`  | Cache Everything       |
| everything else | Bypass cache        |

Docker builds stamp the version via build arg (`APP_VERSION=${{ github.sha }}`,
see `.github/workflows/release.yml`); do not rely on the `latest` tag as the
version since it does not change between deployments — the content hashes are
what bust caches.

## Audit log

Every tree change (person/family add, edit, delete, GEDCOM import/clear), user
lifecycle event (creation, deletion, password change/reset), and invite-link
create/revoke is recorded with actor, action, target, detail, and result
(`success`/`failure`).

Admins view it under **Audit log** in the navbar (`/admin/audit`, 50 entries per
page). An hourly cron job prunes entries older than `AUDIT_RETENTION` days
(default 7) and also clears expired sessions and long-revoked invite links.

Set `AUDIT_DISABLED=1` to stop recording audit entries entirely (the page and
retention job keep running; existing entries are still purged per retention).

## Invite links

On the admin page you can create an invite link granting **editor** or **viewer**
access (never admin), copy or revoke it at any time. The recipient opens the
link, picks a username, password (min 8 characters), and their base person, and
is signed in immediately with a forced password change on next use. Revoked or
invalid links return 404.

## Tech stack

Rust (edition 2024) · [Axum](https://github.com/tokio-rs/axum) · [SQLx](https://github.com/langfield/sqlx) + SQLite · [Askama](https://getaskama.org) templates · Tokió

## Getting started

### Starter account

On first start the app seeds a single admin account:

| Username | Password |
| -------- | -------- |
| `admin`  | `admin`  |

Log in at `/login` with **admin / admin** — you'll be immediately redirected to
the password change page and asked to pick a new one (minimum 8 characters)
before you can use the rest of the app. From then on, create additional users
with viewer/editor/admin roles under **Admin** in the navbar.

> ⚠️ Change the starter password right away — `admin`/`admin` is widely known
> to bots that scan for exposed ports.

### Docker

```sh
make docker-local-serve   # build & run locally from Dockerfile
```

Or use the published image (built by GitHub Actions on `v*` tags):

```yaml
services:
  app:
    image: ghcr.io/zencodinghub/family-tree:latest
    ports:
      - "8088:8088"
    volumes:
      - famdata:/app/data

volumes:
  famdata:
```

The image runs as non-root user `65532` and expects data in `/app/data`.

### From source

```sh
cargo run
```

The app listens on `PORT` (default `8088`). On first start it creates the data
folder, database, and seed files automatically. Then log in with the starter
account — see [Starter account](#starter-account).

### Configuration

Environment variables (or a `.env` file):

| Variable           | Default           | Purpose                                            |
| ------------------ | ----------------- | -------------------------------------------------- |
| `PORT`             | `8088`            | HTTP listen port                                   |
| `DATA_FOLDER`      | `./data`          | Where the DB and GEDCOM live                       |
| `DB_NAME`          | `family_tree.db`  | SQLite database filename                           |
| `GED_NAME`         | `family_tree.ged` | GEDCOM filename                                    |
| `AUDIT_RETENTION`  | `7`               | Days to retain audit entries and revoked invites   |
| `AUDIT_DISABLED`   | unset             | Set to `1`/`true` to disable audit logging         |
| `DISABLE_FOOTER`   | unset             | Set to `1`/`true` to hide the site footer          |
| `ALLOW_SEARCH_ENGINES` | unset        | Set to `1`/`true` to allow search-engine indexing (blocked by default) |
| `HOST`             | `0.0.0.0` | Which host should the app connect to                       |

Boolean variables (`AUDIT_DISABLED`, `DISABLE_FOOTER`, `ALLOW_SEARCH_ENGINES`)
accept `1`, `true`, `yes`, or `on` (case-insensitive).
