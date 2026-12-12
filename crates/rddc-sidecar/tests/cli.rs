//! End-to-end CLI behaviour: exit codes, the generate → confirm → validate
//! flow, JSON reports.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rddc-sidecar"))
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn run(args: &[&str]) -> Output {
    bin().args(args).output().unwrap()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

fn batch(name: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(name);
    copy_dir(&fixtures().join(name), &dir);
    (tmp, dir)
}

#[test]
fn generate_confirm_validate() {
    let (_tmp, dir) = batch("tabular_join");
    let d = dir.to_str().unwrap();
    let source = fixtures().join("rddc_source.json");
    let source = source.to_str().unwrap();
    let common = ["--source", source, "--batch-id", "b01", "--attest-direct-identifiers-removed"];

    // Inferred joins and dictionary targets need confirmation: exit 1. Plain
    // tabular files yield no subjects, so the table is empty too.
    let rules = |report: &Value| -> Vec<String> {
        let mut r: Vec<String> =
            report["findings"].as_array().unwrap().iter().map(|f| f["rule"].as_str().unwrap().to_string()).collect();
        r.dedup();
        r
    };
    let o = run(&[&["generate", d][..], &common[..], &["--format", "json"]].concat());
    assert_eq!(code(&o), 1, "{}", String::from_utf8_lossy(&o.stderr));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(rules(&report), ["subjects.empty_table", "confirmation.unconfirmed_inferred"]);

    // Refuses to overwrite: exit 2.
    let o = run(&[&["generate", d][..], &common[..]].concat());
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("--force"));

    let sidecar = dir.join("_sidecar.json");
    let s = sidecar.to_str().unwrap();
    let o = run(&["confirm", s, "--all-inferred"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(dir.join("_sidecar.json.bak").exists());

    // The backup is not a data file of the batch: only the empty subject
    // table remains.
    let o = run(&["validate", s, "--source", source, "--format", "json"]);
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rules(&report), ["subjects.empty_table"], "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(report["tool"]["name"], "rddc-sidecar");

    // Tampering shows up as an integrity error.
    std::fs::write(dir.join("registry/visits.csv"), "id,patient_id\nV01,R001\n").unwrap();
    let o = run(&["validate", s, "--source", source]);
    assert_eq!(code(&o), 1);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("integrity.size_mismatch") && text.contains("registry/visits.csv"), "{text}");

    let o = run(&["inspect", s, "--format", "json"]);
    assert_eq!(code(&o), 0);
    let summary: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(summary["files"], 3);
    assert_eq!(summary["unconfirmed_inferred"].as_u64().or(summary["unconfirmedInferred"].as_u64()), Some(0));
}

#[test]
fn reject_removes_inferred_join() {
    let (_tmp, dir) = batch("tabular_join");
    let d = dir.to_str().unwrap();
    let o = run(&[
        "generate",
        d,
        "--contributor-id",
        "c",
        "--contributor-contact",
        "c@example.org",
        "--source-id",
        "s",
        "--bucket",
        "rddc-x",
        "--prefix",
        "{sourceId}/{batchId}/",
        "--batch-id",
        "b1",
        "--attest-direct-identifiers-removed",
    ]);
    assert_eq!(code(&o), 1);
    let s = dir.join("_sidecar.json");
    let o = run(&["confirm", s.to_str().unwrap(), "--joins", "--reject"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let doc: Value = serde_json::from_slice(&std::fs::read(&s).unwrap()).unwrap();
    let refs = doc["recordSet"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["field"].as_array().unwrap())
        .filter(|f| f.get("references").is_some())
        .count();
    assert_eq!(refs, 0);
    assert!(doc["valueOrigins"].as_array().unwrap().iter().all(|o| o["origin"] != "inferred"));
}

#[test]
fn usage_and_io_errors_exit_2() {
    assert_eq!(code(&run(&["validate", "/nonexistent/_sidecar.json"])), 2);
    assert_eq!(code(&run(&["generate", "/nonexistent", "--batch-id", "b"])), 2);
    let (_tmp, dir) = batch("omop54");
    // Missing identity options.
    assert_eq!(code(&run(&["generate", dir.to_str().unwrap(), "--batch-id", "b"])), 2);
    // A descriptor that fails its schema.
    let bad = dir.join("bad.json");
    std::fs::write(&bad, "{\"sourceId\": 1}").unwrap();
    assert_eq!(
        code(&run(&["generate", dir.to_str().unwrap(), "--batch-id", "b", "--source", bad.to_str().unwrap()])),
        2
    );
}

#[test]
fn notice_withdraw() {
    let tmp = tempfile::tempdir().unwrap();
    let csv = tmp.path().join("subjects.csv");
    std::fs::write(&csv, "subjectId,idSystem\nP0002,fhir_patient_id\n").unwrap();
    let out = tmp.path().join("_sidecar.json");
    let source = fixtures().join("rddc_source.json");
    let o = run(&[
        "notice",
        "withdraw",
        "--subjects",
        csv.to_str().unwrap(),
        "--notice-ref",
        "govern:notice/2026-0117",
        "--source",
        source.to_str().unwrap(),
        "--batch-id",
        "2026-11-w01",
        "--attest-direct-identifiers-removed",
        "--output",
        out.to_str().unwrap(),
    ]);
    assert_eq!(code(&o), 0, "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let doc: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(doc["interaction"], "withdraw");
    assert_eq!(doc["distribution"], serde_json::json!([]));
    // withdraw without --notice-ref is a usage error.
    let o = run(&[
        "notice",
        "withdraw",
        "--subjects",
        csv.to_str().unwrap(),
        "--source",
        source.to_str().unwrap(),
        "--batch-id",
        "w",
        "--output",
        tmp.path().join("x.json").to_str().unwrap(),
    ]);
    assert_eq!(code(&o), 2);
}

#[test]
fn from_table_verifies_checksums() {
    let (_tmp, dir) = batch("tabular_join");
    let manifest = dir.parent().unwrap().join("manifest.csv");
    std::fs::write(&manifest, format!("key,class,sha256\nregistry/patients.csv,TabularFile,{}\n", "0".repeat(64)))
        .unwrap();
    let args = |m: &Path| {
        vec![
            "from-table".to_string(),
            m.display().to_string(),
            dir.display().to_string(),
            "--contributor-id".into(),
            "c".into(),
            "--contributor-contact".into(),
            "c@example.org".into(),
            "--source-id".into(),
            "s".into(),
            "--bucket".into(),
            "rddc-x".into(),
            "--prefix".into(),
            "p/".into(),
            "--batch-id".into(),
            "b".into(),
            "--force".into(),
        ]
    };
    let o = bin().args(args(&manifest)).output().unwrap();
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("checksum"));
    // The retired modality column is refused, naming its replacement.
    std::fs::write(&manifest, "key,modality\nregistry/patients.csv,consent\n").unwrap();
    let o = bin().args(args(&manifest)).output().unwrap();
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("replaced by `class`"));
    std::fs::write(&manifest, "key,class,subject_id\nregistry/patients.csv,ConsentFile,R001\n").unwrap();
    let o = bin().args(args(&manifest)).output().unwrap();
    let doc: Value = serde_json::from_slice(&std::fs::read(dir.join("_sidecar.json")).unwrap()).unwrap();
    let files: Vec<&Value> =
        doc["distribution"].as_array().unwrap().iter().filter(|d| d["@type"] == "cr:FileObject").collect();
    assert_eq!(files.len(), 1, "only manifest keys are described");
    assert_eq!(files[0]["additionalType"], "rddc:ConsentFile");
    assert_eq!(files[0]["subjectIds"], serde_json::json!(["R001"]));
    // The other two files are unlisted.
    assert_eq!(code(&o), 1);
}

#[test]
fn generate_files_table_adds_to_detection() {
    let (_tmp, dir) = batch("tabular_join");
    let n_files = walk(&dir);
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::create_dir_all(dir.join("guide")).unwrap();
    std::fs::write(dir.join("docs/note.txt"), "seen in clinic").unwrap();
    std::fs::write(dir.join("guide/guide.txt"), "how to read the tables").unwrap();
    let table = dir.parent().unwrap().join("files.csv");
    let gen = |extra: &[&str]| {
        let d = dir.display().to_string();
        let t = table.display().to_string();
        let mut a = vec![
            "generate",
            &d,
            "--files",
            &t,
            "--contributor-id",
            "c",
            "--contributor-contact",
            "c@example.org",
            "--source-id",
            "s",
            "--bucket",
            "rddc-x",
            "--prefix",
            "p/",
            "--batch-id",
            "b",
            "--synthetic",
            "--attest-direct-identifiers-removed",
            "--force",
        ];
        a.extend_from_slice(extra);
        run(&a)
    };
    // Without declarations the two text files are clinical documents with no subject.
    std::fs::write(&table, "key\n").unwrap();
    let o = gen(&[]);
    assert_eq!(code(&o), 1);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("docs/note.txt: ClinicalDocumentFile needs subjectIds") && err.contains("--files"), "{err}");

    std::fs::write(
        &table,
        "key,class,subject_id,id_system\n\
         docs/note.txt,,R002,omop_person_id\n\
         docs/note.txt,,R001,\n\
         guide/guide.txt,DocumentationFile,,\n",
    )
    .unwrap();
    gen(&[]);
    let doc: Value = serde_json::from_slice(&std::fs::read(dir.join("_sidecar.json")).unwrap()).unwrap();
    let files: Vec<&Value> =
        doc["distribution"].as_array().unwrap().iter().filter(|d| d["@type"] == "cr:FileObject").collect();
    assert_eq!(files.len(), n_files + 2, "unlisted files are still described");
    let by_key = |k: &str| *files.iter().find(|f| f["contentUrl"] == k).unwrap();
    let note = by_key("docs/note.txt");
    assert_eq!(note["additionalType"], "rddc:ClinicalDocumentFile");
    assert_eq!(note["subjectIds"], serde_json::json!(["R001", "R002"]));
    let guide = by_key("guide/guide.txt");
    assert_eq!(guide["additionalType"], "rddc:DocumentationFile");
    assert!(guide.get("about").is_none(), "an empty `about` is left out");
    let subjects = doc["subjects"].as_array().unwrap();
    for id in ["R001", "R002"] {
        assert!(subjects.iter().any(|s| s["subjectId"] == id && s["idSystem"] == "omop_person_id"), "{id}");
    }
    // The schema stage accepts what the generator wrote.
    let o = run(&["validate", &dir.join("_sidecar.json").display().to_string(), "--format", "json"]);
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    let schema: Vec<&Value> =
        report["findings"].as_array().unwrap().iter().filter(|f| f["rule"] == "schema.invalid").collect();
    assert!(schema.is_empty(), "{schema:?}");

    // A pattern reads the subject from the path; the table still wins for the files it lists.
    std::fs::write(dir.join("docs/visit-R003-a.txt"), "follow-up").unwrap();
    std::fs::write(&table, "key,class,subject_id\ndocs/note.txt,,R001\nguide/guide.txt,DocumentationFile,\n").unwrap();
    let o = gen(&[
        "--subject-pattern",
        r"visit-(R\d+)-",
        "--subject-format",
        "sub-$1",
        "--subject-id-system",
        "omop_person_id",
    ]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("--subject-pattern set subjectIds on 1 files"));
    let doc: Value = serde_json::from_slice(&std::fs::read(dir.join("_sidecar.json")).unwrap()).unwrap();
    let dist = doc["distribution"].as_array().unwrap();
    let visit = dist.iter().find(|f| f["contentUrl"] == "docs/visit-R003-a.txt").unwrap();
    assert_eq!(visit["subjectIds"], serde_json::json!(["sub-R003"]));
    assert!(visit["valueOrigins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["fieldPath"] == "/subjectIds" && v["origin"] == "declared"));
    let note = dist.iter().find(|f| f["contentUrl"] == "docs/note.txt").unwrap();
    assert_eq!(note["subjectIds"], serde_json::json!(["R001"]));
    let subjects = doc["subjects"].as_array().unwrap();
    assert!(subjects.iter().any(|s| s["subjectId"] == "sub-R003" && s["idSystem"] == "omop_person_id"));
    std::fs::remove_file(dir.join("docs/visit-R003-a.txt")).unwrap();
    let o = gen(&["--subject-pattern", "("]);
    assert_eq!(code(&o), 2);

    // A key that is not in the directory is a usage error.
    std::fs::write(&table, "key,class\nmissing.txt,GenericFile\n").unwrap();
    let o = gen(&[]);
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("missing.txt"));
}

fn walk(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .map(|e| if e.file_type().unwrap().is_dir() { walk(&e.path()) } else { 1 })
        .sum()
}

#[test]
fn schema_and_version() {
    let o = run(&["--version"]);
    let v = String::from_utf8_lossy(&o.stdout);
    assert!(v.contains("schema 0.1.0") && v.contains("rddc-model"), "{v}");
    let o = run(&["schema", "--json-schema"]);
    let s: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["version"], "0.1.0");
    let o = run(&["schema", "--classes"]);
    let c: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(c["schemaVersion"], "0.1.0");
    assert_eq!(c["tool"], serde_json::json!({"name": "rddc-sidecar", "version": env!("CARGO_PKG_VERSION")}));
    assert!(v.contains(c["rddcModel"].as_str().unwrap()), "{v}");
    assert_eq!(
        c["fileClasses"]["rddc:OmopTableFile"],
        serde_json::json!({
            "modality": "clinical_omop",
            "fixedSensitivity": {},
            "defaultSensitivity": {"containsBiometricIdentifiers": false},
            "fileSetClass": "rddc:OmopCdmInstance",
        })
    );
}

#[test]
fn inspect_files() {
    let tmp = tempfile::tempdir().unwrap();
    let mut doc: Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures().join("golden/omop54.json")).unwrap()).unwrap();
    let items = doc["distribution"].as_array_mut().unwrap();
    // Members from the globs alone, as in a set whose hasPart the generator left out.
    let set = items.iter_mut().find(|d| d["@id"] == "omop_cdm_instance").unwrap();
    set.as_object_mut().unwrap().remove("hasPart");
    set["excludes"] = serde_json::json!(["death.csv"]);
    // A second set, so person.csv belongs to two.
    let mut person_only = set.clone();
    person_only["@id"] = "person_only".into();
    person_only["includes"] = serde_json::json!(["person.csv"]);
    person_only.as_object_mut().unwrap().remove("excludes");
    items.push(person_only);
    let person_id = items.iter().find(|d| d["contentUrl"] == "person.csv").unwrap()["@id"].clone();
    let location = items.iter_mut().find(|d| d["contentUrl"] == "location.csv").unwrap();
    location["sensitivity"] = serde_json::json!({"containsDates": false});
    // The batch overrides OmopTableFile's default containsBiometricIdentifiers false.
    doc["sensitivity"]["containsBiometricIdentifiers"] = true.into();
    let path = tmp.path().join("_sidecar.json");
    std::fs::write(&path, serde_json::to_string(&doc).unwrap()).unwrap();
    let p = path.to_str().unwrap();

    let o = run(&["inspect", p, "--files"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(o.stdout, run(&["inspect", p, "--files", "--format", "json"]).stdout);
    let out: Value = serde_json::from_slice(&o.stdout).unwrap();
    let files = out["files"].as_array().unwrap();
    let urls: Vec<_> = files.iter().map(|f| &f["contentUrl"]).collect();
    let want: Vec<_> = doc["distribution"].as_array().unwrap().iter().filter_map(|d| d.get("contentUrl")).collect();
    assert_eq!(urls, want);
    assert_eq!(files.len(), 14);
    let file = |url: &str| files.iter().find(|f| f["contentUrl"] == url).unwrap();
    let person = file("person.csv");
    assert_eq!(
        person,
        &serde_json::json!({
            "contentUrl": "person.csv",
            "@id": person_id,
            "additionalType": "rddc:OmopTableFile",
            "modality": "clinical_omop",
            "sensitivity": {
                "directIdentifiersRemoved": true,
                "synthetic": false,
                "containsDates": true,
                "containsSubStateGeography": true,
                "containsFreeText": true,
                "containsBiometricIdentifiers": true,
            },
            "fileSets": [
                {"@id": "omop_cdm_instance", "conformsTo": ["https://ohdsi.github.io/CommonDataModel/cdm54.html"]},
                {"@id": "person_only", "conformsTo": ["https://ohdsi.github.io/CommonDataModel/cdm54.html"]},
            ],
        })
    );
    for f in files.iter().filter(|f| f["contentUrl"] != "death.csv") {
        assert_eq!(f["fileSets"][0]["@id"], "omop_cdm_instance", "{}", f["contentUrl"]);
    }
    assert_eq!(file("death.csv")["fileSets"], serde_json::json!([]));
    assert_eq!(file("location.csv")["sensitivity"]["containsDates"], false);

    // The batch overrides a class default; when the batch is silent the default applies, and a
    // flag the class says nothing about (patients.csv) is unknown, written as true.
    let o = run(&["inspect", fixtures().join("golden/tabular_join.json").to_str().unwrap(), "--files"]);
    let out: Value = serde_json::from_slice(&o.stdout).unwrap();
    let dictionary = &out["files"][0];
    assert_eq!(dictionary["additionalType"], "rddc:DocumentationFile");
    assert_eq!(dictionary["fileSets"], serde_json::json!([{"@id": "tabular_dataset", "conformsTo": []}]));
    assert_eq!(dictionary["sensitivity"]["containsDates"], true);
    assert_eq!(dictionary["sensitivity"]["containsFreeText"], false);
    assert_eq!(out["files"][1]["sensitivity"]["containsFreeText"], true);
}
