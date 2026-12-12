//! One test per validation rule (spec 7.2): the base batch passes the rule,
//! a mutation fails it.

use std::io::Write;
use std::path::{Path, PathBuf};

use rddc_sidecar_core::confirm::{confirm, Selectors};
use rddc_sidecar_core::generate::{generate, GenerateOptions, IdentityOptions};
use rddc_sidecar_core::io::to_canonical_json;
use rddc_sidecar_core::model::{
    GenomicsAssay, IdSystem, ImagingTechnique, Interaction, Modality, ReferenceGenome, Sidecar, SourceDescriptor,
    SubjectEntry, VariantOrigin,
};
use rddc_sidecar_core::notice::{notice, NoticeOptions};
use rddc_sidecar_core::report::Report;
use rddc_sidecar_core::validate::{validate_document, validate_path, ValidateOptions};
use serde_json::{json, Value};

fn gz(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

const CCDA: &str = r#"<?xml version="1.0"?>
<ClinicalDocument xmlns="urn:hl7-org:v3">
  <templateId root="2.16.840.1.113883.10.20.22.1.1" extension="2015-08-01"/>
  <recordTarget><patientRole><id root="2.16.840.1.113883.19.5" extension="P0001"/></patientRole></recordTarget>
</ClinicalDocument>
"#;

fn base_files() -> Vec<(&'static str, Vec<u8>)> {
    let person =
        "person_id,gender_concept_id,year_of_birth,month_of_birth,day_of_birth,birth_datetime,race_concept_id,\
ethnicity_concept_id,location_id,provider_id,care_site_id,person_source_value,gender_source_value,\
gender_source_concept_id,race_source_value,race_source_concept_id,ethnicity_source_value,ethnicity_source_concept_id\n\
1,8532,1990,1,1,,0,0,,,,p1,F,0,,0,,0\n2,8507,1985,1,1,,0,0,,,,p2,M,0,,0,,0\n";
    vec![
        ("fhir/Patient.ndjson", b"{\"resourceType\":\"Patient\",\"id\":\"p1\"}\n{\"resourceType\":\"Patient\",\"id\":\"p2\"}\n".to_vec()),
        ("fhir/Observation.ndjson.gz", gz(b"{\"resourceType\":\"Observation\",\"id\":\"o1\"}\n")),
        (
            "fhir/export_status.json",
            br#"{"transactionTime":"2026-10-27T08:00:00Z","request":"x","requiresAccessToken":false,
"output":[{"type":"Patient","url":"https://h/Patient.ndjson"},{"type":"Observation","url":"https://h/Observation.ndjson.gz"}],"error":[]}"#
                .to_vec(),
        ),
        ("omop/person.csv", person.as_bytes().to_vec()),
        (
            "omop/observation_period.csv",
            b"observation_period_id,person_id,observation_period_start_date,observation_period_end_date,period_type_concept_id\n1,1,2020-01-01,2021-01-01,0\n".to_vec(),
        ),
        (
            "omop/cdm_source.csv",
            b"cdm_source_name,cdm_source_abbreviation,cdm_holder,source_description,source_documentation_reference,cdm_etl_reference,source_release_date,cdm_release_date,cdm_version,cdm_version_concept_id,vocabulary_version\nSite A,SA,,,,,2026-10-01,2026-10-02,v5.4,756265,v5.0 25-AUG-2026\n".to_vec(),
        ),
        ("registry/patients.csv", b"id,sex\nR1,F\nR2,M\n".to_vec()),
        ("registry/visits.csv", b"id,patient_id,visit_date\nV1,R1,2026-01-01\nV2,R2,2026-01-02\n".to_vec()),
        ("notes/p1-note.txt", b"Seen today.\n".to_vec()),
        ("ccda/doc1.xml", CCDA.as_bytes().to_vec()),
    ]
}

fn descriptor() -> SourceDescriptor {
    serde_json::from_value(json!({
        "conformsTo": ["https://w3id.org/rddc/source-descriptor/0.1.0"],
        "contributorId": "ta2-site-a",
        "contributorContact": "data-steward@ta2-site-a.example.org",
        "sourceId": "src-1",
        "bucket": "rddc-deposit",
        "prefixPattern": "{sourceId}/{batchId}/",
        "modalities": ["clinical_fhir", "clinical_omop", "clinical_tabular", "clinical_text", "clinical_ccda"],
        "registerVersion": "2026-10-20",
        "issuedAt": "2026-10-20T00:00:00Z",
        "issuedBy": {"@type": "sc:Organization", "name": "RDDC ACT"}
    }))
    .unwrap()
}

struct Fx {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    doc: Value,
}

