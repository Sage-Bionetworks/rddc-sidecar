# Implementation notes

How this implementation reads `rddc-model/docs/sidecar_tool_spec.md` (Draft
0.1) where the spec leaves a choice open, where it departs from a suggestion,
and what the spec should be corrected on.

## Rule catalogue

The rules of spec 7.2, plus the rules this implementation adds (marked
*added*). Rule IDs are stable. E = error, W = warning, I = info.

| Rule | Sev | Check |
| --- | --- | --- |
| `syntax.utf8` *added* | E | The document is not UTF-8 |
| `syntax.json` *added* | E | The document is not JSON (line and column only) |
| `schema.invalid` *added* | E | A JSON Schema violation, from the root schema or the item's `$defs/<class>` |
| `schema.unknown_class` | E | `additionalType` missing or not an RDDC class (spec 7.3) |
| `schema.model` *added* | E | Passes the schema but cannot be read into the model (defensive; should not occur) |
| `schema.conforms_to` | E | `conformsTo` lacks Croissant 1.1 or an RDDC sidecar URI |
| `schema.version_unsupported` | E | RDDC version not readable by this build |
| `identity.duplicate_id` | E | `@id` reused across sidecar, items, record sets, fields |
| `identity.duplicate_content_url` | E | `contentUrl` listed twice |
| `identity.reserved_name` | E | An entry for `_sidecar.json` |
| `identity.url_batch_mismatch` | W | `url` does not end with `/<batchId>/` (when the prefix pattern ends with `{batchId}/`) |
| `reconciliation.missing_object` | E | Entry without a file |
| `reconciliation.unlisted_object` | E | File without an entry |
| `reconciliation.listing` *added* | E | The batch directory cannot be listed |
| `integrity.size_mismatch` | E | `contentSize` ≠ stored size |
| `integrity.checksum_mismatch` | E | `sha256` or `md5` mismatch |
| `integrity.skipped` | I | `--no-checksums` |
| `integrity.unreadable` *added* | E | A listed file cannot be read |
| `references.*` | | As spec 7.2 |
| `subjects.*` | | As spec 7.2 |
| `sensitivity.*` | | As spec 7.2 |
| `conformance.*` | | As spec 7.2 |
| `confirmation.unconfirmed_inferred` | E | As spec 7.2 |
| `register.*` | | As spec 7.2; see "Register checks" |

`tests/rules.rs` has one test per rule: the base batch passes it and a
mutation fails it. `schema.model`, `reconciliation.listing` and
`integrity.unreadable` have no test.

## Decisions

**Model types (spec 3.1).** Distribution items are two structs, `FileObject`
and `FileSet`, holding the union of their subclasses' fields, with
`additionalType` as an enum. Which fields a class requires or allows is
enforced by the schema stage, which always runs first and checks each item
against `$defs/<class>`. All structs keep `deny_unknown_fields`. This was the
"first spike" decision: it avoids `flatten` and 22 near-identical structs and
keeps generation and validation code free of per-class matching.

**`serde_json` with `preserve_order`.** The spec suggests it off. It is on so
the bundled context is embedded in its published key order and so `confirm`,
which edits the JSON form, keeps order. Field order still comes from the
structs; output is byte-identical across runs (tested).

**The context.** `rddc_sidecar.context.jsonld` is a context *document*
(`{"@context": {…}}`). The sidecar's `@context` is the inner object, as in
the rddc-model examples. The spec's "embed … verbatim as `@context`" should
say so.

**Crates.** No `parquet`, `noodles`, `dicom-object`, `infer` or `insta`:
Parquet columns and row counts come from a ~150-line Thrift compact reader of
the footer; VCF and BAM headers are parsed directly; magic numbers are a
table; golden files are compared byte for byte (`make golden` rewrites them).
This keeps the binary small and the build portable to musl.

**Value origins.** A `valueOrigins` entry is written for every value that is
declared (options, descriptor, manifest), inferred (needs confirmation), or
detected by a heuristic (for example a `cdmTable` matched by columns rather
than name, or `sequencingPlatform` from a BAM `@RG PL` tag). Values read by a class's
deterministic detector (a Bundle's `bundleType`, an NDJSON `resourceType`,
checksums) carry none. Writing an entry per value per file would roughly
double a 120,000-file sidecar.

