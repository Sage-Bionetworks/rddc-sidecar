//! The hand-written class table in `model.rs` against the vendored model:
//! the concrete classes of `data.yaml` with their `modality`, `contains*`,
//! `biometric` and `fileSetClass` annotations, and the classes the sidecar
//! schema accepts in `distribution`.

use std::collections::BTreeSet;

use rddc_sidecar_core::artifacts;
use rddc_sidecar_core::model::{
    ClassFlag, FileClass, FileObject, FileSensitivity, Flag, SensitivityDeclaration, SetClass,
};
use serde_yaml::Value;

const DATA_YAML: &str = include_str!("../schema/data.yaml");

fn annotation(class: &Value, key: &str) -> Option<String> {
    let a = class.get("annotations")?.get(key)?;
    let v = a.get("value").unwrap_or(a);
    v.as_str().map(str::to_string).or_else(|| v.as_bool().map(|b| b.to_string()))
}

/// Concrete data file classes: those with a `modality` annotation.
fn model_classes() -> Vec<(String, Value)> {
    let doc: Value = serde_yaml::from_str(DATA_YAML).unwrap();
    doc["classes"]
        .as_mapping()
        .unwrap()
        .iter()
        .filter(|(_, c)| !c.get("abstract").and_then(Value::as_bool).unwrap_or(false))
        .filter(|(_, c)| annotation(c, "modality").is_some())
        .map(|(k, c)| (k.as_str().unwrap().to_string(), c.clone()))
        .collect()
}

#[test]
fn file_classes_match_data_yaml() {
    let model = model_classes();
    let names: BTreeSet<&str> = model.iter().map(|(k, _)| k.as_str()).collect();
    let tool: BTreeSet<&str> = FileClass::ALL.iter().map(|c| c.local_name()).collect();
    assert_eq!(tool, names, "FileClass lists the concrete classes of data.yaml");
    for (name, c) in &model {
        let class = FileClass::parse(&format!("rddc:{name}")).unwrap();
        assert_eq!(class.modality().as_str(), annotation(c, "modality").unwrap(), "{name} modality");
        for f in Flag::ALL {
            let expected = match annotation(c, f.as_str()).as_deref() {
                Some("false") => Some(ClassFlag::Default),
                Some("always") => Some(ClassFlag::Always),
                Some("n/a") => Some(ClassFlag::NotApplicable),
                Some(other) => panic!("{name}: unknown {} value {other}", f.as_str()),
                None if f == Flag::ContainsBiometricIdentifiers
                    && annotation(c, "biometric").as_deref() == Some("true") =>
                {
                    Some(ClassFlag::Always)
                }
                None => None,
            };
            assert_eq!(class.class_flag(f), expected, "{name} {}", f.as_str());
        }
    }
}

