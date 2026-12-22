mod config;
mod db;
mod gedcom;
mod templates;

use rand::seq::IteratorRandom;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::signal;

use askama::Template;
use axum::{
    Router,
    extract::{Extension, Form, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::Utc;
use cron_tab::AsyncCron;
use db::{Db, Role, Session};
use gedcom::{FamilyRec, Person, Store, Tree, remove_individual};
use serde::Serialize;

use crate::templates::{
    AdminTpl, AuditTpl, EditFamilyTpl, EditPersonTpl, FamilyTpl, IndRef, Layout, LoginTpl,
    PasswordTpl, PersonTpl, RootInfo, RootsTpl, TreeTpl, html_response,
};

/// Build version embedded at Docker build time (ARG APP_VERSION=${{ github.sha }}).
pub const APP_VERSION: &str = match option_env!("APP_VERSION") {
    Some(v) => v,
    None => "development",
};

type AppResult<T> = Result<T, AppError>;

struct AppError(StatusCode, String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            tracing::error!("app error: {}", self.1);
        }
        let html = ErrorPage {
            title: format!("{} {}", self.0.as_u16(), status_text(self.0)),
            message: self.1,
            style_css: templates::assets::STYLE_CSS,
            favicon_ico: templates::assets::FAVICON_ICO,
            robots: templates::robots_directive(),
        }
        .render()
        .unwrap_or_else(|_| "<p>Something went wrong.</p>".to_string());
        templates::html_response(self.0, html)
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

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    title: String,
    message: String,
    style_css: &'static str,
    favicon_ico: &'static str,
    robots: &'static str,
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

fn template_error<E: std::fmt::Display>(e: E) -> AppError {
    AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

// ---------------------------------------------------------------- state

#[derive(Clone)]
struct AppState {
    db: Arc<Db>,
    store: Arc<Store>,
}

// ---------------------------------------------------------------- helpers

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

fn set_cookie(token: &str, max_age: Option<i64>) -> String {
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
async fn auth_middleware(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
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

fn ext_session(ext: &axum::http::Extensions) -> Result<Session, AppError> {
    ext.get::<Session>()
        .cloned()
        .ok_or(AppError(StatusCode::UNAUTHORIZED, "login required".into()))
}

fn require_edit(session: &Session) -> Result<(), AppError> {
    if session.role.can_edit() {
        Ok(())
    } else {
        Err(AppError(
            StatusCode::FORBIDDEN,
            "viewers cannot change the tree".into(),
        ))
    }
}

fn require_admin(session: &Session) -> Result<(), AppError> {
    if session.role == Role::Admin {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "admin only".into()))
    }
}

fn norm_xref(id: &str) -> String {
    id.trim().trim_matches('@').to_string()
}

fn ind_ref(tree: &Tree, id: &str) -> IndRef {
    tree.ind(id)
        .map(|p| IndRef {
            id: id.to_string(),
            name: p.name(),
            detail: p.birt_date.clone().unwrap_or_else(|| {
                if p.is_alive() {
                    "living".into()
                } else {
                    "deceased".into()
                }
            }),
        })
        .unwrap_or_else(|| IndRef {
            id: id.to_string(),
            name: format!("(unknown: {id})"),
            detail: String::new(),
        })
}

fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn parse_sex(s: &str) -> Option<char> {
    match s.trim() {
        "M" => Some('M'),
        "F" => Some('F'),
        "X" => Some('X'),
        _ => None,
    }
}

// ---------------------------------------------------------------- auth routes

#[derive(serde::Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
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

fn render_login_page(error: Option<&str>, username: &str) -> Response {
    let tpl = LoginTpl { error, username };
    let body = match tpl.render() {
        Ok(body) => body,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let (status, html) = Layout::render_anonymous("", "", false, "Sign in", body, None);
    html_response(status, html)
}

async fn login_submit(State(state): State<AppState>, Form(form): Form<LoginForm>) -> Response {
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

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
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

#[derive(serde::Deserialize)]
struct AdminVerifyForm {
    password: String,
}

// ---------------------------------------------------------------- tree routes

async fn index(State(state): State<AppState>, ext: axum::http::Extensions) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let tree = state.store.tree().await;

    let base_raw = state.db.base_person(session.user_id).await?;
    let base_person_id = base_raw
        .as_deref()
        .map(|b| b.trim().trim_matches('@').to_string())
        .filter(|b| tree.ind(b).is_some())
        .unwrap_or_default();

    let body = TreeTpl {
        signed_in: true,
        username: session.username.clone(),
        role: session.role.as_str().to_string(),
        must_change: session.must_change_password,
        base_person_id,
        style_css: crate::templates::assets::STYLE_CSS,
        favicon_ico: crate::templates::assets::FAVICON_ICO,
        app_js: crate::templates::assets::APP_JS,
        tree_js: crate::templates::assets::TREE_JS,
        robots: crate::templates::robots_directive(),
        show_footer: crate::templates::show_footer(),
    }
    .render()
    .map_err(template_error)?;
    Ok(html_response(StatusCode::OK, body))
}

/// Descendants of a family, including spouses and descendants of later marriages.
fn descendant_ids(tree: &Tree, fam: &FamilyRec) -> HashSet<String> {
    let mut members = HashSet::new();
    let mut visited_families = HashSet::new();
    let mut queue: Vec<String> = fam
        .husband
        .iter()
        .chain(fam.wife.iter())
        .chain(fam.children.iter())
        .cloned()
        .collect();

    while let Some(id) = queue.pop() {
        if !tree.individuals.contains_key(&id) || !members.insert(id.clone()) {
            continue;
        }
        for spouse_family in tree.parent_families(&id) {
            if !visited_families.insert(spouse_family.id.clone()) {
                continue;
            }
            queue.extend(
                spouse_family
                    .husband
                    .iter()
                    .chain(spouse_family.wife.iter())
                    .chain(spouse_family.children.iter())
                    .cloned(),
            );
        }
    }
    members
}

async fn person(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let tree = state.store.tree().await;
    let ind_id = norm_xref(&id);
    let Some(ind) = tree.ind(&ind_id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "person not found".into()));
    };
    let fams: Vec<&FamilyRec> = tree.child_families(&ind_id);
    let father = fams
        .first()
        .and_then(|f| f.husband.as_deref())
        .map(|fid| ind_ref(&tree, fid));
    let mother = fams
        .first()
        .and_then(|f| f.wife.as_deref())
        .map(|fid| ind_ref(&tree, fid));
    let spouse_names: Vec<IndRef> = tree
        .parent_families(&ind_id)
        .into_iter()
        .flat_map(|f| {
            f.husband
                .iter()
                .chain(f.wife.iter())
                .filter(|s| s.as_str() != ind_id.as_str())
        })
        .map(|s| ind_ref(&tree, s))
        .collect();
    let mut sibling_names: Vec<IndRef> = fams
        .iter()
        .flat_map(|f| f.children.iter())
        .filter(|c| c.as_str() != ind_id.as_str())
        .map(|c| ind_ref(&tree, c))
        .collect();
    sibling_names.sort_by(|a, b| a.name.cmp(&b.name));
    let mut child_names: Vec<IndRef> = tree
        .parent_families(&ind_id)
        .into_iter()
        .flat_map(|f| f.children.iter())
        .map(|c| ind_ref(&tree, c))
        .collect();
    child_names.sort_by(|a, b| a.name.cmp(&b.name));

    let body = PersonTpl {
        session_role: session.role.as_str().to_string(),
        ind: ind.clone(),
        father,
        mother,
        spouse_names,
        sibling_names,
        child_names,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, &ind.name(), body, None))
}

async fn family(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let tree = state.store.tree().await;
    let fam_id = norm_xref(&id);
    let Some(fam) = tree.fam(&fam_id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "family not found".into()));
    };
    let mut children: Vec<IndRef> = fam.children.iter().map(|c| ind_ref(&tree, c)).collect();
    children.sort_by(|a, b| a.name.cmp(&b.name));
    let body = FamilyTpl {
        session_role: session.role.as_str().to_string(),
        fam: fam.clone(),
        husband: fam.husband.as_deref().map(|i| ind_ref(&tree, i)),
        wife: fam.wife.as_deref().map(|i| ind_ref(&tree, i)),
        children,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "FamilyRec", body, None))
}