fn write_files(dir: &Path, files: &[(&str, Vec<u8>)]) {
    for (k, v) in files {
        let p = dir.join(k);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v).unwrap();
    }
}

fn gen_opts() -> GenerateOptions {
    GenerateOptions {
        identity: IdentityOptions { descriptor: Some(descriptor()), ..Default::default() },
        batch_id: "b01".into(),
        attest_direct_identifiers_removed: true,
        sidecar_id: Some("urn:uuid:00000000-0000-4000-8000-000000000001".into()),
        created_at: Some("2026-10-28T12:00:00Z".into()),
        ..Default::default()
    }
}

/// The base batch with every inferred value confirmed.
fn fx_with(files: &[(&str, Vec<u8>)], opts: GenerateOptions) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("batch");
    write_files(&dir, files);
    let g = generate(&dir, &opts, &|_, _| {}).unwrap();
    let (sc, _) = confirm(&g.sidecar, &Selectors { all_inferred: true, ..Default::default() }).unwrap();
    let doc = serde_json::from_str(&to_canonical_json(&sc)).unwrap();
    Fx { _tmp: tmp, dir, doc }
}

fn fx() -> Fx {
    fx_with(&base_files(), gen_opts())
}

fn vopts() -> ValidateOptions {
    ValidateOptions { descriptor: Some(descriptor()), ..Default::default() }
}

impl Fx {
    fn validate_doc(&self, doc: &Value, mut opts: ValidateOptions) -> Report {
        let p = self.dir.join("_sidecar.json");
        std::fs::write(&p, serde_json::to_string_pretty(doc).unwrap()).unwrap();
        opts.data_dir = Some(self.dir.clone());
        validate_path(&p, &opts).unwrap()
    }
    fn check(&self, f: impl FnOnce(&mut Value)) -> Report {
        let mut d = self.doc.clone();
        f(&mut d);
        self.validate_doc(&d, vopts())
    }
    fn base(&self) -> Report {
        self.validate_doc(&self.doc, vopts())
    }
    fn file(&self, url: &str) -> usize {
        self.doc["distribution"].as_array().unwrap().iter().position(|d| d["contentUrl"] == url).unwrap()
    }
    fn set(&self, id: &str) -> usize {
        self.doc["distribution"].as_array().unwrap().iter().position(|d| d["@id"] == id).unwrap()
    }
}

fn at<'a>(d: &'a mut Value, p: &str) -> &'a mut Value {
    d.pointer_mut(p).unwrap_or_else(|| panic!("no {p}"))
}

fn obj<'a>(d: &'a mut Value, p: &str) -> &'a mut serde_json::Map<String, Value> {
    at(d, p).as_object_mut().unwrap()
}

fn assert_rule(r: &Report, rule: &str) {
    assert!(r.has_rule(rule), "expected {rule}, got {:#?}", r.findings);
}

#[test]
fn base_batch_is_clean() {
    let fx = fx();
    let r = fx.base();
    assert!(r.ok, "{:#?}", r.findings);
    assert_eq!(r.counts.warning, 0, "{:#?}", r.findings);
}

/// Each rule test checks the base passes the rule, then the mutation fails it.
macro_rules! rule {
    ($name:ident, $rule:literal, |$fx:ident| $body:expr) => {
        #[test]
        fn $name() {
            let $fx = fx();
            assert!(!$fx.base().has_rule($rule), "base batch has {}", $rule);
            let r: Report = $body;
            assert_rule(&r, $rule);
        }
    };
}

fn document(bytes: &[u8]) -> Report {
    validate_document(bytes, "x", &ValidateOptions::default())
}

#[test]
fn syntax_rules() {
    assert_rule(&document(b"{\"a\": "), "syntax.json");
    assert_rule(&document(b"\xff\xfe"), "syntax.utf8");
}

rule!(schema_invalid, "schema.invalid", |fx| fx.check(|d| {
    obj(d, "").insert("batchName".into(), json!("x"));
}));
rule!(schema_unknown_class, "schema.unknown_class", |fx| {
    let i = fx.file("fhir/Patient.ndjson");
    fx.check(|d| *at(d, &format!("/distribution/{i}/additionalType")) = json!("rddc:Nope"))
});
rule!(schema_conforms_to, "schema.conforms_to", |fx| fx.check(|d| {
    *at(d, "/conformsTo") = json!(["http://mlcommons.org/croissant/1.1"]);
}));
rule!(schema_version_unsupported, "schema.version_unsupported", |fx| fx.check(|d| {
    *at(d, "/conformsTo/1") = json!("https://w3id.org/rddc/sidecar/9.0.0");
}));

