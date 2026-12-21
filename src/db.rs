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
        let db = Arc::new(Self {
            pool,
            argon2: Arc::new(Argon2::new(
                Algorithm::Argon2id,
                Version::V0x13,
                argon2::Params::new(16 * 1024, 2, 1, Some(16)).unwrap(),
            )),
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
            "SELECT id, username, password_hash, must_change_password FROM users WHERE username = ?",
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
        .bind(username)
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
            let res = sqlx::query("UPDATE invite_links SET revoked = 1 WHERE revoked = 0")
                .execute(&self.pool)
                .await?;
            return Ok(res.rows_affected());
        }
        let mut n = 0;
        for t in tokens {
            let res = sqlx::query("UPDATE invite_links SET revoked = 1 WHERE token = ? AND revoked = 0")
                .bind(t)
                .execute(&self.pool)
                .await?;
            n += res.rows_affected();
        }
        Ok(n)
    }

    /// Look up a live (non-revoked) invite link's role.
    pub async fn invite_role(&self, token: &str) -> anyhow::Result<Option<Role>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT role FROM invite_links WHERE token = ? AND revoked = 0",
        )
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
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db_path(name: &str) -> String {
        let p = std::env::temp_dir().join(format!("ft-test-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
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
}
