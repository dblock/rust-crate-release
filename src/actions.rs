//! Rust Actions orchestration and independent verification of durable GitHub artifacts.

use crate::cli::{Cli, Command, ReleaseArgs};
use crate::container::archive::Document;
use crate::container::registry::Registry;
use crate::engine::ArtifactPreserver;
use crate::execution::ExecutionProvider;
use crate::git::{BranchUpdates, Git, ReleaseRepository};
use crate::package::{Artifact, checksum};
use crate::{Error, Release, Result};
use clap::Subcommand;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue, LOCATION};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const ZIP_LIMIT: u64 = 1024 * 1024 * 1024;
const JSON_LIMIT: u64 = 2 * 1024 * 1024;
/// GitHub can briefly report a just-uploaded artifact as not found.
const NOT_FOUND_ATTEMPTS: u32 = 6;
const NOT_FOUND_DELAY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Subcommand)]
pub enum ActionCommand {
    /// Run a terminal callback using actual external step outcomes.
    Notify,
    /// Validate the caller and locate retained files.
    Guard,
    /// Install project dependencies/tools before release preparation.
    Setup,
    /// Check publication credentials, push access, and repository rules without changing anything.
    Preflight,
    /// Prepare without publication and expose exact upload paths.
    Prepare,
    /// Verify the uploaded artifact and complete publication.
    Release,
}

/// A kind of attestation that a release can produce for every file and container image it publishes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, clap::ValueEnum)]
pub enum Attestation {
    /// GitHub build provenance from `actions/attest`.
    BuildProvenance,
    /// The release's SBOM, signed by `actions/attest`.
    Sbom,
}

impl Attestation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BuildProvenance => "build-provenance",
            Self::Sbom => "sbom",
        }
    }

    /// Parses the `attestations` input: kinds separated by spaces or commas; empty means none.
    pub fn parse_list(value: &str) -> Result<Vec<Self>> {
        let mut kinds = Vec::new();
        for kind in value
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|kind| !kind.is_empty())
        {
            let kind = match kind {
                "build-provenance" => Self::BuildProvenance,
                "sbom" => Self::Sbom,
                _ => {
                    return Err(Error::invalid(format!(
                        "attestations accepts build-provenance and sbom, not {kind:?}"
                    )));
                }
            };
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        Ok(kinds)
    }
}

fn environment(key: &str) -> Result<String> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::invalid(format!("Actions requires {key}")))
}

/// A commit to release that can be behind its branch.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SourceCommit {
    branch: String,
    sha: String,
    /// Where the commit comes from, as a caller writes it in a workflow.
    origin: &'static str,
}

