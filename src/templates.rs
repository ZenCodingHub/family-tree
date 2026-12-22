use askama::Template;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::{
    db::Session,
    gedcom::{FamilyRec, Person},
};

/// Content-hashed asset URLs (fingerprints emitted by build.rs).
pub mod assets {
    pub const STYLE_CSS: &str = concat!("/static/", env!("ASSET_STYLE_CSS"));
    pub const FAVICON_ICO: &str = concat!("/static/", env!("ASSET_FAVICON_ICO"));
    pub const APP_JS: &str = concat!("/static/", env!("ASSET_APP_JS"));
    pub const TREE_JS: &str = concat!("/static/", env!("ASSET_TREE_JS"));
}

/// Whether the site footer should be rendered (`DISABLE_FOOTER`).
pub fn show_footer() -> bool {
    crate::config::get().show_footer
}

/// Robots directives for rendered HTML pages (meta tag and header value).
/// Search-engine indexing is blocked by default; opt in with
/// `ALLOW_SEARCH_ENGINES`.
pub fn robots_directive() -> &'static str {
    if crate::config::get().allow_search_engines {
        "index, follow"
    } else {
        "noindex, nofollow"
    }
}

#[derive(Template)]
#[template(path = "layout.html")]
pub struct Layout {
    signed_in: bool,
    username: String,
    role: String,
    must_change: bool,
    title: String,
    content: String,
    flash: Option<String>,
    style_css: &'static str,
    favicon_ico: &'static str,
    app_js: &'static str,
    robots: &'static str,
    show_footer: bool,
}

impl Layout {
    pub fn render(session: &Session, title: &str, body: String, flash: Option<String>) -> Response {
        let (status, html) = Self::render_anonymous(
            &session.username,
            session.role.as_str(),
            session.must_change_password,
            title,
            body,
            flash,
        );
        html_response(status, html)
    }

    /// Layout for pages served without an authenticated session (e.g. login).
    pub fn render_anonymous(
        username: &str,
        role: &str,
        must_change: bool,
        title: &str,
        body: String,
        flash: Option<String>,
    ) -> (StatusCode, String) {
        let html = Self {
            signed_in: !username.is_empty(),
            username: username.to_string(),
            role: role.to_string(),
            must_change,
            title: title.to_string(),
            content: body,
            flash,
            style_css: assets::STYLE_CSS,
            favicon_ico: assets::FAVICON_ICO,
            app_js: assets::APP_JS,
            robots: robots_directive(),
            show_footer: show_footer(),
        };
        match html.render() {
            Ok(html) => (StatusCode::OK, html),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
}

/// Build an HTML response with the correct content type. SSR pages are marked
/// non-cacheable (`no-store, must-revalidate`) so browsers and edge caches
/// (e.g. Cloudflare) never serve stale HTML referencing outdated asset URLs.
/// `X-Robots-Tag` mirrors the in-page robots meta tag: search engines are
/// blocked by default unless `ALLOW_SEARCH_ENGINES` is set.
pub fn html_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-cache, no-store, must-revalidate"),
            ("pragma", "no-cache"),
            ("x-robots-tag", robots_directive()),
        ],
        html,
    )
        .into_response()
}

#[derive(Template)]
#[template(path = "login.html")]
pub struct LoginTpl<'a> {
    pub error: Option<&'a str>,
    pub username: &'a str,
}

#[derive(Template)]
#[template(path = "tree.html")]
pub struct TreeTpl {
    pub signed_in: bool,
    pub username: String,
    pub role: String,
    pub must_change: bool,
    pub base_person_id: String,
    pub style_css: &'static str,
    pub favicon_ico: &'static str,
    pub app_js: &'static str,
    pub tree_js: &'static str,
    pub robots: &'static str,
    pub show_footer: bool,
}

#[derive(Template)]
#[template(path = "roots.html")]
pub struct RootsTpl {
    pub roots: Vec<RootInfo>,
}

#[derive(Clone)]
pub struct RootInfo {
    pub family_id: String,
    pub title: String,
    pub member_count: usize,
}

#[derive(Template)]
#[template(path = "person.html")]
pub struct PersonTpl {
    pub session_role: String,
    pub ind: Person,
    pub father: Option<IndRef>,
    pub mother: Option<IndRef>,
    pub spouse_names: Vec<IndRef>,
    pub sibling_names: Vec<IndRef>,
    pub child_names: Vec<IndRef>,
}

#[derive(Clone)]
pub struct IndRef {
    pub id: String,
    pub name: String,
    pub detail: String,
}

#[derive(Template)]
#[template(path = "family.html")]
pub struct FamilyTpl {
    pub session_role: String,
    pub fam: FamilyRec,
    pub husband: Option<IndRef>,
    pub wife: Option<IndRef>,
    pub children: Vec<IndRef>,
}

#[derive(Template)]
#[template(path = "edit_person.html")]
pub struct EditPersonTpl {
    pub error: Option<String>,
    pub ind: Person,
    pub people: Vec<IndRef>,
    pub spouse_name: Option<String>,
    pub parent_father_name: Option<String>,
    pub parent_mother_name: Option<String>,
    /// Current relation ids, pre-selected in the bootstrap-select pickers.
    pub parent_father_id: String,
    pub parent_mother_id: String,
    pub spouse_id: String,
    /// Existing children (as spouse-parent), pre-selected in the Child picker.
    pub child_ids: Vec<String>,
}

impl EditPersonTpl {
    pub fn is_child(&self, id: &str) -> bool {
        self.child_ids.iter().any(|c| c == id)
    }
}

#[derive(Template)]
#[template(path = "edit_family.html")]
pub struct EditFamilyTpl {
    pub error: Option<String>,
    pub fam: FamilyRec,
    pub husbies: Vec<IndRef>,
    pub wifes: Vec<IndRef>,
    pub children: Vec<IndRef>,
    pub available_people: Vec<IndRef>,
}

#[derive(Template)]
#[template(path = "password.html")]
pub struct PasswordTpl {
    pub forced: bool,
    pub error: Option<String>,
}

#[derive(Template)]
#[template(path = "admin.html")]
pub struct AdminTpl<'a> {
    pub session: &'a Session,
    pub flash: Option<String>,
    pub error: Option<String>,
    pub users: Vec<(i64, String, String, bool, Option<String>)>,
    pub invites: Vec<(String, String, bool, String)>,
    pub people: Vec<IndRef>,
}

#[derive(Template)]
#[template(path = "audit.html")]
pub struct AuditTpl {
    pub entries: Vec<crate::db::AuditEntry>,
    pub page: u32,
    pub pages: u32,
    pub total: u64,
}

#[derive(Template)]
#[template(path = "error.html")]
pub struct ErrorPage {
    pub title: String,
    pub message: String,
    pub style_css: &'static str,
    pub favicon_ico: &'static str,
    pub robots: &'static str,
}

#[derive(Template)]
#[template(path = "invite.html")]
pub struct InviteSignupTpl {
    pub token: String,
    pub role_label: &'static str,
    pub error: Option<String>,
    pub username: String,
    pub people: Vec<IndRef>,
}

#[derive(Template)]
#[template(path = "settings.html")]
pub struct SettingsTpl {
    pub forced: bool,
    pub error: Option<String>,
    pub info: Option<String>,
    pub base_person: Option<String>,
    pub base_person_name: Option<String>,
    pub people: Vec<IndRef>,
}
