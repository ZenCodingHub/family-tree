//! Account routes: password change and user settings.

use askama::Template;
use axum::{
    extract::{Form, State},
    response::{IntoResponse, Redirect, Response},
};

use crate::{
    AppState,
    auth::ext_session,
    error::{AppResult, template_error},
    templates::{IndRef, Layout, PasswordTpl, SettingsTpl},
};

#[derive(serde::Deserialize)]
pub struct PasswordForm {
    pub current: String,
    pub new: String,
    pub confirm: String,
}

pub async fn password_page(ext: axum::http::Extensions) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let body = PasswordTpl {
        forced: session.must_change_password,
        error: None,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "Change password", body, None))
}

pub async fn password_submit(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<PasswordForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let render_err = |msg: String| -> AppResult<Response> {
        let body = PasswordTpl {
            forced: session.must_change_password,
            error: Some(msg),
        }
        .render()
        .map_err(template_error)?;
        Ok(Layout::render(&session, "Change password", body, None))
    };
    if form.new.len() < 8 {
        return render_err("New password must be at least 8 characters.".into());
    }
    if form.new != form.confirm {
        return render_err("New passwords do not match.".into());
    }
    match state
        .db
        .authenticate(&session.username, &form.current)
        .await
    {
        Ok(Some(_)) => {}
        _ => return render_err("Current password is incorrect.".into()),
    }
    let was_forced = session.must_change_password;
    state
        .db
        .set_password(session.user_id, &form.new, !was_forced)
        .await?;
    state
        .db
        .audit_for(&session, "user.password_change", None, None, "success")
        .await;
    if was_forced {
        // First-login password change: go straight to the main page.
        Ok(Redirect::to("/").into_response())
    } else {
        render_err("Password updated.".into())
    }
}

// ---------------------------------------------------------------- settings

pub async fn settings_page(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let tree = state.store.tree().await;
    let base = state.db.base_person(session.user_id).await?;
    let base_person_name = base
        .as_deref()
        .and_then(|b| tree.ind(b.trim().trim_matches('@')).map(|p| p.name()));
    let mut people: Vec<IndRef> = tree
        .individuals
        .values()
        .map(|p| IndRef {
            id: p.id.clone(),
            name: p.name(),
            detail: p.birt_date.clone().unwrap_or_default(),
        })
        .collect();
    people.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let body = SettingsTpl {
        forced: session.must_change_password,
        error: None,
        info: None,
        base_person: base,
        base_person_name,
        people,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "Settings", body, None))
}

#[derive(serde::Deserialize)]
pub struct SettingsForm {
    #[serde(default)]
    pub current: String,
    #[serde(default)]
    pub new: String,
    #[serde(default)]
    pub confirm: String,
    #[serde(default)]
    pub base_person: String,
    /// Present only on the normal settings page; absent during the forced
    /// first-login flow so the base person is left untouched.
    #[serde(default)]
    pub save_base: String,
}

pub async fn settings_submit(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<SettingsForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let tree = state.store.tree().await;

    let render_page = |error: Option<String>, info: Option<String>| async {
        let mut people: Vec<IndRef> = tree
            .individuals
            .values()
            .map(|p| IndRef {
                id: p.id.clone(),
                name: p.name(),
                detail: p.birt_date.clone().unwrap_or_default(),
            })
            .collect();
        people.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        let base = state.db.base_person(session.user_id).await.ok().flatten();
        let base_person_name = base
            .as_deref()
            .and_then(|b| tree.ind(b.trim().trim_matches('@')).map(|p| p.name()));
        let body = SettingsTpl {
            forced: session.must_change_password,
            error,
            info,
            base_person: base,
            base_person_name,
            people,
        }
        .render()
        .map_err(template_error)?;
        Ok(Layout::render(&session, "Settings", body, None))
    };

    let was_forced = session.must_change_password;

    // --- base person change (skipped entirely during the forced flow) ---
    if !was_forced && form.save_base == "1" {
        let bp = form.base_person.trim().trim_matches('@').to_string();
        if !bp.is_empty() && tree.ind(&bp).is_none() {
            return render_page(Some("Unknown base person.".into()), None).await;
        }
        state
            .db
            .set_base_person(
                session.user_id,
                if bp.is_empty() { None } else { Some(&bp) },
            )
            .await?;
    }

    // --- password change (optional section) ---
    let wants_pw = !form.new.is_empty() || !form.confirm.is_empty();
    if wants_pw {
        if form.new.len() < 8 {
            return render_page(
                Some("New password must be at least 8 characters.".into()),
                Some("Base person saved.".into()),
            )
            .await;
        }
        if form.new != form.confirm {
            return render_page(
                Some("New passwords do not match.".into()),
                Some("Base person saved.".into()),
            )
            .await;
        }
        // During the forced first-login flow the current password is the one
        // just used to log in, so it is not asked for again.
        if !was_forced {
            match state
                .db
                .authenticate(&session.username, &form.current)
                .await
            {
                Ok(Some(_)) => {}
                _ => return render_page(Some("Current password is incorrect.".into()), None).await,
            }
        }
        state
            .db
            .set_password(session.user_id, &form.new, !was_forced)
            .await?;
        state
            .db
            .audit_for(&session, "user.password_change", None, None, "success")
            .await;
        if was_forced {
            // First-login flow: land on the main page.
            return Ok(Redirect::to("/").into_response());
        }
        return render_page(None, Some("Password saved.".into())).await;
    }

    if was_forced {
        // Forced flow submitted without a password: nudge, don't proceed.
        return render_page(
            Some("Choose a new password before continuing.".into()),
            None,
        )
        .await;
    }

    render_page(None, Some("Base person saved.".into())).await
}