fn is_commit(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `branches` are the exact configured release branches; empty selects only the default branch.
///
/// A prerelease channel build may also run from a `workflow_run` event of a successful run for a push
/// to a release branch of this repository; it then returns the tested branch and commit. A dispatch returns
/// the dispatched branch and the commit of the `commit` input, if it has one.
pub(crate) fn guard(
    values: &impl Fn(&str) -> Option<String>,
    branches: &[String],
    channel: bool,
) -> Result<Option<SourceCommit>> {
    let value = |key| values(key).unwrap_or_default();
    let default = value("RCR_DEFAULT_BRANCH");
    let listed = |name: &str| {
        if branches.is_empty() {
            name == default
        } else {
            branches.iter().any(|branch| branch == name)
        }
    };
    let tested = if channel && value("GITHUB_EVENT_NAME") == "workflow_run" {
        let path = values("GITHUB_EVENT_PATH")
            .filter(|path| !path.is_empty())
            .ok_or_else(|| Error::invalid("Actions requires GITHUB_EVENT_PATH"))?;
        let event: Value = serde_json::from_slice(&fs::read(path)?)?;
        let run = &event["workflow_run"];
        let text = |key: &str| run[key].as_str().unwrap_or_default().to_owned();
        let sha = text("head_sha");
        if text("conclusion") != "success"
            || text("event") != "push"
            || run["head_repository"]["full_name"].as_str() != Some(&value("GITHUB_REPOSITORY"))
            || value("GITHUB_REPOSITORY").is_empty()
            || !listed(&text("head_branch"))
            || !is_commit(&sha)
        {
            return Err(Error::invalid(
                "a channel build from workflow_run needs a successful run for a push to a release branch of this repository",
            ));
        }
        Some(SourceCommit {
            branch: text("head_branch"),
            sha,
            origin: "github.event.workflow_run.head_sha",
        })
    } else {
        None
    };
    let reference = value("GITHUB_REF");
    let allowed = tested.is_some() || reference.strip_prefix("refs/heads/").is_some_and(listed);
    if value("GITHUB_ACTIONS") != "true"
        || value("GITHUB_SERVER_URL") != "https://github.com"
        || (tested.is_none() && value("GITHUB_EVENT_NAME") != "workflow_dispatch")
        || default.is_empty()
        || !allowed
        || value("RUNNER_ENVIRONMENT") != "github-hosted"
        || !value("CARGO_REGISTRY_TOKEN").is_empty()
    {
        return Err(Error::invalid(if branches.is_empty() {
            "releases require manual default-branch dispatch on github.com hosted runners"
        } else {
            "releases require manual dispatch from a branch listed in branches on github.com hosted runners"
        }));
    }
    let sha = value("RCR_COMMIT");
    if sha.is_empty() {
        return Ok(tested);
    }
    if tested.is_some() {
        return Err(Error::invalid(
            "a build from workflow_run releases the tested commit, so it accepts no commit input",
        ));
    }
    if !is_commit(&sha) {
        return Err(Error::invalid(
            "the commit input must be a full 40-character commit SHA",
        ));
    }
    Ok(Some(SourceCommit {
        branch: reference
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
            .to_owned(),
        sha,
        origin: "the commit input",
    }))
}

/// Refuses the `commit` input for a release that brings commits to its branch, because it starts at the
/// branch head.
fn check_commit_input(updates: BranchUpdates, channel: bool) -> Result {
    if updates != BranchUpdates::None && !channel {
        return Err(Error::invalid(
            "the commit input needs a channel or branch-updates = \"none\"; any other release starts at the head of its branch",
        ));
    }
    Ok(())
}

/// Checks out the commit on its branch, so the release reads and moves a local branch as usual.
fn attach(root: &Path, source: &SourceCommit) -> Result {
    let head = crate::command::text(crate::command::run(root, "git", &["rev-parse", "HEAD"])?)?;
    if head != source.sha {
        return Err(Error::invalid(format!(
            "the checkout is at {head}, not the commit {} to release; check out {}",
            source.sha, source.origin
        )));
    }
    crate::command::run(
        root,
        "git",
        &["check-ref-format", "--branch", &source.branch],
    )?;
    crate::command::run(
        root,
        "git",
        &["switch", "--no-guess", "--force-create", &source.branch],
    )?;
    Ok(())
}

/// The `version` input: an exact version, a declared channel, or nothing.
fn version_request() -> Result<Option<crate::cli::VersionRequest>> {
    std::env::var("RCR_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|value| value.parse())
        .transpose()
}

fn output(name: &str, value: &str) -> Result {
    if value.contains(['\r', '\n']) {
        return Err(Error::invalid("invalid Actions output"));
    }
    writeln!(
        OpenOptions::new()
            .append(true)
            .open(environment("GITHUB_OUTPUT")?)?,
        "{name}={value}"
    )?;
    Ok(())
}

pub(crate) fn run(
    cli: &Cli,
    mode: ActionCommand,
    configure: &dyn Fn(&mut crate::engine::ReleaseWorkflow) -> Result,
) -> Result<Value> {
    if matches!(mode, ActionCommand::Notify) {
        return notify(cli);
    }
    let root = dunce::canonicalize(&cli.root)?;
    let path = cli.config.clone().or_else(|| {
        std::env::var_os("RCR_CONFIG")
            .filter(|value| !value.is_empty())
            .map(Into::into)
    });
    let config = crate::cli::Configuration::load(&root, path.as_deref())?;
    require_sbom(
        &Attestation::parse_list(&std::env::var("RCR_ATTESTATIONS").unwrap_or_default())?,
        &config,
    )?;
    let request = version_request()?;
    let (_, channel) = config.resolve(request.as_ref())?;
    let source = guard(
        &|key| std::env::var(key).ok(),
        &config.branches,
        channel.is_some(),
    )?;
    if let (ActionCommand::Guard, Some(source)) = (mode, &source) {
        check_commit_input(config.branch_updates, channel.is_some())?;
        attach(&root, source)?;
    }
    if matches!(mode, ActionCommand::Preflight) {
        return preflight(cli, &root, &config);
    }
    if matches!(mode, ActionCommand::Setup) {
        let command = crate::cli::phase_command("RCR_SETUP_COMMAND", None)?;
        if let Some(argv) = &command {
            let args: Vec<_> = argv[1..].iter().map(String::as_str).collect();
            let output = crate::command::run(&root, &argv[0], &args)?;
            eprint!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Git::check_clean_checkout(&root)?;
        return Ok(json!({"operation":"actions-setup","skipped":command.is_none()}));
    }
    let git = Git::new(&root, environment("RCR_DEFAULT_BRANCH")?, "origin")?;
    let directory = git.artifact_directory()?;
    output(
        "directory",
        directory
            .to_str()
            .ok_or_else(|| Error::invalid("non-UTF-8 artifact path"))?,
    )?;
    if matches!(mode, ActionCommand::Guard) {
        return Ok(json!({"operation":"actions-guard","directory":directory}));
    }
    let inputs = directory.join("source-inputs.json");
    let attestation = if matches!(mode, ActionCommand::Release) {
        // A source-only GitHub release publishes no files to attest, and neither does a channel
        // build of a crate whose channel publishes only GitHub prereleases of its source.
        let binary = config.github_only() && !config.assets.is_empty();
        let source_only = (config.github_only()
            || channel
                .as_ref()
                .is_some_and(|channel| !config.channel_publishes_crates(channel)))
            && !binary;
        attestation_input(&|key| std::env::var(key).ok(), source_only)?
    } else {
        None
    };
    let mut command = cli.clone();
    command.artifact_directory = Some(directory.clone());
    if command.config.is_none() {
        command.config = std::env::var_os("RCR_CONFIG")
            .filter(|value| !value.is_empty())
            .map(Into::into);
    }
    command.command = if matches!(mode, ActionCommand::Prepare) {
        Command::Prepare(ReleaseArgs {
            release_version: request,
            archive: None,
            inputs: None,
            save_inputs: Some(inputs),
        })
    } else {
        command.github_artifact_id = Some(
            environment("RCR_ARTIFACT_ID")?
                .parse()
                .map_err(|_| Error::invalid("invalid GitHub artifact ID"))?,
        );
        Command::Release(ReleaseArgs {
            release_version: None,
            archive: None,
            inputs: Some(inputs),
            save_inputs: None,
        })
    };
    // Diagnostics keep the attestation even when a later release step fails.
    let record = |attestation: &Value| -> Result {
        Ok(fs::write(
            directory.join("attestation.json"),
            serde_json::to_vec_pretty(attestation)?,
        )?)
    };
    if let Some(attestation) = &attestation {
        record(attestation)?;
    }
    let mut completed = crate::cli::run_with(command, configure)?;
    // A project runner can also use pull requests without the setting.
    if matches!(mode, ActionCommand::Release)
        && let Some(pull_request) = completed.get("pull_request")
    {
        output("pull-request", pull_request.as_str().unwrap_or(""))?;
    }
    if let Some(mut attestation) = attestation {
        let subjects = attestation_subjects(&config, &completed)?;
        if !subjects.is_empty() {
            attestation["subjects"] = subjects.iter().map(Subject::json).collect();
        }
        record(&attestation)?;
        completed["attestation"] = attestation;
    }
    for name in ["name", "version"] {
        output(
            name,
            completed[name]
                .as_str()
                .ok_or_else(|| Error::invalid("missing release output"))?,
        )?;
    }
    for name in ["archive", "checksum"] {
        output(name, completed[name].as_str().unwrap_or(""))?;
    }
    let bundle = completed["bundle"]
        .as_str()
        .ok_or_else(|| Error::invalid("missing recovery bundle"))?;
    output("bundle", bundle)?;
    let directory = Path::new(bundle).parent().unwrap();
    // The files the release publishes: the crate archives, or the binary assets and their inventory.
    let mut paths: Vec<_> = if let Some(archive) = completed["archive"].as_str() {
        open_artifact(&config, Path::new(archive))?
            .asset_bytes()?
            .into_iter()
            .map(|(name, _)| directory.join(name).to_string_lossy().into_owned())
            .collect()
    } else {
        Vec::new()
    };
    for companion in completed["crates"].as_array().into_iter().flatten() {
        paths.push(
            companion
                .as_str()
                .ok_or_else(|| Error::invalid("invalid crate archive path"))?
                .to_owned(),
        );
    }
    paths.extend([
        bundle.to_owned(),
        directory
            .join("source-inputs.json")
            .to_string_lossy()
            .into_owned(),
    ]);
    if paths.iter().any(|path| path.contains(['\r', '\n'])) {
        return Err(Error::invalid("invalid preservation path"));
    }
    writeln!(
        OpenOptions::new()
            .append(true)
            .open(environment("GITHUB_OUTPUT")?)?,
        "preservation-paths<<RCR_PRESERVED_PATHS\n{}\nRCR_PRESERVED_PATHS",
        paths.join("\n")
    )?;
    if matches!(mode, ActionCommand::Prepare) {
        let subjects = attestation_subjects(&config, &completed)?;
        let path = if subjects.is_empty() {
            String::new()
        } else {
            let path = directory.join("attestation-subjects.txt");
            fs::write(&path, subject_checksums(&subjects)?)?;
            path.to_string_lossy().into_owned()
        };
        output("attestation-subjects", &path)?;
        // Without the path, the action would sign a second provenance attestation.
        let sbom = completed["sbom"].as_str().unwrap_or("");
        if !subjects.is_empty() && config.sbom.is_some() && sbom.is_empty() {
            return Err(Error::invalid(
                "the release has no SBOM, although rcr.toml asks for one; give it to the runner's package too",
            ));
        }
        output("sbom", sbom)?;
    }
    output(
        "verification",
        &serde_json::to_string(&completed["verification"])?,
    )?;
    Ok(completed)
}

/// Opens the release's archive or inventory with its SBOM.
fn open_artifact(config: &crate::cli::Configuration, archive: &Path) -> Result<Artifact> {
    let artifact = if archive.to_string_lossy().ends_with(".assets.json") {
        Artifact::open_assets(archive)
    } else {
        Artifact::open(archive)
    }?;
    match config.sbom_filename() {
        Some(filename) => artifact.with_sbom(filename),
        None => Ok(artifact),
    }
}

/// An `sbom` attestation needs an SBOM, so a missing one stops before anything changes.
pub(crate) fn require_sbom(kinds: &[Attestation], config: &crate::cli::Configuration) -> Result {
    if kinds.contains(&Attestation::Sbom) && config.sbom.is_none() {
        return Err(Error::invalid(
            "attestations asks for sbom, but rcr.toml has no sbom key",
        ));
    }
    Ok(())
}

/// Reads the results of the composite action's attestation steps before anything is published.
///
/// Returns `None` when `attestations` is empty. A release that publishes files must have an attestation of every
/// kind, so a skipped or failed attestation step publishes nothing.
fn attestation_input(
    values: &impl Fn(&str) -> Option<String>,
    source_only: bool,
) -> Result<Option<Value>> {
    let value = |key| values(key).filter(|value| !value.is_empty());
    let kinds = Attestation::parse_list(&value("RCR_ATTESTATIONS").unwrap_or_default())?;
    if kinds.is_empty() {
        return Ok(None);
    }
    let names: Vec<_> = kinds.iter().map(|kind| kind.as_str()).collect();
    if source_only {
        return Ok(Some(
            json!({"status":"skipped","kinds":names,"reason":"a source-only GitHub release publishes no files to attest"}),
        ));
    }
    let mut attestation = json!({"status":"attested","kinds":names});
    for kind in kinds {
        let (id, url) = match kind {
            Attestation::BuildProvenance => ("RCR_ATTESTATION_ID", "RCR_ATTESTATION_URL"),
            Attestation::Sbom => ("RCR_SBOM_ATTESTATION_ID", "RCR_SBOM_ATTESTATION_URL"),
        };
        let id = value(id).ok_or_else(|| {
            Error::invalid(format!(
                "attestations asks for {} but the attestation step produced no attestation; nothing was published",
                kind.as_str()
            ))
        })?;
        match kind {
            Attestation::BuildProvenance => {
                attestation["id"] = id.into();
                attestation["url"] = value(url).into();
            }
            Attestation::Sbom => attestation["sbom"] = json!({"id":id,"url":value(url)}),
        }
    }
    Ok(Some(attestation))
}

/// A published file or container image that an attestation covers.
#[derive(Debug, Eq, PartialEq)]
struct Subject {
    /// The file name, or the `registry/repository` of an image.
    name: String,
    /// The SHA-256 of the file, or of the image index that the registry reports as its digest.
    sha256: String,
}

impl Subject {
    fn json(&self) -> Value {
        json!({"name":self.name,"sha256":self.sha256})
    }

    fn image(name: String, index: &Document) -> Result<Self> {
        let sha256 = index
            .digest
            .strip_prefix("sha256:")
            .ok_or_else(|| Error::invalid(format!("the digest of {name} is not a SHA-256")))?
            .to_owned();
        Ok(Self { name, sha256 })
    }
}

/// The files that a release publishes.
fn file_subjects(files: &[(String, Vec<u8>)]) -> Vec<Subject> {
    files
        .iter()
        .map(|(name, bytes)| Subject {
            name: name.clone(),
            sha256: checksum(bytes),
        })
        .collect()
}

/// The files and container images that a prepared or completed release publishes.
fn attestation_subjects(
    config: &crate::cli::Configuration,
    release: &Value,
) -> Result<Vec<Subject>> {
    let Some(archive) = release["archive"].as_str() else {
        return Ok(Vec::new());
    };
    let version: semver::Version = release["version"]
        .as_str()
        .ok_or_else(|| Error::invalid("missing release output"))?
        .parse()?;
    let artifact = open_artifact(config, Path::new(archive))?;
    let mut subjects = file_subjects(&artifact.asset_bytes()?);
    for (container, index) in
        config.container_indexes(&version, &artifact, crate::container::host::Unmatched::Stop)?
    {
        subjects.push(Subject::image(container.name(), &index)?);
    }
    for companion in release["crates"].as_array().into_iter().flatten() {
        let path = companion
            .as_str()
            .ok_or_else(|| Error::invalid("invalid crate archive path"))?;
        subjects.extend(file_subjects(
            &Artifact::open(Path::new(path))?.asset_bytes()?,
        ));
    }
    Ok(subjects)
}

/// The `subject-checksums` file of `actions/attest`, in the format of `sha256sum`.
fn subject_checksums(subjects: &[Subject]) -> Result<String> {
    subjects
        .iter()
        .map(|Subject { name, sha256 }| {
            if name.contains(['\r', '\n']) {
                return Err(Error::invalid(format!(
                    "{name:?} cannot be attested, because its name holds a line break"
                )));
            }
            Ok(format!("{sha256}  {name}\n"))
        })
        .collect()
}

/// The workflows that may sign an attestation, as a pattern for `gh attestation verify --cert-identity-regex`.
///
/// The composite action signs as the workflow of `repository` that runs it, and the reusable workflow as itself. With
/// `--repo` alone, `gh` accepts only the first. `--repo` still requires that the release ran in `repository`. The end of
/// the pattern is a Git reference or commit, so that no other file whose name starts with `release.yml@` matches.
pub(crate) fn attestation_signer(repository: &str) -> String {
    format!(
        r"(?i)^https://github\.com/({}/|dblock/rust-crate-release/\.github/workflows/release\.yml@(refs/.*|[0-9a-f]+)$)",
        regex::escape(repository)
    )
}

/// A container image that a release published, and the registry that holds it.
pub(crate) struct PublishedImage {
    pub name: String,
    /// The version's own tag, which never moves to another image.
    pub tag: String,
    /// The index of the retained image files.
    pub index: Document,
    pub registry: Box<dyn Registry>,
}

/// Runs `gh attestation verify <file>` in production, with `--repo`, [`attestation_signer`] and the predicate type of an
/// SBOM. For an SBOM it returns the attestations as JSON.
pub(crate) type CheckAttestation<'a> = dyn Fn(&Path, Option<&str>) -> Result<Vec<u8>> + 'a;

/// Checks the attestations of each of `kinds` for every file and container image the release published.
///
/// An image is the one its registry holds at the version's tag, which must be the retained one. An index is a small
/// JSON file whose SHA-256 is the image's digest, so its attestation is found as for a file, without a registry login
/// for `gh`.
///
/// For an SBOM, one of the attestations that `check` returns must hold the release's SBOM.
pub(crate) fn verify_attestations(
    artifact: &Artifact,
    images: &[PublishedImage],
    kinds: &[Attestation],
    repository: &str,
    check: &CheckAttestation<'_>,
) -> Result<Value> {
    let directory = artifact
        .path()
        .parent()
        .ok_or_else(|| Error::invalid("invalid artifact path"))?;
    let kinds: BTreeSet<_> = kinds.iter().copied().collect();
    let check = |name: &str, file: &Path| -> Result {
        for kind in &kinds {
            let (label, sbom) = match kind {
                Attestation::BuildProvenance => ("build provenance", None),
                Attestation::Sbom => {
                    let sbom = artifact
                        .sbom()
                        .ok_or_else(|| Error::invalid("the release has no SBOM"))?;
                    ("SBOM", Some(sbom))
                }
            };
            let verified =
                check(file, sbom.map(|sbom| sbom.predicate_type())).map_err(|error| {
                    error.context(format!(
                        "{name} has no valid {label} attestation from {repository}"
                    ))
                })?;
            if let Some(sbom) = sbom
                && !sbom
                    .is_attested_by(&verified)
                    .map_err(|error| error.context(name))?
            {
                return Err(Error::invalid(format!(
                    "no SBOM signed for {name} matches {}, the SBOM of this release",
                    sbom.filename()
                )));
            }
        }
        Ok(())
    };
    let files = artifact.asset_bytes()?;
    for (name, _) in &files {
        check(name, &directory.join(name))?;
    }
    let mut subjects = file_subjects(&files);
    let temporary = tempfile::tempdir()?;
    for (position, image) in images.iter().enumerate() {
        let PublishedImage {
            name, tag, index, ..
        } = image;
        let published = image
            .registry
            .manifest_digest(tag)
            .map_err(|error| error.context(format!("reading {name}:{tag}")))?
            .ok_or_else(|| Error::invalid(format!("{name} has no tag {tag}")))?;
        if published != index.digest {
            return Err(Error::invalid(format!(
                "{name}:{tag} holds {published}, not the image {} of this release",
                index.digest
            )));
        }
        let file = temporary.path().join(format!("{position}.json"));
        fs::write(&file, &index.bytes)?;
        check(name, &file)?;
        subjects.push(Subject::image(name.clone(), index)?);
    }
    Ok(
        json!({"repository":repository,"kinds":kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),"subjects":subjects.iter().map(Subject::json).collect::<Value>()}),
    )
}

/// The GitHub repository of this run, or its simulation.
fn github(cli: &Cli) -> Result<crate::hosting::GitHubReleaseHost> {
    let repository = environment("GITHUB_REPOSITORY")?;
    match &cli.test_github_api {
        Some(endpoint) => crate::hosting::GitHubReleaseHost::for_test_server(repository, endpoint),
        None => crate::hosting::GitHubReleaseHost::new(repository),
    }
}

/// Checks what the release needs from GitHub and the registry before any edit, push, or publication.
fn preflight(cli: &Cli, root: &Path, config: &crate::cli::Configuration) -> Result<Value> {
    use crate::cli::Mode;
    use crate::package::{CargoPackage, PackageProject};
    let default = config.branch(root, &|key| std::env::var(key).ok())?;
    let branch = config.release_branch(root, &default)?;
    let publish_command = std::env::var("RCR_PUBLISH_COMMAND").is_ok_and(|value| !value.is_empty())
        || config.publish_command.is_some();
    let git = Git::new(root, &branch, &config.remote)?.with_channels(config.declared_channels()?);
    let mut checks = vec![Git::check_clean_checkout(root)?];
    if let Some(request) = version_request()?
        && let (_, Some(channel)) = config.resolve(Some(&request))?
    {
        checks.push(if config.channel_publishes_crates(&channel) {
            trusted_publishing(cli, publish_command)?
        } else {
            format!(
                "Skipped crates.io trusted publishing: the {} channel publishes only GitHub prereleases",
                channel.name()
            )
        });
        let selected = crate::cli::channel_command(root, config, &request, false);
        // As in the release, an existing build does not wait for the pull request of the last release.
        if config.branch_updates == BranchUpdates::PullRequest
            && !selected
                .as_ref()
                .is_ok_and(|selected| selected["existing"].as_bool() == Some(true))
        {
            pull_requests(github(cli)?, &branch).check_channel(&git)?;
        }
        return channel_preflight(cli, &git, &channel, &selected?, checks);
    }
    let explicit = std::env::var("RCR_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|version| {
            version.parse::<semver::Version>().map_err(|error| {
                Error::from(error)
                    .context("the version input must be a SemVer version such as 1.2.3")
            })
        })
        .transpose()?;
    if config.branch_updates == BranchUpdates::None && matches!(config.workflow, Mode::Numeric) {
        let version = explicit
            .as_ref()
            .ok_or_else(crate::engine::missing_version)?;
        checks.extend(dated_changelog(root, config, version)?);
    }
    checks.push(if config.github_only() {
        "Skipped crates.io trusted publishing: GitHub-only publication".to_owned()
    } else {
        trusted_publishing(cli, publish_command)?
    });
    if config.branch_updates == BranchUpdates::Push {
        checks.push(git.check_push()?);
    }
    let version = match explicit.clone() {
        Some(version) => Some(version),
        None if matches!(config.workflow, Mode::Numeric) => {
            let manifest = root.join(&config.manifest);
            let package = if config.github_only() {
                CargoPackage::for_github_release(root, manifest)?
            } else {
                CargoPackage::from_manifest(manifest)?
            };
            Some(package.metadata()?.version)
        }
        None => None,
    };
    let host = github(cli)?;
    // Prereleases never move floating tags.
    let floating: Vec<String> = version
        .as_ref()
        .filter(|version| version.pre.is_empty())
        .into_iter()
        .flat_map(|version| {
            config
                .floating_tags
                .iter()
                .flatten()
                .map(move |kind| kind.name(version))
        })
        .collect();
    let tag = version.as_ref().map(|version| format!("v{version}"));
    let pull_requests = match config.branch_updates {
        BranchUpdates::PullRequest => Some(pull_requests(github(cli)?, &branch)),
        BranchUpdates::Push | BranchUpdates::None => None,
    };
    let tag_only = TagOnlyRelease {
        version: version.as_ref(),
        explicit: explicit.as_ref(),
        pull_requests: pull_requests.as_ref(),
    };
    if let Some(pull_requests) = &pull_requests {
        checks.push(format!(
            "Skipped push access to {branch}: the release updates it through a pull request"
        ));
        checks.extend(tag_only_checks(&git, &host, &tag_only)?);
        checks.extend(pull_request_checks(
            &git,
            &host,
            pull_requests,
            version.as_ref(),
        )?);
    } else if config.branch_updates == BranchUpdates::None {
        checks.push(
            "Skipped branch checks: a release with branch-updates = \"none\" pushes only its tag"
                .into(),
        );
        checks.extend(tag_only_checks(&git, &host, &tag_only)?);
    } else {
        checks.extend(host.check_release_rules(&branch, tag.as_deref())?);
    }
    if !floating.is_empty() {
        checks.push(host.check_floating_tag_rules(&floating)?);
    }
    if tag.is_none() {
        checks.push("Skipped tag rules: a semantic release decides its version later".into());
    }
    for check in &checks {
        eprintln!("{check}");
    }
    Ok(json!({"operation":"actions-preflight","checks":checks}))
}

/// Checks that the changelog has the dated section that a release with `branch-updates = "none"` needs.
fn dated_changelog(
    root: &Path,
    config: &crate::cli::Configuration,
    version: &semver::Version,
) -> Result<Option<String>> {
    let path = root.join(&config.changelog);
    let provider = config.changelog_provider()?;
    let provider = provider.resolve_file(&path)?.unwrap_or(provider);
    if !provider.enabled() {
        return Ok(None);
    }
    let source = fs::read_to_string(&path).map_err(|error| {
        Error::from(error).context(format!("cannot read {}", config.changelog.display()))
    })?;
    crate::changelog::check_dated(provider.as_ref(), &source, &config.changelog, version)?;
    Ok(Some(format!(
        "Verified the dated section for {version} in {}",
        config.changelog.display()
    )))
}

fn pull_requests(
    host: crate::hosting::GitHubReleaseHost,
    branch: &str,
) -> crate::pull_request::ReleasePullRequests {
    crate::pull_request::ReleasePullRequests {
        provider: Arc::new(host),
        base: branch.into(),
    }
}

/// The releases that the preflight of a release that pushes only its tag looks for.
struct TagOnlyRelease<'a> {
    /// The given version, or the one of the manifest in the numeric workflow.
    version: Option<&'a semver::Version>,
    explicit: Option<&'a semver::Version>,
    pull_requests: Option<&'a crate::pull_request::ReleasePullRequests>,
}

