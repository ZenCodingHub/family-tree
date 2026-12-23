//! Application-wide error type.

use askama::Template;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::templates::{ErrorPage, assets, html_response, robots_directive};

pub(crate) type AppResult<T> = Result<T, AppError>;

pub(crate) struct AppError(pub StatusCode, pub String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            tracing::error!("app error: {}", self.1);
        }
        let html = ErrorPage {
            title: format!("{} {}", self.0.as_u16(), status_text(self.0)),
            message: self.1,
            style_css: assets::STYLE_CSS,
            favicon_ico: assets::FAVICON_ICO,
            robots: robots_directive(),
        }
        .render()
        .unwrap_or_else(|_| "<p>Something went wrong.</p>".to_string());
        html_response(self.0, html)
    }
}

fn status_text(code: StatusCode) -> &'static str {
    match code {
        StatusCode::BAD_REQUEST => "Bad Request",
        StatusCode::UNAUTHORIZED => "Not Signed In",
        StatusCode::FORBIDDEN => "Not Allowed",
        StatusCode::NOT_FOUND => "Not Found",
        StatusCode::UNPROCESSABLE_ENTITY => "Cannot Save",
        _ => "Error",
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

pub(crate) fn template_error<E: std::fmt::Display>(e: E) -> AppError {
    AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