async fn roots(State(state): State<AppState>, ext: axum::http::Extensions) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    roots_page(&state, &session, None).await
}

/// Render the roots listing, optionally carrying a flash message (used after
/// mutations such as deleting a person).
async fn roots_page(
    state: &AppState,
    session: &Session,
    flash: Option<String>,
) -> AppResult<Response> {
    let tree = state.store.tree().await;
    // Roots: families where neither spouse has parents in this tree.
    let mut roots = Vec::new();
    for fam in tree.families.values() {
        let spouse_rooted = |id: &Option<String>| -> bool {
            id.as_ref()
                .map(|i| !tree.parents_of.contains_key(i))
                .unwrap_or(true)
        };
        if spouse_rooted(&fam.husband) && spouse_rooted(&fam.wife) {
            let title = format!(
                "{} & {}",
                fam.husband
                    .as_deref()
                    .and_then(|i| tree.ind(i))
                    .map(|i| i.name())
                    .unwrap_or_else(|| "?".into()),
                fam.wife
                    .as_deref()
                    .and_then(|i| tree.ind(i))
                    .map(|i| i.name())
                    .unwrap_or_else(|| "?".into()),
            );
            let members = descendant_ids(&tree, fam);
            roots.push(RootInfo {
                family_id: fam.id.clone(),
                title,
                member_count: members.len(),
            });
        }
    }
    roots.sort_by(|a, b| b.member_count.cmp(&a.member_count));
    let body = RootsTpl { roots }.render().map_err(template_error)?;
    Ok(Layout::render(session, "RootFamilies", body, flash))
}

/// Delete a person from the GEDCOM. Their relationship links (parents,
/// spouses, children) are cleaned up and any family left without members is
/// removed with them.
async fn delete_person(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let ind_id = norm_xref(&id);
    let ok = {
        let ind_id = ind_id.clone();
        state
            .store
            .mutate(move |tree| remove_individual(tree, &ind_id))
            .await?
    };
    if !ok {
        return Err(AppError(StatusCode::NOT_FOUND, "person not found".into()));
    }
    tracing::info!("deleted person {ind_id}");
    state
        .db
        .audit_for(
            &session,
            "tree.edit",
            Some(ind_id.as_str()),
            Some("deleted person"),
            if ok { "success" } else { "failure" },
        )
        .await;
    roots_page(&state, &session, Some(format!("{ind_id} deleted."))).await
}

// ---------------------------------------------------------------- edit routes

#[derive(serde::Deserialize)]
struct PersonForm {
    given: String,
    surname: String,
    sex: String,
    birt_year: String,
    birt_note: String,
    death_year: String,
    death_note: String,
    note: String,
    /// Family this person belongs to as a child ("new" = create one from the
    /// parent dropdowns below, or an existing family id).
    #[serde(default)]
    famc: String,
    /// Parent-relationship selects (used when famc == "new" or to add a
    /// parent-family for this person).
    #[serde(default)]
    parent_father: String,
    #[serde(default)]
    parent_mother: String,
    /// Spouse of this person ("new" = create a family with this spouse).
    #[serde(default)]
    spouse: String,
    /// Children: a multi-select posted as repeated `add_child` fields or a
    /// comma/space-separated list. Each selected child is placed in a family
    /// with this person as parent.
    #[serde(default, deserialize_with = "deserialize_multi")]
    add_child: Vec<String>,
}

/// Deserialize a multi-value form field posted as a single string, splitting
/// on commas/spaces. (Bootstrap-select `multiple` normally posts repeated
/// fields, but urlencoded collapses those to the last value, so the frontend
/// joins the selection into one comma-separated field.)
fn deserialize_multi<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = <Option<String> as serde::Deserialize>::deserialize(d)?;
    Ok(match s {
        None => Vec::new(),
        Some(s) => s
            .split([',', ' ', '\t'])
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(|p| p.to_string())
            .collect(),
    })
}

/// Resolve a person-select value: "" -> None, "new" is invalid here,
/// otherwise a normalized existing-or-empty id.
fn sel_person(v: &str) -> Option<String> {
    let v = norm_xref(v);
    if v.is_empty() || v == "new" {
        None
    } else {
        Some(v)
    }
}

/// All people as (id, name) sorted by name, for the relationship dropdowns.
fn people_options(tree: &Tree) -> Vec<IndRef> {
    let mut v: Vec<IndRef> = tree
        .individuals
        .values()
        .map(|p| IndRef {
            id: p.id.clone(),
            name: p.name(),
            detail: p.birt_date.clone().unwrap_or_default(),
        })
        .collect();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    v
}

/// Next free xref id in the given namespace: 'I' for individuals, 'F' for
/// families. Each namespace is checked on its own so a new individual can
/// never collide with an existing (or vice versa).
fn next_free(tree: &Tree, prefix: char) -> String {
    let mut n = 1u32;
    loop {
        let cand = format!("{prefix}{n}");
        let taken = match prefix {
            'I' => tree.individuals.contains_key(&cand),
            _ => tree.families.contains_key(&cand),
        };
        if !taken {
            return cand;
        }
        n += 1;
    }
}

