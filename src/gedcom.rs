//! GEDCOM access layer built on the `ged_io` crate.
//!
//! `family_tree.ged` is the single source of truth. The file is parsed with
//! `ged_io` into a `GedcomData`, projected into an indexed read model (`Tree`)
//! for fast lookups, and written back with `ged_io`'s `GedcomWriter` on edits
//! (the file is small, so whole-file atomic writes are cheap and safe).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ged_io::types::GedcomData;
use ged_io::types::event::Event;
use ged_io::types::family::Family;
use ged_io::types::individual::Individual;
use ged_io::types::individual::family_link::FamilyLinkType;
use ged_io::types::individual::gender::GenderType;
use ged_io::types::individual::name::Name as IndiName;
use ged_io::{Gedcom, GedcomWriter};
use tokio::sync::RwLock;

/// Read-model individual used by the web layer.
#[derive(Clone, Debug)]
pub struct Person {
    pub id: String, // xref id, without '@'
    pub given: String,
    pub surname: String,
    pub sex: Option<char>,
    pub birt_date: Option<String>,
    pub birt_place: Option<String>,
    pub death_date: Option<String>,
    pub death_place: Option<String>,
    pub famc: Option<String>, // family where this person is a child
    pub fams: Vec<String>,    // families where this person is a spouse
    pub note: Option<String>,
}

impl Person {
    pub fn name(&self) -> String {
        match (self.given.is_empty(), self.surname.is_empty()) {
            (true, true) => self.id.clone(),
            (false, true) => self.given.clone(),
            (true, false) => self.surname.clone(),
            (false, false) => format!("{} {}", self.given, self.surname),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.death_date.is_none()
    }

    pub fn sex_label(&self) -> &str {
        match self.sex {
            Some('M') => "Male",
            Some('F') => "Female",
            Some('X') => "Non-binary",
            _ => "Sex unknown",
        }
    }

    /// First four-digit year found in a GEDCOM date string (for form input).
    fn date_year(d: &Option<String>) -> String {
        d.as_deref()
            .unwrap_or("")
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|p| p.parse::<u16>().ok())
            .find(|y| (1000..=2100).contains(y))
            .map(|y| y.to_string())
            .unwrap_or_default()
    }

    /// The date string with any four-digit year removed (for the note input).
    fn date_note(d: &Option<String>) -> String {
        let Some(s) = d.as_deref() else {
            return String::new();
        };
        let mut out = String::new();
        let mut digits = String::new();
        for ch in s.chars() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                if digits.len() == 4 {
                    // keep it out of the note; it goes to the year input
                    digits.clear();
                }
            } else {
                if !digits.is_empty() {
                    out.push(' ');
                    digits.clear();
                }
                out.push(ch);
            }
        }
        out.trim().to_string()
    }

    pub fn birt_year_input(&self) -> String {
        Self::date_year(&self.birt_date)
    }
    pub fn birt_note_input(&self) -> String {
        Self::date_note(&self.birt_date)
    }
    pub fn death_year_input(&self) -> String {
        Self::date_year(&self.death_date)
    }
    pub fn death_note_input(&self) -> String {
        Self::date_note(&self.death_date)
    }
}

/// Read-model family used by the web layer.
#[derive(Clone, Debug)]
pub struct FamilyRec {
    pub id: String,
    pub husband: Option<String>,
    pub wife: Option<String>,
    pub marriage_date: Option<String>,
    pub marriage_place: Option<String>,
    pub children: Vec<String>,
}

/// Indexed read model of the whole tree.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub individuals: HashMap<String, Person>,
    pub families: HashMap<String, FamilyRec>,
    /// child id -> parent individual ids
    pub parents_of: HashMap<String, Vec<String>>,
    /// child id -> family ids where the person is a child
    pub child_of: HashMap<String, Vec<String>>,
    /// person id -> family ids where the person is a spouse
    pub spouse_of: HashMap<String, Vec<String>>,
}

impl Tree {
    pub fn ind(&self, id: &str) -> Option<&Person> {
        self.individuals.get(id)
    }
    pub fn fam(&self, id: &str) -> Option<&FamilyRec> {
        self.families.get(id)
    }

    /// Families where a person is a spouse (husband or wife).
    pub fn parent_families(&self, id: &str) -> Vec<&FamilyRec> {
        let mut v: Vec<_> = self
            .spouse_of
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|f| self.families.get(f))
            .collect();
        v.sort_by_key(|f| &f.id);
        v
    }

    pub fn child_families(&self, id: &str) -> Vec<&FamilyRec> {
        let mut v: Vec<_> = self
            .child_of
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|f| self.families.get(f))
            .collect();
        v.sort_by_key(|f| &f.id);
        v
    }
}