/// Checks the source and the tag of a release that does not push to its branch.
fn tag_only_checks(
    git: &Git,
    host: &crate::hosting::GitHubReleaseHost,
    release: &TagOnlyRelease,
) -> Result<Vec<String>> {
    let state = git.inspect()?;
    if state.shallow {
        return Err(Error::invalid("release requires full Git history"));
    }
    // The branch has a release commit itself when its pull request was merged without a next version.
    let source = if git.contains(&state.head, &state.remote_head)? {
        state.head.clone()
    } else {
        git.branch_commit(&state.head)?
    };
    if !git.contains(&source, &state.remote_head)? {
        return Err(crate::engine::source_not_on_branch());
    }
    let mut checks = vec!["Verified the source commit is on the remote release branch".into()];
    // Nothing here changes the checkout, not even its tags.
    let released = match (release.pull_requests, release.version) {
        (Some(_), _) => crate::engine::released_through_pull_request(
            git,
            release.explicit,
            release.version,
            &state,
        )?
        .is_some(),
        (None, Some(version)) => git.find_release(version, &source)?.is_some(),
        (None, None) => false,
    };
    if let Some(pull_requests) = release.pull_requests
        && !released
    {
        pull_requests.check_merged(git)?;
        checks.push("Verified no pull request of an earlier release waits for its merge".into());
    }
    let Some(version) = release.version else {
        // The dry run pushes nothing, so any unused name checks access.
        git.check_tag_push("v0.0.0-preflight")?;
        checks.push("Verified push access to release tags".into());
        return Ok(checks);
    };
    let tag = format!("v{version}");
    match git.remote_tag(&tag)? {
        Some(_) if released => {
            checks.push(format!("Reusing the existing release {tag} of this commit"));
        }
        Some(_) => return Err(crate::git::taken_release_tag(&tag)),
        None if !released && git.local_tag(&tag)?.is_some() => {
            return Err(crate::git::local_release_tag(&tag));
        }
        None => {
            if !released {
                git.check_newer_than_releases(version, None)?;
                checks.push(format!(
                    "Verified {version} is higher than every release of the branch"
                ));
            }
            checks.push(git.check_tag_push(&tag)?);
            checks.push(host.check_tag_rules(&tag)?);
        }
    }
    Ok(checks)
}