/// Apply the relationship selections (parents / spouse / child) to a freshly
/// built or edited individual. `nid` is the person being saved.
/// Err(msg) when a referenced person/family does not exist.
fn apply_relations(tree: &mut Tree, nid: &str, form: &PersonForm) -> Result<(), String> {
    // --- parents (child-family) ---
    let father = sel_person(&form.parent_father);
    let mother = sel_person(&form.parent_mother);
    if let Some(p) = &father {
        if !tree.individuals.contains_key(p) {
            return Err(format!("unknown father: {p}"));
        }
    }
    if let Some(p) = &mother {
        if !tree.individuals.contains_key(p) {
            return Err(format!("unknown mother: {p}"));
        }
    }
    // Resolve which parents-families should link `nid` after this save:
    //  * picking a father/mother merges into an existing family with the same
    //    parent pair instead of stacking another one (re-saving an unchanged
    //    form must stay a no-op, and an already-linked pair is preserved);
    //  * an empty select list without famc leaves the existing links alone, so
    //    a plain info edit can never silently re-parent someone.
    let old_parent_fams: Vec<String> = tree
        .child_of
        .get(nid)
        .map(|v| v.clone())
        .unwrap_or_default();

    enum ParentLink {
        /// Leave every existing parents-family untouched.
        Keep,
        /// Link via a family with exactly this parent pair, creating one if
        /// none of the existing links match.
        Pair(Option<String>, Option<String>),
        /// Link exactly this existing family (chosen by id from the form).
        Exact(String),
    }

    let famc = norm_xref(&form.famc);
    let link = match famc.as_str() {
        "new" => ParentLink::Pair(father, mother),
        "" => {
            if father.is_some() || mother.is_some() {
                ParentLink::Pair(father, mother)
            } else {
                ParentLink::Keep
            }
        }
        other => {
            if !tree.families.contains_key(other) {
                return Err("unknown or invalid person in relationships".into());
            }
            ParentLink::Exact(other.to_string())
        }
    };

    // Which families survive this save, given the requested link.
    let mut keep: Vec<String> = Vec::new();
    match &link {
        ParentLink::Keep => keep.extend(old_parent_fams.iter().cloned()),
        ParentLink::Exact(fam_id) => keep.push(fam_id.clone()),
        ParentLink::Pair(h, w) => {
            let reuse = old_parent_fams.iter().find(|fid| {
                tree.fam(fid)
                    .is_some_and(|f| &f.husband == h && &f.wife == w)
            });
            match reuse {
                Some(fid) => keep.push(fid.clone()),
                None => {
                    let fam_id = next_free(tree, 'F');
                    tree.families.insert(
                        fam_id.clone(),
                        FamilyRec {
                            id: fam_id.clone(),
                            husband: h.clone(),
                            wife: w.clone(),
                            marriage_date: None,
                            marriage_place: None,
                            children: Vec::new(),
                        },
                    );
                    keep.push(fam_id);
                }
            }
        }
    }

    // Detach from every family we are not keeping. A removed link leaves the
    // family intact (siblings/other parents still belong to it); the family is
    // deleted only when no spouses and no children remain in it.
    for fam_id in &old_parent_fams {
        if keep.contains(fam_id) {
            continue;
        }
        if let Some(f) = tree.families.get_mut(fam_id) {
            f.children.retain(|c| c != nid);
            if f.husband.is_none() && f.wife.is_none() && f.children.is_empty() {
                for p in tree.individuals.values_mut() {
                    p.fams.retain(|x| x != fam_id);
                }
                tree.families.remove(fam_id);
            }
        }
    }

    // Ensure the child link and spouse-side FAMS links exist on kept families.
    for fam_id in &keep {
        let parents: Vec<String> = match tree.fam(fam_id) {
            Some(f) => f.husband.iter().chain(f.wife.iter()).cloned().collect(),
            None => Vec::new(),
        };
        if let Some(f) = tree.families.get_mut(fam_id) {
            if !f.children.iter().any(|c| c == nid) {
                f.children.push(nid.to_string());
            }
        }
        for parent in parents {
            if let Some(p) = tree.individuals.get_mut(&parent) {
                if !p.fams.iter().any(|f| f == fam_id) {
                    p.fams.push(fam_id.clone());
                }
            }
        }
    }

    // The read model tracks a single primary FAMC per person; point it at one
    // of the linked families. Full membership lives in `tree.child_of`.
    if let Some(ind) = tree.individuals.get_mut(nid) {
        ind.famc = keep.first().cloned();
    }

    // --- spouse family ---
    let spouse = sel_person(&form.spouse);
    if let Some(sp) = spouse {
        if !tree.individuals.contains_key(&sp) {
            return Err("unknown or invalid person in relationships".into());
        }
        let female = tree.ind(nid).map(|p| p.sex) == Some(Some('F'));
        let (husb, wif) = if female {
            (Some(sp.clone()), Some(nid.to_string()))
        } else {
            (Some(nid.to_string()), Some(sp.clone()))
        };
        // Reuse an existing marriage family with the same pair instead of
        // stacking another one on every save.
        let existing = tree
            .parent_families(nid)
            .iter()
            .find(|f| {
                f.husband.as_deref() == husb.as_deref() && f.wife.as_deref() == wif.as_deref()
            })
            .map(|f| f.id.clone());
        match existing {
            Some(fam_id) => {
                for pid in [&husb, &wif].into_iter().flatten() {
                    if let Some(p) = tree.individuals.get_mut(pid) {
                        if !p.fams.iter().any(|f| f == &fam_id) {
                            p.fams.push(fam_id.clone());
                        }
                    }
                }
            }
            None => {
                let fam_id = next_free(tree, 'F');
                let fam = FamilyRec {
                    id: fam_id.clone(),
                    husband: husb.clone(),
                    wife: wif.clone(),
                    marriage_date: None,
                    marriage_place: None,
                    children: Vec::new(),
                };
                for pid in fam.husband.iter().chain(fam.wife.iter()) {
                    if let Some(p) = tree.individuals.get_mut(pid) {
                        if !p.fams.iter().any(|f| f == &fam_id) {
                            p.fams.push(fam_id.clone());
                        }
                    }
                }
                tree.families.insert(fam_id, fam);
            }
        }
    }

    // --- children: one family per selected child, with this person as parent ---
    for raw in &form.add_child {
        let cid = norm_xref(raw);
        if cid.is_empty() {
            continue;
        }
        if cid == nid || !tree.individuals.contains_key(&cid) {
            return Err("unknown or invalid person in relationships".into());
        }
        // Gender-aware parent placement.
        let (husb, wif) = if tree.ind(nid).map(|p| p.sex) == Some(Some('F')) {
            (None, Some(nid.to_string()))
        } else {
            (Some(nid.to_string()), None)
        };
        // Reuse an existing family with exactly these parents if this child is
        // already in it; otherwise attach to a single-parent family of this
        // person, creating one on first use. Never stack duplicates.
        let target = tree
            .child_of
            .get(&cid)
            .and_then(|fids| {
                fids.iter().find(|fid| {
                    tree.fam(fid).is_some_and(|f| {
                        f.husband.as_deref() == husb.as_deref()
                            && f.wife.as_deref() == wif.as_deref()
                    })
                })
            })
            .cloned();
        let fam_id = match target {
            Some(id) => id,
            None => {
                let fam_id = next_free(tree, 'F');
                let fam = FamilyRec {
                    id: fam_id.clone(),
                    husband: husb.clone(),
                    wife: wif.clone(),
                    marriage_date: None,
                    marriage_place: None,
                    children: Vec::new(),
                };
                tree.families.insert(fam_id.clone(), fam);
                fam_id
            }
        };
        if let Some(f) = tree.families.get_mut(&fam_id) {
            if !f.children.iter().any(|c| c == &cid) {
                f.children.push(cid.clone());
            }
        }
        for pid in [&husb, &wif].into_iter().flatten() {
            if let Some(p) = tree.individuals.get_mut(pid) {
                if !p.fams.iter().any(|f| f == &fam_id) {
                    p.fams.push(fam_id.clone());
                }
            }
        }
        if let Some(c) = tree.individuals.get_mut(&cid) {
            if c.famc.is_none() {
                c.famc = Some(fam_id.clone());
            }
        }
    }
    Ok(())
}