fn xref_id(x: &Option<String>) -> Option<String> {
    x.as_deref().map(|s| s.trim_matches('@').to_string())
}

fn date_str(d: &Option<ged_io::types::date::Date>) -> Option<String> {
    d.as_ref()
        .and_then(|d| d.value.clone())
        .filter(|v| !v.trim().is_empty())
}

fn place_of(d: &ged_io::types::event::detail::Detail) -> Option<String> {
    d.place
        .as_ref()
        .and_then(|p| p.value.clone())
        .filter(|v| !v.trim().is_empty())
}

fn event_of<'a>(
    events: &'a [ged_io::types::event::detail::Detail],
    ev: Event,
) -> Option<&'a ged_io::types::event::detail::Detail> {
    events.iter().find(|e| e.event == ev)
}

fn name_fields(names: &[IndiName]) -> (String, String) {
    names
        .first()
        .map(|n| {
            (
                n.given.clone().unwrap_or_default(),
                n.surname.clone().unwrap_or_default(),
            )
        })
        .unwrap_or_default()
}

/// Build the indexed read model from `ged_io`'s `GedcomData`.
pub fn build_tree(data: &GedcomData) -> Tree {
    let mut tree = Tree::default();
    for ind in &data.individuals {
        let Some(id) = xref_id(&ind.xref) else {
            continue;
        };
        let (given, surname) = name_fields(&ind.names);
        let mut famc = None;
        let mut fams = Vec::new();
        for link in &ind.families {
            let lid = link.xref.trim_matches('@').to_string();
            match link.family_link_type {
                FamilyLinkType::Child => {
                    if famc.is_none() {
                        famc = Some(lid);
                    }
                }
                FamilyLinkType::Spouse => fams.push(lid),
            }
        }
        let birt = event_of(&ind.events, Event::Birth);
        let deat = event_of(&ind.events, Event::Death);
        tree.individuals.insert(
            id.clone(),
            Person {
                id,
                given,
                surname,
                sex: ind.sex.as_ref().map(|g| match g.value {
                    GenderType::Male => 'M',
                    GenderType::Female => 'F',
                    GenderType::Nonbinary => 'X',
                    _ => 'U',
                }),
                birt_date: birt.and_then(|b| date_str(&b.date)),
                birt_place: birt.and_then(place_of),
                death_date: deat.and_then(|d| date_str(&d.date)),
                death_place: deat.and_then(place_of),
                famc,
                fams,
                note: ind.notes.first().and_then(|n| n.value.clone()),
            },
        );
    }
    for fam in &data.families {
        let Some(id) = xref_id(&fam.xref) else {
            continue;
        };
        let marr = event_of(&fam.events, Event::Marriage)
            .or_else(|| fam.family_event.iter().find(|e| e.event == Event::Marriage));
        tree.families.insert(
            id.clone(),
            FamilyRec {
                id,
                husband: xref_id(&fam.individual1),
                wife: xref_id(&fam.individual2),
                marriage_date: marr.as_ref().and_then(|m| date_str(&m.date)),
                marriage_place: marr.as_ref().and_then(|m| {
                    m.place
                        .as_ref()
                        .and_then(|p| p.value.clone())
                        .filter(|v| !v.trim().is_empty())
                }),
                children: fam
                    .children
                    .iter()
                    .filter_map(|c| xref_id(&Some(c.clone())))
                    .collect(),
            },
        );
    }
    reindex(&mut tree);
    tree
}

/// (Re)build the parents_of / child_of / spouse_of lookup maps from the
/// current individuals and families. Call after any mutation so runtime
/// edits are reflected in queries without a restart.
pub fn reindex(tree: &mut Tree) {
    tree.parents_of.clear();
    tree.child_of.clear();
    tree.spouse_of.clear();
    for fam in tree.families.values() {
        let mut parents: Vec<String> = fam.husband.iter().chain(fam.wife.iter()).cloned().collect();
        parents.sort();
        parents.dedup();
        for child in &fam.children {
            let entry = tree.parents_of.entry(child.clone()).or_default();
            for p in &parents {
                if !entry.contains(p) {
                    entry.push(p.clone());
                }
            }
            tree.child_of
                .entry(child.clone())
                .or_default()
                .push(fam.id.clone());
        }
        if let Some(h) = &fam.husband {
            tree.spouse_of
                .entry(h.clone())
                .or_default()
                .push(fam.id.clone());
        }
        if let Some(w) = &fam.wife {
            tree.spouse_of
                .entry(w.clone())
                .or_default()
                .push(fam.id.clone());
        }
    }
}