rule!(identity_duplicate_id, "identity.duplicate_id", |fx| {
    let (a, b) = (fx.file("fhir/Patient.ndjson"), fx.file("notes/p1-note.txt"));
    fx.check(|d| {
        let id = d["distribution"][a]["@id"].clone();
        *at(d, &format!("/distribution/{b}/@id")) = id;
    })
});
rule!(identity_duplicate_content_url, "identity.duplicate_content_url", |fx| {
    let b = fx.file("notes/p1-note.txt");
    fx.check(|d| *at(d, &format!("/distribution/{b}/contentUrl")) = json!("fhir/Patient.ndjson"))
});
rule!(identity_reserved_name, "identity.reserved_name", |fx| {
    let b = fx.file("notes/p1-note.txt");
    fx.check(|d| *at(d, &format!("/distribution/{b}/contentUrl")) = json!("_sidecar.json"))
});
rule!(identity_url_batch_mismatch, "identity.url_batch_mismatch", |fx| fx.check(|d| {
    *at(d, "/url") = json!("s3://rddc-deposit/src-1/other/");
}));

rule!(reconciliation_missing_object, "reconciliation.missing_object", |fx| {
    std::fs::remove_file(fx.dir.join("notes/p1-note.txt")).unwrap();
    fx.check(|_| {})
});
rule!(reconciliation_unlisted_object, "reconciliation.unlisted_object", |fx| {
    std::fs::write(fx.dir.join("notes/extra.txt"), b"x").unwrap();
    fx.check(|_| {})
});

rule!(integrity_size_mismatch, "integrity.size_mismatch", |fx| {
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| *at(d, &format!("/distribution/{i}/contentSize")) = json!("1 B"))
});
rule!(integrity_checksum_mismatch, "integrity.checksum_mismatch", |fx| {
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| *at(d, &format!("/distribution/{i}/sha256")) = json!("0".repeat(64)))
});
rule!(integrity_skipped, "integrity.skipped", |fx| {
    let d = fx.doc.clone();
    fx.validate_doc(&d, ValidateOptions { checksums: false, ..vopts() })
});

#[test]
fn integrity_checksums_off_still_checks_sizes() {
    let fx = fx();
    let i = fx.file("notes/p1-note.txt");
    let mut d = fx.doc.clone();
    *at(&mut d, &format!("/distribution/{i}/sha256")) = json!("0".repeat(64));
    let r = fx.validate_doc(&d, ValidateOptions { checksums: false, ..vopts() });
    assert!(!r.has_rule("integrity.checksum_mismatch"));
    *at(&mut d, &format!("/distribution/{i}/contentSize")) = json!("1 B");
    let r = fx.validate_doc(&d, ValidateOptions { checksums: false, ..vopts() });
    assert_rule(&r, "integrity.size_mismatch");
}

rule!(references_unknown_node, "references.unknown_node", |fx| {
    let s = fx.set("omop_cdm_instance");
    fx.check(|d| {
        *at(d, &format!("/distribution/{s}/hasPart/0/@id")) = json!("urn:uuid:00000000-0000-4000-8000-0000000000ff")
    })
});
rule!(references_member_not_file, "references.member_not_file", |fx| {
    let s = fx.set("omop_cdm_instance");
    fx.check(|d| *at(d, &format!("/distribution/{s}/hasPart/0/@id")) = json!("fhir_bulk_export"))
});
rule!(references_glob_empty, "references.glob_empty", |fx| {
    let s = fx.set("omop_cdm_instance");
    fx.check(|d| *at(d, &format!("/distribution/{s}/includes")) = json!(["nothing/*.csv"]))
});
rule!(references_glob_member_mismatch, "references.glob_member_mismatch", |fx| {
    let s = fx.set("omop_cdm_instance");
    fx.check(|d| *at(d, &format!("/distribution/{s}/includes")) = json!(["omop/person.csv"]))
});
rule!(references_self, "references.self", |fx| {
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| {
        let id = d["distribution"][i]["@id"].clone();
        obj(d, &format!("/distribution/{i}")).insert("wasDerivedFrom".into(), json!([{"@id": id}]));
    })
});

rule!(references_unknown_input_file, "references.unknown_node", |fx| {
    // A file's wasDerivedFrom names only files in the same sidecar.
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| {
        obj(d, &format!("/distribution/{i}"))
            .insert("wasDerivedFrom".into(), json!([{"@id": "urn:uuid:00000000-0000-4000-8000-0000000000aa"}]));
    })
});

