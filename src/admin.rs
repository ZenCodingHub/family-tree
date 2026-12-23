//! Admin routes: users, invites, audit log and GEDCOM maintenance.

use std::collections::HashMap;

use askama::Template;
use axum::{
    extract::{Extension, Form, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use rand::seq::IteratorRandom;

use crate::{
    AppState,
    auth::{ext_session, require_admin},
    db::{Role, Session},
    error::{AppError, AppResult, template_error},
    helpers::all_people_refs,
    templates::{AdminTpl, AuditTpl, Layout},
};

#[derive(serde::Deserialize)]
pub struct AdminVerifyForm {
    pub password: String,
}

pub async fn admin_page(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    admin_render(&state, &session, None, None).await
}

/// Render the admin page (user list + forms) with optional flash/error.
pub async fn admin_render(
    state: &AppState,
    session: &Session,
    flash: Option<String>,
    error: Option<String>,
) -> AppResult<Response> {
    let users = state.db.list_users().await.unwrap_or_default();
    let invites = state.db.list_invites().await.unwrap_or_default();
    let tree = state.store.tree().await;
    let people = all_people_refs(&tree);
    let body = AdminTpl {
        session,
        flash,
        error,
        users,
        invites,
        people,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(session, "Admin", body, None))
}

#[derive(serde::Deserialize)]
pub struct CreateUserForm {
    pub username: String,
    pub password: String,
    pub role: String,
    #[serde(default)]
    pub must_change: String,
    #[serde(default)]
    pub base_person: String,
}

pub async fn admin_create_user(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<CreateUserForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    let render_page = |flash: Option<String>, error: Option<String>| async {
        admin_render(&state, &session, flash, error).await
    };
    // Usernames are case-insensitive and stored lowercase.
    let username = form.username.trim().to_lowercase();
    if username.is_empty()
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return render_page(
            None,
            Some("Username must be alphanumeric (or _ - .).".into()),
        )
        .await;
    }
    if form.password.len() < 8 {
        return render_page(None, Some("Password must be at least 8 characters.".into())).await;
    }
    let Some(role) = Role::parse(&form.role) else {
        return render_page(None, Some("Invalid role.".into())).await;
    };
    let tree = state.store.tree().await;

    let bp = form.base_person.trim().trim_matches('@');

    let bp = if bp.is_empty() {
        let random_person = {
            tree.individuals
                .values()
                .choose(&mut rand::rng())
                .map(|person| person.id.clone())
        };

        match random_person {
            Some(id) => id,
            None => {
                return render_page(None, Some("No individuals found in tree.".into())).await;
            }
        }
    } else {
        let bp = bp.to_string();

        if tree.ind(&bp).is_none() {
            return render_page(None, Some("Unknown base person.".into())).await;
        }

        bp
    };
    let created = state
        .db
        .create_user(
            &username,
            &form.password,
            role,
            form.must_change == "on",
            if bp.is_empty() { None } else { Some(&bp) },
        )
        .await?;
    state
        .db
        .audit_for(
            &session,
            "user.create",
            Some(username.as_str()),
            Some(role.as_str()),
            if created { "success" } else { "failure" },
        )
        .await;
    if !created {
        return render_page(None, Some(format!("User '{username}' already exists."))).await;
    }
    render_page(
        Some(format!("Created user {username} ({}).", role.as_str())),
        None,
    )
    .await
}

#[derive(serde::Deserialize)]
pub struct DeleteUserForm {
    pub id: i64,
}

pub async fn admin_delete_user(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<DeleteUserForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    let (flash, error) = if form.id == session.user_id {
        (
            None,
            Some("You cannot delete your own account.".to_string()),
        )
    } else {
        let deleted = state.db.delete_user(form.id).await?;
        state
            .db
            .audit_for(
                &session,
                "user.delete",
                Some(&form.id.to_string()),
                None,
                if deleted { "success" } else { "failure" },
            )
            .await;
        if deleted {
            (Some("User deleted.".into()), None)
        } else {
            (None, Some("No such user.".into()))
        }
    };
    admin_render(&state, &session, flash, error).await
}

#[derive(serde::Deserialize)]
pub struct ResetPasswordForm {
    pub id: i64,
    pub password: String,
}

/// Admin-side password reset for any user. The target must change the
/// password again on their next login.
pub async fn admin_reset_password(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<ResetPasswordForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    if form.password.len() < 8 {
        return admin_render(
            &state,
            &session,
            None,
            Some("Password must be at least 8 characters.".to_string()),
        )
        .await;
    }
    let changed = state.db.reset_password(form.id, &form.password).await?;
    state
        .db
        .audit_for(
            &session,
            "user.password_reset",
            Some(&form.id.to_string()),
            None,
            if changed { "success" } else { "failure" },
        )
        .await;
    let (flash, error) = if changed {
        (
            Some("Password reset — the user must change it on next login.".into()),
            None,
        )
    } else {
        (None, Some("No such user.".to_string()))
    };
    admin_render(&state, &session, flash, error).await
}

#[derive(serde::Deserialize)]
pub struct CreateInviteForm {
    pub role: String,
}

/// Admin creates an invite link (editor or viewer only). The flash carries
/// the full join URL so it can be shared immediately.
pub async fn admin_create_invite(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<CreateInviteForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    let Some(role) = Role::parse(&form.role) else {
        return admin_render(&state, &session, None, Some("Invalid role.".to_string())).await;
    };
    if role == Role::Admin {
        return admin_render(
            &state,
            &session,
            None,
            Some("Invite links can only grant editor or viewer access.".to_string()),
        )
        .await;
    }
    let (token, _) = state.db.create_invite_link(role, session.user_id).await?;
    state
        .db
        .audit_for(
            &session,
            "invite.create",
            Some(token.as_str()),
            Some(role.as_str()),
            "success",
        )
        .await;
    admin_render(
        &state,
        &session,
        Some(format!(
            "Invite link created ({}) — share: /invite/{token}",
            role.as_str()
        )),
        None,
    )
    .await
}

#[derive(serde::Deserialize)]
pub struct RevokeInviteForm {
    pub token: String,
}

/// Revoke a single invite link by token.
pub async fn admin_revoke_invite(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<RevokeInviteForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    let n = state
        .db
        .revoke_invite_links(&[form.token.trim().to_string()])
        .await?;
    state
        .db
        .audit_for(
            &session,
            "invite.revoke",
            Some(form.token.trim()),
            None,
            if n > 0 { "success" } else { "failure" },
        )
        .await;
    let (flash, error) = if n > 0 {
        (Some("Invite link revoked.".into()), None)
    } else {
        (None, Some("No such active invite link.".to_string()))
    };
    admin_render(&state, &session, flash, error).await
}

// ---------------------------------------------------------------- audit log

const AUDIT_PAGE_SIZE: u32 = 50;

/// GET /admin/audit?page=N — paginated audit table, admins only.
pub async fn admin_audit_page(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Query(q): Query<HashMap<String, String>>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    let page = q
        .get("page")
        .and_then(|p| p.parse::<u32>().ok())
        .map(|p| p.max(1))
        .unwrap_or(1);
    let (entries, total) = state.db.audit_page(page, AUDIT_PAGE_SIZE).await?;
    let pages = ((total as f64) / (AUDIT_PAGE_SIZE as f64)).ceil() as u32;
    let body = AuditTpl {
        entries,
        page,
        pages,
        total,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "Audit log", body, None))
}

