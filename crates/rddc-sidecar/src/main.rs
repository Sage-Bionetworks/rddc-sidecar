//! `rddc-sidecar`: generate and validate RDDC metadata sidecars.

mod render;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Context, Result};
use clap::builder::PossibleValuesParser;
use clap::{Args, Parser, Subcommand, ValueEnum};

use rddc_sidecar_core::artifacts::{self, SIDECAR_NAME};
use rddc_sidecar_core::confirm::{self, Selectors};
use rddc_sidecar_core::detect::FhirSubject;
use rddc_sidecar_core::generate::{self, GenerateOptions, IdentityOptions};
use rddc_sidecar_core::model::{
    Flag, GenomicsAssay, IdSystem, ImagingTechnique, Interaction, ReferenceGenome, SequencingPlatform, Sidecar,
    VariantOrigin,
};
use rddc_sidecar_core::report::Report;
use rddc_sidecar_core::validate::{self, ValidateOptions};
use rddc_sidecar_core::{inspect, io as rio, manifest, notice};

fn long_version() -> &'static str {
    Box::leak(
        format!(
            "{} (schema {}, rddc-model {})",
            artifacts::TOOL_VERSION,
            artifacts::schema_version(),
            artifacts::model_ref()
        )
        .into_boxed_str(),
    )
}

#[derive(Parser)]
#[command(name = "rddc-sidecar", version = long_version(), about = "Generate and validate RDDC metadata sidecars")]
struct Cli {
    /// Report output format.
    #[arg(long, global = true, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Print only errors (text) and no progress.
    #[arg(long, global = true)]
    quiet: bool,
    /// Worker threads for detection and hashing (default: all cores).
    #[arg(long, global = true)]
    threads: Option<usize>,
    /// Plain text output without colors.
    #[arg(long, global = true)]
    no_color: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Text,
    Json,
}

#[derive(Subcommand)]
enum Command {
    /// Draft _sidecar.json for a batch directory, then validate it.
    Generate {
        batch_dir: PathBuf,
        /// CSV of per-file declarations (key, class, subject_id, id_system, sha256, md5) for
        /// values detection cannot find. Files it does not list are still described. Repeat a
        /// key for a file with several subjects.
        #[arg(long, value_name = "CSV")]
        files: Option<PathBuf>,
        #[command(flatten)]
        g: GenerateArgs,
    },
    /// Check a sidecar against its directory and source descriptor; exit 1 on errors.
    Validate(ValidateArgs),
    /// Accept or reject inferred values.
    Confirm(ConfirmArgs),
    /// Write a file-free sidecar for a withdrawal, restriction or consent batch.
    Notice(NoticeArgs),
    /// Describe only the files listed in a manifest CSV (key, class, subject_id, id_system, sha256, md5).
    FromTable {
        manifest: PathBuf,
        batch_dir: PathBuf,
        #[command(flatten)]
        g: GenerateArgs,
    },
    /// Summarize a sidecar: counts, sets, subjects, sensitivity.
    Inspect {
        sidecar: PathBuf,
        /// List each file instead, as JSON: class, modality, sensitivity and file sets.
        #[arg(long)]
        files: bool,
    },
    /// Print bundled artifacts.
    Schema(SchemaArgs),
}

#[derive(Args, Clone, Default)]
struct IdentityArgs {
    /// ACT source descriptor (JSON). Fills contributorId, contributorContact, sourceId, url and
    /// registerVersion.
    #[arg(long = "source", value_name = "FILE")]
    source: Option<PathBuf>,
    #[arg(long)]
    contributor_id: Option<String>,
    /// Contact email for the batch.
    #[arg(long, value_name = "EMAIL")]
    contributor_contact: Option<String>,
    #[arg(long)]
    source_id: Option<String>,
    #[arg(long)]
    bucket: Option<String>,
    /// Batch prefix in the bucket; {sourceId} and {batchId} are substituted.
    #[arg(long)]
    prefix: Option<String>,
    /// Contributor-assigned batch ID.
    #[arg(long, required = true)]
    batch_id: String,
}