/// Remove an individual from the tree and clean up every reference to them:
/// FAMC/FAMS links on other individuals, HUSB/WIFE/CHIL slots in families,
/// and any family left without spouses or children (it no longer describes a
/// relationship). Returns false when the individual does not exist.
pub fn remove_individual(tree: &mut Tree, id: &str) -> bool {
    if tree.individuals.remove(id).is_none() {
        return false;
    }
    for p in tree.individuals.values_mut() {
        if p.famc.as_deref() == Some(id) {
            p.famc = None;
        }
        p.fams.retain(|f| f != id);
    }
    let empty_families: Vec<String> = tree
        .families
        .values()
        .filter(|f| {
            f.husband.as_deref() == Some(id)
                || f.wife.as_deref() == Some(id)
                || f.children.iter().any(|c| c == id)
        })
        .map(|f| f.id.clone())
        .collect();
    for fam_id in empty_families {
        if let Some(f) = tree.families.get_mut(&fam_id) {
            if f.husband.as_deref() == Some(id) {
                f.husband = None;
            }
            if f.wife.as_deref() == Some(id) {
                f.wife = None;
            }
            f.children.retain(|c| c != id);
            if f.husband.is_none() && f.wife.is_none() && f.children.is_empty() {
                tree.families.remove(&fam_id);
            }
        }
    }
    reindex(tree);
    true
}

fn make_detail(
    ev: Event,
    date: Option<&str>,
    place: Option<&str>,
) -> Option<ged_io::types::event::detail::Detail> {
    if date.is_none() && place.is_none() {
        return None;
    }
    Some(ged_io::types::event::detail::Detail {
        event: ev,
        value: None,
        date: date.map(|v| ged_io::types::date::Date {
            value: Some(v.to_string()),
            time: None,
            phrase: None,
        }),
        address: None,
        phone: Vec::new(),
        email: Vec::new(),
        fax: Vec::new(),
        website: Vec::new(),
        place: place.map(|v| ged_io::types::place::Place {
            value: Some(v.to_string()),
            ..Default::default()
        }),
        notes: Vec::new(),
        family_link: None,
        family_event_details: Vec::new(),
        event_type: None,
        citations: Vec::new(),
        multimedia: Vec::new(),
        sort_date: None,
        associations: Vec::new(),
        cause: None,
        restriction: None,
        age: None,
        agency: None,
        religion: None,
        custom_data: Vec::new(),
    })
}

fn make_family_link(
    id: &str,
    ty: FamilyLinkType,
) -> ged_io::types::individual::family_link::FamilyLink {
    ged_io::types::individual::family_link::FamilyLink {
        xref: format!("@{id}@"),
        family_link_type: ty,
        pedigree_linkage_type: None,
        child_linkage_status: None,
        adopted_by: None,
        notes: Vec::new(),
        custom_data: Vec::new(),
    }
}

/// Convert the read model back into `ged_io`'s `GedcomData`, preserving all
/// records not edited through the app (submitters, sources, multimedia, ...).
fn to_gedcom_data(tree: &Tree, base: &GedcomData) -> GedcomData {
    let mut data = base.clone();
    data.individuals.clear();
    data.families.clear();

    for p in tree.individuals.values() {
        let mut names = Vec::new();
        if !p.given.is_empty() || !p.surname.is_empty() {
            names.push(IndiName {
                value: Some(format!("{} /{}/", p.given, p.surname)),
                given: if p.given.is_empty() {
                    None
                } else {
                    Some(p.given.clone())
                },
                surname: if p.surname.is_empty() {
                    None
                } else {
                    Some(p.surname.clone())
                },
                ..Default::default()
            });
        }
        let mut events = Vec::new();
        if let Some(d) = make_detail(
            Event::Birth,
            p.birt_date.as_deref(),
            p.birt_place.as_deref(),
        ) {
            events.push(d);
        }
        if let Some(d) = make_detail(
            Event::Death,
            p.death_date.as_deref(),
            p.death_place.as_deref(),
        ) {
            events.push(d);
        }
        let mut families = Vec::new();
        if let Some(f) = &p.famc {
            families.push(make_family_link(f, FamilyLinkType::Child));
        }
        for f in &p.fams {
            families.push(make_family_link(f, FamilyLinkType::Spouse));
        }
        data.individuals.push(Individual {
            xref: Some(format!("@{}@", p.id)),
            names,
            sex: p.sex.map(|s| ged_io::types::individual::gender::Gender {
                value: match s {
                    'M' => GenderType::Male,
                    'F' => GenderType::Female,
                    'X' => GenderType::Nonbinary,
                    _ => GenderType::Unknown,
                },
                fact: None,
                sources: Vec::new(),
                custom_data: Vec::new(),
            }),
            families,
            events,
            notes: p
                .note
                .as_ref()
                .map(|n| {
                    vec![ged_io::types::note::Note {
                        value: Some(n.clone()),
                        ..Default::default()
                    }]
                })
                .unwrap_or_default(),
            ..Default::default()
        });
    }

    for f in tree.families.values() {
        let mut events = Vec::new();
        if let Some(d) = make_detail(
            Event::Marriage,
            f.marriage_date.as_deref(),
            f.marriage_place.as_deref(),
        ) {
            events.push(d);
        }
        data.families.push(Family {
            xref: Some(format!("@{}@", f.id)),
            individual1: f.husband.as_ref().map(|h| format!("@{h}@")),
            individual2: f.wife.as_ref().map(|w| format!("@{w}@")),
            children: f.children.iter().map(|c| format!("@{c}@")).collect(),
            events,
            ..Default::default()
        });
    }
    data
}