#[derive(serde::Deserialize)]
pub struct ImportGedcomForm {
    pub gedcom: String,
}

/// Replace the current GEDCOM with user-supplied text. The import is parsed
/// before anything is written, so invalid input leaves the tree untouched.
pub async fn admin_import_gedcom(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<ImportGedcomForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    if form.gedcom.trim().is_empty() {
        return admin_render(
            &state,
            &session,
            None,
            Some("Paste the GEDCOM text first.".to_string()),
        )
        .await;
    }
    match state.store.replace(&form.gedcom).await {
        Ok(()) => {
            tracing::info!("GEDCOM replaced via admin import");
            state
                .db
                .audit_for(&session, "tree.import_gedcom", None, None, "success")
                .await;
            admin_render(
                &state,
                &session,
                Some("GEDCOM imported and saved.".to_string()),
                None,
            )
            .await
        }
        Err(e) => {
            let msg = format!("{e:#}");
            state
                .db
                .audit_for(&session, "tree.import_gedcom", None, None, "failure")
                .await;
            admin_render(
                &state,
                &session,
                None,
                Some(format!(
                    "Import failed — the current GEDCOM was left unchanged. {msg}"
                )),
            )
            .await
        }
    }
}
pub async fn download_gedcom(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
) -> Result<Response, AppError> {
    require_admin(&session)?;

    let gedcom = state.store.export().await.map_err(|e| {
        tracing::error!("Failed to export GEDCOM: {e}");
        AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to export family tree.".into(),
        )
    })?;

    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"family_tree.ged\"",
            ),
        ],
        gedcom,
    )
        .into_response())
}
pub async fn admin_clear_tree(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
    Form(form): Form<AdminVerifyForm>,
) -> Result<impl IntoResponse, AppError> {
    require_admin(&session)?;

    // Re-authenticate the current admin.
    let authenticated = state
        .db
        .authenticate(&session.username, &form.password)
        .await
        .map_err(|e| {
            AppError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Authentication failed: {e}"),
            )
        })?;

    match authenticated {
        Some(user) if user.user_id == session.user_id && user.role == Role::Admin => {}
        _ => {
            return Err(AppError(
                StatusCode::UNAUTHORIZED,
                "Incorrect password. Please try again.".into(),
            ));
        }
    }

    // Clear the GEDCOM file and in-memory tree.
    state.store.clear().await.map_err(|e| {
        tracing::error!("Failed to clear family tree: {e}");
        AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to clear the family tree.".into(),
        )
    })?;

    tracing::warn!("Admin {} cleared the family tree", session.username);
    state
        .db
        .audit_for(&session, "tree.clear", None, None, "success")
        .await;

    Ok(Redirect::to("/admin"))
}
