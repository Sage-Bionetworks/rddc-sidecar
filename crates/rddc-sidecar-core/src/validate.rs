//! Validation (spec section 7). Stages 1–2 stop on failure; from stage 3 on,
//! every stage runs and all findings are reported. Messages never contain
//! data values.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde_json::Value;

use crate::artifacts::{self, SIDECAR_NAME};
use crate::batch;
use crate::content;
use crate::detect::{self, media};
use crate::error::{Error, Result};
use crate::identifiers;
use crate::model::*;
use crate::omop_cdm;
use crate::report::{Finding, Report, Severity};
use crate::schema;
use crate::standards;
use crate::store::{BatchStore, LocalDir, ObjectMeta};

use Severity::{Error as E, Info as I, Warning as W};

/// Head bytes read for content sniffing when not hashing.
const SNIFF_BYTES: usize = 64 * 1024;
/// Rows scanned for identifier columns.
const SCAN_ROWS: usize = 1_000;

#[derive(Debug, Clone)]
pub struct ValidateOptions {
    /// The batch directory; `None` runs document-level stages only.
    pub data_dir: Option<PathBuf>,
    pub descriptor: Option<SourceDescriptor>,
    pub checksums: bool,
    pub exclude: Vec<String>,
    /// Keys left out of reconciliation besides the defaults (a sidecar with
    /// another name inside the batch directory).
    pub skip_keys: Vec<String>,
    pub follow_symlinks: bool,
    /// Report `integrity.skipped` when checksums are off.
    pub report_skipped_checksums: bool,
}

impl Default for ValidateOptions {
    fn default() -> Self {
        ValidateOptions {
            data_dir: None,
            descriptor: None,
            checksums: true,
            exclude: Vec::new(),
            skip_keys: Vec::new(),
            follow_symlinks: false,
            report_skipped_checksums: true,
        }
    }
}

/// Validate a sidecar file. I/O failures (unreadable sidecar, missing
/// directory) are errors, not findings.
pub fn validate_path(sidecar: &Path, opts: &ValidateOptions) -> Result<Report> {
    let bytes = std::fs::read(sidecar).map_err(|e| Error::io(sidecar, e))?;
    let store = match &opts.data_dir {
        Some(d) => Some(LocalDir::new(d, opts.follow_symlinks)?),
        None => None,
    };
    let mut opts = opts.clone();
    if let (Some(dir), Some(name)) = (&opts.data_dir, sidecar.file_name().and_then(|n| n.to_str())) {
        // A sidecar with another name inside the batch directory is not a data file.
        let parent = sidecar.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if same_dir(parent, dir) {
            opts.skip_keys.push(name.to_string());
            opts.skip_keys.push(format!("{name}.bak"));
        }
    }
    Ok(validate_bytes(&bytes, &sidecar.display().to_string(), store.as_ref().map(|s| s as &dyn BatchStore), &opts))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Validate a document without a batch directory (document-level stages).
pub fn validate_document(bytes: &[u8], label: &str, opts: &ValidateOptions) -> Report {
    validate_bytes(bytes, label, None, opts)
}

pub(crate) fn validate_bytes(
    bytes: &[u8],
    label: &str,
    store: Option<&dyn BatchStore>,
    opts: &ValidateOptions,
) -> Report {
    let mut out = Vec::new();
    if let Some(sc) = parse(bytes, &mut out) {
        check(&sc, store, opts, &mut out);
    }
    Report::new(label.to_string(), out)
}

/// Stages 1–2. Returns the typed sidecar when both pass.
fn parse(bytes: &[u8], out: &mut Vec<Finding>) -> Option<Sidecar> {
    if let Err(e) = std::str::from_utf8(bytes) {
        out.push(Finding::new(E, "syntax.utf8", "", format!("not UTF-8 (invalid byte at offset {})", e.valid_up_to())));
        return None;
    }
    let v: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(e) => {
            out.push(Finding::new(
                E,
                "syntax.json",
                "",
                format!("not valid JSON ({:?} error at line {}, column {})", e.classify(), e.line(), e.column()),
            ));
            return None;
        }
    };
    let errs = schema::check(&v);
    if !errs.is_empty() {
        out.extend(errs);
        return None;
    }
    match serde_json::from_value::<Sidecar>(v) {
        Ok(s) => Some(s),
        Err(_) => {
            out.push(Finding::new(
                E,
                "schema.model",
                "",
                "the document passes the schema but cannot be read into the model",
            ));
            None
        }
    }
}