async fn new_person_form(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let tree = state.store.tree().await;
    let body = EditPersonTpl {
        error: None,
        ind: Person {
            id: String::new(),
            given: String::new(),
            surname: String::new(),
            sex: None,
            birt_date: None,
            birt_place: None,
            death_date: None,
            death_place: None,
            famc: None,
            fams: Vec::new(),
            note: None,
        },
        people: people_options(&tree),
        spouse_name: None,
        parent_father_name: None,
        parent_mother_name: None,
        parent_father_id: String::new(),
        parent_mother_id: String::new(),
        spouse_id: String::new(),
        child_ids: Vec::new(),
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "Add person", body, None))
}

async fn edit_person_page(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let tree = state.store.tree().await;
    let ind_id = norm_xref(&id);
    let Some(ind) = tree.ind(&ind_id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "person not found".into()));
    };
    let rel = current_relation_ids(&tree, &ind_id);
    let body = EditPersonTpl {
        error: None,
        ind: ind.clone(),
        people: people_options(&tree),
        spouse_name: current_spouse_name(&tree, &ind_id),
        parent_father_name: current_parent_name(&tree, &ind_id, true),
        parent_mother_name: current_parent_name(&tree, &ind_id, false),
        parent_father_id: rel.0.clone(),
        parent_mother_id: rel.1.clone(),
        spouse_id: rel.2.clone(),
        child_ids: current_child_ids(&tree, &ind_id),
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(
        &session,
        &format!("Edit {}", ind.name()),
        body,
        None,
    ))
}

/// Current relation ids for pre-selecting the edit-form dropdowns. A person may
/// be linked to several parents-families (one per FAMC); aggregate every
/// father/mother across them so re-opening the form shows what is actually
/// stored — and what gets merged back on save.
fn current_relation_ids(tree: &Tree, id: &str) -> (String, String, String) {
    let fams = tree.child_families(id);

    // Prefer a family that already has both parents; fall back to spreading
    // across all links when each family only carries one of the two.
    let mut father = String::new();
    let mut mother = String::new();
    if let Some(f) = fams
        .iter()
        .find(|f| f.husband.is_some() && f.wife.is_some())
    {
        father = f.husband.clone().unwrap_or_default();
        mother = f.wife.clone().unwrap_or_default();
    } else {
        for f in &fams {
            if father.is_empty() {
                father = f.husband.clone().unwrap_or_default();
            }
            if mother.is_empty() {
                mother = f.wife.clone().unwrap_or_default();
            }
        }
    }
    let spouse = tree
        .parent_families(id)
        .iter()
        .flat_map(|f| f.husband.iter().chain(f.wife.iter()))
        .find(|s| s.as_str() != id)
        .cloned()
        .unwrap_or_default();
    (father, mother, spouse)
}

/// Ids of people who are children of `id` in families where they are a spouse.
fn current_child_ids(tree: &Tree, id: &str) -> Vec<String> {
    tree.parent_families(id)
        .iter()
        .flat_map(|f| f.children.iter().cloned())
        .collect()
}

fn current_spouse_name(tree: &Tree, id: &str) -> Option<String> {
    tree.parent_families(id)
        .iter()
        .flat_map(|f| f.husband.iter().chain(f.wife.iter()))
        .find(|s| s.as_str() != id)
        .and_then(|s| tree.ind(s).map(|p| p.name()))
}

fn current_parent_name(tree: &Tree, id: &str, father: bool) -> Option<String> {
    // Scan every parents-family so the "Current" hint matches what the form
    // pre-selects even when several FAMC links exist.
    let pid = tree.child_families(id).iter().find_map(|f| {
        if father {
            f.husband.as_deref()
        } else {
            f.wife.as_deref()
        }
    })?;
    tree.ind(pid).map(|p| p.name())
}

async fn edit_person_submit(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
    Form(form): Form<PersonForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let ind_id = norm_xref(&id);
    let ind_id_for_closure = ind_id.clone();
    let rel_err: std::sync::Arc<std::sync::Mutex<Option<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let rel_slot = rel_err.clone();
    let ok = state
        .store
        .mutate(move |tree| {
            let Some(ind) = tree.individuals.get_mut(ind_id_for_closure.as_str()) else {
                return false;
            };
            ind.given = form.given.trim().to_string();
            ind.surname = form.surname.trim().to_string();
            ind.sex = parse_sex(&form.sex);
            ind.birt_date = merge_date(&form.birt_year, &form.birt_note);
            ind.birt_place = opt(&form.birt_note);
            ind.death_date = merge_date(&form.death_year, &form.death_note);
            ind.death_place = opt(&form.death_note);
            ind.note = opt(&form.note);
            match apply_relations(tree, ind_id_for_closure.as_str(), &form) {
                Ok(()) => true,
                Err(e) => {
                    *rel_slot.lock().unwrap() = Some(e);
                    false
                }
            }
        })
        .await
        .map_err(AppError::from)?;
    let rel_error = rel_err.lock().unwrap().take();
    state
        .db
        .audit_for(
            &session,
            "tree.edit",
            Some(ind_id.as_str()),
            Some("edited person and relationships"),
            if ok { "success" } else { "failure" },
        )
        .await;
    let flash = if !ok {
        rel_error
    } else {
        Some("Person saved and family_tree.ged updated.".to_string())
    };
    let tree = state.store.tree().await;
    let Some(ind) = tree.ind(&ind_id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "person not found".into()));
    };
    let rel = current_relation_ids(&tree, &ind_id);
    let body = EditPersonTpl {
        error: if ok {
            None
        } else {
            Some("Save failed (unknown person or family).".into())
        },
        ind: ind.clone(),
        people: people_options(&tree),
        spouse_name: current_spouse_name(&tree, &ind_id),
        parent_father_name: current_parent_name(&tree, &ind_id, true),
        parent_mother_name: current_parent_name(&tree, &ind_id, false),
        parent_father_id: rel.0.clone(),
        parent_mother_id: rel.1.clone(),
        spouse_id: rel.2.clone(),
        child_ids: current_child_ids(&tree, &ind_id),
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(
        &session,
        &format!("Edit {}", ind.name()),
        body,
        flash,
    ))
}