#[test]
fn references_input_file_in_sidecar() {
    let fx = fx();
    let (i, j) = (fx.file("notes/p1-note.txt"), fx.file("fhir/Patient.ndjson"));
    let mut d = fx.doc.clone();
    let id = d["distribution"][j]["@id"].clone();
    obj(&mut d, &format!("/distribution/{i}")).insert("wasDerivedFrom".into(), json!([{"@id": id}]));
    let r = fx.validate_doc(&d, vopts());
    assert!(r.ok, "{:#?}", r.findings);
}

rule!(subjects_duplicate, "subjects.duplicate", |fx| fx.check(|d| {
    let s = d["subjects"][0].clone();
    at(d, "/subjects").as_array_mut().unwrap().push(s);
}));
rule!(subjects_unresolved, "subjects.unresolved", |fx| {
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| *at(d, &format!("/distribution/{i}/subjectIds")) = json!(["nobody"]))
});
rule!(subjects_name_like_id, "subjects.name_like_id", |fx| {
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| {
        *at(d, "/subjects/0/subjectId") = json!("John_Smith");
        *at(d, &format!("/distribution/{i}/subjectIds")) = json!(["John_Smith"]);
    })
});

fn notice_doc(interaction: Interaction, consent_ref: Option<&str>) -> Value {
    let subjects = vec![SubjectEntry {
        subject_id: "P1".into(),
        id_system: IdSystem::Contributor,
        identifier_system_uri: None,
        consent_ref: consent_ref.map(str::to_string),
        additional_property: None,
    }];
    let o = NoticeOptions {
        identity: IdentityOptions { descriptor: Some(descriptor()), ..Default::default() },
        batch_id: "n01".into(),
        interaction: Some(interaction),
        notice_ref: Some("govern:notice/1".into()),
        attest_direct_identifiers_removed: true,
        ..Default::default()
    };
    serde_json::from_str(&to_canonical_json(&notice(subjects, &o).unwrap())).unwrap()
}

#[test]
fn notice_rules() {
    let v = |d: &Value| validate_document(&serde_json::to_vec(d).unwrap(), "x", &vopts());
    let w = notice_doc(Interaction::Withdraw, None);
    assert!(v(&w).ok, "{:#?}", v(&w).findings);
    let mut empty = w.clone();
    *at(&mut empty, "/subjects") = json!([]);
    assert_rule(&v(&empty), "subjects.empty_table");
    let mut with_file = w.clone();
    let fx = fx();
    let f = fx.doc["distribution"][fx.file("notes/p1-note.txt")].clone();
    at(&mut with_file, "/distribution").as_array_mut().unwrap().push(f);
    assert_rule(&v(&with_file), "subjects.files_in_notice");
    let c = notice_doc(Interaction::Consent, Some("consent/v2"));
    assert!(v(&c).ok, "{:#?}", v(&c).findings);
    let mut no_ref = c.clone();
    obj(&mut no_ref, "/subjects/0").shift_remove("consentRef");
    assert_rule(&v(&no_ref), "subjects.consent_ref_missing");
}

#[test]
fn subjects_empty_table_in_add_batches() {
    let fx = fx();
    let mut d = fx.doc.clone();
    *at(&mut d, "/subjects") = json!([]);
    // Clinical files need subjects.
    let r = fx.validate_doc(&d, vopts());
    assert_rule(&r, "subjects.empty_table");
    // An add batch of metadata files alone may have none.
    let meta = |d: &mut Value| {
        for item in at(d, "/distribution").as_array_mut().unwrap() {
            if item["@type"] == "cr:FileObject" {
                item["modality"] = json!("metadata");
            }
        }
    };
    meta(&mut d);
    let r = fx.validate_doc(&d, vopts());
    assert!(!r.has_rule("subjects.empty_table"), "{:#?}", r.findings);
}

#[test]
fn subjects_unreferenced() {
    let fx = fx();
    assert!(!fx.base().has_rule("subjects.unreferenced"));
    let mut d = fx.doc.clone();
    // Every file lists subjects; the table has one more.
    for item in at(&mut d, "/distribution").as_array_mut().unwrap() {
        if item["@type"] == "cr:FileObject" && item.get("subjectIds").is_none() {
            item.as_object_mut().unwrap().insert("subjectIds".into(), json!(["p1"]));
        }
    }
    at(&mut d, "/subjects").as_array_mut().unwrap().push(json!({"subjectId": "zz9", "idSystem": "contributor"}));
    assert_rule(&fx.validate_doc(&d, vopts()), "subjects.unreferenced");
}