/// Checks the branch and the permissions of the pull request that a release opens after publication.
fn pull_request_checks(
    git: &Git,
    host: &crate::hosting::GitHubReleaseHost,
    pull_requests: &crate::pull_request::ReleasePullRequests,
    version: Option<&semver::Version>,
) -> Result<Vec<String>> {
    use crate::hosting::TAG_ONLY_ADVICE;
    let head = match version {
        Some(version) => crate::pull_request::release_branch(version),
        // The version comes later, so this stands for the branch of any release.
        None => "release/v0.0.0-preflight".into(),
    };
    // The release looks for its pull request only after publication, so find out now whether it can.
    pull_requests.provider.find(&head, None)?;
    let mut checks = vec![
        git.check_pull_request_push(&head)?,
        host.check_pull_request_rules(&head)?,
    ];
    checks.push(match host.actions_create_pull_requests()? {
        Some(true) => "Verified GitHub Actions may create pull requests".into(),
        Some(false) => {
            return Err(Error::invalid(format!(
                "GitHub Actions may not create pull requests in this repository; allow it in the Actions settings of the repository. {TAG_ONLY_ADVICE}"
            )));
        }
        None => format!(
            "Warning: the token cannot read whether GitHub Actions may create pull requests; allow it in the Actions settings of the repository, or the pull request fails after publication. {TAG_ONLY_ADVICE}"
        ),
    });
    Ok(checks)
}