**Inferred values the generator produces.** Joins between tables of a
`TabularDataset`; `about` of data dictionaries; `subjectIds` of clinical
documents taken from a known subject ID in the file name (Synthea notes);
`pairedWith` of FASTQ mates; a reference genome inferred from contig lengths;
`conformsTo` of a C-CDA set whose documents do not all declare R2.1, and of
an OMOP set whose `cdm_source` and columns do not say CDM 5.4; a missing
`bundleType`; the class of a VCF (`SomaticVariantFile` when the header names a
tumor sample or a somatic caller, else `GermlineVariantFile`).

**Values the generator cannot find.** The model requires
`measurementTechnique` and `sequencingPlatform` on genomics files,
`referenceGenome` on alignments and variants, and `measurementTechnique` on
images, each from a closed list. There is no valid placeholder, so the
generator leaves the field out, writes a note naming the option that fills it
(`--assay`, `--sequencing-platform`, `--reference-genome`,
`--imaging-technique`), and validation reports the missing field. A value in
the file's header wins over the option. A clinical document without a subject
likewise has no `subjectIds` and a note. An inferred class cannot be rejected
with `confirm --reject`; regenerate with `--variant-origin` instead.

**Classes beyond the table in spec 5.** A Bulk Data status or `$import`
Parameters manifest is a `DocumentationFile` whose `about` lists the declared
outputs present in the batch. FHIR NDJSON mixing resource types is a
`GenericFile` (`application/fhir+ndjson`) with a note; non-FHIR JSON Lines is
a `TabularFile`. An index file whose target is absent is a `GenericFile`.
`FhirResourceFile`s join a `FhirResourceCollection`.

**Modality.** The class sets it (the `modality` annotation in `data.yaml`,
vendored with the schemas; `tests/classes.rs` checks the tool's table
against it). `register.modality` skips `DocumentationFile`s: modality
`metadata` accompanies registered data and is not registered itself.

**Class sensitivity flags.** A class can fix a flag (`always` or `n/a` in
`data.yaml`) or give its default (`false`). A file's effective flag follows
rddc-model's order: what the class fixes, else the file's value, else the
batch's, else the class default, else unknown, which is read as true. The
generator writes no per-file flag for a flag that its class fixes. A file whose
content shows a flag that the batch declares false gets a per-file true, even
when its class defaults the flag.
`sensitivity.free_text_contradiction` compares the batch's `containsFreeText`
with `ClinicalDocumentFile`, which fixes it.

**Class table.** `schema --classes` prints the class annotations that the
generator and validator read and the JSON Schema leaves out. It reads them
from the table in `model.rs`, which `tests/classes.rs` checks against
`data.yaml`. It does not print `structure`, `rai:dataCollectionType`,
`identifying` or `embedsFiles`, which no rule of the tool reads; a consumer
that needs them reads `data.yaml`. For each class the schema accepts as a
`cr:FileObject`, it gives
the `modality`; `fixedSensitivity`, from `always` (true), `n/a` (false) and
`biometric` (`containsBiometricIdentifiers` true); `defaultSensitivity`, from
`false`; and `fileSetClass`, which is `null` when the class has none. The
output names the tool, schema and rddc-model versions, so a consumer that pins
one release gets both the schema and the table from it.

**`inspect --files`.** Lists each file with its `contentUrl`, `@id`,
`additionalType`, the class's `modality`, its `sensitivity` and its
`fileSets` (`@id` and `conformsTo`), as JSON whatever `--format` says. The
sensitivity holds every flag of the batch's sensitivity, resolved for the
file: `directIdentifiersRemoved`
and `synthetic` (false when absent) are the batch's, and each `contains*` flag
follows the order under "Class sensitivity flags", with unknown written as
true. Set membership is the validator's: `hasPart`, plus the files that
`includes` matches and `excludes` does not. The generator leaves out `hasPart`
above 10,000 members, so the globs give a large set's members.

**Documentation by path.** A Markdown file (`.md`, `.markdown`) under a
directory named `docs` at any depth is a `DocumentationFile`. Other text stays
a `ClinicalDocumentFile`, the cautious default: it is flagged as free text and
needs `subjectIds`.

**Compression.** BAM, CRAM and index files compress themselves: they carry
no `compression` and `conformance.compression` does not flag their magic.
Other BGZF files (`.vcf.gz` from bgzip) are `bgzf`, told from gzip by the
`BC` extra field.

**Checksums.** `md5` is required and `sha256` optional. The generator writes
both; `generate --previous` matches content by `sha256` when the earlier
entry has it, else by `md5`.

**Missing `interaction`.** The model makes `interaction` optional for now;
the validator reads an absent value as `add`. The generator always writes it.