rule!(sensitivity_attestation, "sensitivity.attestation", |fx| fx.check(|d| {
    *at(d, "/sensitivity/directIdentifiersRemoved") = json!(false);
}));
rule!(sensitivity_identifier_column, "sensitivity.identifier_column", |fx| {
    std::fs::write(fx.dir.join("registry/patients.csv"), b"id,sex,SSN\nR1,F,x\nR2,M,y\n").unwrap();
    fx.check(|_| {})
});
rule!(sensitivity_identifier_in_key, "sensitivity.identifier_in_key", |fx| {
    std::fs::rename(fx.dir.join("notes/p1-note.txt"), fx.dir.join("notes/John_Smith.txt")).unwrap();
    let i = fx.file("notes/p1-note.txt");
    fx.check(|d| {
        *at(d, &format!("/distribution/{i}/contentUrl")) = json!("notes/John_Smith.txt");
        *at(d, &format!("/distribution/{i}/name")) = json!("notes/John_Smith.txt");
    })
});
rule!(sensitivity_free_text_contradiction, "sensitivity.free_text_contradiction", |fx| fx.check(|d| {
    *at(d, "/sensitivity/containsFreeText") = json!(false);
}));

#[test]
fn sensitivity_biometrics_undeclared() {
    let mut files = base_files();
    files.push(("images/scan.png", b"\x89PNG\r\n\x1a\n0000".to_vec()));
    let opts = GenerateOptions { imaging_technique: Some(ImagingTechnique::Photography), ..gen_opts() };
    let fx = fx_with(&files, opts.clone());
    assert_rule(&fx.base(), "sensitivity.biometrics_undeclared");
    let declared = fx_with(
        &files,
        GenerateOptions {
            declare: vec![(rddc_sidecar_core::model::Flag::ContainsBiometricIdentifiers, false)],
            ..opts
        },
    );
    assert!(!declared.base().has_rule("sensitivity.biometrics_undeclared"));
}

/// A class default does not stop a detected flag from overriding a batch that declares it false.
#[test]
fn detected_flag_overrides_a_declared_false_on_a_defaulting_class() {
    use rddc_sidecar_core::manifest::{Manifest, ManifestRow};
    use rddc_sidecar_core::model::{FileClass, Flag};
    let mut files = base_files();
    files.push(("lab/results.csv", b"id,zip\nR1,02139\n".to_vec()));
    // GeneticTestResultFile defaults containsSubStateGeography to false.
    let row = ManifestRow { class: Some(FileClass::GeneticTestResultFile), ..Default::default() };
    let manifest = Manifest { rows: [("lab/results.csv".to_string(), row)].into() };
    let declare = vec![(Flag::ContainsSubStateGeography, false)];
    let fx = fx_with(&files, GenerateOptions { declare, manifest: Some(manifest), ..gen_opts() });
    let d = &fx.doc["distribution"][fx.file("lab/results.csv")];
    assert_eq!(d["additionalType"], "rddc:GeneticTestResultFile");
    assert_eq!(d["sensitivity"]["containsSubStateGeography"], true);
}

#[test]
fn synthetic_turns_identifier_errors_into_warnings() {
    let fx = fx();
    let mut d = fx.doc.clone();
    *at(&mut d, "/subjects/0/subjectId") = json!("John_Smith");
    let sev = |r: &Report| r.findings.iter().find(|f| f.rule == "subjects.name_like_id").unwrap().severity;
    assert_eq!(sev(&fx.validate_doc(&d, vopts())), rddc_sidecar_core::report::Severity::Error);
    obj(&mut d, "/sensitivity").insert("synthetic".into(), json!(true));
    assert_eq!(sev(&fx.validate_doc(&d, vopts())), rddc_sidecar_core::report::Severity::Warning);
}