/// What an `@id` names.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Node {
    Sidecar,
    File(usize),
    Set(usize),
    RecordSet,
    Field,
}

struct Ctx<'a> {
    sc: &'a Sidecar,
    opts: &'a ValidateOptions,
    nodes: HashMap<&'a str, Node>,
    /// Severity of identifier findings: warnings for synthetic data.
    id_sev: Severity,
}

impl Ctx<'_> {
    fn file(&self, i: usize) -> &FileObject {
        match &self.sc.distribution[i] {
            DistributionItem::File(f) => f,
            DistributionItem::Set(_) => unreachable!("index of a file"),
        }
    }
}

/// What each `@id` names. A reused `@id` names its first node.
fn nodes(sc: &Sidecar) -> HashMap<&str, Node> {
    let mut nodes = HashMap::new();
    nodes.insert(sc.id.as_str(), Node::Sidecar);
    for (i, d) in sc.distribution.iter().enumerate() {
        let n = match d {
            DistributionItem::File(_) => Node::File(i),
            DistributionItem::Set(_) => Node::Set(i),
        };
        nodes.entry(d.id()).or_insert(n);
    }
    for rs in sc.record_sets() {
        nodes.entry(rs.id.as_str()).or_insert(Node::RecordSet);
        for f in &rs.field {
            nodes.entry(f.id.as_str()).or_insert(Node::Field);
        }
    }
    nodes
}

fn check(sc: &Sidecar, store: Option<&dyn BatchStore>, opts: &ValidateOptions, out: &mut Vec<Finding>) {
    let ctx = Ctx { sc, opts, nodes: nodes(sc), id_sev: if sc.is_synthetic() { W } else { E } };
    conforms_to(&ctx, out);
    identity(&ctx, out);
    if let Some(store) = store {
        reconcile(&ctx, store, out);
    }
    references(&ctx, out);
    subjects(&ctx, out);
    sensitivity(&ctx, out);
    conformance(&ctx, out);
    confirmation(&ctx, out);
    register(&ctx, out);
}

fn ptr(i: usize, field: &str) -> String {
    format!("/distribution/{i}/{field}")
}

fn conforms_to(ctx: &Ctx, out: &mut Vec<Finding>) {
    let ct = &ctx.sc.conforms_to;
    let rddc: Vec<&str> = ct.iter().filter_map(|c| c.strip_prefix(artifacts::RDDC_SIDECAR_URI_PREFIX)).collect();
    if !ct.iter().any(|c| c == artifacts::CROISSANT_URI) || rddc.is_empty() {
        out.push(Finding::new(E, "schema.conforms_to", "/conformsTo", schema::conforms_to_message()));
    }
    for v in rddc {
        if !artifacts::version_supported(v) {
            out.push(Finding::new(
                E,
                "schema.version_unsupported",
                "/conformsTo",
                format!(
                    "RDDC sidecar version {v} is not supported by this build (schema {})",
                    artifacts::schema_version()
                ),
            ));
        }
    }
}