#[test]
fn classes_match_the_distribution_schema() {
    let schema = artifacts::sidecar_schema();
    let items = &schema["properties"]["distribution"]["items"];
    let accepted: BTreeSet<String> = items["anyOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["$ref"].as_str().unwrap().rsplit('/').next().unwrap().to_string())
        .collect();
    let tool: BTreeSet<String> = FileClass::ALL
        .iter()
        .map(|c| c.local_name().to_string())
        .chain(SetClass::ALL.iter().map(|c| c.local_name().to_string()))
        .collect();
    assert_eq!(tool, accepted);
}

#[test]
fn notes_only_sensitivity_matches_the_schema() {
    let defs = &artifacts::sidecar_schema()["$defs"];
    for c in FileClass::ALL {
        let s = &defs[c.local_name()]["properties"]["sensitivity"]["anyOf"][0]["$ref"];
        let fixed = s.as_str() == Some("#/$defs/FixedSensitivity");
        assert_eq!(c.sensitivity_notes_only(), fixed, "{}", c.local_name());
    }
}

#[test]
fn generator_helpers_match_required_fields() {
    let defs = &artifacts::sidecar_schema()["$defs"];
    for c in FileClass::ALL {
        let required: BTreeSet<&str> =
            defs[c.local_name()]["required"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        let name = c.local_name();
        assert_eq!(required.contains("referenceGenome"), c.requires_reference_genome(), "{name} referenceGenome");
        assert_eq!(required.contains("sequencingPlatform"), c.is_genomics(), "{name} sequencingPlatform");
        if c.is_genomics() || c.is_imaging() {
            assert!(required.contains("measurementTechnique"), "{name} measurementTechnique");
        }
    }
}

/// A file's flag in rddc-model's order: what the class fixes, the file, the batch, the class default.
#[test]
fn effective_flag_follows_the_model_order() {
    let bio = Flag::ContainsBiometricIdentifiers;
    let header = |v| SensitivityDeclaration { contains_biometric_identifiers: v, ..Default::default() };
    let flag = |class, file: Option<bool>, batch| {
        let mut f = FileObject::new("f".into(), class, "f".into(), 0, "text/csv".into(), "0".into(), None);
        f.sensitivity = file.map(|v| FileSensitivity { contains_biometric_identifiers: Some(v), ..Default::default() });
        f.effective_flag(&header(batch), bio)
    };
    // OmopTableFile defaults the flag to false; the batch and then the file override the default.
    assert_eq!(flag(FileClass::OmopTableFile, None, None), Some(false));
    assert_eq!(flag(FileClass::OmopTableFile, None, Some(true)), Some(true));
    assert_eq!(flag(FileClass::OmopTableFile, Some(false), Some(true)), Some(false));
    // FacialImagingFile fixes it; TabularFile says nothing, so it stays unknown.
    assert_eq!(flag(FileClass::FacialImagingFile, None, Some(false)), Some(true));
    // FastqFile marks it n/a: fixed false, whatever the batch says.
    assert_eq!(flag(FileClass::FastqFile, None, Some(true)), Some(false));
    assert_eq!(flag(FileClass::TabularFile, None, None), None);
}

/// `schema --classes` against the table built straight from `data.yaml` and the schema: each
/// `cr:FileObject` class the schema accepts in `distribution`, keyed by its `additionalType`.
#[test]
fn class_table_matches_data_yaml() {
    let doc: Value = serde_yaml::from_str(DATA_YAML).unwrap();
    let schema = artifacts::sidecar_schema();
    let mut expected = serde_json::Map::new();
    for r in schema["properties"]["distribution"]["items"]["anyOf"].as_array().unwrap() {
        let name = r["$ref"].as_str().unwrap().rsplit('/').next().unwrap();
        let props = &schema["$defs"][name]["properties"];
        if props["@type"]["const"] != "cr:FileObject" {
            continue;
        }
        let c = &doc["classes"][name];
        let (mut fixed, mut default) = (serde_json::Map::new(), serde_json::Map::new());
        for f in Flag::ALL.map(Flag::as_str) {
            match annotation(c, f).as_deref() {
                Some("always") => fixed.insert(f.into(), true.into()),
                Some("n/a") => fixed.insert(f.into(), false.into()),
                Some("false") => default.insert(f.into(), false.into()),
                None => None,
                Some(other) => panic!("{name}: unknown {f} value {other}"),
            };
        }
        if annotation(c, "biometric").as_deref() == Some("true") {
            fixed.insert("containsBiometricIdentifiers".into(), true.into());
        }
        let key = props["additionalType"]["enum"][0].as_str().unwrap().to_string();
        let facts = serde_json::json!({
            "modality": annotation(c, "modality").unwrap(),
            "fixedSensitivity": fixed,
            "defaultSensitivity": default,
            "fileSetClass": annotation(c, "fileSetClass").map(|s| format!("rddc:{s}")),
        });
        expected.insert(key, facts);
    }
    let table = artifacts::file_classes();
    assert_eq!(table["fileClasses"], serde_json::Value::Object(expected));
    assert!(table["fileClasses"].as_object().unwrap().keys().is_sorted());
    assert_eq!(table["schemaVersion"], artifacts::schema_version());
    assert_eq!(table["rddcModel"], artifacts::model_ref());
}