**OMOP CDM version.** The model pins OMOP CDM 5.4 in the set's `conformsTo`
and dropped `cdmSource.cdmVersion`. Another version in `cdm_source` gives a
note and an inferred `conformsTo` with confidence 0. An unknown `cdmTable` is
a `schema.invalid` finding; the former `conformance.omop_unknown_table`
warning is gone.

**Identifier scans.** A column is reported by `sensitivity.identifier_column`
only when it holds a value (all rows at generation; the first 1,000 rows at
validation), so empty structural columns (OMOP `location.address_1`) do not
block a deposit. `sensitivity.identifier_in_key` flags a capitalised word
followed by digits (Synthea's `Aliza77`), two adjacent capitalised words that
are not known vocabulary (FHIR resource types, OMOP tables, …), and SSN, email
and phone patterns. A single capitalised word (`Claim.ndjson`) is not flagged.

**Validation without checksums.** `--no-checksums` still opens every file for
content sniffing, reading only its head (64 KiB). NDJSON `resourceType` is
then checked on the head's complete lines; with checksums it is checked on
every line during the hashing read. `generate` validates its own output
without re-hashing and without the `integrity.skipped` note.

**Corrections.** The model removed `supersedes`, `supersedesBatch` and
`retiredFiles`, and how corrections and resubmissions work is still open in
rddc-model. The tool has no correction mode until that is settled.
`generate --previous` only carries file `@id`s forward (spec 6.3): a file
whose content changed in place gets a new `@id` (FR-6) and is never matched
as a move. `validate` takes no `--previous`: every reference resolves within
the document.

**Empty subject tables.** `subjects.empty_table` allows an empty table only
in an `add` batch whose files all have modality `metadata`. The generator
finds no subjects in plain tabular files (it does not guess a subject
column), so such a batch fails until subjects are supplied, for example via
the `subject_id` column of a `from-table` manifest.

**File tables.** `generate --files` and `from-table` share one CSV reader
(`manifest.rs`). `from-table` describes only the listed files; `generate
--files` describes every file and applies the table to the ones it lists. A
key that is not in the directory is a usage error in both. A repeated key adds
a subject; its other columns must be empty or equal to the first row's.
Declared subjects enter the subject table with the row's `id_system`
(`contributor` by default), and a declared `subjectIds` replaces detected ones.
A documentation file with nothing to document is written without `about`,
since the schema does not allow an empty list.

**Subject pattern.** `--subject-pattern` is a regex searched in the file key.
It sets `subjectIds` only where detection found no subject and the file table
gave none, so content and the table both win over it. Every non-overlapping
match yields a subject (a trio VCF named after three subjects gets three). The
origin is `declared` (`option.subject_pattern`), not `inferred`: the
contributor stated the rule, so it needs no confirmation, unlike the built-in
match of known subject IDs in clinical document names.

**Register checks.** `register.mismatch` checks the bucket and batch prefix
of every sidecar. `register.descriptor_stale` also fires when the sidecar has
no `registerVersion`.

**Supported versions.** "Current and previous major" is read with the minor
as the major for 0.x versions: this build reads 0.1.x and 0.0.x.

**`generate --interaction`.** Accepts only `add`; notices use `notice`. A
consent batch that carries files is not supported yet. `validate` rejects
the plan's label `upsert` with a `schema.invalid` finding that names `add`.

**`notice` output.** Defaults to `./_sidecar.json`.

**Thresholds (spec Q1).** `hasPart` up to 10,000 members, per-file
`subjectIds` up to 1,000 subjects, join overlap 95% of up to 2,000 sampled
child values against up to 200,000 distinct parent values. Constants in
`generate.rs` and `detect/tabular.rs`.

**Decompression.** Sniffing reads a bounded head (1 MiB decompressed at
generation, 64 KiB at validation). Detectors that need whole content (NDJSON,
delimited tables, FASTQ) stream it with bounded memory but no limit on
decompressed length.

## Measurements

`scripts/scale.sh` on a 120,000-file C-CDA batch (8-core laptop, SSD):

| Operation | Time | Peak RSS |
| --- | --- | --- |
| generate (hashing, detection) | 2.4 s | 1.06 GB |
| validate, no checksums | 1.5 s | 686 MB |
| validate, `--no-data` | 1.1 s | 657 MB |
| validate, checksums | 1.5 s | 687 MB |

The sidecar was 93 MB when entries carried `md5`, two template IDs and
`subjectIds` each; v0.1.0 dropped `templateIds`, so `make scale` now gives a
smaller file.
