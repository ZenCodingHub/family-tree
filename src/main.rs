mod account;
mod admin;
mod api;
mod auth;
mod config;
mod db;
mod edit;
mod error;
mod gedcom;
mod helpers;
mod invite;
mod misc;
mod templates;
mod tree;

use std::sync::Arc;

use axum::{
    Router,
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use chrono::Utc;
use cron_tab::AsyncCron;
use tokio::signal;

use crate::config::APP_VERSION;
use account::{password_page, password_submit, settings_page, settings_submit};
use admin::{
    admin_audit_page, admin_clear_tree, admin_create_invite, admin_create_user, admin_delete_user,
    admin_import_gedcom, admin_page, admin_reset_password, admin_revoke_invite, download_gedcom,
};
use api::{api_people, tree_full, tree_node};
use auth::{auth_middleware, login_page, login_submit, logout};
use db::Db;
use edit::{
    add_person, edit_family_page, edit_family_submit, edit_person_page, edit_person_submit,
    new_family, new_person_form,
};
use gedcom::Store;
use invite::{invite_signup_page, invite_signup_submit};
use misc::{health, robots_txt, serve_static};
use tree::{delete_person, family, index, person, roots};

// ---------------------------------------------------------------- state

#[derive(Clone)]
struct AppState {
    pub db: Arc<Db>,
    pub store: Arc<Store>,
}

// ---------------------------------------------------------------- shutdown

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal;

        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    println!("Shutdown signal received, starting graceful shutdown");
}

// ---------------------------------------------------------------- main

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();
    dotenvy::dotenv().ok();

    let config = crate::config::get();

    let data_folder = config.data_folder.clone();
    if !data_folder.exists() {
        std::fs::create_dir_all(&data_folder)?;
    }
    let db_name = &config.db_name;
    let db_path = data_folder.join(db_name);
    let ged_name = &config.ged_name;
    let ged_path = data_folder.join(ged_name);

    let db = Db::connect(&db_path.to_string_lossy().as_ref()).await?;

    let store = Store::load(ged_path.to_string_lossy().as_ref()).await?;
    let state = AppState { db, store };

    // Audit/invite retention window in days (env AUDIT_RETENTION, default 7).
    let audit_retention: i64 = config.audit_retention_days;

    // Hourly housekeeping: prune audit rows and long-revoked invite links
    // older than the retention window, plus expired sessions.
    // (sec min hour day month weekday year)
    let mut cron = AsyncCron::new(Utc);
    cron.add_fn("0 0 * * * * *", {
        let db = state.db.clone();
        move || {
            let db = db.clone();
            async move {
                if let Err(e) = db.run_maintenance(audit_retention).await {
                    tracing::warn!("hourly maintenance failed: {e:#}");
                }
            }
        }
    })
    .await?;
    cron.start().await;

    let protected = Router::new()
        .route("/", get(index))
        .route("/p/new", get(new_person_form).post(add_person))
        .route("/p/{id}", get(person))
        .route("/p/{id}/delete", post(delete_person))
        .route(
            "/p/{id}/edit",
            get(edit_person_page).post(edit_person_submit),
        )
        .route("/f/{id}", get(family))
        .route(
            "/f/{id}/edit",
            get(edit_family_page).post(edit_family_submit),
        )
        .route("/f/new", post(new_family))
        .route(
            "/account/password",
            get(password_page).post(password_submit),
        )
        .route("/roots", get(roots))
        .route(
            "/account/settings",
            get(settings_page).post(settings_submit),
        )
        .route("/tree/node/{id}", get(tree_node))
        .route("/tree/full", get(tree_full))
        .route("/api/people", get(api_people))
        .route("/admin", get(admin_page))
        .route("/admin/users", post(admin_create_user))
        .route("/admin/users/delete", post(admin_delete_user))
        .route("/admin/users/password", post(admin_reset_password))
        .route("/admin/audit", get(admin_audit_page))
        .route("/admin/invites", post(admin_create_invite))
        .route("/admin/invites/revoke", post(admin_revoke_invite))
        .route("/admin/gedcom", post(admin_import_gedcom))
        .route("/admin/gedcom/clear", post(admin_clear_tree))
        .route("/admin/gedcom", get(download_gedcom))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state.clone());

    let app = Router::new()
        .route("/login", get(login_page).post(login_submit))
        .route(
            "/invite/{token}",
            get(invite_signup_page).post(invite_signup_submit),
        )
        .route("/logout", get(logout))
        .route("/healthz", get(health))
        .route("/robots.txt", get(robots_txt))
        .merge(protected)
        .route("/static/{*file}", get(serve_static))
        .fallback(|| async { (StatusCode::NOT_FOUND, "not found") })
        .with_state(state);

    let port = crate::config::get().port;
    let host = crate::config::get().host.clone();
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}")).await?;
    tracing::info!("version {APP_VERSION}, listening on http://{host}:{port}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            shutdown_signal().await;
        })
        .await?;
    Ok(())
}
