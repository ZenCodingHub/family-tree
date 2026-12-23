use std::sync::Arc;

use argon2::{
    Algorithm, Argon2, Version,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use chrono::{Duration, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Pool, Sqlite};

pub const ADMIN_USERNAME: &str = "admin";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Admin,
    Editor,
    Viewer,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Editor => "editor",
            Role::Viewer => "viewer",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "admin" => Some(Role::Admin),
            "editor" => Some(Role::Editor),
            "viewer" => Some(Role::Viewer),
            _ => None,
        }
    }
    /// Admins and editors may change the tree; viewers are read-only.
    pub fn can_edit(self) -> bool {
        matches!(self, Role::Admin | Role::Editor)
    }
}

#[derive(Clone)]
pub struct Db {
    pool: Pool<Sqlite>,
    argon2: Arc<Argon2<'static>>,
    /// When false (AUDIT_DISABLED=1), audit entries are not recorded.
    /// Shared+atomic so callers holding the Arc can toggle it in tests.
    audit_enabled: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Clone)]
pub struct Session {
    pub user_id: i64,
    pub username: String,
    pub role: Role,
    pub must_change_password: bool,
}

const SESSION_TTL_DAYS: i64 = 14;

impl Db {
    pub async fn connect(path: &str) -> anyhow::Result<Arc<Self>> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY,
                username TEXT NOT NULL UNIQUE,
                password_hash TEXT NOT NULL,
                role TEXT NOT NULL,
                must_change_password INTEGER NOT NULL DEFAULT 0,
                base_person TEXT
             )",
        )
        .execute(&pool)
        .await?;
        // Migration: add base_person to existing databases.
        let _ = sqlx::query("ALTER TABLE users ADD COLUMN base_person TEXT")
            .execute(&pool)
            .await;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL,
                expires_at TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id)")
            .execute(&pool)
            .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS invite_links (
                token TEXT PRIMARY KEY,
                role TEXT NOT NULL,
                created_by INTEGER,
                created_at TEXT NOT NULL,
                revoked INTEGER NOT NULL DEFAULT 0
             )",
        )
        .execute(&pool)
        .await?;
        // Migration: track when each invite link was revoked (for retention).
        let _ = sqlx::query("ALTER TABLE invite_links ADD COLUMN revoked_at TEXT")
            .execute(&pool)
            .await;
        // Migration: usernames are case-insensitive; convert existing rows to
        // lowercase so future lookups and the UNIQUE constraint stay simple.
        // Idempotent: re-running matches zero rows.
        sqlx::query("UPDATE users SET username = LOWER(username)")
            .execute(&pool)
            .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS audit_log (
                id INTEGER PRIMARY KEY,
                ts TEXT NOT NULL,
                user_id INTEGER,
                username TEXT,
                action TEXT NOT NULL,
                target TEXT,
                detail TEXT,
                result TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_log(ts DESC)")
            .execute(&pool)
            .await?;
        let audit_enabled = crate::config::get().audit_enabled;
        if !audit_enabled {
            tracing::info!("audit logging disabled via AUDIT_DISABLED");
        }
        let db = Arc::new(Self {
            pool,
            argon2: Arc::new(Argon2::new(
                Algorithm::Argon2id,
                Version::V0x13,
                argon2::Params::new(16 * 1024, 2, 1, Some(16)).unwrap(),
            )),
            audit_enabled: Arc::new(std::sync::atomic::AtomicBool::new(audit_enabled)),
        });
        db.ensure_admin().await?;
        Ok(db)
    }

    async fn ensure_admin(&self) -> anyhow::Result<()> {
        let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM users WHERE username = ?")
            .bind(ADMIN_USERNAME)
            .fetch_optional(&self.pool)
            .await?;
        if row.is_none() {
            let hash = self.hash_password("admin")?;
            sqlx::query(
                "INSERT INTO users (username, password_hash, role, must_change_password)
                 VALUES (?, ?, 'admin', 1)",
            )
            .bind(ADMIN_USERNAME)
            .bind(hash)
            .execute(&self.pool)
            .await?;
            tracing::info!(
                "Seeded default admin account (admin/admin); change password on first login"
            );
        }
        Ok(())
    }

    fn hash_password(&self, pw: &str) -> anyhow::Result<String> {
        let hash = self
            .argon2
            .hash_password(pw.as_bytes())
            .map_err(|e| anyhow::anyhow!("hash error: {e}"))?
            .to_string();
        Ok(hash)
    }

    fn verify_password(&self, hash: &str, pw: &str) -> bool {
        PasswordHash::new(hash)
            .ok()
            .and_then(|h| self.argon2.verify_password(pw.as_bytes(), &h).ok())
            .is_some()
    }

    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> anyhow::Result<Option<Session>> {
        let row: Option<(i64, String, String, i64)> = sqlx::query_as(
            // COLLATE NOCASE makes login case-insensitive; usernames are stored
            // lowercase (see migration in connect).
            "SELECT id, username, password_hash, must_change_password FROM users WHERE username = ? COLLATE NOCASE",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, uname, hash, must)) = row else {
            // Burn comparable time so unknown usernames aren't distinguishable.
            let _ = self.hash_password(password);
            return Ok(None);
        };
        if !self.verify_password(&hash, password) {
            return Ok(None);
        }
        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let role = role
            .as_deref()
            .and_then(Role::parse)
            .unwrap_or(Role::Viewer);
        Ok(Some(Session {
            user_id: id,
            username: uname,
            role,
            must_change_password: must != 0,
        }))
    }

    pub async fn set_password(
        &self,
        user_id: i64,
        new_password: &str,
        clear_flag: bool,
    ) -> anyhow::Result<()> {
        let hash = self.hash_password(new_password)?;
        sqlx::query("UPDATE users SET password_hash = ?, must_change_password = ? WHERE id = ?")
            .bind(hash)
            .bind(clear_flag as i64)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Admin-side password reset: sets a new password and forces the user to
    /// choose their own on next login.
    pub async fn reset_password(&self, user_id: i64, new_password: &str) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE users SET password_hash = ?, must_change_password = 1 WHERE id = ?",
        )
        .bind(self.hash_password(new_password)?)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Usernames are case-insensitive: they are stored lowercase, so every
    /// caller's input is normalized here.
    pub async fn create_user(
        &self,
        username: &str,
        password: &str,
        role: Role,
        must_change: bool,
        base_person: Option<&str>,
    ) -> anyhow::Result<bool> {
        let hash = self.hash_password(password)?;
        let res = sqlx::query(
            "INSERT INTO users (username, password_hash, role, must_change_password, base_person)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(username.to_lowercase())
        .bind(hash)
        .bind(role.as_str())
        .bind(must_change as i64)
        .bind(base_person)
        .execute(&self.pool)
        .await;
        Ok(res.map(|_| true).unwrap_or(false))
    }

    pub async fn set_base_person(
        &self,
        user_id: i64,
        person_id: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query("UPDATE users SET base_person = ? WHERE id = ?")
            .bind(person_id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn base_person(&self, user_id: i64) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT base_person FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?
                .flatten(),
        )
    }

    pub async fn delete_user(&self, user_id: i64) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// (id, username, role, must_change, base_person)
    pub async fn list_users(
        &self,
    ) -> anyhow::Result<Vec<(i64, String, String, bool, Option<String>)>> {
        Ok(sqlx::query_as(
            "SELECT id, username, role, must_change_password, base_person FROM users ORDER BY username",
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(id, u, r, m, b): (i64, String, String, i64, Option<String>)| {
            (id, u, r, m != 0, b)
        })
        .collect())
    }

    pub async fn create_session(&self, user_id: i64) -> anyhow::Result<String> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let expires = Utc::now() + Duration::days(SESSION_TTL_DAYS);
        sqlx::query(
            "INSERT INTO sessions (token, user_id, expires_at) VALUES (?, ?, ?)
             ON CONFLICT(token) DO UPDATE SET expires_at = excluded.expires_at",
        )
        .bind(&token)
        .bind(user_id)
        .bind(expires.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(token)
    }

    pub async fn session(&self, token: &str) -> anyhow::Result<Option<Session>> {
        let row: Option<(i64, String, String, String, i64)> = sqlx::query_as(
            "SELECT s.user_id, u.username, u.role, u.password_hash, u.must_change_password
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token = ? AND s.expires_at > ?",
        )
        .bind(token)
        .bind(Utc::now().to_rfc3339())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(user_id, username, role, _hash, must)| Session {
            user_id,
            username,
            role: Role::parse(&role).unwrap_or(Role::Viewer),
            must_change_password: must != 0,
        }))
    }

    pub async fn delete_session(&self, token: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token = ?")
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_expired_sessions(&self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ------------------------------------------------------------ invite links

    /// Create an invite link with the given role (editor or viewer only).
    pub async fn create_invite_link(
        &self,
        role: Role,
        created_by: i64,
    ) -> anyhow::Result<(String, Role)> {
        if role == Role::Admin {
            anyhow::bail!("invite links cannot grant admin");
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        sqlx::query(
            "INSERT INTO invite_links (token, role, created_by, created_at, revoked)
             VALUES (?, ?, ?, ?, 0)",
        )
        .bind(&token)
        .bind(role.as_str())
        .bind(created_by)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok((token, role))
    }

    /// Revoke one or all invite links. Returns the number of rows affected.
    pub async fn revoke_invite_links(&self, tokens: &[String]) -> anyhow::Result<u64> {
        if tokens.is_empty() {
            let res = sqlx::query(
                "UPDATE invite_links SET revoked = 1, revoked_at = ? WHERE revoked = 0",
            )
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
            return Ok(res.rows_affected());
        }
        let mut n = 0;
        for t in tokens {
            let res = sqlx::query(
                "UPDATE invite_links SET revoked = 1, revoked_at = ? WHERE token = ? AND revoked = 0",
            )
            .bind(Utc::now().to_rfc3339())
            .bind(t)
            .execute(&self.pool)
            .await?;
            n += res.rows_affected();
        }
        Ok(n)
    }

    /// Look up a live (non-revoked) invite link's role.
    pub async fn invite_role(&self, token: &str) -> anyhow::Result<Option<Role>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT role FROM invite_links WHERE token = ? AND revoked = 0")
                .bind(token)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(r,)| Role::parse(&r)))
    }

    /// (token, role, revoked, created_at)
    pub async fn list_invites(&self) -> anyhow::Result<Vec<(String, String, bool, String)>> {
        Ok(sqlx::query_as(
            "SELECT token, role, revoked, created_at FROM invite_links ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    // ------------------------------------------------------------ audit log

    pub fn audit_enabled(&self) -> bool {
        self.audit_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: override the env-driven audit flag on a shared instance.
    #[cfg(test)]
    pub fn set_audit_enabled(&self, v: bool) {
        self.audit_enabled
            .store(v, std::sync::atomic::Ordering::Relaxed);
    }

    /// Record an audit entry. `user_id`/`username` may be None for system actions.
    pub async fn audit(
        &self,
        user_id: Option<i64>,
        username: Option<&str>,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
        result: &str,
    ) -> anyhow::Result<()> {
        if !self.audit_enabled() {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO audit_log (ts, user_id, username, action, target, detail, result)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(user_id)
        .bind(username)
        .bind(action)
        .bind(target)
        .bind(detail)
        .bind(result)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Convenience wrapper that takes the acting user's session identity.
    pub async fn audit_for(
        &self,
        session: &Session,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
        result: &str,
    ) {
        let r = self
            .audit(
                Some(session.user_id),
                Some(&session.username),
                action,
                target,
                detail,
                result,
            )
            .await;
        if let Err(e) = r {
            tracing::warn!("failed to write audit log: {e:#}");
        }
    }

    /// One page of audit entries, newest first. (id, ts, username, action,
    /// target, detail, result)
    pub async fn audit_page(
        &self,
        page: u32,
        per_page: u32,
    ) -> anyhow::Result<(Vec<AuditEntry>, u64)> {
        let total: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_log")
            .fetch_one(&self.pool)
            .await?;
        let rows = sqlx::query_as(
            "SELECT id, ts, username, action, target, detail, result
             FROM audit_log ORDER BY id DESC LIMIT ? OFFSET ?",
        )
        .bind(i64::from(per_page))
        .bind(i64::from(page.saturating_sub(1)) * i64::from(per_page))
        .fetch_all(&self.pool)
        .await?;
        Ok((rows, total.0 as u64))
    }

    /// Delete audit entries older than the retention window (in days).
    /// Returns the number of rows removed.
    pub async fn delete_audit_before_days(&self, retention_days: i64) -> anyhow::Result<u64> {
        let cutoff = Utc::now() - chrono::Duration::days(retention_days.max(1));
        let res = sqlx::query("DELETE FROM audit_log WHERE ts < ?")
            .bind(cutoff.to_rfc3339())
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    /// Delete revoked invite links whose revocation is older than the
    /// retention window. Falls back to `created_at` for rows revoked before
    /// `revoked_at` tracking existed.
    pub async fn purge_revoked_invites(&self, retention_days: i64) -> anyhow::Result<u64> {
        let cutoff = Utc::now() - chrono::Duration::days(retention_days.max(1));
        let res = sqlx::query(
            "DELETE FROM invite_links WHERE revoked = 1
             AND COALESCE(revoked_at, created_at) < ?",
        )
        .bind(cutoff.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Hourly housekeeping: prune old audit rows and long-revoked invite links.
    pub async fn run_maintenance(&self, retention_days: i64) -> anyhow::Result<()> {
        let audit_n = self.delete_audit_before_days(retention_days).await?;
        let invite_n = self.purge_revoked_invites(retention_days).await?;
        if audit_n + invite_n > 0 {
            tracing::info!(
                "maintenance: purged {audit_n} audit rows and {invite_n} expired invite links"
            );
        }
        self.delete_expired_sessions().await?;
        Ok(())
    }
}

/// One audit-log row as returned by [Db::audit_page].
#[derive(sqlx::FromRow)]
#[allow(dead_code)] // `id` is selected for stable ordering, not displayed.
pub struct AuditEntry {
    pub id: i64,
    pub ts: String,
    pub username: Option<String>,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<String>,
    pub result: String,
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db_path(name: &str) -> String {
        let p = std::env::temp_dir().join(format!("ft-test-{name}-{}.db", std::process::id()));
        // Also drop WAL/SHM sidecars so a re-connect starts from a clean slate.
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("db-wal"));
        let _ = std::fs::remove_file(p.with_extension("db-shm"));
        p.to_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn hash_verify_roundtrip() {
        let db = Db::connect(&tmp_db_path("hv")).await.unwrap();
        let hash = db.hash_password("secret123").unwrap();
        assert!(db.verify_password(&hash, "secret123"));
        assert!(!db.verify_password(&hash, "wrong"));
    }

    #[tokio::test]
    async fn admin_seeded_and_auth() {
        let db = Db::connect(&tmp_db_path("seed")).await.unwrap();
        assert!(db.authenticate("admin", "admin").await.unwrap().is_some());
        assert!(db.authenticate("admin", "nope").await.unwrap().is_none());
        let s = db.authenticate("admin", "admin").await.unwrap().unwrap();
        assert_eq!(s.role, Role::Admin);
        assert!(s.must_change_password);
    }

    #[tokio::test]
    async fn usernames_are_case_insensitive() {
        let db = Db::connect(&tmp_db_path("ci")).await.unwrap();
        // Stored lowercase even when created with mixed case.
        assert!(
            db.create_user("MiXeDcAsE", "password1", Role::Viewer, false, None)
                .await
                .unwrap()
        );
        let uname = sqlx::query_scalar::<_, String>("SELECT username FROM users WHERE id = 2")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(uname, "mixedcase");
        // Login works with any casing of the same name...
        for spelling in ["mixedcase", "MIXEDCASE", "MiXeDcAsE"] {
            assert!(
                db.authenticate(spelling, "password1")
                    .await
                    .unwrap()
                    .is_some(),
                "{spelling} should authenticate"
            );
        }
        // ...and duplicates differing only in case are rejected by UNIQUE.
        assert!(
            !db.create_user("MixedCase", "password2", Role::Viewer, false, None)
                .await
                .unwrap()
        );
        // The startup migration lowercases pre-existing rows: simulate a
        // legacy row and re-run connect on the same file. (Reuse the path
        // directly — tmp_db_path would delete it.)
        sqlx::query("INSERT INTO users (username, password_hash, role, must_change_password) VALUES ('LegacyUser', 'x', 'viewer', 0)")
            .execute(&db.pool).await.unwrap();
        drop(db);
        let path = std::env::temp_dir()
            .join(format!("ft-test-ci-{}.db", std::process::id()))
            .to_str()
            .unwrap()
            .to_string();
        let db2 = Db::connect(&path).await.unwrap();
        let legacy = sqlx::query_scalar::<_, String>("SELECT username FROM users WHERE id = 3")
            .fetch_one(&db2.pool)
            .await
            .unwrap();
        assert_eq!(legacy, "legacyuser");
        // Legacy row is findable by any casing (invalid hash => no session,
        // but lookup itself must succeed without error).
        assert!(
            db2.authenticate("LEGACYUSER", "whatever")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn set_password_and_session() {
        let db = Db::connect(&tmp_db_path("pw")).await.unwrap();
        db.set_password(1, "newpass1", false).await.unwrap();
        let s = db.authenticate("admin", "newpass1").await.unwrap().unwrap();
        assert!(!s.must_change_password);
        let token = db.create_session(s.user_id).await.unwrap();
        let sess = db.session(&token).await.unwrap().unwrap();
        assert_eq!(sess.username, "admin");
        db.delete_session(&token).await.unwrap();
        assert!(db.session(&token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn invite_links_create_revoke() {
        let db = Db::connect(&tmp_db_path("invite")).await.unwrap();
        // Admin role is not allowed.
        assert!(db.create_invite_link(Role::Admin, 1).await.is_err());
        let (token, role) = db.create_invite_link(Role::Editor, 1).await.unwrap();
        assert_eq!(role, Role::Editor);
        assert_eq!(db.invite_role(&token).await.unwrap(), Some(Role::Editor));
        // Listing shows it.
        let invites = db.list_invites().await.unwrap();
        assert_eq!(invites.len(), 1);
        assert!(!invites[0].2); // not revoked
        // Revoking removes it from live lookups.
        assert_eq!(db.revoke_invite_links(&[token.clone()]).await.unwrap(), 1);
        assert_eq!(db.invite_role(&token).await.unwrap(), None);
        // Revoking again affects nothing.
        assert_eq!(db.revoke_invite_links(&[token]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn audit_record_page_and_purge() {
        let db = Db::connect(&tmp_db_path("audit")).await.unwrap();
        db.audit(
            Some(1),
            Some("admin"),
            "user.create",
            Some("bob"),
            Some("editor"),
            "success",
        )
        .await
        .unwrap();
        db.audit(None, None, "system.test", None, None, "failure")
            .await
            .unwrap();
        let (entries, total) = db.audit_page(1, 50).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].action, "system.test"); // newest first
        // Purging with a huge retention keeps everything; with zero days it
        // clamps to 1 day so fresh rows survive.
        assert_eq!(db.delete_audit_before_days(365).await.unwrap(), 0);
        assert_eq!(db.purge_revoked_invites(7).await.unwrap(), 0);
        let (entries, _) = db.audit_page(1, 1).await.unwrap();
        assert_eq!(entries.len(), 1); // pagination limit works
    }

    #[tokio::test]
    async fn audit_can_be_disabled() {
        let db = Db::connect(&tmp_db_path("auditoff")).await.unwrap();
        db.set_audit_enabled(false);
        assert!(!db.audit_enabled());
        db.audit(Some(1), Some("admin"), "user.create", None, None, "success")
            .await
            .unwrap();
        let (_, total) = db.audit_page(1, 50).await.unwrap();
        assert_eq!(total, 0); // nothing recorded while disabled
        db.set_audit_enabled(true);
        db.audit(Some(1), Some("admin"), "user.create", None, None, "success")
            .await
            .unwrap();
        let (_, total) = db.audit_page(1, 50).await.unwrap();
        assert_eq!(total, 1);
    }
}