/// Combine the year select and the free-text note into one GEDCOM date value.
fn merge_date(year: &str, note: &str) -> Option<String> {
    let y = year.trim();
    let n = note.trim();
    match (y.is_empty(), n.is_empty()) {
        (true, true) => None,
        (false, true) => Some(y.to_string()),
        (true, false) => Some(n.to_string()),
        (false, false) => Some(format!("{n} {y}")),
    }
}

async fn add_person(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<PersonForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    if form.given.trim().is_empty() && form.surname.trim().is_empty() {
        return Ok((StatusCode::BAD_REQUEST, "Name is required").into_response());
    }
    let new_id = {
        let tree = state.store.tree().await;
        let mut n = 1u32;
        loop {
            let cand = format!("I{n}");
            if !tree.individuals.contains_key(&cand) {
                break cand;
            }
            n += 1;
        }
    };
    let redirect_path = format!("/p/{new_id}");
    let audit_target = new_id.clone();
    let rel_err: std::sync::Arc<std::sync::Mutex<Option<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let rel_slot = rel_err.clone();
    let ok = state
        .store
        .mutate(move |tree| {
            let nid = new_id;
            if tree.individuals.contains_key(&nid) {
                return false;
            }
            let ind = Person {
                id: nid.clone(),
                given: form.given.trim().to_string(),
                surname: form.surname.trim().to_string(),
                sex: parse_sex(&form.sex),
                birt_date: merge_date(&form.birt_year, &form.birt_note),
                birt_place: opt(&form.birt_note),
                death_date: merge_date(&form.death_year, &form.death_note),
                death_place: opt(&form.death_note),
                famc: None,
                fams: Vec::new(),
                note: opt(&form.note),
            };
            tree.individuals.insert(nid.clone(), ind);
            match apply_relations(tree, &nid, &form) {
                Ok(()) => true,
                Err(e) => {
                    *rel_slot.lock().unwrap() = Some(e);
                    false
                }
            }
        })
        .await
        .map_err(AppError::from)?;
    state
        .db
        .audit_for(
            &session,
            "tree.add_person",
            Some(audit_target.as_str()),
            None,
            if ok { "success" } else { "failure" },
        )
        .await;
    if ok {
        Ok(Redirect::to(&redirect_path).into_response())
    } else {
        let msg = rel_err
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| "could not add person".into());
        // Render the form again with the error instead of a bare 500.
        Err(AppError(StatusCode::UNPROCESSABLE_ENTITY, msg))
    }
}

#[derive(serde::Deserialize)]
struct FamilyForm {
    #[serde(default)]
    husband: String,
    #[serde(default)]
    wife: String,
    #[serde(default)]
    marriage_date: String,
    #[serde(default)]
    marriage_place: String,
    #[serde(default)]
    add_child: String,
    #[serde(default)]
    remove_child: Vec<String>,
    #[serde(default)]
    remove_husband: String,
    #[serde(default)]
    remove_wife: String,
}

fn available_people(tree: &Tree, fam: &FamilyRec) -> Vec<IndRef> {
    let mut v: Vec<IndRef> = tree
        .individuals
        .values()
        .filter(|i| {
            !fam.children.contains(&i.id)
                && fam.husband.as_deref() != Some(i.id.as_str())
                && fam.wife.as_deref() != Some(i.id.as_str())
        })
        .map(|i| IndRef {
            id: i.id.clone(),
            name: i.name(),
            detail: String::new(),
        })
        .collect();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    v
}

async fn edit_family_page(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let tree = state.store.tree().await;
    let fam_id = norm_xref(&id);
    let Some(fam) = tree.fam(&fam_id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "family not found".into()));
    };
    let body = EditFamilyTpl {
        error: None,
        fam: fam.clone(),
        husbies: fam.husband.iter().map(|h| ind_ref(&tree, h)).collect(),
        wifes: fam.wife.iter().map(|w| ind_ref(&tree, w)).collect(),
        children: fam.children.iter().map(|c| ind_ref(&tree, c)).collect(),
        available_people: available_people(&tree, fam),
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "Edit family", body, None))
}

async fn edit_family_submit(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
    Form(form): Form<FamilyForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let fam_id = norm_xref(&id);
    let ok = state
        .store
        .mutate(|tree| {
            let Some(fam) = tree.families.get_mut(&fam_id) else {
                return false;
            };
            fam.marriage_date = opt(&form.marriage_date);
            fam.marriage_place = opt(&form.marriage_place);
            if !form.remove_husband.trim().is_empty() {
                if let Some(h) = fam.husband.take() {
                    if let Some(i) = tree.individuals.get_mut(&h) {
                        i.fams.retain(|f| f != &fam_id);
                    }
                }
            }
            if !form.remove_wife.trim().is_empty() {
                if let Some(w) = fam.wife.take() {
                    if let Some(i) = tree.individuals.get_mut(&w) {
                        i.fams.retain(|f| f != &fam_id);
                    }
                }
            }
            if !form.husband.trim().is_empty() {
                let h = norm_xref(&form.husband);
                if !tree.individuals.contains_key(&h) {
                    return false;
                }
                fam.husband = Some(h.clone());
                if let Some(i) = tree.individuals.get_mut(&h) {
                    if !i.fams.contains(&fam_id) {
                        i.fams.push(fam_id.clone());
                    }
                }
            }
            if !form.wife.trim().is_empty() {
                let w = norm_xref(&form.wife);
                if !tree.individuals.contains_key(&w) {
                    return false;
                }
                fam.wife = Some(w.clone());
                if let Some(i) = tree.individuals.get_mut(&w) {
                    if !i.fams.contains(&fam_id) {
                        i.fams.push(fam_id.clone());
                    }
                }
            }
            for rc in &form.remove_child {
                let rc = norm_xref(rc);
                fam.children.retain(|c| *c != rc);
                if let Some(i) = tree.individuals.get_mut(&rc) {
                    if i.famc.as_deref() == Some(fam_id.as_str()) {
                        i.famc = None;
                    }
                }
            }
            if !form.add_child.trim().is_empty() {
                let c = norm_xref(&form.add_child);
                if !tree.individuals.contains_key(&c) || fam.children.contains(&c) {
                    return false;
                }
                fam.children.push(c.clone());
                if let Some(i) = tree.individuals.get_mut(&c) {
                    i.famc = Some(fam_id.clone());
                }
            }
            true
        })
        .await
        .map_err(AppError::from)?;
    state
        .db
        .audit_for(
            &session,
            "tree.family",
            Some(fam_id.as_str()),
            None,
            if ok { "success" } else { "failure" },
        )
        .await;
    let flash = ok.then(|| "Family saved and family_tree.ged updated.".to_string());
    let tree = state.store.tree().await;
    let Some(fam) = tree.fam(&fam_id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "family not found".into()));
    };
    let body = FamilyTpl {
        session_role: session.role.as_str().to_string(),
        fam: fam.clone(),
        husband: fam.husband.as_deref().map(|i| ind_ref(&tree, i)),
        wife: fam.wife.as_deref().map(|i| ind_ref(&tree, i)),
        children: fam.children.iter().map(|c| ind_ref(&tree, c)).collect(),
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "FamilyRec", body, flash))
}