fn serialize(tree: &Tree, base: &GedcomData) -> anyhow::Result<String> {
    let data = to_gedcom_data(tree, base);
    Ok(GedcomWriter::new().write_to_string(&data)?)
}

fn parse(text: &str) -> anyhow::Result<(GedcomData, Tree)> {
    let mut g = Gedcom::new(text.chars())?;
    let data = g.parse_data()?;
    let tree = build_tree(&data);
    Ok((data, tree))
}

/// Thread-safe shared tree with the GEDCOM path bound to it.
///
/// `GedcomData` (needed for writing) and the indexed `Tree` (needed for reads)
/// are kept in separate locks so readers never block on writers of the other.
pub struct Store {
    path: PathBuf,
    data: RwLock<GedcomData>,
    tree: RwLock<Tree>,
    write_lock: RwLock<()>, // serializes disk writes + data/tree updates
}

impl Store {
    pub async fn load(path: impl AsRef<Path>) -> anyhow::Result<Arc<Self>> {
        let path = path.as_ref().to_path_buf();
        let text = match tokio::fs::read_to_string(&path).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // No GEDCOM yet: create an empty one in the data directory so
                // the app can start and be edited from scratch.
                Self::write_empty(&path).await?;
                String::new()
            }
            Err(e) => return Err(e.into()),
        };
        let (data, tree) = if text.trim().is_empty() {
            (GedcomData::default(), Tree::default())
        } else {
            parse(&text)?
        };
        Ok(Arc::new(Self {
            path,
            data: RwLock::new(data),
            tree: RwLock::new(tree),
            write_lock: RwLock::new(()),
        }))
    }

    pub async fn clear(&self) -> anyhow::Result<()> {
        let empty = GedcomWriter::new().write_to_string(&GedcomData::default())?;
        self.replace(&empty).await
    }

    pub async fn export(&self) -> anyhow::Result<String> {
        tokio::fs::read_to_string(&self.path)
            .await
            .map_err(Into::into)
    }

    async fn write_empty(path: &Path) -> anyhow::Result<()> {
        let empty = GedcomWriter::new().write_to_string(&GedcomData::default())?;
        tokio::fs::write(path, empty).await?;
        tracing::info!("created empty GEDCOM at {}", path.display());
        Ok(())
    }

    pub async fn tree(&self) -> tokio::sync::RwLockReadGuard<'_, Tree> {
        self.tree.read().await
    }

    /// Run `f` with a mutable tree; if it returns true, serialize and persist
    /// atomically via `ged_io`'s writer, then re-parse so `GedcomData` stays
    /// in sync with the read model.
    pub async fn mutate(
        &self,
        f: impl FnOnce(&mut Tree) -> bool + Send + Unpin,
    ) -> anyhow::Result<bool> {
        let _write = self.write_lock.write().await;
        let mut tree = self.tree.write().await;
        if !f(&mut tree) {
            return Ok(false);
        }
        reindex(&mut tree);
        let data_guard = self.data.read().await;
        let text = serialize(&tree, &data_guard)?;
        drop(data_guard);
        drop(tree);
        let tmp = self.path.with_extension("ged.tmp");
        tokio::fs::write(&tmp, &text).await?;
        tokio::fs::rename(&tmp, &self.path).await?;
        let mut g = Gedcom::new(text.chars())?;
        let new_data = g.parse_data()?;
        *self.data.write().await = new_data;
        Ok(true)
    }

    /// Replace the entire GEDCOM with `text`. The text must parse; the file,
    /// read model, and write-side data are all updated atomically under the
    /// same lock as `mutate`.
    pub async fn replace(&self, text: &str) -> anyhow::Result<()> {
        let (data, tree) = parse(text)?;
        let _write = self.write_lock.write().await;
        let tmp = self.path.with_extension("ged.tmp");
        tokio::fs::write(&tmp, text).await?;
        tokio::fs::rename(&tmp, &self.path).await?;
        *self.data.write().await = data;
        *self.tree.write().await = tree;
        tracing::info!("replaced GEDCOM at {}", self.path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "0 HEAD\n1 CHAR UTF-8\n0 @I1@ INDI\n1 NAME John /Doe/\n2 GIVN John\n2 SURN Doe\n1 SEX M\n1 FAMC @F1@\n1 BIRT\n2 DATE 1900\n2 PLAC Paris\n0 @I2@ INDI\n1 NAME Jane /Roe/\n2 GIVN Jane\n2 SURN Roe\n1 SEX F\n1 FAMS @F1@\n0 @I3@ INDI\n1 NAME Baby /Doe/\n2 GIVN Baby\n2 SURN Doe\n1 FAMC @F1@\n0 @F1@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 CHIL @I3@\n1 MARR\n2 DATE 1925\n0 TRLR\n";

    #[test]
    fn parses_sample() {
        let (_, tree) = parse(SAMPLE).unwrap();
        assert_eq!(tree.individuals.len(), 3);
        assert_eq!(tree.families.len(), 1);
        let i1 = tree.ind("I1").unwrap();
        assert_eq!(i1.name(), "John Doe");
        assert_eq!(i1.birt_date.as_deref(), Some("1900"));
        assert_eq!(i1.birt_place.as_deref(), Some("Paris"));
        assert_eq!(tree.parents_of["I3"], vec!["I1", "I2"]);
        assert_eq!(tree.fam("F1").unwrap().children, vec!["I3".to_string()]);
    }

    #[test]
    fn roundtrips_through_writer() {
        let (data, tree) = parse(SAMPLE).unwrap();
        let out = serialize(&tree, &data).unwrap();
        let (data2, tree2) = parse(&out).unwrap();
        assert_eq!(tree2.individuals.len(), 3);
        assert_eq!(tree2.ind("I1").unwrap().given, "John");
        assert_eq!(tree2.fam("F1").unwrap().children, vec!["I3".to_string()]);
        // non-individual/family records (header/TRLR) survive
        assert!(!data2.individuals.is_empty());
    }

    #[test]
    fn removes_individual_and_cleans_references() {
        let (_, mut tree) = parse(SAMPLE).unwrap();
        assert!(remove_individual(&mut tree, "I3"));
        // gone from the individuals...
        assert!(!tree.individuals.contains_key("I3"));
        // ...and the parent-child links are rebuilt without them
        assert!(!tree.parents_of.contains_key("I3"));
        // F1 still describes a couple, so it survives
        let f1 = tree.fam("F1").unwrap();
        assert_eq!(f1.children, Vec::<String>::new());
        assert_eq!(f1.husband.as_deref(), Some("I1"));

        // Removing one spouse leaves a couple too.
        assert!(remove_individual(&mut tree, "I2"));
        let f1 = tree.fam("F1").unwrap();
        assert_eq!(f1.wife, None);

        // Removing the last spouse empties the family out entirely.
        assert!(remove_individual(&mut tree, "I1"));
        assert!(!tree.families.contains_key("F1"));
        assert!(tree.individuals.is_empty());
        assert!(!remove_individual(&mut tree, "nope"));
    }

    #[test]
    fn parses_real_family_tree_file() {
        let text = std::fs::read_to_string("family_tree.ged").unwrap();
        let (_, tree) = parse(&text).unwrap();
        assert!(tree.individuals.len() >= 70);
        assert!(tree.families.len() >= 15);
        // every FAMC/FAMS reference resolves
        for p in tree.individuals.values() {
            if let Some(f) = &p.famc {
                assert!(tree.families.contains_key(f), "dangling FAMC {f}");
            }
            for f in &p.fams {
                assert!(tree.families.contains_key(f), "dangling FAMS {f}");
            }
        }
    }
}
