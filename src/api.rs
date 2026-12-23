//! JSON API: interactive tree data (D3) and the people search endpoint.

use std::collections::{HashMap, HashSet};

use axum::{
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::{
    AppState,
    auth::ext_session,
    error::{AppError, AppResult},
    gedcom::{Person, Tree},
    helpers::norm_xref,
};

/// Compute the current age from a GEDCOM birth date (best effort: first
/// four-digit year in the string).
pub fn age_from_birt(birt: &str) -> String {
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

pub fn married_of(tree: &Tree, id: &str) -> bool {
    tree.spouse_of.contains_key(id) && !tree.parent_families(id).is_empty()
}

pub fn birth_line(p: &Person) -> String {
    match &p.birt_date {
        Some(d) if !d.trim().is_empty() => format!("b. {d}"),
        _ => String::new(),
    }
}

/// One person card in the interactive tree.
#[derive(serde::Serialize)]
pub struct NodeJson {
    id: String,
    name: String,
    sex: Option<char>,
    birth: String,
    age: String,
    deceased: bool,
    married: bool,
    link: String,
}

pub fn node_json(tree: &Tree, id: &str) -> Option<NodeJson> {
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
pub struct NodeBlockJson {
    pub root: NodeJson,
    /// Spouse families of the root: each has the spouse card + the family's children.
    pub spouse_families: Vec<SpouseFamilyJson>,
    /// Families where the root is a child (max 2: father/mother side).
    pub parent_families: Vec<ParentFamilyJson>,
}

#[derive(serde::Serialize)]
pub struct SpouseFamilyJson {
    pub fam: String,
    pub spouse: Option<NodeJson>,
    pub children: Vec<NodeJson>,
}

#[derive(serde::Serialize)]
pub struct ParentFamilyJson {
    pub fam: String,
    pub father: Option<NodeJson>,
    pub mother: Option<NodeJson>,
    pub children: Vec<NodeJson>,
}

pub async fn tree_node(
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
pub async fn tree_full(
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
pub async fn api_people(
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
