# rddc-sidecar

`rddc-sidecar` is the tool contributors to the Rare Disease Data Commons (RDDC) run
on a batch directory to **generate** its metadata sidecar
(`_sidecar.json`), **validate** it, and fix validation reports
before upload. It is a single self-contained binary with no runtime and no network
access needed on the contributor's machine.

A sidecar is a Croissant 1.1 dataset with RDDC extensions. The model is
governed in [rddc-model](https://github.com/Sage-Bionetworks/rddc-model). This
tool vendors the generated JSON Schema, JSON-LD context and examples from a
tagged rddc-model release.

| Bundled | Version |
| --- | --- |
| Sidecar schema | 0.1.0 |
| rddc-model release | `v0.1.0` (see `crates/rddc-sidecar-core/schema/MODEL_REF` and `rddc-sidecar --version`) |

## Install

Tagged releases publish binaries for Linux (x86_64, aarch64; static musl),
macOS (arm64, x86_64) and Windows (x86_64) as GitHub release assets with
SHA-256 sums (`.github/workflows/release.yml`). To build from source:

```bash
cargo build --release          # target/release/rddc-sidecar
```

## Usage

For use with this tool, we expect a **source descriptor** (`rddc_source.json`) issued by the ACT at
onboarding. It carries contributor ID, source ID, bucket, prefix pattern
and registered modalities. With it, the generator fills the batch identity and
the validator runs the register checks offline.

```bash
# Draft the sidecar, then validate it (generate does both; exit 1 on errors)
rddc-sidecar generate ./batch --source rddc_source.json --batch-id 2026-10-b01 \
    --attest-direct-identifiers-removed

# Accept the values the generator inferred (joins, dictionary targets, …)
rddc-sidecar confirm ./batch/_sidecar.json --all-inferred
rddc-sidecar confirm ./batch/_sidecar.json --joins --reject     # or drop them

# Validate again: checksums, reconciliation with the directory, all rules
rddc-sidecar validate ./batch/_sidecar.json --source rddc_source.json
rddc-sidecar validate ./batch/_sidecar.json --format json      # machine-readable report

rddc-sidecar inspect ./batch/_sidecar.json
rddc-sidecar inspect ./batch/_sidecar.json --files                 # JSON: each file's class, modality, sensitivity, sets
```

Then upload the data files first **and the sidecar last** (the
Synapse client/provided scripts). This tool **does not upload**. Do not upload
`_sidecar.json.bak`, which `confirm` keeps next to the sidecar.

Without a descriptor, pass in the register values as below. Register checks are
then deferred to receipt with a warning:

```bash
rddc-sidecar generate ./batch --contributor-id ta2-site-a --source-id src-ta2-01 \
    --bucket rddc-deposit-ta2 --prefix '{sourceId}/{batchId}/' --batch-id 2026-10-b01 \
    --attest-direct-identifiers-removed
```

Other commands:

```bash
# Carry file IDs forward from an earlier sidecar of the source (changed content gets a new ID)
rddc-sidecar generate ./batch --source rddc_source.json --batch-id 2026-11-b02 \
    --previous old/_sidecar.json --attest-direct-identifiers-removed

# File-free notices (subjects CSV: subjectId, idSystem[, identifierSystemUri, consentRef])
rddc-sidecar notice withdraw --subjects withdraw.csv --notice-ref govern:notice/2026-0117 \
    --source rddc_source.json --batch-id 2026-11-w01 --attest-direct-identifiers-removed

# Declare what detection cannot find: a file's class or its subjects (see "File tables")
rddc-sidecar generate ./batch --files files.csv --source rddc_source.json --batch-id b01 \
    --attest-direct-identifiers-removed

# Describe only the files a manifest CSV lists; its checksums are verified
rddc-sidecar from-table manifest.csv ./batch --source rddc_source.json --batch-id b01 \
    --attest-direct-identifiers-removed

rddc-sidecar schema --json-schema | --descriptor-schema | --context | --classes | --version
```

Useful `generate` options: `--synthetic` (identifier findings become
warnings), `--declare containsSubStateGeography=false` (header sensitivity flags),
`--contributor-contact <email>` (without `--source`),
`--fhir-subject identifier --identifier-system <uri>`, `--exclude <glob>`, `--export-time`,
`--vocabulary-version` / `--cdm-source-name` (when the batch
lacks a bulk status manifest or a `cdm_source` table), `--us-core <version|none>`,
`--assay` / `--sequencing-platform` / `--reference-genome` (genomics files whose
headers do not say), `--imaging-technique` (images without a DICOM Modality),
`--variant-origin germline|somatic` (instead of inferring it from VCF headers),
and `--sidecar-id` / `--created-at` for reproducible output.

Global options: `--format text|json`, `--quiet`, `--threads N`, `--no-color`.
Exit status: 0 no errors (warnings allowed), 1 errors, 2 usage or I/O failure.

Reports never contain data values, only rule IDs, JSON pointers, file keys and
column names. Text output shortens file keys that are themselves flagged as
identifiers.

## File tables

`generate --files` and `from-table` read the same CSV. Only `key` (the file path) is required.

| Column | Meaning |
| --- | --- |
| `key` | File path relative to the batch directory |
| `class` | RDDC file class, for example `ConsentFile`, to override automated detection |
| `subject_id` | A subject the file is about. Repeat the key, one row per subject |
| `id_system` | `idSystem` of the subject IDs (default `contributor`) |
| `sha256`, `md5` | Expected checksums. A mismatch stops generation |

```csv
key,class,subject_id,id_system
reports/R001.txt,,P001,
results/results.json,GeneticTestResultFile,P001,
results/results.json,,P002,
docs/guide.md,DocumentationFile,,
```

When the subject ID is in the file path, a pattern replaces the `subject_id`
rows. It applies to files whose content and table row give no subject, and
every match in a path is a subject:

```bash
# files/images/media-0001-02.png  ->  subject patient-0001
rddc-sidecar generate ./batch --subject-pattern 'media-(\d+)-' --subject-format 'patient-$1' \
    --subject-id-system fhir_patient_id ...
```

The ID is the group named `subject`, else the first group, else the whole
match. `--subject-format` builds it from the groups (`$1`, `${subject}`).

With `generate --files`, every file in the directory is described and the table
adds to what detection finds. With `from-table`, only the listed files are
described. Some classes are never detected and can only be declared here:
`ConsentFile`, `IntakeFormFile`, `GeneticTestResultFile`,
`DifferentialDiagnosisFile`, `FacialImagingFile`, `GeneExpressionFile` and the
sensor classes. Fields specific to those classes (for example `formDefinition`)
are not set by the table yet and must be added by hand.

## File types detected

| Content | Class |
| --- | --- |
| FHIR Bundle JSON / other FHIR JSON / FHIR NDJSON | `FhirBundleFile` / `FhirResourceFile` / `FhirNdjsonFile` |
| Bulk Data `$export` status or `$import` Parameters manifest | `DocumentationFile` about the declared outputs |
| CSV/TSV/Parquet matching a CDM 5.4 table | `OmopTableFile` |
| C-CDA `ClinicalDocument` | `CcdaDocumentFile` |
| Other tables, JSON Lines | `TabularFile` (joins inferred within a directory) |
| `*dictionary*`, `*codebook*`, `README*`, Markdown under a `docs/` directory | `DocumentationFile` |
| Other text, PDF, RTF | `ClinicalDocumentFile` |
| FASTQ / BAM with or without `@SQ` / CRAM | `FastqFile` / `BamFile`, `UnalignedBamFile` / `CramFile` |
| VCF | `GermlineVariantFile`, or `SomaticVariantFile` when the header names a tumor sample or somatic caller (inferred) |
| `.bai/.crai/.tbi/.csi` | `IndexFile` |
| DICOM / PNG, JPEG, TIFF | `DicomImageFile` / `ImageFile` |
| MP4, WebM, QuickTime / WAV, MP3, FLAC, Ogg | `VideoFile` / `AudioFile` |
| Anything else | `GenericFile` |

The class sets the modality, and fixes or defaults some sensitivity flags (the
annotations in rddc-model's `data.yaml`). `validate` reads every concrete
class of the model, including ones `generate` does not detect.
`rddc-sidecar schema --classes` prints those annotations as JSON, keyed by
`additionalType`: each class's `modality`, the flags it fixes
(`fixedSensitivity`), the defaults a file or the batch can override
(`defaultSensitivity`) and its `fileSetClass`, with the tool, schema and
rddc-model versions.

gzip, BGZF, bzip2, xz and zstd are detected from the magic number; detection runs on
the decompressed stream while the checksums cover the stored bytes. File sets
(`FhirBulkExport`, `FhirBundleCollection`, `FhirResourceCollection`, `OmopCdmInstance`,
`CcdaDocumentSet`, `TabularDataset`) are proposed with `includes` globs, and
`hasPart` up to 10,000 members. See [docs/implementation.md](docs/implementation.md)
for the rule catalog and the decisions undefined by the spec.

## Repository layout

| Path | Contents |
| --- | --- |
| `crates/rddc-sidecar-core` | Library: model types, detection, generation, validation, reports. Not published API |
| `crates/rddc-sidecar-core/schema/` | Vendored rddc-model artifacts and examples (`make vendor`) |
| `crates/rddc-sidecar` | The CLI |
| `fixtures/` | Small Synthea, OMOP 5.4 and tabular fixtures; `golden/` holds the expected sidecars |
| `fuzz/` | `cargo fuzz` targets for the sidecar parser and the detectors |
| `scripts/` | Fixture cutting, Synthea → OMOP fixture generator, mlcroissant cross-check, scale check |

## Development

```bash
make test        # unit, conformance, rule, golden and CLI tests
make lint        # rustfmt + clippy -D warnings
make golden      # rewrite fixtures/golden/ after an intended output change; review the diff
make croissant   # golden and vendored examples through mlcroissant 1.1.x (needs uv)
make scale       # 120,000-file C-CDA batch: timings and peak RSS
```

### Branches and releases

`develop` is the default branch; work merges there through pull requests.
A release is stabilised on its own `release-*` branch cut from `develop`, and
fixes made there are merged back. Pushing a `v*` tag builds the release
binaries. CI runs on `develop`, on `release-*` branches and on pull requests.

### Schema updates

The schema is authoritative. Changes need a tagged release, which can then be vendored.

```bash
make vendor MODEL_REF=v0.1.0          # from a sibling rddc-model checkout; MODEL_URL=… to fetch over HTTPS
make golden && make test
```

Bump the tool version in the same commit when the bundled schema changes.

### Test data

Synthea data is generated with the jar under `synthea/` (not committed), for
example a Bulk Data export plus CSV:

```bash
java -jar synthea/synthea-with-dependencies.jar -p 30 -s 7 \
  --exporter.baseDirectory=./testdata/synthea_bulk/ \
  --exporter.fhir.bulk_data=true --exporter.csv.export=true Massachusetts
python3 scripts/synthea_to_omop.py testdata/synthea_bulk/csv testdata/omop54
scripts/make_fixtures.sh      # re-cut fixtures/ from synthea/output and testdata/
```

Synthea file names contain patient names; they are expected to trigger
`sensitivity.identifier_in_key`.

## Acknowledgements

### Funding

This research was, in part, funded by the Advanced Research Projects Agency for Health (ARPA-H). 
The views and conclusions contained in this document are those of the authors and should not be interpreted as representing the official policies, either expressed or implied, of the United States Government.

### Inspiration

The approach of generating Croissant metadata straight from a directory of
files follows [Croissant Baker](https://github.com/MIT-LCP/croissant-baker)
(MIT-LCP). `rddc-sidecar` applies it to RDDC deposits, adding the RDDC
extensions and RDDC-specific validation a batch must pass before upload.

## License

Apache-2.0.