/// Checks that the job may publish to crates.io with trusted publishing, unless something else uploads.
fn trusted_publishing(cli: &Cli, publish_command: bool) -> Result<String> {
    Ok(if publish_command {
        "Skipped crates.io trusted publishing: publish-command owns authentication".to_owned()
    } else if cli.test_registry.is_some() {
        "Skipped crates.io trusted publishing: isolated test publication".to_owned()
    } else {
        match crate::registry::CratesIoPublisher::new()?.check_trusted_publishing() {
            Ok(check) => check,
            // A dry run in a fork or on a scratch branch may have no matching publisher yet.
            Err(error) if std::env::var("RCR_DRY_RUN").as_deref() == Ok("true") => {
                format!("Warning: {error}")
            }
            Err(error) => return Err(error),
        }
    })
}

/// A channel build pushes only a new tag, so after the crates.io check only the tag matters.
fn channel_preflight(
    cli: &Cli,
    git: &Git,
    channel: &crate::channel::PrereleaseChannel,
    selected: &Value,
    mut checks: Vec<String>,
) -> Result<Value> {
    let tag = selected["tag"]
        .as_str()
        .ok_or_else(|| Error::invalid("missing channel build tag"))?
        .to_owned();
    checks.push(format!(
        "Skipped branch checks: the {} channel build pushes only tag {tag}",
        channel.name()
    ));
    if selected["existing"].as_bool() == Some(true) {
        checks.push(format!("Reusing the existing build {tag} of this commit"));
    } else {
        checks.push(git.check_tag_push(&tag)?);
        let repository = environment("GITHUB_REPOSITORY")?;
        let host = match &cli.test_github_api {
            Some(endpoint) => {
                crate::hosting::GitHubReleaseHost::for_test_server(repository, endpoint)?
            }
            None => crate::hosting::GitHubReleaseHost::new(repository)?,
        };
        checks.push(host.check_tag_rules(&tag)?);
    }
    for check in &checks {
        eprintln!("{check}");
    }
    Ok(json!({"operation":"actions-preflight","checks":checks}))
}

