//! Tree browsing routes: index, person, family and roots pages.

use std::collections::HashSet;

use askama::Template;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};

use crate::{
    AppState,
    auth::{ext_session, require_edit},
    db::Session,
    error::{AppError, AppResult, template_error},
    gedcom::{FamilyRec, Tree, remove_individual},
    helpers::{ind_ref, norm_xref},
    templates::{FamilyTpl, IndRef, Layout, PersonTpl, RootInfo, RootsTpl, TreeTpl, html_response},
};

pub async fn index(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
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

pub async fn person(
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

pub async fn family(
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

pub async fn roots(
    State(state): State<AppState>,
    ext: axum::http::Extensions,
) -> AppResult<Response> {
    let session = ext_session(&ext)?;
    roots_page(&state, &session, None).await
}

/// Render the roots listing, optionally carrying a flash message (used after
/// mutations such as deleting a person).
pub async fn roots_page(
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
pub async fn delete_person(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gedcom::{Person, reindex};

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
            attributes: Vec::new(),
            obje: Vec::new(),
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
        reindex(&mut tree);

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
