//! Small shared helpers used across the route modules.

use crate::{gedcom::Tree, templates::IndRef};

pub(crate) fn norm_xref(id: &str) -> String {
    id.trim().trim_matches('@').to_string()
}

pub(crate) fn ind_ref(tree: &Tree, id: &str) -> IndRef {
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

pub(crate) fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

pub(crate) fn parse_sex(s: &str) -> Option<char> {
    match s.trim() {
        "M" => Some('M'),
        "F" => Some('F'),
        "X" => Some('X'),
        _ => None,
    }
}

pub(crate) fn all_people_refs(tree: &Tree) -> Vec<IndRef> {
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