fn notify(cli: &Cli) -> Result<Value> {
    use crate::execution::{
        CommandCallbacks, ExecutionContext, execution_provider, external_steps,
    };
    let root = dunce::canonicalize(&cli.root)?;
    let path = cli.config.clone().or_else(|| {
        std::env::var_os("RCR_CONFIG")
            .filter(|value| !value.is_empty())
            .map(Into::into)
    });
    let config = crate::cli::Configuration::load(&root, path.as_deref())?;
    let command = |key: &str, fallback| -> Result<Option<Vec<String>>> {
        std::env::var(key)
            .ok()
            .filter(|value| !value.is_empty())
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|_| Error::invalid("callback input must be JSON argv"))
            })
            .transpose()
            .map(|value| value.or(fallback))
    };
    let status_success = environment("RCR_STATUS")? == "success";
    let mut run = execution_provider(&config.default_branch).metadata();
    run.external_steps = external_steps(std::env::var("RCR_STEPS").ok().as_deref())?;
    let success = status_success
        && !run.external_steps.iter().any(|step| {
            matches!(
                step.conclusion,
                crate::execution::StepOutcome::Failure | crate::execution::StepOutcome::Cancelled
            )
        });
    let execution = ExecutionContext {
        run,
        ..ExecutionContext::default()
    };
    CommandCallbacks {
        root,
        success_command: command("RCR_SUCCESS_COMMAND", config.success_command)?,
        failure_command: command("RCR_FAILURE_COMMAND", config.failure_command)?,
    }
    .notify(success, &execution)?;
    Ok(json!({"operation":"actions-notify","success":success}))
}

/// Verifies an immutable upload from this run/attempt through GitHub's public REST API.
///
/// The ID selects real remote bytes; it is not a trusted completion receipt.
pub struct GitHubArtifacts {
    id: u64,
    http: ArtifactApi,
    source_only: bool,
    binary_assets: bool,
    crates: Vec<String>,
    sbom: Option<String>,
}

/// Authenticated artifact API requests and ZIP downloads that never forward the token to storage.
struct ArtifactApi {
    api: Url,
    client: Client,
    test_server: bool,
    wait: Arc<dyn Fn(Duration) + Send + Sync>,
}

#[derive(Deserialize)]
struct StoredArtifact {
    id: u64,
    name: String,
    size_in_bytes: u64,
    expired: bool,
    digest: Option<String>,
    workflow_run: StoredRun,
}

#[derive(Deserialize)]
struct StoredRun {
    id: u64,
}

impl StoredArtifact {
    fn validate(&self, id: u64, run: &str, attempt: &str) -> Result {
        if self.id != id
            || self.expired
            || self.size_in_bytes == 0
            || self.size_in_bytes > ZIP_LIMIT
            || self.workflow_run.id.to_string() != run
            || self.name != format!("rcr-release-{run}-{attempt}")
        {
            return Err(Error::invalid(
                "GitHub artifact does not match this run and attempt",
            ));
        }
        Ok(())
    }
}

impl GitHubArtifacts {
    /// Preserves the source bundle and explicit inputs without expecting a Cargo archive.
    pub fn source_only(mut self) -> Self {
        self.source_only = true;
        self.binary_assets = false;
        self
    }

    /// Preserves a binary asset inventory and every source-bound retained asset.
    pub fn binary_assets(mut self) -> Self {
        self.source_only = false;
        self.binary_assets = true;
        self
    }

    /// Also requires the retained archives of these other crates of the release.
    pub fn crates(mut self, names: Vec<String>) -> Self {
        self.crates = names;
        self
    }

    /// Also requires the retained SBOM of a crate release; an asset inventory already lists its own.
    pub fn sbom(mut self, filename: Option<String>) -> Self {
        self.sbom = filename;
        self
    }

    pub fn new(id: u64) -> Result<Self> {
        Self::at(id, Url::parse("https://api.github.com").unwrap(), false)
    }

    /// Explicit loopback simulator; never reads production credentials.
    pub fn for_test_server(id: u64, endpoint: &str) -> Result<Self> {
        Self::at(id, test_endpoint_url(endpoint)?, true)
    }

    fn at(id: u64, api: Url, test_server: bool) -> Result<Self> {
        if id == 0 {
            return Err(Error::invalid("GitHub artifact ID must be positive"));
        }
        Ok(Self {
            id,
            http: ArtifactApi::new(api, test_server)?,
            source_only: false,
            binary_assets: false,
            crates: Vec::new(),
            sbom: None,
        })
    }
}

/// Parses an explicit loopback artifact simulator origin.
fn test_endpoint_url(endpoint: &str) -> Result<Url> {
    let url = Url::parse(endpoint).map_err(|_| Error::invalid("invalid artifact test endpoint"))?;
    if !crate::http::is_loopback_origin(&url) {
        return Err(Error::invalid(
            "artifact test endpoint must be a bare loopback origin",
        ));
    }
    Ok(url)
}

