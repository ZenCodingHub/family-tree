//! Public invite-link signup flow.

use askama::Template;
use axum::{
    extract::{Form, Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};

use crate::{
    AppState,
    auth::set_cookie,
    helpers::all_people_refs,
    templates::{IndRef, InviteSignupTpl, Layout, html_response},
};

pub fn render_invite_page(
    token: &str,
    role_label: &'static str,
    error: Option<String>,
    username: &str,
    people: &[IndRef],
) -> Response {
    let tpl = InviteSignupTpl {
        token: token.to_string(),
        role_label,
        error,
        username: username.to_string(),
        people: people.to_vec(),
    };
    let body = match tpl.render() {
        Ok(body) => body,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let (status, html) = Layout::render_anonymous("", "", false, "Join", body, None);
    html_response(status, html)
}

/// GET /invite/{token} — public sign-up page for a valid, live invite link.
pub async fn invite_signup_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let token = token.trim().to_string();
    match state.db.invite_role(&token).await {
        Ok(Some(role)) => {
            let role_label = if role.can_edit() { "editor" } else { "viewer" };
            let tree = state.store.tree().await;
            render_invite_page(&token, role_label, None, "", &all_people_refs(&tree))
        }
        _ => (StatusCode::NOT_FOUND, "Invalid or expired invite link.").into_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct InviteSignupForm {
    pub token: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub base_person: String,
}

/// POST /invite/{token} — validate username/password/base person, create the
/// account with the invite's role (forced password change), then sign them in.
pub async fn invite_signup_submit(
    State(state): State<AppState>,
    Path(_token): Path<String>,
    Form(form): Form<InviteSignupForm>,
) -> Response {
    let token = form.token.trim().to_string();
    let Some(role) = state.db.invite_role(&token).await.unwrap_or(None) else {
        return (StatusCode::NOT_FOUND, "Invalid or expired invite link.").into_response();
    };
    let role_label = if role.can_edit() { "editor" } else { "viewer" };
    let tree = state.store.tree().await;
    let people_list = all_people_refs(&tree);

    // Usernames are case-insensitive and stored lowercase.
    let username = form.username.trim().to_lowercase();
    if username.is_empty()
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return render_invite_page(
            &token,
            role_label,
            Some("Username must be alphanumeric (or _ - .).".into()),
            &username,
            &people_list,
        );
    }
    if form.password.len() < 8 {
        return render_invite_page(
            &token,
            role_label,
            Some("Password must be at least 8 characters.".into()),
            &username,
            &people_list,
        );
    }

    // Resolve the requested base person; unknown ids are rejected.
    let bp = form.base_person.trim().trim_matches('@').to_string();
    if !bp.is_empty() && tree.ind(&bp).is_none() {
        return render_invite_page(
            &token,
            role_label,
            Some("Unknown base person.".into()),
            &username,
            &people_list,
        );
    }

    match state
        .db
        .create_user(
            &username,
            &form.password,
            role,
            true,
            if bp.is_empty() {
                None
            } else {
                Some(bp.as_str())
            },
        )
        .await
    {
        Ok(true) => {
            tracing::info!("new user '{username}' signed up via invite link");
            state
                .db
                .audit(
                    None,
                    Some(&username),
                    "user.create",
                    Some(&token),
                    Some("signed up via invite link"),
                    "success",
                )
                .await
                .ok();
            match state.db.authenticate(&username, &form.password).await {
                Ok(Some(session)) => match state.db.create_session(session.user_id).await {
                    Ok(sess_token) => {
                        let mut resp = Redirect::to("/account/settings").into_response();
                        resp.headers_mut().insert(
                            header::SET_COOKIE,
                            header::HeaderValue::from_str(&set_cookie(
                                &sess_token,
                                Some(14 * 24 * 3600),
                            ))
                            .expect("valid cookie"),
                        );
                        resp
                    }
                    Err(e) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Account created but sign-in failed: {e}"),
                    )
                        .into_response(),
                },
                _ => {
                    // Sign-in did not resolve; still tell them the account exists.
                    let (_, html) = Layout::render_anonymous(
                        "",
                        "",
                        false,
                        "Sign in",
                        "<div class=\"card p-4\"><p>Your account was created. <a href=\"/login\">Log in</a> with your new credentials.</p></div>".to_string(),
                        None,
                    );
                    html_response(StatusCode::OK, html)
                }
            }
        }
        Ok(false) => {
            state
                .db
                .audit(
                    None,
                    Some(&username),
                    "user.create",
                    Some(&token),
                    None,
                    "failure",
                )
                .await
                .ok();
            render_invite_page(
                &token,
                role_label,
                Some(format!("Username '{username}' is already taken.")),
                &username,
                &people_list,
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Could not create account: {e}"),
        )
            .into_response(),
    }
}