rule!(conformance_class_mismatch, "conformance.class_mismatch", |fx| {
    std::fs::write(fx.dir.join("ccda/doc1.xml"), b"<note/>").unwrap();
    fx.check(|_| {})
});
rule!(conformance_resource_type_mismatch, "conformance.resource_type_mismatch", |fx| {
    std::fs::write(
        fx.dir.join("fhir/Patient.ndjson"),
        b"{\"resourceType\":\"Patient\",\"id\":\"p1\"}\n{\"resourceType\":\"Observation\",\"id\":\"o\"}\n",
    )
    .unwrap();
    fx.check(|_| {})
});
rule!(conformance_set_member_class, "conformance.set_member_class", |fx| {
    let (s, f) = (fx.set("omop_cdm_instance"), fx.file("fhir/Patient.ndjson"));
    fx.check(|d| {
        let id = d["distribution"][f]["@id"].clone();
        at(d, &format!("/distribution/{s}/hasPart")).as_array_mut().unwrap().push(json!({"@id": id}));
    })
});
rule!(conformance_omop_required_tables, "conformance.omop_required_tables", |fx| {
    let (s, op) = (fx.set("omop_cdm_instance"), fx.file("omop/observation_period.csv"));
    fx.check(|d| {
        let id = d["distribution"][op]["@id"].clone();
        *at(d, &format!("/distribution/{s}/includes")) = json!(["omop/person.csv", "omop/cdm_source.csv"]);
        at(d, &format!("/distribution/{s}/hasPart")).as_array_mut().unwrap().retain(|p| p["@id"] != id);
    })
});
rule!(schema_omop_unknown_table, "schema.invalid", |fx| {
    let i = fx.file("omop/person.csv");
    fx.check(|d| *at(d, &format!("/distribution/{i}/cdmTable")) = json!("personnel"))
});
rule!(conformance_fhir_bulk_patient, "conformance.fhir_bulk_patient", |fx| {
    let (s, p) = (fx.set("fhir_bulk_export"), fx.file("fhir/Patient.ndjson"));
    fx.check(|d| {
        let id = d["distribution"][p]["@id"].clone();
        *at(d, &format!("/distribution/{s}/includes")) = json!(["fhir/*.ndjson.gz"]);
        at(d, &format!("/distribution/{s}/hasPart")).as_array_mut().unwrap().retain(|x| x["@id"] != id);
    })
});
rule!(conformance_pinned_standard, "conformance.pinned_standard", |fx| {
    let s = fx.set("fhir_bulk_export");
    fx.check(|d| *at(d, &format!("/distribution/{s}/conformsTo")) = json!(["http://hl7.org/fhir/R5"]))
});
rule!(conformance_compression, "conformance.compression", |fx| {
    let i = fx.file("fhir/Observation.ndjson.gz");
    fx.check(|d| {
        obj(d, &format!("/distribution/{i}")).shift_remove("compression");
    })
});
rule!(conformance_unassigned, "conformance.unassigned", |fx| fx.check(|d| {
    at(d, "/distribution").as_array_mut().unwrap().retain(|x| x["@id"] != "fhir_bulk_export");
}));

#[test]
fn confirmation_unconfirmed_inferred() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path(), &base_files());
    let g = generate(tmp.path(), &gen_opts(), &|_, _| {}).unwrap();
    let p = tmp.path().join("_sidecar.json");
    std::fs::write(&p, to_canonical_json(&g.sidecar)).unwrap();
    let opts = ValidateOptions { data_dir: Some(tmp.path().into()), ..vopts() };
    assert_rule(&validate_path(&p, &opts).unwrap(), "confirmation.unconfirmed_inferred");
    assert!(!fx().base().has_rule("confirmation.unconfirmed_inferred"));
}

#[test]
fn register_descriptor_absent() {
    let fx = fx();
    let d = fx.doc.clone();
    assert_rule(&fx.validate_doc(&d, ValidateOptions::default()), "register.descriptor_absent");
}
rule!(register_mismatch, "register.mismatch", |fx| fx.check(|d| {
    *at(d, "/contributorId") = json!("someone-else");
}));
#[test]
fn register_modality() {
    // The class sets the modality: clinical notes need clinical_text registered.
    let fx = fx();
    let mut d = descriptor();
    d.modalities.retain(|m| m.as_str() != "clinical_text");
    let r = fx.validate_doc(&fx.doc, ValidateOptions { descriptor: Some(d), ..vopts() });
    assert_rule(&r, "register.modality");
}
rule!(register_descriptor_stale, "register.descriptor_stale", |fx| fx.check(|d| {
    *at(d, "/registerVersion") = json!("2026-01-01");
}));

#[test]
fn previous_gives_changed_content_a_new_id() {
    let fx = fx();
    let prev: Sidecar = serde_json::from_value(fx.doc.clone()).unwrap();
    std::fs::write(fx.dir.join("notes/p1-note.txt"), b"Seen today. Corrected.\n").unwrap();
    std::fs::remove_file(fx.dir.join("_sidecar.json")).ok();
    let opts = GenerateOptions { batch_id: "b02".into(), previous: Some(prev.clone()), ..gen_opts() };
    let g = generate(&fx.dir, &opts, &|_, _| {}).unwrap();
    assert_eq!(g.sidecar.files().count(), prev.files().count(), "every file is listed");
    let old = prev.files().find(|(_, f)| f.content_url == "notes/p1-note.txt").unwrap().1;
    let new = g.sidecar.files().find(|(_, f)| f.content_url == "notes/p1-note.txt").unwrap().1;
    assert_ne!(new.id, old.id, "changed content gets a new @id (FR-6)");
}