impl ArtifactApi {
    fn new(api: Url, test_server: bool) -> Result<Self> {
        let mut builder = Client::builder()
            .user_agent("rust-crate-release")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(120));
        if test_server {
            builder = builder.no_proxy();
        }
        Ok(Self {
            api,
            test_server,
            wait: Arc::new(std::thread::sleep),
            client: builder
                .build()
                .map_err(|_| Error::invalid("artifact HTTP client failed"))?,
        })
    }

    fn url(&self, path: &str) -> Result<Url> {
        self.api
            .join(path)
            .map_err(|_| Error::invalid("invalid artifact API URL"))
    }

    fn request(&self, url: Url) -> Result<Response> {
        let value = if self.test_server {
            "rcr-loopback-test-token".into()
        } else {
            environment("GITHUB_TOKEN")?
        };
        let mut token = HeaderValue::from_str(&format!("Bearer {value}"))
            .map_err(|_| Error::invalid("invalid GitHub artifact token"))?;
        token.set_sensitive(true);
        self.client
            .get(url)
            .header(AUTHORIZATION, token)
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(|_| Error::invalid("GitHub artifact request failed"))
    }

    /// Requests this run's upload, waiting only while GitHub does not find it yet.
    fn request_upload(&self, url: Url) -> Result<Response> {
        for attempt in 1..NOT_FOUND_ATTEMPTS {
            let response = self.request(url.clone())?;
            if response.status() != StatusCode::NOT_FOUND {
                return Ok(response);
            }
            eprintln!(
                "GitHub does not find the artifact yet (attempt {attempt} of {NOT_FOUND_ATTEMPTS})."
            );
            (self.wait)(NOT_FOUND_DELAY);
        }
        self.request(url)
    }

    fn download(&self, url: Url, size: u64) -> Result<Vec<u8>> {
        let response = self.request(url.clone())?;
        self.receive(url, response, size)
    }

    /// Reads the ZIP of an API response, following its signed location without the token.
    fn receive(&self, url: Url, response: Response, size: u64) -> Result<Vec<u8>> {
        let response = if response.status() == StatusCode::FOUND {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| Error::invalid("artifact download has no signed location"))?;
            let location = url
                .join(location)
                .map_err(|_| Error::invalid("invalid artifact download location"))?;
            if !location.username().is_empty()
                || location.password().is_some()
                || location.fragment().is_some()
                || if self.test_server {
                    location.origin() != self.api.origin()
                } else {
                    location.scheme() != "https"
                }
            {
                return Err(Error::invalid("unsafe artifact download location"));
            }
            // Never forward the repository token to a signed storage URL.
            self.client
                .get(location)
                .send()
                .map_err(|_| Error::invalid("GitHub artifact download failed"))?
        } else {
            response
        };
        let bytes = read_response(response, size)?;
        if bytes.len() as u64 != size {
            return Err(Error::invalid(
                "GitHub artifact download size differs from metadata",
            ));
        }
        Ok(bytes)
    }
}

#[derive(Deserialize)]
struct ListedArtifacts {
    artifacts: Vec<StoredArtifact>,
}

/// Downloads artifacts that earlier jobs of the current workflow run uploaded.
pub struct RunArtifacts {
    http: ArtifactApi,
    repository: String,
    run: u64,
}

impl RunArtifacts {
    /// Selects the run from `GITHUB_REPOSITORY` and `GITHUB_RUN_ID`; `GITHUB_TOKEN` is read per request.
    ///
    /// `test_endpoint` selects an explicit loopback simulator that never receives real credentials.
    pub fn from_environment(test_endpoint: Option<&str>) -> Result<Self> {
        let run = environment("GITHUB_RUN_ID")?
            .parse()
            .map_err(|_| Error::invalid("GITHUB_RUN_ID must be a run number"))?;
        let repository = environment("GITHUB_REPOSITORY")?;
        match test_endpoint {
            Some(endpoint) => Self::at(test_endpoint_url(endpoint)?, true, repository, run),
            None => Self::at(
                Url::parse("https://api.github.com").unwrap(),
                false,
                repository,
                run,
            ),
        }
    }

    /// Explicit loopback simulator; never reads production credentials.
    pub fn for_test_server(endpoint: &str, repository: &str, run: u64) -> Result<Self> {
        Self::at(test_endpoint_url(endpoint)?, true, repository.into(), run)
    }

    fn at(api: Url, test_server: bool, repository: String, run: u64) -> Result<Self> {
        crate::hosting::validate_repository(&repository)?;
        if run == 0 {
            return Err(Error::invalid("GitHub run ID must be positive"));
        }
        Ok(Self {
            http: ArtifactApi::new(api, test_server)?,
            repository,
            run,
        })
    }

    fn select(&self, matches: &dyn Fn(&str) -> bool) -> Result<Vec<StoredArtifact>> {
        let mut selected = Vec::new();
        let mut names = BTreeSet::new();
        for page in 1..=100 {
            let mut url = self.http.url(&format!(
                "/repos/{}/actions/runs/{}/artifacts",
                self.repository, self.run
            ))?;
            url.query_pairs_mut()
                .append_pair("per_page", "100")
                .append_pair("page", &page.to_string());
            let listed: ListedArtifacts =
                serde_json::from_slice(&read_response(self.http.request(url)?, JSON_LIMIT)?)
                    .map_err(|_| Error::invalid("invalid GitHub artifact listing"))?;
            let complete = listed.artifacts.len() < 100;
            for artifact in listed.artifacts {
                if artifact.id == 0 || artifact.workflow_run.id != self.run {
                    return Err(Error::invalid("GitHub listed an artifact of another run"));
                }
                if !matches(&artifact.name) {
                    continue;
                }
                if artifact.expired {
                    return Err(Error::invalid(format!(
                        "artifact {} has expired",
                        artifact.name
                    )));
                }
                if artifact.size_in_bytes == 0 || artifact.size_in_bytes > ZIP_LIMIT {
                    return Err(Error::invalid(format!(
                        "artifact {} is empty or too large",
                        artifact.name
                    )));
                }
                if !names.insert(artifact.name.clone()) {
                    return Err(Error::invalid(format!(
                        "this run has more than one artifact named {}",
                        artifact.name
                    )));
                }
                selected.push(artifact);
            }
            if complete {
                return Ok(selected);
            }
        }
        Err(Error::invalid(
            "GitHub artifact listing exceeded the bounded page limit",
        ))
    }

