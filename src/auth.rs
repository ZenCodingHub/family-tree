//! Session cookies, the authentication middleware and login/logout routes.

use askama::Template;
use axum::{
    Form,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};

use crate::{
    AppState,
    db::{Role, Session},
    error::AppError,
    templates::{Layout, LoginTpl, html_response},
};

const COOKIE: &str = "sid";

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(';').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                (k.trim() == COOKIE).then(|| v.trim().to_string())
            })
        })
}

pub(crate) fn set_cookie(token: &str, max_age: Option<i64>) -> String {
    let mut val = format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax");
    if let Some(age) = max_age {
        val.push_str(&format!("; Max-Age={age}"));
    }
    val
}

async fn session_of(state: &AppState, headers: &HeaderMap) -> Option<Session> {
    let token = cookie_token(headers)?;
    state.db.session(&token).await.ok().flatten()
}

/// Middleware: authenticate everything; force password change when flagged.
pub(crate) async fn auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let Some(session) = session_of(&state, req.headers()).await else {
        return Redirect::to("/login").into_response();
    };
    if session.must_change_password && path != "/account/settings" && path != "/logout" {
        return Redirect::to("/account/settings").into_response();
    }
    req.extensions_mut().insert(session);
    next.run(req).await
}

pub(crate) fn ext_session(ext: &axum::http::Extensions) -> Result<Session, AppError> {
    ext.get::<Session>()
        .cloned()
        .ok_or(AppError(StatusCode::UNAUTHORIZED, "login required".into()))
}

pub(crate) fn require_edit(session: &Session) -> Result<(), AppError> {
    if session.role.can_edit() {
        Ok(())
    } else {
        Err(AppError(
            StatusCode::FORBIDDEN,
            "viewers cannot change the tree".into(),
        ))
    }
}

pub(crate) fn require_admin(session: &Session) -> Result<(), AppError> {
    if session.role == Role::Admin {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "admin only".into()))
    }
}

#[derive(serde::Deserialize)]
pub struct LoginForm {
    pub username: String,
    pub password: String,
}

pub async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(s) = session_of(&state, &headers).await {
        let target = if s.must_change_password {
            "/account/settings"
        } else {
            "/"
        };
        return Redirect::to(target).into_response();
    }
    render_login_page(None, "")
}

pub fn render_login_page(error: Option<&str>, username: &str) -> Response {
    let tpl = LoginTpl { error, username };
    let body = match tpl.render() {
        Ok(body) => body,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let (status, html) = Layout::render_anonymous("", "", false, "Sign in", body, None);
    html_response(status, html)
}

pub async fn login_submit(State(state): State<AppState>, Form(form): Form<LoginForm>) -> Response {
    let uname = form.username.trim().to_string();
    let result = match state.db.authenticate(&uname, &form.password).await {
        Ok(Some(session)) => match state.db.create_session(session.user_id).await {
            Ok(token) => {
                let target = if session.must_change_password {
                    "/account/settings"
                } else {
                    "/"
                };
                let mut resp = Redirect::to(target).into_response();
                resp.headers_mut().insert(
                    header::SET_COOKIE,
                    header::HeaderValue::from_str(&set_cookie(&token, Some(14 * 24 * 3600)))
                        .expect("valid cookie"),
                );
                return resp;
            }
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("db error: {e}")).into_response(),
        },
        Ok(None) => {
            let body = LoginTpl {
                error: Some("Invalid username or password"),
                username: &uname,
            };
            let html = match body.render() {
                Ok(html) => html,
                Err(e) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
                }
            };
            let (_, html) = Layout::render_anonymous("", "", false, "Sign in", html, None);
            html_response(StatusCode::UNAUTHORIZED, html)
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("db error: {e}")).into_response(),
    };
    result
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_token(&headers) {
        let _ = state.db.delete_session(&token).await;
    }
    let mut resp = Redirect::to("/login").into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        header::HeaderValue::from_static("sid=; Path=/; Max-Age=0"),
    );
    resp
}