#[test]
fn previous_carries_ids_forward_and_follows_moves() {
    let fx = fx();
    let prev: Sidecar = serde_json::from_value(fx.doc.clone()).unwrap();
    let old = prev.files().find(|(_, f)| f.content_url == "notes/p1-note.txt").unwrap().1.clone();
    std::fs::remove_file(fx.dir.join("_sidecar.json")).ok();
    std::fs::rename(fx.dir.join("notes/p1-note.txt"), fx.dir.join("notes/p1-moved.txt")).unwrap();
    let opts = GenerateOptions { batch_id: "b02".into(), previous: Some(prev.clone()), ..gen_opts() };
    let g = generate(&fx.dir, &opts, &|_, _| {}).unwrap();
    let moved = g.sidecar.files().find(|(_, f)| f.content_url == "notes/p1-moved.txt").unwrap().1;
    assert_eq!(moved.id, old.id, "a move keeps the @id");
    let same = g.sidecar.files().find(|(_, f)| f.content_url == "fhir/Patient.ndjson").unwrap().1;
    let was = prev.files().find(|(_, f)| f.content_url == "fhir/Patient.ndjson").unwrap().1;
    assert_eq!(same.id, was.id, "unchanged files keep the @id under a new batch ID");
}

#[test]
fn reports_never_contain_values() {
    let fx = fx();
    std::fs::write(fx.dir.join("registry/patients.csv"), b"id,sex,SSN\nR1,F,123-45-6789\nR2,M,987-65-4321\n").unwrap();
    let r = fx.check(|_| {});
    let text = serde_json::to_string(&r).unwrap();
    assert!(text.contains("column `SSN`"));
    assert!(!text.contains("123-45") && !text.contains("987-65"), "{text}");
}

#[test]
fn hostile_file_names() {
    let long = format!("deep/{}/{}.txt", "d".repeat(200), "n".repeat(200));
    // Tables throughout: a .txt file would be a clinical document, which needs subjects.
    let long = long.replace(".txt", ".csv");
    // Windows does not allow `*` or `?` in a file name and, by default, no path over 260
    // characters, so those two cases are narrowed there.
    let (glob, long) = if cfg!(windows) {
        ("glob/[x].csv", format!("deep/{}/{}.csv", "d".repeat(60), "n".repeat(60)))
    } else {
        ("glob/[x]*?.csv", long)
    };
    let names = ["unicode/ünïcødé 文件.csv", "spaces/a file with spaces.csv", glob, "dots/a..b.csv", &long];
    let files: Vec<(&str, Vec<u8>)> = names.iter().map(|n| (*n, b"a,b\n1,2\n3,4\n".to_vec())).collect();
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path(), &files);
    std::fs::write(tmp.path().join(".DS_Store"), b"x").unwrap();
    let opts = GenerateOptions {
        identity: IdentityOptions {
            contributor_id: Some("c".into()),
            contributor_contact: Some("c@example.org".into()),
            source_id: Some("s".into()),
            bucket: Some("rddc-x".into()),
            prefix: Some("{sourceId}/{batchId}/".into()),
            ..Default::default()
        },
        ..gen_opts()
    };
    let g = generate(tmp.path(), &opts, &|_, _| {}).unwrap();
    let urls: Vec<String> = g.sidecar.files().map(|(_, f)| f.content_url.clone()).collect();
    assert_eq!(urls.len(), names.len(), "hidden files are left out: {urls:?}");
    let (sc, _) = confirm(&g.sidecar, &Selectors { all_inferred: true, ..Default::default() }).unwrap();
    let p = tmp.path().join("_sidecar.json");
    std::fs::write(&p, to_canonical_json(&sc)).unwrap();
    let r = validate_path(&p, &ValidateOptions { data_dir: Some(tmp.path().into()), ..Default::default() }).unwrap();
    let unexpected: Vec<_> = r
        .findings
        .iter()
        // Plain tables yield no subjects.
        .filter(|f| {
            !matches!(f.rule.as_str(), "register.descriptor_absent" | "subjects.name_like_id" | "subjects.empty_table")
        })
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:#?}");
}

/// A gzipped BAM with the given SAM header text.
fn bam_bytes(header: &str) -> Vec<u8> {
    let mut raw = b"BAM\x01".to_vec();
    raw.extend((header.len() as u32).to_le_bytes());
    raw.extend(header.as_bytes());
    raw.extend(0u32.to_le_bytes());
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&raw).unwrap();
    enc.finish().unwrap()
}

fn genomics_files() -> Vec<(&'static str, Vec<u8>)> {
    let mut files = base_files();
    let fq = b"@r1\nACGT\n+\nIIII\n".to_vec();
    files.push(("seq/s1_R1.fastq", fq.clone()));
    files.push(("seq/s1_R2.fastq", fq));
    files.push(("seq/s1.bam", bam_bytes("@HD\tVN:1.6\n@SQ\tSN:chr1\tLN:248956422\n@RG\tID:r\tPL:ILLUMINA\n")));
    files.push(("seq/s1.vcf", b"##fileformat=VCFv4.2\n##contig=<ID=chr1,length=248956422>\n#CHROM\tPOS\n".to_vec()));
    files.push(("images/face.png", b"\x89PNG\r\n\x1a\n0000".to_vec()));
    files
}