    /// Every unexpired artifact of the run whose name `matches`, as verified ZIP bytes.
    pub fn download(
        &self,
        matches: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<crate::download::Fetched>> {
        self.select(matches)?
            .into_iter()
            .map(|artifact| {
                let url = self.http.url(&format!(
                    "/repos/{}/actions/artifacts/{}/zip",
                    self.repository, artifact.id
                ))?;
                let bytes = self.http.download(url, artifact.size_in_bytes)?;
                if let Some(digest) = &artifact.digest
                    && *digest != format!("sha256:{}", checksum(&bytes))
                {
                    return Err(Error::invalid(format!(
                        "artifact {} differs from its digest",
                        artifact.name
                    )));
                }
                Ok(crate::download::Fetched {
                    name: artifact.name,
                    bytes,
                })
            })
            .collect()
    }
}

fn read_response(response: Response, limit: u64) -> Result<Vec<u8>> {
    if response.status() != StatusCode::OK
        || response.content_length().is_some_and(|size| size > limit)
    {
        return Err(Error::invalid(
            "GitHub artifact response failed or exceeded its size limit",
        ));
    }
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::invalid("GitHub artifact response could not be read"))?;
    if bytes.len() as u64 > limit {
        return Err(Error::invalid(
            "GitHub artifact response exceeded its size limit",
        ));
    }
    Ok(bytes)
}

fn regular_bytes(path: &Path) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(Error::invalid("preservation requires regular files"));
    }
    Ok(fs::read(path)?)
}

fn verify_snapshot(bytes: &[u8], directory: &Path, stem: &str) -> Result {
    let required = [
        format!("{stem}.crate"),
        format!("{stem}.bundle"),
        "source-inputs.json".into(),
    ];
    verify_snapshot_files(bytes, directory, &required)
}

fn verify_snapshot_files(bytes: &[u8], directory: &Path, required: &[String]) -> Result {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| Error::invalid("invalid preserved artifact ZIP"))?;
    let mut seen = BTreeSet::new();
    for index in 0..zip.len() {
        let mut file = zip
            .by_index(index)
            .map_err(|_| Error::invalid("invalid artifact ZIP entry"))?;
        let name = file
            .name()
            .map_err(|_| Error::invalid("invalid artifact ZIP filename"))?
            .into_owned();
        if !seen.insert(name.clone())
            || !required.contains(&name)
                && !matches!(name.as_str(), "release.json" | "execution.json")
            || !file.is_file()
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != 0o100000)
        {
            return Err(Error::invalid(
                "unexpected or non-regular preserved artifact file",
            ));
        }
        if required.contains(&name) {
            let expected = regular_bytes(&directory.join(&name))?;
            if expected.is_empty() || file.size() != expected.len() as u64 {
                return Err(Error::invalid(
                    "preserved artifact file size differs from retained bytes",
                ));
            }
            let mut downloaded = Vec::new();
            file.take(expected.len() as u64 + 1)
                .read_to_end(&mut downloaded)?;
            if downloaded != expected {
                return Err(Error::invalid(
                    "preserved artifact file differs from retained bytes",
                ));
            }
        } else {
            if file.size() > JSON_LIMIT {
                return Err(Error::invalid(
                    "preserved diagnostic exceeds its size limit",
                ));
            }
            let mut diagnostic = Vec::new();
            (&mut file)
                .take(JSON_LIMIT + 1)
                .read_to_end(&mut diagnostic)?;
            if diagnostic.len() as u64 > JSON_LIMIT {
                return Err(Error::invalid(
                    "preserved diagnostic exceeds its size limit",
                ));
            }
        }
    }
    if required.iter().any(|name| !seen.contains(name)) {
        return Err(Error::invalid(
            "preserved artifact is missing required recovery files",
        ));
    }
    Ok(())
}

impl ArtifactPreserver for GitHubArtifacts {
    fn preserve(
        &self,
        release: &Release,
        directory: &Path,
        execution: &dyn ExecutionProvider,
    ) -> Result {
        let metadata = execution.metadata();
        if metadata.platform != "github" {
            return Err(Error::invalid("GitHub artifacts require GitHub execution"));
        }
        let repository = metadata
            .repository
            .ok_or_else(|| Error::invalid("missing artifact repository"))?;
        crate::hosting::validate_repository(&repository)?;
        let numeric = |value: Option<String>| -> Result<String> {
            value
                .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) && v != "0")
                .ok_or_else(|| Error::invalid("invalid artifact run identity"))
        };
        let run = numeric(metadata.run_id)?;
        let attempt = numeric(metadata.attempt)?;
        let archive = if self.source_only {
            None
        } else {
            let name = format!(
                "{}-{}.{}",
                release.name(),
                release.version(),
                if self.binary_assets {
                    "assets.json"
                } else {
                    "crate"
                }
            );
            regular_bytes(&directory.join(&name))?;
            let archive = if self.binary_assets {
                Artifact::open_assets(&directory.join(name))?
            } else {
                Artifact::open(&directory.join(name))?
            };
            if archive.name() != release.name() || archive.version() != release.version() {
                return Err(Error::invalid(
                    "preserved archive differs from release identity",
                ));
            }
            Some(archive)
        };
        let url = self.http.url(&format!(
            "/repos/{repository}/actions/artifacts/{}",
            self.id
        ))?;
        let stored: StoredArtifact =
            serde_json::from_slice(&read_response(self.http.request_upload(url)?, JSON_LIMIT)?)
                .map_err(|_| Error::invalid("invalid GitHub artifact metadata"))?;
        stored.validate(self.id, &run, &attempt)?;
        let download_url = self.http.url(&format!(
            "/repos/{repository}/actions/artifacts/{}/zip",
            self.id
        ))?;
        let response = self.http.request_upload(download_url.clone())?;
        let bytes = self
            .http
            .receive(download_url, response, stored.size_in_bytes)?;
        if let Some(digest) = stored.digest
            && digest != format!("sha256:{}", checksum(&bytes))
        {
            return Err(Error::invalid(
                "GitHub artifact ZIP digest differs from metadata",
            ));
        }
        let stem = format!("{}-{}", release.name(), release.version());
        if self.source_only {
            verify_snapshot_files(
                &bytes,
                directory,
                &[format!("{stem}.bundle"), "source-inputs.json".into()],
            )?;
        } else if self.binary_assets {
            let mut required = vec![format!("{stem}.bundle"), "source-inputs.json".into()];
            required.extend(
                archive
                    .as_ref()
                    .unwrap()
                    .asset_bytes()?
                    .into_iter()
                    .map(|(name, _)| name),
            );
            verify_snapshot_files(&bytes, directory, &required)?;
        } else if self.crates.is_empty() && self.sbom.is_none() {
            verify_snapshot(&bytes, directory, &stem)?;
        } else {
            let mut required = vec![
                format!("{stem}.crate"),
                format!("{stem}.bundle"),
                "source-inputs.json".into(),
            ];
            required.extend(
                self.crates
                    .iter()
                    .map(|name| format!("{name}-{}.crate", release.version())),
            );
            required.extend(self.sbom.clone());
            verify_snapshot_files(&bytes, directory, &required)?;
            for name in &self.crates {
                Artifact::open(&directory.join(format!("{name}-{}.crate", release.version())))?
                    .verify()?;
            }
        }
        if let Some(archive) = archive {
            archive.verify()?;
        }
        eprintln!("Verified durable GitHub recovery artifact before publication.");
        Ok(())
    }
}

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