#[derive(serde::Deserialize)]
struct NewFamilyForm {
    husband: String,
    wife: String,
}

async fn new_family(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Form(form): Form<NewFamilyForm>,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_edit(&session)?;
    let h = norm_xref(&form.husband);
    let w = norm_xref(&form.wife);
    if h.is_empty() && w.is_empty() {
        return Err(AppError(
            StatusCode::BAD_REQUEST,
            "need at least one spouse".into(),
        ));
    }
    {
        let tree = state.store.tree().await;
        if !h.is_empty() && !tree.individuals.contains_key(&h) {
            return Err(AppError(StatusCode::BAD_REQUEST, "unknown husband".into()));
        }
        if !w.is_empty() && !tree.individuals.contains_key(&w) {
            return Err(AppError(StatusCode::BAD_REQUEST, "unknown wife".into()));
        }
    }
    let fam_id = {
        let tree = state.store.tree().await;
        let mut n = 1u32;
        loop {
            let cand = format!("F{n}");
            if !tree.families.contains_key(&cand) {
                break cand;
            }
            n += 1;
        }
    };
    let redirect_path = format!("/f/{fam_id}");
    let audit_target = fam_id.clone();
    let ok = state
        .store
        .mutate(move |tree| {
            let fam_id2 = &fam_id;
            if tree.families.contains_key(fam_id2) {
                return false;
            }
            if !h.is_empty() {
                if let Some(i) = tree.individuals.get_mut(&h) {
                    if !i.fams.contains(fam_id2) {
                        i.fams.push(fam_id2.clone());
                    }
                }
            }
            if !w.is_empty() {
                if let Some(i) = tree.individuals.get_mut(&w) {
                    if !i.fams.contains(fam_id2) {
                        i.fams.push(fam_id2.clone());
                    }
                }
            }
            let fam = FamilyRec {
                id: fam_id2.clone(),
                husband: if h.is_empty() { None } else { Some(h.clone()) },
                wife: if w.is_empty() { None } else { Some(w.clone()) },
                marriage_date: None,
                marriage_place: None,
                children: Vec::new(),
            };
            tree.families.insert(fam_id2.clone(), fam);
            true
        })
        .await
        .map_err(AppError::from)?;
    state
        .db
        .audit_for(
            &session,
            "tree.add_family",
            Some(audit_target.as_str()),
            None,
            if ok { "success" } else { "failure" },
        )
        .await;
    if ok {
        Ok(Redirect::to(&redirect_path).into_response())
    } else {
        Err(AppError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create family".into(),
        ))
    }
}

// ---------------------------------------------------------------- password

#[derive(serde::Deserialize)]
struct PasswordForm {
    current: String,
    new: String,
    confirm: String,
}

async fn password_page(ext: axum::http::Extensions) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    let body = PasswordTpl {
        forced: session.must_change_password,
        error: None,
    }
    .render()
    .map_err(template_error)?;
    Ok(Layout::render(&session, "Change password", body, None))
}