#[test]
fn genomics_and_imaging_get_concrete_classes_and_declared_values() {
    let files = genomics_files();
    let opts = GenerateOptions {
        assay: Some(GenomicsAssay::Wgs),
        // Fills the FASTQs; the BAM header states its own platform.
        sequencing_platform: Some(rddc_sidecar_core::model::SequencingPlatform::Other),
        imaging_technique: Some(ImagingTechnique::Photography),
        declare: vec![(rddc_sidecar_core::model::Flag::ContainsBiometricIdentifiers, true)],
        ..gen_opts()
    };
    let fx = fx_with(&files, opts);
    let item = |url: &str| fx.doc["distribution"][fx.file(url)].clone();
    assert_eq!(item("seq/s1_R1.fastq")["additionalType"], "rddc:FastqFile");
    assert_eq!(item("seq/s1_R1.fastq")["encodingFormat"], "text/plain");
    assert_eq!(item("seq/s1_R1.fastq")["sequencingPlatform"], "other");
    assert!(item("seq/s1_R1.fastq")["pairedWith"].is_object());
    assert_eq!(item("seq/s1.bam")["additionalType"], "rddc:BamFile");
    assert_eq!(item("seq/s1.bam")["sequencingPlatform"], "illumina");
    assert_eq!(item("seq/s1.bam")["referenceGenome"], ReferenceGenome::Grch38.as_str());
    assert_eq!(item("seq/s1.bam")["measurementTechnique"], "wgs");
    assert_eq!(item("seq/s1.vcf")["additionalType"], "rddc:GermlineVariantFile");
    assert_eq!(item("images/face.png")["additionalType"], "rddc:ImageFile");
    assert_eq!(item("images/face.png")["measurementTechnique"], "photography");
    // Genomics files carry no per-file flags: the class fixes them.
    assert!(item("seq/s1.bam").get("sensitivity").is_none());
    let mut d = descriptor();
    d.modalities.extend([Modality::Genomics, Modality::Imaging]);
    let r = fx.validate_doc(&fx.doc, ValidateOptions { descriptor: Some(d), ..vopts() });
    assert!(r.ok, "{:#?}", r.findings);
}

#[test]
fn undeclared_genomics_values_are_noted_and_fail_the_schema() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path(), &genomics_files());
    let g = generate(tmp.path(), &gen_opts(), &|_, _| {}).unwrap();
    let notes = g.notes.join("\n");
    assert!(notes.contains("seq/s1_R1.fastq: the file does not state measurementTechnique (--assay)"), "{notes}");
    assert!(notes.contains("--imaging-technique"), "{notes}");
    let doc = serde_json::to_vec(&g.sidecar).unwrap();
    let r = validate_document(&doc, "x", &ValidateOptions::default());
    assert!(r.findings.iter().any(|f| f.rule == "schema.invalid" && f.message.contains("measurementTechnique")));
}

#[test]
fn variant_origin_declares_the_class() {
    let opts = GenerateOptions {
        assay: Some(GenomicsAssay::Wes),
        sequencing_platform: Some(rddc_sidecar_core::model::SequencingPlatform::Illumina),
        imaging_technique: Some(ImagingTechnique::Photography),
        variant_origin: Some(VariantOrigin::Somatic),
        ..gen_opts()
    };
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path(), &genomics_files());
    let g = generate(tmp.path(), &opts, &|_, _| {}).unwrap();
    let (_, vcf) = g.sidecar.files().find(|(_, f)| f.content_url == "seq/s1.vcf").unwrap();
    assert_eq!(vcf.additional_type.as_str(), "rddc:SomaticVariantFile");
    let o = vcf.value_origins.iter().flatten().find(|o| o.field_path == "/additionalType").unwrap();
    assert_eq!(o.origin.as_str(), "declared");
    // An inferred class is confirmed or regenerated, never rejected.
    let plain = generate(tmp.path(), &gen_opts(), &|_, _| {}).unwrap();
    let (i, _) = plain.sidecar.files().find(|(_, f)| f.content_url == "seq/s1.vcf").unwrap();
    let sel =
        Selectors { fields: vec![format!("/distribution/{i}/additionalType")], reject: true, ..Default::default() };
    assert!(confirm(&plain.sidecar, &sel).is_err());
}