fn identity(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let mut ids: Vec<(&str, String)> = vec![(sc.id.as_str(), "/@id".to_string())];
    ids.extend(sc.distribution.iter().enumerate().map(|(i, d)| (d.id(), ptr(i, "@id"))));
    for (i, rs) in sc.record_sets().iter().enumerate() {
        ids.push((&rs.id, format!("/recordSet/{i}/@id")));
        for (j, f) in rs.field.iter().enumerate() {
            ids.push((&f.id, format!("/recordSet/{i}/field/{j}/@id")));
        }
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for (id, path) in ids {
        if !seen.insert(id) {
            out.push(Finding::new(E, "identity.duplicate_id", path, "@id is used by more than one node"));
        }
    }
    let mut urls = HashSet::new();
    for (i, f) in sc.files() {
        if !urls.insert(f.content_url.as_str()) {
            out.push(
                Finding::new(
                    E,
                    "identity.duplicate_content_url",
                    ptr(i, "contentUrl"),
                    "contentUrl is listed more than once",
                )
                .file(&f.content_url),
            );
        }
        if f.content_url == SIDECAR_NAME {
            out.push(
                Finding::new(
                    E,
                    "identity.reserved_name",
                    ptr(i, "contentUrl"),
                    "the sidecar itself must not be listed",
                )
                .file(&f.content_url),
            );
        }
    }
    let expect_end = format!("/{}/", sc.batch_id);
    let pattern_ends_with_batch = ctx.opts.descriptor.as_ref().is_none_or(|d| d.prefix_pattern.ends_with("{batchId}/"));
    if pattern_ends_with_batch && !sc.url.ends_with(&expect_end) {
        out.push(Finding::new(W, "identity.url_batch_mismatch", "/url", "url does not end with /<batchId>/"));
    }
}

/// Stage 4 (reconciliation), stage 5 (integrity) and the content half of
/// stages 8–9, in one parallel pass over the files.
fn reconcile(ctx: &Ctx, store: &dyn BatchStore, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let objs = match batch::list(store, &ctx.opts.exclude, &ctx.opts.skip_keys) {
        Ok(o) => o,
        Err(e) => {
            out.push(Finding::new(E, "reconciliation.listing", "", format!("cannot list the batch directory: {e}")));
            return;
        }
    };
    let present: HashMap<&str, &ObjectMeta> = objs.iter().map(|o| (o.key.as_str(), o)).collect();
    let listed: HashSet<&str> = sc.files().map(|(_, f)| f.content_url.as_str()).collect();
    for (i, f) in sc.files() {
        if !present.contains_key(f.content_url.as_str()) {
            out.push(
                Finding::new(
                    E,
                    "reconciliation.missing_object",
                    ptr(i, "contentUrl"),
                    "listed file is not in the directory",
                )
                .file(&f.content_url),
            );
        }
    }
    for o in objs.iter().filter(|o| !listed.contains(o.key.as_str())) {
        out.push(
            Finding::new(E, "reconciliation.unlisted_object", "/distribution", "file in the directory is not listed")
                .file(&o.key),
        );
    }
    if !ctx.opts.checksums && ctx.opts.report_skipped_checksums {
        out.push(Finding::new(I, "integrity.skipped", "/distribution", "checksums were not verified (--no-checksums)"));
    }
    let work: Vec<(usize, &FileObject, &ObjectMeta)> =
        sc.files().filter_map(|(i, f)| present.get(f.content_url.as_str()).map(|o| (i, f, *o))).collect();
    let found: Vec<Vec<Finding>> = work.par_iter().map(|(i, f, o)| check_content(ctx, store, *i, f, o)).collect();
    out.extend(found.into_iter().flatten());
}

fn check_content(ctx: &Ctx, store: &dyn BatchStore, i: usize, f: &FileObject, o: &ObjectMeta) -> Vec<Finding> {
    let mut out = Vec::new();
    let url = f.content_url.as_str();
    let push = |out: &mut Vec<Finding>, sev, rule: &str, field: &str, msg: String| {
        out.push(Finding::new(sev, rule, ptr(i, field), msg).file(url));
    };
    if f.size_bytes() != Some(o.size) {
        push(
            &mut out,
            E,
            "integrity.size_mismatch",
            "contentSize",
            "contentSize does not match the stored size".into(),
        );
    }
    let res = (|| -> io::Result<()> {
        let raw = store.open(url).map_err(|e| io::Error::other(e.to_string()))?;
        let (mut opened, handle) = content::open(raw, ctx.opts.checksums)?;
        let magic = opened.compression;
        // BAM, CRAM and index files compress themselves: no `compression`.
        let intrinsic = matches!(
            f.additional_type,
            FileClass::BamFile | FileClass::UnalignedBamFile | FileClass::CramFile | FileClass::IndexFile
        );
        if f.compression != magic && !(intrinsic && f.compression.is_none()) {
            push(
                &mut out,
                E,
                "conformance.compression",
                "compression",
                "compression does not match the file's magic number".into(),
            );
        }
        content_rules(ctx, i, f, &mut opened.reader, &mut out)?;
        if ctx.opts.checksums {
            opened.finish()?;
            if let Some(d) = handle.finish() {
                if f.sha256.as_ref().is_some_and(|s| *s != d.sha256) {
                    push(&mut out, E, "integrity.checksum_mismatch", "sha256", "sha256 does not match the file".into());
                }
                if f.md5 != d.md5 {
                    push(&mut out, E, "integrity.checksum_mismatch", "md5", "md5 does not match the file".into());
                }
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        push(&mut out, E, "integrity.unreadable", "contentUrl", format!("file cannot be read: {}", e.kind()));
    }
    out
}

/// Class-specific content checks on the decompressed stream.
fn content_rules(
    ctx: &Ctx,
    i: usize,
    f: &FileObject,
    r: &mut dyn io::BufRead,
    out: &mut Vec<Finding>,
) -> io::Result<()> {
    let url = f.content_url.as_str();
    let mismatch = |out: &mut Vec<Finding>, what: &str| {
        out.push(
            Finding::new(E, "conformance.class_mismatch", ptr(i, "additionalType"), format!("content is not {what}"))
                .file(url),
        );
    };
    let head = |r: &mut dyn io::BufRead| -> io::Result<Vec<u8>> { content::read_head(r, SNIFF_BYTES) };
    match f.additional_type {
        FileClass::FhirNdjsonFile => {
            let expected = f.resource_type.clone().unwrap_or_default();
            let (lines, bad) = if ctx.opts.checksums {
                detect::ndjson_resource_types(r, &expected)?
            } else {
                // Complete lines of the head only.
                let h = head(r)?;
                let end = if h.len() < SNIFF_BYTES {
                    h.len()
                } else {
                    h.iter().rposition(|b| *b == b'\n').map_or(0, |p| p + 1)
                };
                detect::ndjson_resource_types(&mut &h[..end], &expected)?
            };
            if lines > 0 && bad == lines {
                mismatch(out, "FHIR NDJSON of the declared resourceType");
            } else if bad > 0 {
                out.push(
                    Finding::new(
                        E,
                        "conformance.resource_type_mismatch",
                        ptr(i, "resourceType"),
                        format!("{bad} of {lines} lines do not have the declared resourceType"),
                    )
                    .file(url),
                );
            }
        }
        FileClass::FhirBundleFile | FileClass::FhirResourceFile => {
            let expected = if f.additional_type == FileClass::FhirBundleFile {
                "Bundle".to_string()
            } else {
                f.resource_type.clone().unwrap_or_default()
            };
            let rt =
                if ctx.opts.checksums { detect::json_resource_type(r) } else { detect::head_resource_type(&head(r)?) };
            if rt.as_deref() != Some(expected.as_str()) {
                mismatch(
                    out,
                    if expected == "Bundle" { "a FHIR Bundle" } else { "a FHIR resource of the declared resourceType" },
                );
            }
        }
        FileClass::CcdaDocumentFile => {
            if !detect::is_clinical_document(r) {
                mismatch(out, "a C-CDA ClinicalDocument");
            }
        }
        FileClass::OmopTableFile | FileClass::TabularFile | FileClass::DocumentationFile => {
            if f.encoding_format == media::PARQUET {
                if f.compression.is_none() && !head(r)?.starts_with(b"PAR1") {
                    mismatch(out, "Parquet");
                }
                return Ok(());
            }
            let Some(delim) = detect::delimiter_for(&f.encoding_format) else { return Ok(()) };
            let cols = detect::header_with_values(r, delim, SCAN_ROWS)?;
            if f.additional_type == FileClass::OmopTableFile {
                let names: Vec<String> = cols.iter().map(|(c, _)| c.clone()).collect();
                let table = f.cdm_table.as_deref().unwrap_or("");
                let matched = omop_cdm::match_table(&names, table).is_some_and(|m| m.table == table);
                if !matched && omop_cdm::table_columns(table).is_some() {
                    mismatch(out, "the declared OMOP CDM table");
                }
            }
            if f.additional_type != FileClass::DocumentationFile {
                for (c, has_values) in &cols {
                    if let (true, Some(kind)) = (*has_values, identifiers::identifier_column(c)) {
                        out.push(
                            Finding::new(
                                ctx.id_sev,
                                "sensitivity.identifier_column",
                                ptr(i, "contentUrl"),
                                format!("column `{c}` matches a direct identifier ({kind})"),
                            )
                            .file(url),
                        );
                    }
                }
            }
        }
        // VCF only: BCF and MAF variant files are not checked.
        FileClass::GermlineVariantFile | FileClass::SomaticVariantFile if f.encoding_format == media::TEXT => {
            if !head(r)?.starts_with(b"##fileformat=VCF") {
                mismatch(out, "VCF");
            }
        }
        FileClass::BamFile | FileClass::UnalignedBamFile => {
            if !head(r)?.starts_with(b"BAM\x01") {
                mismatch(out, "BAM");
            }
        }
        FileClass::CramFile => {
            if !head(r)?.starts_with(b"CRAM") {
                mismatch(out, "CRAM");
            }
        }
        FileClass::FastqFile => {
            if !head(r)?.starts_with(b"@") {
                mismatch(out, "FASTQ");
            }
        }
        FileClass::DicomImageFile => {
            let h = head(r)?;
            if h.len() < 132 || &h[128..132] != b"DICM" {
                mismatch(out, "DICOM");
            }
        }
        FileClass::ClinicalDocumentFile => {
            let h = head(r)?;
            let ok = match f.encoding_format.as_str() {
                "application/pdf" => h.starts_with(b"%PDF-"),
                "application/rtf" => h.starts_with(b"{\\rtf"),
                _ => !h.contains(&0),
            };
            if !ok {
                mismatch(out, "a document of the declared encodingFormat");
            }
        }
        _ => {}
    }
    Ok(())
}

/// Each file set with its members (`distribution` indices), as validation reads them.
pub fn file_sets(sc: &Sidecar) -> Vec<(&FileSet, Vec<usize>)> {
    let nodes = nodes(sc);
    sc.sets().map(|(_, s)| (s, set_members(sc, &nodes, s))).collect()
}

/// Members of a set: `hasPart` plus files matched by `includes` minus `excludes`.
fn set_members(sc: &Sidecar, nodes: &HashMap<&str, Node>, s: &FileSet) -> Vec<usize> {
    let mut m: BTreeSet<usize> = BTreeSet::new();
    for p in s.has_part.iter().flatten() {
        if let Some(Node::File(i)) = nodes.get(p.id.as_str()) {
            m.insert(*i);
        }
    }
    let inc = s.includes.as_deref().map(batch::glob_set);
    let exc = s.excludes.as_deref().map(batch::glob_set);
    if let Some(Ok(inc)) = inc {
        let exc = exc.and_then(|e| e.ok());
        for (i, f) in sc.files() {
            if inc.is_match(&f.content_url) && !exc.as_ref().is_some_and(|e| e.is_match(&f.content_url)) {
                m.insert(i);
            }
        }
    }
    m.into_iter().collect()
}

fn references(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let resolve =
        |id: &str, ok: &dyn Fn(Node) -> bool, path: String, what: &str, out: &mut Vec<Finding>| match ctx.nodes.get(id)
        {
            Some(n) if ok(*n) => {}
            _ => out.push(Finding::new(
                E,
                "references.unknown_node",
                path,
                format!("does not resolve to {what} in this sidecar"),
            )),
        };
    let is_file = |n: Node| matches!(n, Node::File(_));

    let urls: Vec<(usize, &str)> = sc.files().map(|(i, f)| (i, f.content_url.as_str())).collect();
    for (i, d) in sc.distribution.iter().enumerate() {
        match d {
            DistributionItem::File(f) => {
                for (k, a) in f.about.iter().flatten().enumerate() {
                    resolve(
                        &a.id,
                        &|n| matches!(n, Node::File(_) | Node::RecordSet),
                        ptr(i, &format!("about/{k}")),
                        "a file or record set",
                        out,
                    );
                }
                if let Some(x) = &f.index_of {
                    resolve(&x.id, &is_file, ptr(i, "indexOf"), "a file", out);
                }
                if let Some(x) = &f.paired_with {
                    resolve(&x.id, &is_file, ptr(i, "pairedWith"), "a file", out);
                }
                for (k, w) in f.was_derived_from.iter().flatten().enumerate() {
                    let path = ptr(i, &format!("wasDerivedFrom/{k}"));
                    if w.id == f.id {
                        out.push(
                            Finding::new(E, "references.self", path, "the file derives from itself")
                                .file(&f.content_url),
                        );
                    } else {
                        resolve(&w.id, &is_file, path, "a file", out);
                    }
                }
            }
            DistributionItem::Set(s) => {
                for (k, p) in s.has_part.iter().flatten().enumerate() {
                    let path = ptr(i, &format!("hasPart/{k}"));
                    match ctx.nodes.get(p.id.as_str()) {
                        Some(Node::File(_)) => {}
                        Some(_) => out.push(Finding::new(
                            E,
                            "references.member_not_file",
                            path,
                            "hasPart names a node that is not a file",
                        )),
                        None => out.push(Finding::new(
                            E,
                            "references.unknown_node",
                            path,
                            "does not resolve to a file in this sidecar",
                        )),
                    }
                }
                for (k, w) in s.was_derived_from.iter().flatten().enumerate() {
                    let path = ptr(i, &format!("wasDerivedFrom/{k}"));
                    if w.id == s.id {
                        out.push(Finding::new(E, "references.self", path, "the file set derives from itself"));
                    } else {
                        resolve(&w.id, &|n| matches!(n, Node::Set(_)), path, "a file set", out);
                    }
                }
                if let Some(inc) = &s.includes {
                    match batch::glob_set(inc) {
                        Err(_) => out.push(Finding::new(
                            E,
                            "references.glob_empty",
                            ptr(i, "includes"),
                            "includes holds an invalid glob",
                        )),
                        Ok(g) => {
                            if !urls.iter().any(|(_, u)| g.is_match(u)) {
                                out.push(Finding::new(
                                    E,
                                    "references.glob_empty",
                                    ptr(i, "includes"),
                                    "includes matches no listed file",
                                ));
                            }
                            for (k, p) in s.has_part.iter().flatten().enumerate() {
                                if let Some(Node::File(j)) = ctx.nodes.get(p.id.as_str()) {
                                    let f = ctx.file(*j);
                                    if !g.is_match(&f.content_url) {
                                        out.push(
                                            Finding::new(
                                                W,
                                                "references.glob_member_mismatch",
                                                ptr(i, &format!("hasPart/{k}")),
                                                "member is not matched by includes",
                                            )
                                            .file(&f.content_url),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for (i, rs) in sc.record_sets().iter().enumerate() {
        let field_ids: HashSet<&str> = rs.field.iter().map(|f| f.id.as_str()).collect();
        for (k, key) in rs.key.iter().flatten().enumerate() {
            let path = format!("/recordSet/{i}/key/{k}");
            if !field_ids.contains(key.id.as_str()) {
                resolve(&key.id, &|n| n == Node::Field, path, "a field", out);
            }
        }
        for (j, f) in rs.field.iter().enumerate() {
            let base = format!("/recordSet/{i}/field/{j}");
            if let Some(fo) = &f.source.file_object {
                resolve(&fo.id, &is_file, format!("{base}/source/fileObject"), "a file", out);
            }
            if let Some(fs) = &f.source.file_set {
                resolve(&fs.id, &|n| matches!(n, Node::Set(_)), format!("{base}/source/fileSet"), "a file set", out);
            }
            if let Some(r) = &f.references {
                resolve(&r.field.id, &|n| n == Node::Field, format!("{base}/references/field"), "a field", out);
            }
        }
    }
}

fn subjects(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let mut seen = HashSet::new();
    let mut ids: HashSet<&str> = HashSet::new();
    for (k, s) in sc.subjects.iter().enumerate() {
        let path = format!("/subjects/{k}");
        if !seen.insert((s.id_system, s.identifier_system_uri.as_deref(), s.subject_id.as_str())) {
            out.push(Finding::new(E, "subjects.duplicate", path.clone(), "subject is listed more than once"));
        }
        ids.insert(&s.subject_id);
        if identifiers::subject_id_name_like(&s.subject_id) {
            out.push(Finding::new(
                ctx.id_sev,
                "subjects.name_like_id",
                format!("{path}/subjectId"),
                "subject ID looks like a name",
            ));
        }
        if sc.interaction() == Interaction::Consent && s.consent_ref.is_none() {
            out.push(Finding::new(E, "subjects.consent_ref_missing", path, "consent rows need a consentRef"));
        }
    }
    // Only an add batch of metadata files alone may have an empty table.
    let metadata_only =
        sc.interaction() == Interaction::Add && sc.files().all(|(_, f)| f.modality() == Modality::Metadata);
    if sc.subjects.is_empty() && !metadata_only {
        let msg = match sc.interaction() {
            Interaction::Add => "an add batch with files other than modality metadata needs subjects".to_string(),
            other => format!("a {other} batch needs subjects"),
        };
        out.push(Finding::new(E, "subjects.empty_table", "/subjects", msg));
    }
    if matches!(sc.interaction(), Interaction::Withdraw | Interaction::Restrict) {
        for (i, f) in sc.files() {
            out.push(
                Finding::new(
                    E,
                    "subjects.files_in_notice",
                    ptr(i, "@id"),
                    format!("a {} batch lists no data files", sc.interaction()),
                )
                .file(&f.content_url),
            );
        }
    }
    let mut referenced: HashSet<&str> = HashSet::new();
    let mut all_listed = true;
    let mut any_file = false;
    for (i, f) in sc.files() {
        any_file = true;
        match &f.subject_ids {
            Some(v) => {
                for (k, s) in v.iter().enumerate() {
                    referenced.insert(s);
                    if !ids.contains(s.as_str()) {
                        out.push(
                            Finding::new(
                                E,
                                "subjects.unresolved",
                                ptr(i, &format!("subjectIds/{k}")),
                                "subject ID is not in the subject table",
                            )
                            .file(&f.content_url),
                        );
                    }
                }
            }
            None => all_listed = false,
        }
    }
    if any_file && all_listed {
        for (k, s) in sc.subjects.iter().enumerate() {
            if !referenced.contains(s.subject_id.as_str()) {
                out.push(Finding::new(
                    W,
                    "subjects.unreferenced",
                    format!("/subjects/{k}"),
                    "subject appears in no file",
                ));
            }
        }
    }
}

fn sensitivity(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    if !sc.sensitivity.direct_identifiers_removed && !sc.is_synthetic() {
        out.push(Finding::new(
            E,
            "sensitivity.attestation",
            "/sensitivity/directIdentifiersRemoved",
            "directIdentifiersRemoved must be true for non-synthetic data",
        ));
    }
    for (i, f) in sc.files() {
        if let Some(kind) = identifiers::identifier_in_key(&f.content_url) {
            out.push(
                Finding::new(
                    ctx.id_sev,
                    "sensitivity.identifier_in_key",
                    ptr(i, "contentUrl"),
                    format!("contentUrl contains {kind}"),
                )
                .file(&f.content_url),
            );
        }
        // The class fixes free text, so only the batch value can contradict it.
        if f.additional_type == FileClass::ClinicalDocumentFile
            && sc.sensitivity.flag(Flag::ContainsFreeText) == Some(false)
        {
            out.push(
                Finding::new(
                    W,
                    "sensitivity.free_text_contradiction",
                    ptr(i, "sensitivity"),
                    "containsFreeText is false for a clinical document",
                )
                .file(&f.content_url),
            );
        }
        // FacialImagingFile fixes the flag; other images and recordings declare it.
        if matches!(
            f.additional_type,
            FileClass::DicomImageFile | FileClass::ImageFile | FileClass::AudioFile | FileClass::VideoFile
        ) && f.effective_flag(&sc.sensitivity, Flag::ContainsBiometricIdentifiers).is_none()
        {
            out.push(
                Finding::new(
                    W,
                    "sensitivity.biometrics_undeclared",
                    ptr(i, "sensitivity"),
                    "containsBiometricIdentifiers is not declared for an image or recording",
                )
                .file(&f.content_url),
            );
        }
    }
}

fn allowed_members(class: SetClass) -> Option<&'static [FileClass]> {
    use FileClass::*;
    Some(match class {
        SetClass::FhirBulkExport => &[FhirNdjsonFile, DocumentationFile],
        SetClass::FhirBundleCollection => &[FhirBundleFile, DocumentationFile],
        SetClass::FhirResourceCollection => &[FhirResourceFile, DocumentationFile],
        SetClass::OmopCdmInstance => &[OmopTableFile, DocumentationFile],
        SetClass::CcdaDocumentSet => &[CcdaDocumentFile, DocumentationFile],
        SetClass::TabularDataset => &[TabularFile, DocumentationFile],
        SetClass::DocumentSet => &[ClinicalDocumentFile, DocumentationFile],
        SetClass::FileCollection => return None,
    })
}

fn conformance(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let mut assigned: HashSet<usize> = HashSet::new();
    for (i, s) in sc.sets() {
        let members = set_members(sc, &ctx.nodes, s);
        assigned.extend(members.iter().copied());
        if let Some(allowed) = allowed_members(s.additional_type) {
            for &m in &members {
                let f = ctx.file(m);
                if !allowed.contains(&f.additional_type) {
                    out.push(
                        Finding::new(
                            E,
                            "conformance.set_member_class",
                            ptr(i, "@id"),
                            format!(
                                "a {} does not fit a {}",
                                f.additional_type.local_name(),
                                s.additional_type.local_name()
                            ),
                        )
                        .file(&f.content_url),
                    );
                }
            }
        }
        match s.additional_type {
            SetClass::OmopCdmInstance => {
                let tables: HashSet<&str> = members.iter().filter_map(|&m| ctx.file(m).cdm_table.as_deref()).collect();
                let missing: Vec<&str> =
                    omop_cdm::REQUIRED_TABLES.iter().copied().filter(|t| !tables.contains(t)).collect();
                if !missing.is_empty() {
                    out.push(Finding::new(
                        E,
                        "conformance.omop_required_tables",
                        ptr(i, "@id"),
                        format!("OMOP CDM instance lacks {}", missing.join(" and ")),
                    ));
                }
            }
            SetClass::FhirBulkExport
                if !members.iter().any(|&m| ctx.file(m).resource_type.as_deref() == Some("Patient")) =>
            {
                out.push(Finding::new(
                    E,
                    "conformance.fhir_bulk_patient",
                    ptr(i, "@id"),
                    "FHIR bulk export has no Patient file",
                ));
            }
            _ => {}
        }
        for (k, c) in s.conforms_to.iter().flatten().enumerate() {
            if !standards::PINNED.contains(&c.as_str()) {
                out.push(Finding::new(
                    E,
                    "conformance.pinned_standard",
                    ptr(i, &format!("conformsTo/{k}")),
                    "conformsTo value is not a pinned standard version",
                ));
            }
        }
    }
    for (i, f) in sc.files() {
        if f.additional_type.file_set_class().is_some() && !assigned.contains(&i) {
            out.push(
                Finding::new(
                    W,
                    "conformance.unassigned",
                    ptr(i, "@id"),
                    "FHIR, OMOP or C-CDA file belongs to no file set",
                )
                .file(&f.content_url),
            );
        }
    }
}

fn confirmation(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let unconfirmed = |o: &ValueOrigin| o.origin == Origin::Inferred && o.confirmed != Some(true);
    for (k, o) in sc.value_origins.iter().flatten().enumerate() {
        if unconfirmed(o) {
            out.push(Finding::new(
                E,
                "confirmation.unconfirmed_inferred",
                format!("/valueOrigins/{k}"),
                format!("inferred value at {} is not confirmed (rddc-sidecar confirm)", o.field_path),
            ));
        }
    }
    for (i, d) in sc.distribution.iter().enumerate() {
        for (k, o) in d.value_origins().iter().enumerate() {
            if unconfirmed(o) {
                let mut f = Finding::new(
                    E,
                    "confirmation.unconfirmed_inferred",
                    ptr(i, &format!("valueOrigins/{k}")),
                    format!("inferred value at {} is not confirmed (rddc-sidecar confirm)", o.field_path),
                );
                if let DistributionItem::File(file) = d {
                    f = f.file(&file.content_url);
                }
                out.push(f);
            }
        }
    }
}

fn register(ctx: &Ctx, out: &mut Vec<Finding>) {
    let sc = ctx.sc;
    let Some(d) = &ctx.opts.descriptor else {
        out.push(Finding::new(
            W,
            "register.descriptor_absent",
            "",
            "no source descriptor; register checks are deferred to receipt",
        ));
        return;
    };
    let mut mismatch = |path: &str, what: &str| {
        out.push(Finding::new(E, "register.mismatch", path, format!("{what} differs from the source descriptor")));
    };
    if sc.contributor_id != d.contributor_id {
        mismatch("/contributorId", "contributorId");
    }
    if sc.source_id != d.source_id {
        mismatch("/sourceId", "sourceId");
    }
    let bucket = sc.url.strip_prefix("s3://").and_then(|r| r.split('/').next()).unwrap_or("");
    if bucket != d.bucket {
        mismatch("/url", "the bucket in url");
    } else if sc.url != d.url_for(&sc.batch_id) {
        mismatch("/url", "the batch prefix in url (prefixPattern)");
    }
    // Documentation (modality metadata) accompanies registered data and is
    // not registered itself.
    for (i, f) in sc.files().filter(|(_, f)| f.modality() != Modality::Metadata) {
        if !d.modalities.contains(&f.modality()) {
            out.push(
                Finding::new(
                    E,
                    "register.modality",
                    ptr(i, "additionalType"),
                    format!(
                        "modality {} ({}) is not registered for the source",
                        f.modality(),
                        f.additional_type.local_name()
                    ),
                )
                .file(&f.content_url),
            );
        }
    }
    if sc.register_version.as_deref() != Some(d.register_version.as_str()) {
        out.push(Finding::new(
            W,
            "register.descriptor_stale",
            "/registerVersion",
            "registerVersion differs from the source descriptor's",
        ));
    }
}
