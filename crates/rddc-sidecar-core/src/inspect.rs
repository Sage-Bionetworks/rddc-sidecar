//! `inspect`: a summary of a sidecar, or its files.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;

use crate::model::*;
use crate::validate;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSummary {
    pub id: String,
    pub class: &'static str,
    pub members: Option<usize>,
    pub includes: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub url: String,
    pub interaction: Interaction,
    pub files: usize,
    pub bytes: u64,
    pub by_class: BTreeMap<&'static str, usize>,
    pub by_modality: BTreeMap<&'static str, usize>,
    pub sets: Vec<SetSummary>,
    pub record_sets: usize,
    pub subjects: usize,
    pub subjects_by_id_system: BTreeMap<&'static str, usize>,
    pub sensitivity: SensitivityDeclaration,
    pub file_overrides: usize,
    pub unconfirmed_inferred: usize,
}

pub fn summarize(sc: &Sidecar) -> Summary {
    let mut by_class = BTreeMap::new();
    let mut by_modality = BTreeMap::new();
    let mut bytes = 0;
    let mut overrides = 0;
    for (_, f) in sc.files() {
        *by_class.entry(f.additional_type.local_name()).or_insert(0) += 1;
        *by_modality.entry(f.modality().as_str()).or_insert(0) += 1;
        bytes += f.size_bytes().unwrap_or(0);
        overrides += usize::from(f.sensitivity.as_ref().is_some_and(|s| !s.is_empty()));
    }
    let mut subjects_by_id_system = BTreeMap::new();
    for s in &sc.subjects {
        *subjects_by_id_system.entry(s.id_system.as_str()).or_insert(0) += 1;
    }
    let inferred = |o: &ValueOrigin| o.origin == Origin::Inferred && o.confirmed != Some(true);
    let unconfirmed = sc.value_origins.iter().flatten().filter(|o| inferred(o)).count()
        + sc.distribution.iter().flat_map(|d| d.value_origins()).filter(|o| inferred(o)).count();
    Summary {
        id: sc.id.clone(),
        name: sc.name.clone(),
        url: sc.url.clone(),
        interaction: sc.interaction(),
        files: sc.files().count(),
        bytes,
        by_class,
        by_modality,
        sets: sc
            .sets()
            .map(|(_, s)| SetSummary {
                id: s.id.clone(),
                class: s.additional_type.local_name(),
                members: s.has_part.as_ref().map(Vec::len),
                includes: s.includes.clone().unwrap_or_default(),
            })
            .collect(),
        record_sets: sc.record_sets().len(),
        subjects: sc.subjects.len(),
        subjects_by_id_system,
        sensitivity: sc.sensitivity.clone(),
        file_overrides: overrides,
        unconfirmed_inferred: unconfirmed,
    }
}

/// A file set a file belongs to.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetRef {
    #[serde(rename = "@id")]
    pub id: String,
    pub conforms_to: Vec<String>,
}

/// A file of `inspect --files`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub content_url: String,
    #[serde(rename = "@id")]
    pub id: String,
    pub additional_type: FileClass,
    pub modality: Modality,
    /// Every flag of the batch's sensitivity, resolved for the file.
    pub sensitivity: SensitivityDeclaration,
    pub file_sets: Vec<SetRef>,
}

/// Each file with its class's modality, its sensitivity and the file sets it belongs to, as
/// validation reads them. An unknown flag is true; an absent `synthetic` is false.
pub fn files(sc: &Sidecar) -> Vec<FileEntry> {
    let mut sets: HashMap<usize, Vec<SetRef>> = HashMap::new();
    for (s, members) in validate::file_sets(sc) {
        for m in members {
            let r = SetRef { id: s.id.clone(), conforms_to: s.conforms_to.clone().unwrap_or_default() };
            sets.entry(m).or_default().push(r);
        }
    }
    sc.files()
        .map(|(i, f)| {
            let mut sensitivity = SensitivityDeclaration {
                direct_identifiers_removed: sc.sensitivity.direct_identifiers_removed,
                synthetic: Some(sc.is_synthetic()),
                ..Default::default()
            };
            for flag in Flag::ALL {
                sensitivity.set_flag(flag, Some(f.effective_flag(&sc.sensitivity, flag).unwrap_or(true)));
            }
            FileEntry {
                content_url: f.content_url.clone(),
                id: f.id.clone(),
                additional_type: f.additional_type,
                modality: f.modality(),
                sensitivity,
                file_sets: sets.remove(&i).unwrap_or_default(),
            }
        })
        .collect()
}