impl IdentityArgs {
    fn options(&self) -> Result<IdentityOptions> {
        Ok(IdentityOptions {
            descriptor: self.source.as_deref().map(rio::read_descriptor).transpose()?,
            contributor_id: self.contributor_id.clone(),
            contributor_contact: self.contributor_contact.clone(),
            source_id: self.source_id.clone(),
            bucket: self.bucket.clone(),
            prefix: self.prefix.clone(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum FhirSubjectArg {
    Id,
    Identifier,
}

#[derive(Args, Clone)]
struct GenerateArgs {
    #[command(flatten)]
    identity: IdentityArgs,
    /// Payload interaction. File-free interactions use `notice`.
    #[arg(long, default_value = "add", value_parser = ["add"])]
    interaction: String,
    /// An earlier sidecar of the source: carry file @ids forward.
    #[arg(long, value_name = "SIDECAR")]
    previous: Option<PathBuf>,
    /// Attest that Safe Harbor direct identifiers were removed.
    #[arg(long)]
    attest_direct_identifiers_removed: bool,
    /// The payload is synthetic: identifier findings become warnings.
    #[arg(long)]
    synthetic: bool,
    /// Declare a header sensitivity flag, e.g. containsSubStateGeography=false (repeatable).
    #[arg(long, value_name = "FLAG=BOOL")]
    declare: Vec<String>,
    /// How FHIR subject IDs are taken.
    #[arg(long, value_enum, default_value_t = FhirSubjectArg::Id)]
    fhir_subject: FhirSubjectArg,
    /// Patient.identifier system for --fhir-subject identifier.
    #[arg(long, value_name = "URI", required_if_eq("fhir_subject", "identifier"))]
    identifier_system: Option<String>,
    /// Regex that finds subject IDs in file paths, for files whose content gives none. The ID is
    /// the group named `subject`, else the first group, else the whole match; every match in a
    /// path is a subject. Example: 'media-(\d+)-'
    #[arg(long, value_name = "REGEX")]
    subject_pattern: Option<String>,
    /// Builds the subject ID from a --subject-pattern match, for example 'patient-$1'.
    #[arg(long, value_name = "TEMPLATE", requires = "subject_pattern")]
    subject_format: Option<String>,
    /// idSystem of the subject IDs from --subject-pattern.
    #[arg(long, value_name = "ID_SYSTEM", default_value = "contributor", requires = "subject_pattern",
          value_parser = clap::builder::PossibleValuesParser::new(IdSystem::ALL.iter().map(|s| s.as_str())))]
    subject_id_system: String,
    /// Leave matching files out (repeatable).
    #[arg(long, value_name = "GLOB")]
    exclude: Vec<String>,
    /// Output path [default: <batch-dir>/_sidecar.json].
    #[arg(long)]
    output: Option<PathBuf>,
    /// Overwrite an existing output.
    #[arg(long)]
    force: bool,
    /// Fix the sidecar @id (urn:uuid:…), for tests and reproducible builds.
    #[arg(long)]
    sidecar_id: Option<String>,
    /// Fix dateCreated (YYYY-MM-DDThh:mm:ssZ).
    #[arg(long)]
    created_at: Option<String>,
    /// exportTime for FHIR bulk exports without a status manifest.
    #[arg(long)]
    export_time: Option<String>,
    /// OHDSI vocabulary version when there is no cdm_source table.
    #[arg(long)]
    vocabulary_version: Option<String>,
    /// cdm_source_name when there is no cdm_source table.
    #[arg(long)]
    cdm_source_name: Option<String>,
    /// Sequencing assay of genomics files whose headers do not say.
    #[arg(long, value_parser = PossibleValuesParser::new(GenomicsAssay::ALL.iter().map(|v| v.as_str())))]
    assay: Option<String>,
    /// Sequencing platform of genomics files whose headers do not say.
    #[arg(long, value_parser = PossibleValuesParser::new(SequencingPlatform::ALL.iter().map(|v| v.as_str())))]
    sequencing_platform: Option<String>,
    /// Reference assembly of alignments and variants whose headers do not say.
    #[arg(long, value_parser = PossibleValuesParser::new(ReferenceGenome::ALL.iter().map(|v| v.as_str())))]
    reference_genome: Option<String>,
    /// Imaging technique of images whose headers do not say.
    #[arg(long, value_parser = PossibleValuesParser::new(ImagingTechnique::ALL.iter().map(|v| v.as_str())))]
    imaging_technique: Option<String>,
    /// Declare every VCF germline or somatic instead of inferring it from the header.
    #[arg(long, value_parser = PossibleValuesParser::new(VariantOrigin::ALL.iter().map(|v| v.as_str())))]
    variant_origin: Option<String>,
    /// US Core version for FHIR sets (e.g. 6.1), or `none`.
    #[arg(long)]
    us_core: Option<String>,
    /// Follow symlinks (still confined to the batch directory).
    #[arg(long)]
    follow_symlinks: bool,
}

#[derive(Args)]
struct ValidateArgs {
    sidecar: PathBuf,
    /// Batch directory [default: the sidecar's directory].
    #[arg(long, conflicts_with = "no_data")]
    data_dir: Option<PathBuf>,
    /// Run document-level stages only.
    #[arg(long)]
    no_data: bool,
    /// ACT source descriptor (JSON).
    #[arg(long = "source", value_name = "FILE")]
    source: Option<PathBuf>,
    /// Skip hashing; sizes and reconciliation still run.
    #[arg(long)]
    no_checksums: bool,
    /// Leave matching files out of reconciliation (repeatable).
    #[arg(long, value_name = "GLOB")]
    exclude: Vec<String>,
    #[arg(long)]
    follow_symlinks: bool,
}

#[derive(Args)]
struct ConfirmArgs {
    sidecar: PathBuf,
    /// Every inferred value.
    #[arg(long)]
    all_inferred: bool,
    /// The value at this JSON pointer, e.g. /distribution/3/about (repeatable).
    #[arg(long, value_name = "JSON-POINTER")]
    field: Vec<String>,
    /// Inferred values of the node with this @id (repeatable).
    #[arg(long, value_name = "ID")]
    node: Vec<String>,
    /// Inferred joins (record set references).
    #[arg(long)]
    joins: bool,
    /// Drop the selected values instead of confirming them.
    #[arg(long)]
    reject: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum NoticeKind {
    Withdraw,
    Restrict,
    Consent,
}

#[derive(Args)]
struct NoticeArgs {
    kind: NoticeKind,
    /// CSV with subjectId, idSystem, optional identifierSystemUri, consentRef.
    #[arg(long, value_name = "CSV")]
    subjects: PathBuf,
    /// The GOVERN notice (required for withdraw and restrict).
    #[arg(long)]
    notice_ref: Option<String>,
    #[command(flatten)]
    identity: IdentityArgs,
    #[arg(long)]
    attest_direct_identifiers_removed: bool,
    #[arg(long)]
    synthetic: bool,
    /// Output path.
    #[arg(long, default_value = SIDECAR_NAME)]
    output: PathBuf,
    #[arg(long)]
    force: bool,
    #[arg(long)]
    sidecar_id: Option<String>,
    #[arg(long)]
    created_at: Option<String>,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct SchemaArgs {
    /// The sidecar JSON Schema.
    #[arg(long)]
    json_schema: bool,
    /// The source descriptor JSON Schema.
    #[arg(long)]
    descriptor_schema: bool,
    /// The JSON-LD context.
    #[arg(long)]
    context: bool,
    /// Each file class's modality, sensitivity and file set class, as JSON.
    #[arg(long)]
    classes: bool,
    /// Tool, schema and rddc-model versions.
    #[arg(long)]
    version: bool,
}

struct Ui {
    format: Format,
    quiet: bool,
    color: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let ui = Ui {
        format: cli.format,
        quiet: cli.quiet,
        color: !cli.no_color && std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal(),
    };
    if let Some(n) = cli.threads {
        if let Err(e) = rayon::ThreadPoolBuilder::new().num_threads(n).build_global() {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    }
    match run(cli.command, &ui) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cmd: Command, ui: &Ui) -> Result<ExitCode> {
    match cmd {
        Command::Generate { batch_dir, files, g } => {
            let m = files.as_deref().map(manifest::read_manifest).transpose()?;
            generate_cmd(&batch_dir, &g, m, false, ui)
        }
        Command::FromTable { manifest, batch_dir, g } => {
            let m = manifest::read_manifest(&manifest)?;
            generate_cmd(&batch_dir, &g, Some(m), true, ui)
        }
        Command::Validate(a) => validate_cmd(&a, ui),
        Command::Confirm(a) => confirm_cmd(&a, ui),
        Command::Notice(a) => notice_cmd(&a, ui),
        Command::Inspect { sidecar, files } => {
            let sc = rio::read_sidecar(&sidecar)?;
            if files {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "files": inspect::files(&sc) }))?);
                return Ok(ExitCode::SUCCESS);
            }
            let s = inspect::summarize(&sc);
            match ui.format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&s)?),
                Format::Text => print!("{}", render::summary(&s)),
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Schema(a) => {
            if a.json_schema {
                print!("{}", artifacts::SIDECAR_SCHEMA);
            } else if a.descriptor_schema {
                print!("{}", artifacts::SOURCE_DESCRIPTOR_SCHEMA);
            } else if a.context {
                print!("{}", artifacts::CONTEXT);
            } else if a.classes {
                println!("{}", serde_json::to_string_pretty(&artifacts::file_classes())?);
            } else {
                println!("rddc-sidecar {}", long_version());
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn parse_declare(items: &[String]) -> Result<Vec<(Flag, bool)>> {
    items
        .iter()
        .map(|d| {
            let (k, v) = d.split_once('=').ok_or_else(|| anyhow!("--declare expects FLAG=BOOL, got {d:?}"))?;
            let flag = Flag::parse(k).ok_or_else(|| {
                anyhow!(
                    "unknown flag {k:?}; one of {}",
                    Flag::ALL.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", ")
                )
            })?;
            let v = match v {
                "true" => true,
                "false" => false,
                _ => bail!("--declare {k} expects true or false"),
            };
            Ok((flag, v))
        })
        .collect()
}

/// The key of `path` relative to `dir`, when `path` lies inside it.
fn key_in(dir: &Path, path: &Path) -> Option<String> {
    let dir = dir.canonicalize().ok()?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let full = parent.canonicalize().ok()?.join(path.file_name()?);
    let rel = full.strip_prefix(&dir).ok()?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/"))
}

fn generate_cmd(
    batch_dir: &Path,
    g: &GenerateArgs,
    manifest: Option<manifest::Manifest>,
    manifest_only_listed: bool,
    ui: &Ui,
) -> Result<ExitCode> {
    if !batch_dir.is_dir() {
        bail!("{} is not a directory", batch_dir.display());
    }
    let output = g.output.clone().unwrap_or_else(|| batch_dir.join(SIDECAR_NAME));
    if output.exists() && !g.force {
        bail!("{} exists; use --force to overwrite", output.display());
    }
    let identity = g.identity.options()?;
    let previous = g.previous.as_deref().map(rio::read_sidecar).transpose()?;
    let mut skip_keys = Vec::new();
    if let Some(k) = key_in(batch_dir, &output) {
        skip_keys.push(format!("{k}.bak"));
        skip_keys.push(k);
    }
    let opts = GenerateOptions {
        identity: identity.clone(),
        batch_id: g.identity.batch_id.clone(),
        previous,
        attest_direct_identifiers_removed: g.attest_direct_identifiers_removed,
        synthetic: g.synthetic,
        declare: parse_declare(&g.declare)?,
        fhir_subject: match g.fhir_subject {
            FhirSubjectArg::Id => FhirSubject::Id,
            FhirSubjectArg::Identifier => {
                FhirSubject::Identifier { system: g.identifier_system.clone().expect("required by clap") }
            }
        },
        exclude: g.exclude.clone(),
        skip_keys: skip_keys.clone(),
        sidecar_id: g.sidecar_id.clone(),
        created_at: g.created_at.clone(),
        export_time: g.export_time.clone(),
        vocabulary_version: g.vocabulary_version.clone(),
        cdm_source_name: g.cdm_source_name.clone(),
        assay: g.assay.as_deref().and_then(GenomicsAssay::parse),
        sequencing_platform: g.sequencing_platform.as_deref().and_then(SequencingPlatform::parse),
        reference_genome: g.reference_genome.as_deref().and_then(ReferenceGenome::parse),
        imaging_technique: g.imaging_technique.as_deref().and_then(ImagingTechnique::parse),
        variant_origin: g.variant_origin.as_deref().and_then(VariantOrigin::parse),
        us_core: g.us_core.clone(),
        follow_symlinks: g.follow_symlinks,
        subject_pattern: g
            .subject_pattern
            .as_deref()
            .map(|p| {
                let system = IdSystem::parse(&g.subject_id_system).expect("checked by clap");
                generate::SubjectPattern::new(p, g.subject_format.as_deref(), system)
            })
            .transpose()?,
        manifest,
        manifest_only_listed,
    };
    let show_progress = !ui.quiet && std::io::stderr().is_terminal();
    let progress = |done: usize, total: usize| {
        if show_progress && (done.is_multiple_of(97) || done == total) {
            eprint!("\rdetecting {done}/{total}");
            if done == total {
                eprintln!();
            }
        }
    };
    let generated = generate::generate(batch_dir, &opts, &progress)?;
    rio::write_sidecar(&output, &generated.sidecar, g.force)?;
    if !ui.quiet && ui.format == Format::Text {
        for n in &generated.notes {
            eprintln!("note: {n}");
        }
        eprintln!("wrote {}", output.display());
    }
    // Validate the output as written. Checksums were just computed.
    let vopts = ValidateOptions {
        data_dir: Some(batch_dir.to_path_buf()),
        descriptor: identity.descriptor,
        checksums: false,
        exclude: g.exclude.clone(),
        skip_keys,
        follow_symlinks: g.follow_symlinks,
        report_skipped_checksums: false,
    };
    let report = validate::validate_path(&output, &vopts)?;
    emit(&report, ui)
}

fn emit(report: &Report, ui: &Ui) -> Result<ExitCode> {
    let mut stdout = std::io::stdout().lock();
    match ui.format {
        Format::Json => writeln!(stdout, "{}", serde_json::to_string_pretty(report)?)?,
        Format::Text => write!(stdout, "{}", render::report(report, ui.color, ui.quiet))?,
    }
    Ok(if report.ok { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn validate_cmd(a: &ValidateArgs, ui: &Ui) -> Result<ExitCode> {
    let data_dir = if a.no_data {
        None
    } else {
        Some(a.data_dir.clone().unwrap_or_else(|| {
            a.sidecar.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf()
        }))
    };
    if let Some(d) = &data_dir {
        if !d.is_dir() {
            bail!("{} is not a directory", d.display());
        }
    }
    let opts = ValidateOptions {
        data_dir,
        descriptor: a.source.as_deref().map(rio::read_descriptor).transpose()?,
        checksums: !a.no_checksums,
        exclude: a.exclude.clone(),
        skip_keys: Vec::new(),
        follow_symlinks: a.follow_symlinks,
        report_skipped_checksums: true,
    };
    let report = validate::validate_path(&a.sidecar, &opts)?;
    emit(&report, ui)
}

fn confirm_cmd(a: &ConfirmArgs, ui: &Ui) -> Result<ExitCode> {
    let sc: Sidecar = rio::read_sidecar(&a.sidecar)?;
    let sel = Selectors {
        all_inferred: a.all_inferred,
        fields: a.field.clone(),
        nodes: a.node.clone(),
        joins: a.joins,
        reject: a.reject,
    };
    let (out, outcome) = confirm::confirm(&sc, &sel)?;
    let bak = PathBuf::from(format!("{}.bak", a.sidecar.display()));
    std::fs::copy(&a.sidecar, &bak).with_context(|| format!("writing {}", bak.display()))?;
    rio::write_sidecar(&a.sidecar, &out, true)?;
    match ui.format {
        Format::Json => {
            println!("{}", serde_json::json!({"confirmed": outcome.confirmed, "rejected": outcome.rejected}))
        }
        Format::Text if !ui.quiet => {
            println!(
                "confirmed {}, rejected {}; previous version kept as {}",
                outcome.confirmed,
                outcome.rejected,
                bak.display()
            )
        }
        Format::Text => {}
    }
    Ok(ExitCode::SUCCESS)
}

fn notice_cmd(a: &NoticeArgs, ui: &Ui) -> Result<ExitCode> {
    if a.output.exists() && !a.force {
        bail!("{} exists; use --force to overwrite", a.output.display());
    }
    let identity = a.identity.options()?;
    let subjects = notice::read_subjects(&a.subjects)?;
    let o = notice::NoticeOptions {
        identity: identity.clone(),
        batch_id: a.identity.batch_id.clone(),
        interaction: Some(match a.kind {
            NoticeKind::Withdraw => Interaction::Withdraw,
            NoticeKind::Restrict => Interaction::Restrict,
            NoticeKind::Consent => Interaction::Consent,
        }),
        notice_ref: a.notice_ref.clone(),
        attest_direct_identifiers_removed: a.attest_direct_identifiers_removed,
        synthetic: a.synthetic,
        sidecar_id: a.sidecar_id.clone(),
        created_at: a.created_at.clone(),
    };
    let sc = notice::notice(subjects, &o)?;
    rio::write_sidecar(&a.output, &sc, a.force)?;
    if !ui.quiet && ui.format == Format::Text {
        eprintln!("wrote {}", a.output.display());
    }
    let vopts = ValidateOptions { descriptor: identity.descriptor, ..Default::default() };
    let report = validate::validate_path(&a.output, &vopts)?;
    emit(&report, ui)
}