async fn password_submit(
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

// ---------------------------------------------------------------- admin

async fn admin_page(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    require_admin(&session)?;
    admin_render(&state, &session, None, None).await
}

/// Render the admin page (user list + forms) with optional flash/error.
async fn admin_render(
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
struct CreateUserForm {
    username: String,
    password: String,
    role: String,
    #[serde(default)]
    must_change: String,
    #[serde(default)]
    base_person: String,
}

async fn admin_create_user(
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
struct DeleteUserForm {
    id: i64,
}

async fn admin_delete_user(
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
struct ResetPasswordForm {
    id: i64,
    password: String,
}

/// Admin-side password reset for any user. The target must change the
/// password again on their next login.
async fn admin_reset_password(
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
struct CreateInviteForm {
    role: String,
}

/// Admin creates an invite link (editor or viewer only). The flash carries
/// the full join URL so it can be shared immediately.
async fn admin_create_invite(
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
struct RevokeInviteForm {
    token: String,
}

/// Revoke a single invite link by token.
async fn admin_revoke_invite(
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
async fn admin_audit_page(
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

// ---------------------------------------------------------------- invite signup (public)

#[derive(Template)]
#[template(path = "invite.html")]
struct InviteSignupTpl {
    token: String,
    role_label: &'static str,
    error: Option<String>,
    username: String,
    people: Vec<IndRef>,
}

fn render_invite_page(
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
async fn invite_signup_page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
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
struct InviteSignupForm {
    token: String,
    username: String,
    password: String,
    #[serde(default)]
    base_person: String,
}

/// POST /invite/{token} — validate username/password/base person, create the
/// account with the invite's role (forced password change), then sign them in.
async fn invite_signup_submit(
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

#[derive(serde::Deserialize)]
struct ImportGedcomForm {
    gedcom: String,
}

/// Replace the current GEDCOM with user-supplied text. The import is parsed
/// before anything is written, so invalid input leaves the tree untouched.
async fn admin_import_gedcom(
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
async fn download_gedcom(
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
async fn admin_clear_tree(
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

// ---------------------------------------------------------------- tree data (for D3)

/// Compute the current age from a GEDCOM birth date (best effort: first
/// four-digit year in the string).
fn age_from_birt(birt: &str) -> String {
    let year = birt
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|p| p.parse::<i32>().ok())
        .find(|y| (1000..=3000).contains(y));
    match year {
        Some(y) => {
            let now = chrono::Utc::now()
                .format("%Y")
                .to_string()
                .parse::<i32>()
                .unwrap_or(y);
            format!("{}", (now - y).max(0))
        }
        None => String::new(),
    }
}

fn married_of(tree: &Tree, id: &str) -> bool {
    tree.spouse_of.contains_key(id) && !tree.parent_families(id).is_empty()
}

fn birth_line(p: &Person) -> String {
    match &p.birt_date {
        Some(d) if !d.trim().is_empty() => format!("b. {d}"),
        _ => String::new(),
    }
}

/// One person card in the interactive tree.
#[derive(serde::Serialize)]
struct NodeJson {
    id: String,
    name: String,
    sex: Option<char>,
    birth: String,
    age: String,
    deceased: bool,
    married: bool,
    link: String,
}

fn node_json(tree: &Tree, id: &str) -> Option<NodeJson> {
    let p = tree.ind(id)?;
    Some(NodeJson {
        id: p.id.clone(),
        name: p.name(),
        sex: p.sex,
        birth: birth_line(p),
        age: p
            .birt_date
            .as_deref()
            .map(age_from_birt)
            .unwrap_or_default(),
        deceased: !p.is_alive(),
        married: married_of(tree, id),
        link: format!("/p/{}", p.id),
    })
}

/// GET /tree/node/{id} — a couple block: the person, their spouses (one card
/// per spouse family), and the children of that family. The client expands
/// nodes lazily using this.
#[derive(serde::Serialize)]
struct NodeBlockJson {
    root: NodeJson,
    /// Spouse families of the root: each has the spouse card + the family's children.
    spouse_families: Vec<SpouseFamilyJson>,
    /// Families where the root is a child (max 2: father/mother side).
    parent_families: Vec<ParentFamilyJson>,
}

#[derive(serde::Serialize)]
struct SpouseFamilyJson {
    fam: String,
    spouse: Option<NodeJson>,
    children: Vec<NodeJson>,
}

#[derive(serde::Serialize)]
struct ParentFamilyJson {
    fam: String,
    father: Option<NodeJson>,
    mother: Option<NodeJson>,
    children: Vec<NodeJson>,
}

async fn tree_node(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let _session = ext_session(&ext)?;
    let tree = state.store.tree().await;
    let id = norm_xref(&id);
    let Some(root) = node_json(&tree, &id) else {
        return Err(AppError(StatusCode::NOT_FOUND, "person not found".into()));
    };

    let spouse_families: Vec<SpouseFamilyJson> = tree
        .parent_families(&id)
        .into_iter()
        .map(|f| {
            let spouse_id = f
                .husband
                .iter()
                .chain(f.wife.iter())
                .find(|s| s.as_str() != id.as_str())
                .cloned();
            SpouseFamilyJson {
                fam: f.id.clone(),
                spouse: spouse_id.as_deref().and_then(|s| node_json(&tree, s)),
                children: f
                    .children
                    .iter()
                    .filter_map(|c| node_json(&tree, c))
                    .collect(),
            }
        })
        .collect();

    // Parent families of the root, each including the root's siblings.
    let parent_families: Vec<ParentFamilyJson> = tree
        .child_families(&id)
        .into_iter()
        .map(|f| ParentFamilyJson {
            fam: f.id.clone(),
            father: f.husband.as_deref().and_then(|h| node_json(&tree, h)),
            mother: f.wife.as_deref().and_then(|w| node_json(&tree, w)),
            children: f
                .children
                .iter()
                .filter_map(|c| node_json(&tree, c))
                .collect(),
        })
        .collect();

    let block = NodeBlockJson {
        root,
        spouse_families,
        parent_families,
    };
    Ok((
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        serde_json::to_string(&block)?,
    )
        .into_response())
}

// ---------------------------------------------------------------- full tree endpoint
// Returns a map of person ID to its full NodeBlockJson, pre‑computed for the entire tree.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipKind {
    ParentOf,
    SpouseOf,
}

#[derive(Debug, Clone, Serialize)]
pub struct GraphEdge<T> {
    pub kind: RelationshipKind,
    pub a: T,
    pub b: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct TreeGraphJson<N, T> {
    nodes: Vec<N>,
    relationships: Vec<GraphEdge<T>>,
}
async fn tree_full(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
    let _session = ext_session(&ext)?;
    let tree = state.store.tree().await;

    let mut nodes = Vec::with_capacity(tree.individuals.len());
    let mut relationships = Vec::new();
    let mut seen_spouses: HashSet<(&str, &str, &str)> = HashSet::new();
    let mut seen_parents: HashSet<(&str, &str, &str)> = HashSet::new();

    for id in tree.individuals.keys() {
        if let Some(node) = node_json(&tree, id) {
            nodes.push(node);
        }
    }

    // Assuming `tree.families` (or iterating `parent_families` per individual if
    // your `GedcomTree` doesn't expose a direct families map).
    for fam in tree.families.values() {
        let parents: Vec<&str> = fam
            .husband
            .iter()
            .chain(fam.wife.iter())
            .map(String::as_str)
            .collect();

        // Spouse edges (undirected, canonicalized so A<->B is only emitted once).
        if let (Some(h), Some(w)) = (fam.husband.as_deref(), fam.wife.as_deref()) {
            let pair = if h <= w { (h, w) } else { (w, h) };
            if seen_spouses.insert((pair.0, pair.1, fam.id.as_str())) {
                relationships.push(GraphEdge {
                    kind: RelationshipKind::SpouseOf,
                    a: pair.0.to_string(),
                    b: pair.1.to_string(),
                    family_id: Some(fam.id.clone()),
                });
            }
        }

        // Parent -> child edges (directed, deduplicated).
        for &parent in &parents {
            for child in &fam.children {
                let edge_key = (parent, child.as_str(), fam.id.as_str());
                if seen_parents.insert(edge_key) {
                    relationships.push(GraphEdge {
                        kind: RelationshipKind::ParentOf,
                        a: parent.to_string(),
                        b: child.as_str().to_string(),
                        family_id: Some(fam.id.clone()),
                    });
                }
            }
        }
    }

    let payload = TreeGraphJson {
        nodes,
        relationships,
    };

    Ok((
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        serde_json::to_string(&payload)?,
    )
        .into_response())
}

// ---------------------------------------------------------------- search (for base-person pickers)

/// GET /api/people?q=... — lightweight JSON list for searchable dropdowns.
async fn api_people(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
    Query(q): Query<HashMap<String, String>>,
) -> AppResult<Response> {
    let _session = ext_session(&ext)?;
    let term = q.get("q").cloned().unwrap_or_default().to_lowercase();
    let tree = state.store.tree().await;
    let mut out: Vec<(String, String)> = tree
        .individuals
        .values()
        .map(|p| (p.id.clone(), p.name()))
        .filter(|(_, name)| term.is_empty() || name.to_lowercase().contains(&term))
        .collect();
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out.truncate(50);
    Ok((
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        serde_json::to_string(&out)?,
    )
        .into_response())
}

fn all_people_refs(tree: &Tree) -> Vec<IndRef> {
    let mut v: Vec<IndRef> = tree
        .individuals
        .values()
        .map(|p| IndRef {
            id: p.id.clone(),
            name: p.name(),
            detail: p.birt_date.clone().unwrap_or_default(),
        })
        .collect();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    v
}

// ---------------------------------------------------------------- settings

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsTpl {
    forced: bool,
    error: Option<String>,
    info: Option<String>,
    base_person: Option<String>,
    base_person_name: Option<String>,
    people: Vec<IndRef>,
}

async fn settings_page(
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
struct SettingsForm {
    #[serde(default)]
    current: String,
    #[serde(default)]
    new: String,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    base_person: String,
    /// Present only on the normal settings page; absent during the forced
    /// first-login flow so the base person is left untouched.
    #[serde(default)]
    save_base: String,
}

async fn settings_submit(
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

// ---------------------------------------------------------------- static assets

async fn serve_static(Path(file): Path<String>) -> Response {
    // Only serve known asset types from the static dir; no traversal.
    // Filenames carry a content hash (emitted by build.rs, e.g. style.ab12cd.css)
    // so unchanged files keep stable URLs and changed ones get new ones.
    let (body, mime): (&'static [u8], &'static str) = match file.as_str() {
        f if f == env!("ASSET_STYLE_CSS") => (
            include_bytes!("../static/style.css"),
            "text/css; charset=utf-8",
        ),
        f if f == env!("ASSET_APP_JS") => (
            include_bytes!("../static/app.js"),
            "application/javascript; charset=utf-8",
        ),
        f if f == env!("ASSET_TREE_JS") => (
            include_bytes!("../static/tree.js"),
            "application/javascript; charset=utf-8",
        ),
        f if f == env!("ASSET_FAVICON_ICO") => {
            (include_bytes!("../static/favicon.ico"), "image/x-icon")
        }
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    (
        [(header::CONTENT_TYPE, mime)],
        // Content-hashed: safe to cache aggressively and mark immutable.
        [(header::CACHE_CONTROL, "public, max-age=31536000, immutable")],
        body,
    )
        .into_response()
}

// ---------------------------------------------------------------- health

/// Liveness probe: no auth required, so container/VM health checks can hit it.
async fn health() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "pong",
    )
        .into_response()
}

/// Crawler policy: disallow everything by default. Set `ALLOW_SEARCH_ENGINES`
/// to `1`/`true` in the environment to allow indexing of public pages.
async fn robots_txt() -> Response {
    let body = if crate::config::get().allow_search_engines {
        "User-agent: *\nAllow: /\nDisallow: /admin\n".to_string()
    } else {
        "User-agent: *\nDisallow: /\n".to_string()
    };
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: &str) -> Person {
        Person {
            id: id.into(),
            given: id.into(),
            surname: String::new(),
            sex: None,
            birt_date: None,
            birt_place: None,
            death_date: None,
            death_place: None,
            famc: None,
            fams: Vec::new(),
            note: None,
        }
    }

    fn family(id: &str, husband: &str, wife: &str, children: &[&str]) -> FamilyRec {
        FamilyRec {
            id: id.into(),
            husband: Some(husband.into()),
            wife: Some(wife.into()),
            marriage_date: None,
            marriage_place: None,
            children: children.iter().map(|id| (*id).into()).collect(),
        }
    }

    fn form(parent_father: &str, parent_mother: &str) -> PersonForm {
        PersonForm {
            given: String::new(),
            surname: String::new(),
            sex: String::new(),
            birt_year: String::new(),
            birt_note: String::new(),
            death_year: String::new(),
            death_note: String::new(),
            note: String::new(),
            famc: String::new(),
            parent_father: parent_father.into(),
            parent_mother: parent_mother.into(),
            spouse: String::new(),
            add_child: Vec::new(),
        }
    }

    /// Editing someone without touching the parent selects must never change
    /// their parents-family links.
    #[test]
    fn apply_relations_empty_select_keeps_existing_parents() {
        let mut tree = Tree::default();
        for id in ["C", "F", "M"] {
            tree.individuals.insert(id.into(), person(id));
        }
        tree.families
            .insert("F1".into(), family("F1", "F", "M", &["C"]));
        gedcom::reindex(&mut tree);

        apply_relations(&mut tree, "C", &form("", "")).unwrap();
        assert_eq!(tree.child_of.get("C").map(|v| v.len()), Some(1));
        assert_eq!(tree.families.len(), 1, "no duplicate family created");
        assert_eq!(tree.fam("F1").unwrap().children, vec!["C".to_string()]);
    }

    /// Re-saving the unchanged father/mother pair merges into the existing
    /// family instead of stacking another one on top of it.
    #[test]
    fn apply_relations_same_pair_merges_not_duplicates() {
        let mut tree = Tree::default();
        for id in ["C", "F", "M"] {
            tree.individuals.insert(id.into(), person(id));
        }
        tree.families
            .insert("F1".into(), family("F1", "F", "M", &["C"]));
        gedcom::reindex(&mut tree);

        // Simulate a second stray link onto a half-built family (the bug the
        // old code could leave behind): unlink nothing first, just save again.
        apply_relations(&mut tree, "C", &form("F", "M")).unwrap();
        assert_eq!(tree.families.len(), 1);
        assert_eq!(
            tree.child_of.get("C").map(|v| v.clone()),
            Some(vec!["F1".to_string()])
        );
        assert_eq!(tree.fam("F1").unwrap().children, vec!["C".to_string()]);
    }

    /// Choosing a different mother drops the stale link and keeps siblings'
    /// original family intact.
    #[test]
    fn apply_relations_changed_parent_relinks() {
        let mut tree = Tree::default();
        for id in ["C", "S", "F", "M", "M2"] {
            tree.individuals.insert(id.into(), person(id));
        }
        tree.families.insert(
            "F1".into(),
            FamilyRec {
                id: "F1".into(),
                husband: Some("F".into()),
                wife: Some("M".into()),
                marriage_date: None,
                marriage_place: None,
                children: vec!["C".into(), "S".into()],
            },
        );
        gedcom::reindex(&mut tree);

        // C now has father F + mother M2 alongside sibling S.
        apply_relations(&mut tree, "C", &form("F", "M2")).unwrap();
        // Old family lost C but kept sibling S and its parents.
        let f1 = tree.fam("F1").unwrap();
        assert_eq!(f1.children, vec!["S".to_string()]);
        // A new family carries C under F + M2.
        let others: Vec<&FamilyRec> = tree.families.values().filter(|f| f.id != "F1").collect();
        assert_eq!(others.len(), 1);
        let nf = others[0];
        assert_eq!(nf.husband.as_deref(), Some("F"));
        assert_eq!(nf.wife.as_deref(), Some("M2"));
        assert!(nf.children.contains(&"C".to_string()));
        assert_eq!(tree.parents_of.get("C").map(|v| v.len()), Some(2));
    }

    #[test]
    fn descendant_ids_includes_recursive_marriages() {
        let mut tree = Tree::default();
        for id in ["I1", "I2", "I3", "I4", "I5"] {
            tree.individuals.insert(id.into(), person(id));
        }
        for fam in [
            family("F1", "I1", "I2", &["I3"]),
            family("F2", "I3", "I4", &["I5"]),
        ] {
            tree.families.insert(fam.id.clone(), fam);
        }
        gedcom::reindex(&mut tree);

        let members = descendant_ids(&tree, tree.fam("F1").unwrap());
        assert_eq!(
            members,
            HashSet::from([
                "I1".into(),
                "I2".into(),
                "I3".into(),
                "I4".into(),
                "I5".into()
            ])
        );
    }
}
