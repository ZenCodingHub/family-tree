# Family Tree

A self-hosted web app for viewing and editing your family tree. It loads a
GEDCOM file, stores users and sessions in SQLite, and serves a server-rendered
UI (Askama templates) with an interactive tree view — no JavaScript framework
required.

## Contents

- [Features](#features)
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
- **Session auth** — Argon2-hashed passwords, cookie sessions, and a forced password change on first login
- **Small JSON API** — `/api/people` for programmatic access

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

| Variable      | Default                     | Purpose                          |
| ------------- | --------------------------- | -------------------------------- |
| `PORT`        | `8088`                      | HTTP listen port                 |
| `DATA_FOLDER` | `./data`                    | Where the DB and GEDCOM live     |
| `DB_NAME`     | `family_tree.db`            | SQLite database filename         |
| `GED_NAME`    | `family_tree.ged`           | GEDCOM filename                  |
