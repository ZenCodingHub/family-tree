//! Editing routes: person and family forms and relationship handling.

use std::collections::HashSet;

use askama::Template;
use axum::{
    extract::{Form, Path, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
};

use crate::{
    AppState,
    auth::{ext_session, require_edit},
    error::{AppError, AppResult, template_error},
    gedcom::{FamilyRec, Person, Tree},
    helpers::{ind_ref, norm_xref, opt, parse_sex},
    templates::{EditFamilyTpl, EditPersonTpl, FamilyTpl, IndRef, Layout},
};

#[derive(serde::Deserialize)]
pub struct PersonForm {
    pub given: String,
    pub surname: String,
    pub sex: String,
    pub birt_year: String,
    pub birt_note: String,
    pub death_year: String,
    pub death_note: String,
    pub note: String,
    /// Family this person belongs to as a child ("new" = create one from the
    /// parent dropdowns below, or an existing family id).
    #[serde(default)]
    pub famc: String,
    /// Parent-relationship selects (used when famc == "new" or to add a
    /// parent-family for this person).
    #[serde(default)]
    pub parent_father: String,
    #[serde(default)]
    pub parent_mother: String,
    /// Spouse of this person ("new" = create a family with this spouse).
    #[serde(default)]
    pub spouse: String,
    /// Children: a multi-select posted as repeated `add_child` fields or a
    /// comma/space-separated list. Each selected child is placed in a family
    /// with this person as parent.
    #[serde(default, deserialize_with = "deserialize_multi")]
    pub add_child: Vec<String>,
}

/// Deserialize a multi-value form field posted as a single string, splitting
/// on commas/spaces. (Bootstrap-select `multiple` normally posts repeated
/// fields, but urlencoded collapses those to the last value, so the frontend
/// joins the selection into one comma-separated field.)
pub fn deserialize_multi<'de, D>(d: D) -> Result<Vec<String>, D::Error>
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
pub fn sel_person(v: &str) -> Option<String> {
    let v = norm_xref(v);
    if v.is_empty() || v == "new" {
        None
    } else {
        Some(v)
    }
}

/// All people as (id, name) sorted by name, for the relationship dropdowns.
pub fn people_options(tree: &Tree) -> Vec<IndRef> {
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
pub fn next_free(tree: &Tree, prefix: char) -> String {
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
pub fn apply_relations(tree: &mut Tree, nid: &str, form: &PersonForm) -> Result<(), String> {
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

    // --- children: one family per selected child, with this person as parent.
    // Only genuinely *new* selections create anything: a child already in a
    // family with this person is left where it is, so re-saving an unchanged
    // form stays a no-op and never stacks another family for the same kid.
    // (Snapshot ids first so later mutations don't fight the borrow.)
    let my_children: HashSet<String> = tree
        .child_families(nid)
        .iter()
        .flat_map(|f| f.children.iter().cloned())
        .collect();
    for raw in &form.add_child {
        let cid = norm_xref(raw);
        if cid.is_empty() {
            continue;
        }
        if cid == nid || !tree.individuals.contains_key(&cid) {
            return Err("unknown or invalid person in relationships".into());
        }
        if my_children.contains(&cid) {
            continue;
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

pub async fn new_person_form(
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
            attributes: Vec::new(),
            obje: Vec::new(),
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

pub async fn edit_person_page(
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

pub async fn edit_person_submit(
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
            // Places are not editable through this form (the note field feeds
            // the date); keep whatever place is already stored instead of
            // letting an unchanged save invent one from the date note.
            ind.death_date = merge_date(&form.death_year, &form.death_note);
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
    // A note that already contains a full four-digit year (e.g. "1 Jan 1929")
    // is kept verbatim; the year select only contributes when the note has no
    // year of its own. This keeps dates like "1 Jan 1929" from being split
    // into a bare "Jan 1929" plus a bogus place.
    let note_has_year = !n.is_empty()
        && n.split(|c: char| !c.is_ascii_digit())
            .filter_map(|p| p.parse::<u16>().ok())
            .any(|y| (1000..=2100).contains(&y));
    match (y.is_empty(), n.is_empty()) {
        (true, true) => None,
        (false, true) => Some(y.to_string()),
        (true, false) => Some(n.to_string()),
        (false, false) if note_has_year => Some(n.to_string()),
        (false, false) => Some(format!("{n} {y}")),
    }
}

pub async fn add_person(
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
                birt_place: None,
                death_date: merge_date(&form.death_year, &form.death_note),
                death_place: None,
                famc: None,
                fams: Vec::new(),
                attributes: Vec::new(),
                obje: Vec::new(),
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
pub struct FamilyForm {
    #[serde(default)]
    pub husband: String,
    #[serde(default)]
    pub wife: String,
    #[serde(default)]
    pub marriage_date: String,
    #[serde(default)]
    pub marriage_place: String,
    #[serde(default)]
    pub add_child: String,
    #[serde(default)]
    pub remove_child: Vec<String>,
    #[serde(default)]
    pub remove_husband: String,
    #[serde(default)]
    pub remove_wife: String,
}

pub fn available_people(tree: &Tree, fam: &FamilyRec) -> Vec<IndRef> {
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

pub async fn edit_family_page(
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

pub async fn edit_family_submit(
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
pub struct NewFamilyForm {
    pub husband: String,
    pub wife: String,
}

pub async fn new_family(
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
    let (fam_id, created) = {
        let tree = state.store.tree().await;
        // Reuse an existing family with the same couple instead of creating a
        // duplicate (mutate-time dedupe would otherwise remove it instantly).
        let existing = tree
            .families
            .values()
            .find(|f| {
                f.husband.as_deref() == Some(h.as_str()) && f.wife.as_deref() == Some(w.as_str())
            })
            .map(|f| (f.id.clone(), false));
        match existing {
            Some(pair) => pair,
            None => {
                let mut n = 1u32;
                loop {
                    let cand = format!("F{n}");
                    if !tree.families.contains_key(&cand) {
                        break (cand, true);
                    }
                    n += 1;
                }
            }
        }
    };
    let redirect_path = format!("/f/{fam_id}");
    let audit_target = fam_id.clone();
    let ok = state
        .store
        .mutate(move |tree| {
            let fam_id2 = &fam_id;
            if tree.families.contains_key(fam_id2) {
                return !created; // existing family reused: nothing to write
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
            created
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gedcom::reindex;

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
        reindex(&mut tree);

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
        reindex(&mut tree);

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

    /// Re-saving someone whose existing children are still pre-selected on the
    /// form must not stack another family per child.
    #[test]
    fn apply_relations_preset_children_stay_put() {
        let mut tree = Tree::default();
        for id in ["P", "C1", "C2"] {
            tree.individuals.insert(id.into(), person(id));
        }
        tree.families.insert(
            "F1".into(),
            FamilyRec {
                id: "F1".into(),
                husband: Some("P".into()),
                wife: None,
                marriage_date: None,
                marriage_place: None,
                children: vec!["C1".to_string(), "C2".to_string()],
            },
        );
        reindex(&mut tree);

        // Simulate an unchanged save where the multi-select posts the
        // already-linked children back (the frontend pre-selects them).
        let mut f = form("", "");
        f.add_child = vec!["C1".to_string(), "C2".to_string()];
        apply_relations(&mut tree, "P", &f).unwrap();
        assert_eq!(tree.families.len(), 1, "no duplicate child families");
        assert_eq!(tree.fam("F1").unwrap().children, vec!["C1".to_string(), "C2".to_string()]);
    }

    /// A new child selection still creates its own single-parent family.
    #[test]
    fn apply_relations_new_child_gets_family() {
        let mut tree = Tree::default();
        for id in ["P", "C1", "C3"] {
            tree.individuals.insert(id.into(), person(id));
        }
        tree.families.insert(
            "F1".into(),
            FamilyRec {
                id: "F1".into(),
                husband: Some("P".into()),
                wife: None,
                marriage_date: None,
                marriage_place: None,
                children: vec!["C1".to_string()],
            },
        );
        reindex(&mut tree);

        let mut f = form("", "");
        f.add_child = vec!["C3".to_string()];
        apply_relations(&mut tree, "P", &f).unwrap();
        assert_eq!(tree.families.len(), 2);
        let others: Vec<&FamilyRec> = tree.families.values().filter(|f| f.id != "F1").collect();
        assert_eq!(others[0].children, vec!["C3".to_string()]);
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
        reindex(&mut tree);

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
}
