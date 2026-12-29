//! Data-only configuration and the built-in release commands.

use crate::changelog::{
    AutomaticChangelog, Changelog, ChangelogTemplate, GeneratedChangelog, IntrideaChangelog,
    KeepAChangelog, NoChangelog,
};
use crate::channel::{CommitNotes, PrereleaseChannel};
use crate::container::host::Unmatched;
use crate::download::{Download, DownloadEntry, Fetch, GitHubFetch, Source, Web};
use crate::engine::{
    Analyzed, Captured, CapturedInputs, CommandValidator, Edited, Hosted, NextEdited, NextVersion,
    RegistryVerifier, ReleaseRequest, ReleaseWorkflow, SystemClock,
};
use crate::execution::{ExecutionContext, execution_provider};
use crate::git::{BranchUpdates, Git, GitHistory, ReleaseRepository, TagUpdates};
use crate::globs;
use crate::hooks::LifecycleHook;
use crate::hosting::{GitHubReleaseHost, GitHubReleaseNotes};
use crate::package::{Artifact, BinaryPackage, CargoPackage, PackageProject, SbomSource};
use crate::registry::{CratesIoPublisher, PackagePublisher};
use crate::store::DirectoryReleaseStore;
use crate::testing::SimulatedRegistry;
use crate::{Error, Result};
use clap::{Args, Parser, Subcommand};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Parser)]
#[command(
    name = "rcr",
    version,
    about = "Release Cargo source, exact crate archives, or binary assets"
)]
pub struct Cli {
    #[arg(long, global = true, default_value = ".")]
    pub root: PathBuf,
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    #[arg(long, global = true)]
    pub artifact_directory: Option<PathBuf>,
    /// Immutable GitHub upload to verify independently before publication.
    #[arg(long, global = true, hide = true)]
    pub github_artifact_id: Option<u64>,
    /// Explicit loopback artifact API for isolated durable preservation tests.
    #[arg(long, global = true, hide = true)]
    pub test_artifact_api: Option<String>,
    /// Explicit isolated publication adapter; never auto-selected.
    #[arg(long, global = true, hide = true)]
    pub test_registry: Option<PathBuf>,
    /// Explicit loopback container registry for every repository; never reads real credentials.
    #[arg(long, global = true, hide = true)]
    pub test_container_registry: Option<String>,
    /// Explicit isolated hosting adapter; never contacts GitHub.
    #[arg(long, global = true, hide = true)]
    pub test_host: Option<PathBuf>,
    /// Explicit loopback GitHub PR API; never reads real credentials.
    #[arg(long, global = true, hide = true)]
    pub test_github_api: Option<String>,
    /// Explicit loopback crates.io API for isolated trusted publisher tests; the token still comes from the usual places.
    #[arg(long, global = true, hide = true)]
    pub test_crates_api: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// GitHub Actions preparation and publication using the same Rust engine.
    Actions {
        #[command(subcommand)]
        command: crate::actions::ActionCommand,
    },
    /// Validate, commit, package, tag, and retain; do not publish or push.
    Prepare(ReleaseArgs),
    /// Reconcile and complete the release, then verify the released archive.
    Release(ReleaseArgs),
    /// Read-only verification of an explicit released identity and archive.
    Verify {
        #[arg(long)]
        name: String,
        #[arg(long)]
        release_version: Version,
        #[arg(long)]
        archive: PathBuf,
        /// Also check these attestations of each released file with `gh`: `build-provenance`, `sbom` or both.
        #[arg(long, value_delimiter = ',')]
        attestations: Vec<crate::actions::Attestation>,
    },
    /// Print the version of the next build on a channel declared in rcr.toml, such as 0.2.0-next.14.
    ///
    /// Pass the channel name, or a build version to check that this commit can still have it.
    Channel { version: VersionRequest },
    /// Write the next channel build version into the manifest, Cargo.lock, and version references,
    /// so a job can build release files for it. With branch-updates = "none", also accept the version to release.
    SetVersion { version: VersionRequest },
    /// Reserve a new crate name with an empty, yanked 0.0.0 placeholder.
    Reserve(ReserveArgs),
    /// Trust the repository's release workflow and environment to publish the crate with no token, then print the crate's trusted publishers.
    Trust {
        #[command(subcommand)]
        action: Option<TrustAction>,
        #[command(flatten)]
        args: TrustArgs,
    },
    /// Reserve a new crate name, then trust the release workflow, checking both before publishing.
    Bootstrap(BootstrapArgs),
}

/// What `rcr trust` does when it does not do both.
#[derive(Clone, Debug, Subcommand)]
pub enum TrustAction {
    /// Print the crate's trusted publishers.
    List(TrustArgs),
    /// Trust the repository's release workflow and environment, unless the crate already does.
    Add(TrustArgs),
}

#[derive(Clone, Debug, Args)]
pub struct ReserveArgs {
    /// The crate, by default the package of the manifest. It must not exist on crates.io.
    #[arg(long)]
    pub name: Option<String>,
    /// The SPDX license of the placeholder, by default that of the manifest.
    #[arg(long)]
    pub license: Option<String>,
    /// A file holding a crates.io token with the publish-new and yank scopes. By default rcr reads
    /// CRATES_IO_TOKEN, then ~/.config/crates-io/token, and otherwise Cargo uses its own login.
    #[arg(long)]
    pub token_file: Option<PathBuf>,
    /// Print the placeholder and the Cargo commands without contacting crates.io.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Clone, Debug, Args)]
pub struct TrustArgs {
    /// The crate, by default the package of the manifest. It must already exist on crates.io.
    #[arg(long)]
    pub name: Option<String>,
    /// The GitHub repository as owner/name, by default the one that rcr releases to.
    #[arg(long)]
    pub repo: Option<String>,
    /// The workflow file that publishes, in the repository's `.github/workflows` directory.
    #[arg(long, default_value = "release.yml")]
    pub file: String,
    /// The environment that the publishing job runs in.
    #[arg(long, default_value = "release")]
    pub env: String,
    /// A file holding a crates.io token with the trusted-publishing scope. By default
    /// rcr reads CRATES_IO_TOKEN, then ~/.config/crates-io/token.
    #[arg(long)]
    pub token_file: Option<PathBuf>,
    /// Print what would be trusted without contacting crates.io.
    #[arg(long)]
    pub dry_run: bool,
}

impl TrustArgs {
    fn is_default(&self) -> bool {
        self.name.is_none()
            && self.repo.is_none()
            && self.file == "release.yml"
            && self.env == "release"
            && self.token_file.is_none()
            && !self.dry_run
    }
}

#[derive(Clone, Debug, Args)]
pub struct BootstrapArgs {
    /// The crate, by default the package of the manifest. It must not exist on crates.io.
    #[arg(long)]
    pub name: Option<String>,
    /// The SPDX license of the placeholder, by default that of the manifest.
    #[arg(long)]
    pub license: Option<String>,
    /// The GitHub repository as owner/name, by default the one that rcr releases to.
    #[arg(long)]
    pub repo: Option<String>,
    /// The workflow file that publishes, in the repository's `.github/workflows` directory.
    #[arg(long, default_value = "release.yml")]
    pub file: String,
    /// The environment that the publishing job runs in.
    #[arg(long, default_value = "release")]
    pub env: String,
    /// A file holding a crates.io token with the publish-new, yank and trusted-publishing scopes. By
    /// default rcr reads CRATES_IO_TOKEN, then ~/.config/crates-io/token.
    #[arg(long)]
    pub token_file: Option<PathBuf>,
    /// Print the placeholder, the Cargo commands and what would be trusted without contacting crates.io.
    #[arg(long)]
    pub dry_run: bool,
}

/// What `--release-version` and the Actions `version` input select: an exact version, or a declared channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VersionRequest {
    /// An exact version, such as `1.2.0`, the prerelease `1.2.0-rc.1`, or the channel build `1.2.0-next.4`.
    Version(Version),
    /// The next build on a channel declared in rcr.toml, such as `next`.
    Channel(String),
}

impl std::str::FromStr for VersionRequest {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        if let Ok(version) = Version::parse(value) {
            return Ok(Self::Version(version));
        }
        if matches!(value, "major" | "minor" | "patch") {
            return Err(Error::invalid(format!(
                "the version input cannot be the increment {value:?}; give the exact version to release, such as 1.2.3"
            )));
        }
        if PrereleaseChannel::new(value).is_ok() {
            return Ok(Self::Channel(value.into()));
        }
        Err(Error::invalid(format!(
            "the version input must be a SemVer version such as 1.2.3, or the name of a channel declared in rcr.toml, such as next, not {value:?}"
        )))
    }
}

impl std::fmt::Display for VersionRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Version(version) => version.fmt(formatter),
            Self::Channel(name) => formatter.write_str(name),
        }
    }
}

/// One `[channels.<name>]` table of rcr.toml.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Channel {
    /// Where builds go; GitHub prereleases by default.
    pub destinations: Vec<Destination>,
    /// How many of the newest builds keep their GitHub prerelease and tag; all of them when absent.
    pub keep: Option<u64>,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            destinations: vec![Destination::Github],
            keep: None,
        }
    }
}

#[derive(Clone, Debug, Default, Args)]
pub struct ReleaseArgs {
    /// An exact version, or the name of a channel declared in rcr.toml.
    #[arg(long)]
    pub release_version: Option<VersionRequest>,
    #[arg(long, value_parser = parse_archive)]
    pub archive: Option<PathBuf>,
    /// Explicit immutable source inputs, not a workflow checkpoint.
    #[arg(long)]
    pub inputs: Option<PathBuf>,
    /// Save immutable source inputs before preparation edits.
    #[arg(long)]
    pub save_inputs: Option<PathBuf>,
}

fn parse_archive(value: &str) -> std::result::Result<PathBuf, std::convert::Infallible> {
    Ok(PathBuf::from(value))
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Numeric,
    Semantic,
}

/// A destination of a release, listed in `destinations`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Destination {
    /// The crate archive on crates.io, or the registry `publish-command` uploads to.
    CratesIo,
    /// A GitHub Release of the tag.
    Github,
    /// The container images among the release's files, in each `[[containers]]` repository.
    Container,
}

/// One repository of one registry that a release publishes container images to.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ContainerTarget {
    /// The registry host, such as `ghcr.io`.
    pub registry: String,
    /// The repository in that registry, such as `owner/image`.
    pub repository: String,
    /// Glob patterns for the names of the retained assets that are images, one per platform.
    pub images: Vec<String>,
    /// How the registry login finds its credentials.
    #[serde(default)]
    pub auth: ContainerAuth,
    /// The environment variable that holds the user name, with `auth = "variables"`.
    pub username_variable: Option<String>,
    /// The environment variable that holds the password or token, with `auth = "variables"`.
    pub token_variable: Option<String>,
}

/// How a `[[containers]]` repository logs in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContainerAuth {
    /// The Actions run's `GITHUB_ACTOR` and `GITHUB_TOKEN`, only for `ghcr.io`.
    #[default]
    GithubToken,
    /// The variables that `username-variable` and `token-variable` name.
    Variables,
}

impl ContainerTarget {
    /// The `registry/repository` name that messages use.
    #[must_use]
    pub fn name(&self) -> String {
        format!("{}/{}", self.registry, self.repository)
    }

    fn validate(&self) -> Result {
        let name = self.name();
        crate::container::registry::validate_host(&self.registry)?;
        crate::container::registry::validate_repository(&self.repository)?;
        if self.images.is_empty() || self.images.iter().any(String::is_empty) {
            return Err(Error::invalid(format!(
                "container {name} needs images patterns that name its image files"
            )));
        }
        for pattern in &self.images {
            globs::Entry::new(pattern).map_err(|error| {
                error.context(format!(
                    "container {name} image pattern {pattern} is invalid"
                ))
            })?;
        }
        // Any other registry would receive the GitHub token as its password.
        if self.auth == ContainerAuth::GithubToken && !self.is_github_registry() {
            return Err(Error::invalid(format!(
                "container {name} can't send the GitHub token to {}, which isn't ghcr.io; set auth = \"variables\" with username-variable and token-variable.",
                self.registry
            )));
        }
        let variables = (&self.username_variable, &self.token_variable);
        match (self.auth, variables) {
            (ContainerAuth::GithubToken, (None, None))
            | (ContainerAuth::Variables, (Some(_), Some(_))) => Ok(()),
            (ContainerAuth::GithubToken, _) => Err(Error::invalid(format!(
                "container {name} takes username-variable and token-variable only with auth = \"variables\""
            ))),
            (ContainerAuth::Variables, _) => Err(Error::invalid(format!(
                "container {name} with auth = \"variables\" needs username-variable and token-variable"
            ))),
        }
    }

    /// Whether the registry is GitHub's, with no port or other suffix.
    fn is_github_registry(&self) -> bool {
        self.registry.eq_ignore_ascii_case("ghcr.io")
    }

    /// The credentials from the environment, or none when the variables aren't set, or when
    /// `auth = "github-token"` names a registry other than `ghcr.io`.
    #[must_use]
    pub fn credentials(&self) -> Option<crate::container::registry::Credentials> {
        self.credentials_from(|name| std::env::var(name).ok())
    }

    fn credentials_from(
        &self,
        value: impl Fn(&str) -> Option<String>,
    ) -> Option<crate::container::registry::Credentials> {
        let read = |name: &str| value(name).filter(|value| !value.is_empty());
        let (user, token) = match (self.auth, &self.username_variable, &self.token_variable) {
            (ContainerAuth::Variables, Some(user), Some(token)) => (read(user), read(token)),
            (ContainerAuth::GithubToken, ..) if self.is_github_registry() => (
                read("GITHUB_ACTOR"),
                read("GH_TOKEN").or_else(|| read("GITHUB_TOKEN")),
            ),
            _ => return None,
        };
        Some(crate::container::registry::Credentials::new(user?, token?))
    }

    /// The variables of the login that aren't set, so a release can stop before it publishes.
    fn missing_variables(&self, value: impl Fn(&str) -> Option<String>) -> Vec<&str> {
        let unset = |name: &str| value(name).is_none_or(|value| value.is_empty());
        match (self.auth, &self.username_variable, &self.token_variable) {
            (ContainerAuth::Variables, Some(user), Some(token)) => [user.as_str(), token]
                .into_iter()
                .filter(|name| unset(name))
                .collect(),
            _ => {
                let mut missing = Vec::new();
                if unset("GITHUB_ACTOR") {
                    missing.push("GITHUB_ACTOR");
                }
                if unset("GH_TOKEN") && unset("GITHUB_TOKEN") {
                    missing.push("GITHUB_TOKEN");
                }
                missing
            }
        }
    }
}

impl Destination {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CratesIo => "crates-io",
            Self::Github => "github",
            Self::Container => "container",
        }
    }
}

/// Spells a destination list the way `rcr.toml` does, such as `["crates-io", "github"]`.
pub fn destination_list(destinations: &[Destination]) -> String {
    let names: Vec<_> = destinations
        .iter()
        .map(|destination| format!("{:?}", destination.as_str()))
        .collect();
    format!("[{}]", names.join(", "))
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangelogFormat {
    Automatic,
    Disabled,
    KeepAChangelog,
    Intridea,
    Generated,
    GithubReleaseNotes,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Configuration {
    /// Where a release goes: `crates-io`, `github`, or both, the default.
    pub destinations: Vec<Destination>,
    pub package_command: Option<Vec<String>>,
    pub artifact_check_command: Option<Vec<String>>,
    pub assets: Vec<String>,
    /// The SBOM that the release publishes: a file that the project builds, or one that rcr generates.
    pub sbom: Option<SbomSource>,
    /// The repositories that container images are published to, with `destinations = [..., "container"]`.
    pub containers: Vec<ContainerTarget>,
    /// Crate archive files that a build generates or downloads instead of taking them from Git.
    pub generated_files: Vec<String>,
    /// Other workspace members released with the manifest package, under its version and tag.
    pub crates: Vec<String>,
    /// Files whose captured version follows the package: the release version, then the next development version.
    pub version_references: Vec<Reference>,
    /// Files whose captured version points at the latest release, updated only to the release version.
    pub release_references: Vec<Reference>,
    /// Files that binary packaging downloads before `package_command`.
    pub download: Vec<DownloadEntry>,
    pub prepare_command: Option<Vec<String>>,
    pub publish_command: Option<Vec<String>>,
    pub bump_command: Option<Vec<String>>,
    pub success_command: Option<Vec<String>>,
    pub failure_command: Option<Vec<String>>,
    pub runner: Option<Vec<String>>,
    pub workflow: Mode,
    pub manifest: PathBuf,
    /// Empty selects Actions repository metadata or the remote's advertised HEAD.
    pub default_branch: String,
    /// Exact names of the branches a release may run from; empty selects only the default branch.
    pub branches: Vec<String>,
    pub remote: String,
    pub timezone: String,
    pub changelog: PathBuf,
    pub changelog_format: Option<ChangelogFormat>,
    pub placeholder: Option<String>,
    pub sections: Vec<String>,
    pub next_version: Option<String>,
    /// Whether a release pushes its commits to the branch, or only its tag.
    pub branch_updates: BranchUpdates,
    /// Whether the tag has a commit with the changes of the release, or is on the source commit.
    pub tag_updates: TagUpdates,
    pub validation: Vec<Vec<String>>,
    pub github_repository: Option<String>,
    pub artifact_directory: Option<PathBuf>,
    pub verification_attempts: usize,
    pub verification_delay_seconds: u64,
    /// Tags moved to each stable release, such as `["major", "minor"]` for `v1` and `v1.2`.
    pub floating_tags: Option<Vec<crate::git::FloatingTag>>,
    /// Prerelease channels that `version = "<name>"` builds on, such as `[channels.next]`.
    pub channels: std::collections::BTreeMap<String, Channel>,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            destinations: vec![Destination::CratesIo, Destination::Github],
            package_command: None,
            artifact_check_command: None,
            assets: Vec::new(),
            sbom: None,
            containers: Vec::new(),
            generated_files: Vec::new(),
            crates: Vec::new(),
            version_references: Vec::new(),
            release_references: Vec::new(),
            download: Vec::new(),
            prepare_command: None,
            publish_command: None,
            bump_command: None,
            success_command: None,
            failure_command: None,
            runner: None,
            workflow: Mode::Numeric,
            manifest: "Cargo.toml".into(),
            default_branch: String::new(),
            branches: Vec::new(),
            remote: "origin".into(),
            timezone: "UTC".into(),
            changelog: "CHANGELOG.md".into(),
            changelog_format: None,
            placeholder: None,
            sections: Vec::new(),
            next_version: None,
            branch_updates: BranchUpdates::Push,
            tag_updates: TagUpdates::Commit,
            floating_tags: None,
            validation: CommandValidator::default().commands,
            github_repository: None,
            artifact_directory: None,
            verification_attempts: 6,
            verification_delay_seconds: 5,
            channels: std::collections::BTreeMap::new(),
        }
    }
}

impl Configuration {
    pub(crate) fn branch(
        &self,
        root: &Path,
        values: &impl Fn(&str) -> Option<String>,
    ) -> Result<String> {
        if !self.default_branch.is_empty() {
            return Ok(self.default_branch.clone());
        }
        if values("GITHUB_ACTIONS").as_deref() == Some("true") {
            if let Some(branch) = values("RCR_DEFAULT_BRANCH").filter(|value| !value.is_empty()) {
                return Ok(branch);
            }
            if let Some(path) = values("GITHUB_EVENT_PATH").filter(|value| !value.is_empty()) {
                let event: Value = serde_json::from_slice(&fs::read(path)?)?;
                if let Some(branch) = event["repository"]["default_branch"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                {
                    return Ok(branch.into());
                }
            }
        }
        Git::default_branch(root, &self.remote)
    }

    /// The branch whose releases number a channel build. With `branch-updates = "none"` and listed `branches`,
    /// it is the branch that CI tested, the checked-out branch, or the branch that the run was started from.
    fn channel_branch(
        &self,
        root: &Path,
        values: &impl Fn(&str) -> Option<String>,
    ) -> Result<String> {
        if self.branches.is_empty() || self.branch_updates == BranchUpdates::Push {
            return self.branch(root, values);
        }
        let value = |key: &str| values(key).filter(|value| !value.is_empty());
        let mut candidates = Vec::new();
        if value("GITHUB_EVENT_NAME").as_deref() == Some("workflow_run") {
            if let Some(path) = value("GITHUB_EVENT_PATH") {
                let event: Value = serde_json::from_slice(&fs::read(path)?)?;
                candidates.extend(
                    event["workflow_run"]["head_branch"]
                        .as_str()
                        .map(str::to_owned),
                );
            }
        } else {
            // A detached checkout has no branch.
            let head =
                crate::command::run(root, "git", &["symbolic-ref", "--quiet", "--short", "HEAD"]);
            candidates.extend(head.and_then(crate::command::text).ok());
            candidates.extend(
                value("GITHUB_REF")
                    .and_then(|name| name.strip_prefix("refs/heads/").map(str::to_owned)),
            );
        }
        candidates
            .into_iter()
            .find(|branch| self.branches.contains(branch))
            .ok_or_else(|| {
                Error::invalid(
                    "a channel build requires a branch listed in branches; check it out first",
                )
            })
    }

    /// Selects the checked-out branch when it is listed; without a list, only the default branch.
    pub(crate) fn release_branch(&self, root: &Path, default: &str) -> Result<String> {
        if self.branches.is_empty() {
            return Ok(default.into());
        }
        let current = crate::command::text(crate::command::run(
            root,
            "git",
            &["symbolic-ref", "--short", "HEAD"],
        )?)?;
        if !self.branches.contains(&current) {
            return Err(Error::invalid(
                "release requires a branch listed in branches",
            ));
        }
        Ok(current)
    }

    /// Whether the release goes to GitHub only, with no crate archive on crates.io.
    pub fn github_only(&self) -> bool {
        !self.destinations.contains(&Destination::CratesIo)
    }

    /// The image index that a release of `version` publishes to each `[[containers]]` repository,
    /// read from the retained assets of `artifact`. A version with a suffix publishes no image.
    pub(crate) fn container_indexes(
        &self,
        version: &Version,
        artifact: &Artifact,
        unmatched: Unmatched,
    ) -> Result<Vec<(&ContainerTarget, crate::container::archive::Document)>> {
        if self.containers.is_empty() || !crate::container::tags::is_stable(version) {
            return Ok(Vec::new());
        }
        // The artifact can lack the SBOM that the configuration names.
        let assets = artifact.image_candidates(self.sbom_filename())?;
        self.containers
            .iter()
            .map(|container| {
                let index = crate::container::host::index(
                    &container.name(),
                    &container.images,
                    &assets,
                    unmatched,
                )?;
                Ok((container, index))
            })
            .collect()
    }

    fn validate_containers(&self) -> Result {
        let publishes = self.destinations.contains(&Destination::Container);
        if publishes != !self.containers.is_empty() {
            return Err(Error::invalid(
                "destinations lists \"container\" exactly when rcr.toml has [[containers]] tables",
            ));
        }
        if !publishes {
            return Ok(());
        }
        if !self.github_release() || self.assets.is_empty() {
            return Err(Error::invalid(
                "publishing container images needs destinations to list \"github\" and assets to select the image files",
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for container in &self.containers {
            container.validate()?;
            if !seen.insert((
                container.registry.to_ascii_lowercase(),
                container.repository.clone(),
            )) {
                return Err(Error::invalid(format!(
                    "container {} is listed twice",
                    container.name()
                )));
            }
        }
        Ok(())
    }

    fn validate_sbom(&self) -> Result {
        let Some(sbom) = &self.sbom else {
            return Ok(());
        };
        if !self.github_release() || self.github_only() && self.assets.is_empty() {
            return Err(Error::invalid(
                "sbom needs destinations to list \"github\", and either \"crates-io\" or assets, because it describes published files",
            ));
        }
        match sbom {
            SbomSource::Path(path) => crate::package::sbom::validate_path(path),
            SbomSource::Generate(generated) => generated.validate(),
        }
    }

    /// Adds the configured SBOM, retained next to `artifact`.
    fn attach_sbom(&self, artifact: Artifact) -> Result<Artifact> {
        match self.sbom_filename() {
            Some(filename) => artifact.with_sbom(filename),
            None => Ok(artifact),
        }
    }

    /// The name of the SBOM as a release asset.
    pub(crate) fn sbom_filename(&self) -> Option<&str> {
        self.sbom.as_ref()?.filename().ok()
    }

    /// Whether the release creates a GitHub Release.
    pub fn github_release(&self) -> bool {
        self.destinations.contains(&Destination::Github)
    }

    fn hosting_repository(
        &self,
        root: &Path,
        values: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<String>> {
        if !self.github_release() {
            return Ok(None);
        }
        self.github_repository_of(root, values)
    }

    /// The GitHub repository from configuration, Actions, or the remote, even without `github` in `destinations`.
    fn github_repository_of(
        &self,
        root: &Path,
        values: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<String>> {
        if let Some(repository) = &self.github_repository {
            return Ok(Some(repository.clone()));
        }
        if values("GITHUB_ACTIONS").as_deref() == Some("true")
            && values("GITHUB_SERVER_URL").is_none_or(|value| value == "https://github.com")
            && let Some(repository) = values("GITHUB_REPOSITORY").filter(|value| !value.is_empty())
        {
            crate::hosting::validate_repository(&repository)?;
            return Ok(Some(repository));
        }
        let remote = crate::command::text(crate::command::run(
            root,
            "git",
            &["remote", "get-url", &self.remote],
        )?)?;
        repository_from_remote(&remote)
    }

    pub fn load(root: &Path, explicit: Option<&Path>) -> Result<Self> {
        let path = root.join(explicit.unwrap_or_else(|| Path::new("rcr.toml")));
        let config: Self = match fs::read_to_string(path) {
            Ok(source) => {
                let invalid = |error: toml::de::Error| {
                    Error::invalid(format!("invalid rcr configuration: {}", error.message()))
                };
                toml::from_str(&source).map_err(invalid)?
            }
            Err(error) if explicit.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
                Self::default()
            }
            Err(error) => return Err(error.into()),
        };
        let mut destinations = config.destinations.clone();
        destinations.sort();
        destinations.dedup();
        if destinations.is_empty() || destinations.len() != config.destinations.len() {
            return Err(Error::invalid(format!(
                "destinations lists each destination once, such as [\"crates-io\", \"github\"], not {}",
                destination_list(&config.destinations)
            )));
        }
        config.validate_containers()?;
        config.validate_sbom()?;
        if let Some(tags) = &config.floating_tags
            && (tags.is_empty()
                || tags
                    .iter()
                    .enumerate()
                    .any(|(index, tag)| tags[..index].contains(tag)))
        {
            return Err(Error::invalid(
                "floating-tags must list \"major\", \"minor\" or both, each once",
            ));
        }
        if config.github_only() && config.publish_command.is_some() {
            return Err(Error::invalid(
                "destinations = [\"github\"] publishes no crate archive, so it forbids publish-command",
            ));
        }
        if config.github_only() && !config.generated_files.is_empty() {
            return Err(Error::invalid(
                "generated-files applies to crate archives, which GitHub-only publication does not build",
            ));
        }
        for reference in config
            .version_references
            .iter()
            .chain(&config.release_references)
        {
            reference.validate(root)?;
        }
        if config.validation.is_empty()
            || config
                .validation
                .iter()
                .any(|args| args.first().is_none_or(String::is_empty))
        {
            return Err(Error::invalid(
                "configuration requires nonempty validation argv",
            ));
        }
        if config
            .runner
            .as_ref()
            .is_some_and(|argv| argv.first().is_none_or(String::is_empty))
        {
            return Err(Error::invalid("runner requires nonempty program argv"));
        }
        for argv in [
            &config.success_command,
            &config.failure_command,
            &config.prepare_command,
            &config.publish_command,
            &config.bump_command,
        ]
        .into_iter()
        .flatten()
        {
            if argv.first().is_none_or(String::is_empty) {
                return Err(Error::invalid("callbacks require nonempty program argv"));
            }
        }
        match (config.workflow, config.changelog_format) {
            (Mode::Numeric, Some(ChangelogFormat::Generated))
            | (
                Mode::Semantic,
                Some(
                    ChangelogFormat::Intridea
                    | ChangelogFormat::KeepAChangelog
                    | ChangelogFormat::GithubReleaseNotes,
                ),
            ) => {
                return Err(Error::invalid(
                    "changelog format is incompatible with workflow",
                ));
            }
            _ => {}
        }
        for name in &config.crates {
            crate::package::validate_name(name).map_err(|_| {
                Error::invalid(format!("crates lists an invalid package name {name:?}"))
            })?;
        }
        if !config.crates.is_empty()
            && (matches!(config.workflow, Mode::Semantic)
                || config.github_only()
                || config.publish_command.is_some())
        {
            return Err(Error::invalid(
                "crates needs the numeric workflow and crates.io publication without publish-command",
            ));
        }
        if config.branches.iter().any(String::is_empty) {
            return Err(Error::invalid("branches requires nonempty branch names"));
        }
        if matches!(config.workflow, Mode::Semantic) && !config.branches.is_empty() {
            return Err(Error::invalid(
                "semantic releases do not accept branches; they run from the default branch",
            ));
        }
        if config.branch_updates == BranchUpdates::None && config.next()? != NextVersion::Disabled {
            return Err(Error::invalid(
                "branch-updates = \"none\" never changes the branch, so next-version must be disabled, the default",
            ));
        }
        config.check_tag_updates()?;
        if matches!(config.workflow, Mode::Semantic)
            && let NextVersion::Exact(version) = config.next()?
            && !version.pre.is_empty()
        {
            return Err(Error::invalid(
                "semantic releases do not accept a prerelease next-version",
            ));
        }
        if matches!(config.workflow, Mode::Semantic)
            && (config.placeholder.is_some() || !config.sections.is_empty())
        {
            return Err(Error::invalid(
                "generated changelogs do not accept handwritten templates",
            ));
        }
        if matches!(
            config.changelog_format(),
            ChangelogFormat::Disabled | ChangelogFormat::GithubReleaseNotes
        ) && (config.placeholder.is_some() || !config.sections.is_empty())
        {
            return Err(Error::invalid(
                "disabled changelogs and GitHub release notes do not accept handwritten templates",
            ));
        }
        for (name, channel) in &config.channels {
            let channel_name = PrereleaseChannel::new(name)?;
            if crate::channel::RESERVED.contains(&name.as_str()) {
                return Err(Error::invalid(format!(
                    "channel {name:?} is a reserved version word; choose another name"
                )));
            }
            config.check_channel(&channel_name)?;
            let mut destinations = channel.destinations.clone();
            destinations.sort();
            destinations.dedup();
            if destinations.len() != channel.destinations.len()
                || !destinations.contains(&Destination::Github)
            {
                return Err(Error::invalid(format!(
                    "channel {name:?} publishes GitHub prereleases: destinations = [\"github\"], the default, or [\"crates-io\", \"github\"], not {}",
                    destination_list(&channel.destinations)
                )));
            }
            if channel.keep == Some(0) {
                return Err(Error::invalid(format!(
                    "channel {name:?} needs keep = 1 or more, the number of newest builds to keep; leave keep out to keep every build"
                )));
            }
            if channel.keep.is_some() && channel.destinations.contains(&Destination::CratesIo) {
                return Err(Error::invalid(format!(
                    "channel {name:?} publishes to crates.io, whose versions point at their build tags, so it keeps every build; remove keep"
                )));
            }
            if channel.destinations.contains(&Destination::CratesIo) && config.github_only() {
                return Err(Error::invalid(format!(
                    "channel {name:?} publishes to crates.io, which needs crates-io in destinations"
                )));
            }
            if channel.destinations.contains(&Destination::CratesIo)
                && config.tag_updates == TagUpdates::None
            {
                return Err(Error::invalid(format!(
                    "channel {name:?} publishes to crates.io, which needs the version of each build in Cargo.toml, so tag-updates must be \"commit\""
                )));
            }
        }
        config.verifier()?;
        SystemClock::new(&config.timezone)?;
        config.next()?;
        ChangelogTemplate::new(config.placeholder.clone(), config.sections.clone())?;
        Ok(config)
    }
}

fn repository_from_remote(remote: &str) -> Result<Option<String>> {
    let path = if let Some(path) = remote.strip_prefix("git@github.com:") {
        path.to_owned()
    } else {
        let Ok(url) = reqwest::Url::parse(remote) else {
            return Ok(None);
        };
        if url.host_str() != Some("github.com")
            || !matches!(url.scheme(), "https" | "ssh" | "git")
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Ok(None);
        }
        url.path().trim_start_matches('/').to_owned()
    };
    let path = path.trim_end_matches('/');
    let repository = path.strip_suffix(".git").unwrap_or(path);
    crate::hosting::validate_repository(repository)?;
    Ok(Some(repository.into()))
}

pub(crate) fn phase_command(
    key: &str,
    fallback: Option<Vec<String>>,
) -> Result<Option<Vec<String>>> {
    let command = std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .map(|value| {
            serde_json::from_str::<Vec<String>>(&value)
                .map_err(|_| Error::invalid(format!("{key} must be JSON argv")))
        })
        .transpose()?
        .or(fallback);
    if command
        .as_ref()
        .is_some_and(|argv| argv.first().is_none_or(String::is_empty))
    {
        return Err(Error::invalid(format!(
            "{key} requires nonempty program argv"
        )));
    }
    Ok(command)
}

fn execute_phase(root: &Path, argv: &[String], environment: &[(&str, &str)]) -> Result {
    let args: Vec<_> = argv[1..].iter().map(String::as_str).collect();
    let output = crate::command::run_with_env_and_remove(
        root,
        &argv[0],
        &args,
        environment,
        &["CRATE_ARCHIVE"],
    )?;
    std::io::stderr().write_all(&output.stdout)?;
    std::io::stderr().write_all(&output.stderr)?;
    Ok(())
}

/// A file and a regular expression with exactly one capture group, which holds a version.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    /// Path relative to the project root, or a glob such as `**/package.json`.
    pub file: PathBuf,
    /// `^` and `$` match at line starts and ends, also with CRLF line endings.
    pub pattern: String,
}

impl Reference {
    fn regex(&self) -> Result<regex::Regex> {
        let regex = regex::RegexBuilder::new(&self.pattern)
            .multi_line(true)
            .crlf(true)
            .build()
            .map_err(|_| {
                Error::invalid(format!(
                    "the pattern for {} is not a valid regular expression: {}",
                    self.file.display(),
                    self.pattern
                ))
            })?;
        if regex.captures_len() != 2 {
            return Err(Error::invalid(format!(
                "the pattern for {} must have exactly one capture group: {}",
                self.file.display(),
                self.pattern
            )));
        }
        Ok(regex)
    }

    fn validate(&self, root: &Path) -> Result {
        if self.file.as_os_str().is_empty()
            || self
                .file
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(Error::invalid(format!(
                "reference file {} must be a relative path inside the project",
                self.file.display()
            )));
        }
        self.glob(root)?;
        self.regex().map(|_| ())
    }

    fn file(&self) -> Result<&str> {
        self.file
            .to_str()
            .ok_or_else(|| Error::invalid("reference file paths must be UTF-8"))
    }

    /// The matcher when `file` is a glob. An existing file with exactly that name, such as `[id].md`, is not.
    fn glob(&self, root: &Path) -> Result<Option<globs::Entry>> {
        let file = self.file()?;
        if !globs::has_glob_characters(file) || fs::symlink_metadata(root.join(file)).is_ok() {
            return Ok(None);
        }
        globs::Entry::new(file)
            .map(Some)
            .map_err(|error| error.context(format!("reference file {file} is not a valid glob")))
    }

    /// Replaces the capture group of every match with `version`; a pattern that matches nothing fails.
    /// A glob skips the files that the pattern does not match, and reports both kinds on standard error.
    pub fn update(&self, root: &Path, version: &Version) -> Result {
        self.update_with(root, version, BranchUpdates::Push)
    }

    fn update_with(&self, root: &Path, version: &Version, updates: BranchUpdates) -> Result {
        let regex = self.regex()?;
        match self.glob(root)? {
            Some(glob) => self.update_matching(root, version, updates, &regex, &glob),
            None => self.update_file(root, version, updates, &regex),
        }
    }

    fn update_file(
        &self,
        root: &Path,
        version: &Version,
        updates: BranchUpdates,
        regex: &regex::Regex,
    ) -> Result {
        let file = self.file()?;
        require_regular(root, file)?;
        let tracked = crate::command::run(
            root,
            "git",
            &["--literal-pathspecs", "ls-files", "--", file],
        )?;
        if tracked.stdout.is_empty() {
            return Err(Error::invalid(format!(
                "reference file {file} must be tracked by Git, so the release commit includes it"
            )));
        }
        let source = fs::read_to_string(root.join(file)).map_err(|error| {
            Error::from(error).context(format!("cannot read reference file {file}"))
        })?;
        let updated = self
            .replace(regex, file, &source, version)?
            .ok_or_else(|| {
                Error::invalid(format!(
                    "the pattern for {file} does not match: {}",
                    self.pattern
                ))
            })?;
        if refused_workflow(file, &source, &updated, updates) {
            return Err(Error::invalid(format!(
                "reference file {file} is a workflow, which the token of a workflow cannot push; remove the reference"
            )));
        }
        write_changed(root, file, &source, &updated)
    }

    fn update_matching(
        &self,
        root: &Path,
        version: &Version,
        updates: BranchUpdates,
        regex: &regex::Regex,
        glob: &globs::Entry,
    ) -> Result {
        let name = self.file()?;
        let list = |args: &[&str]| {
            String::from_utf8(crate::command::run(root, "git", args)?.stdout).map_err(|_| {
                Error::invalid(format!("cannot match {name}: a tracked path is not UTF-8"))
            })
        };
        let tracked = list(&["ls-files", "-z"])?;
        // Git still tracks a file that a hook deleted, until the release stages the deletion.
        let deleted = list(&["ls-files", "-z", "--deleted"])?;
        let deleted: std::collections::BTreeSet<_> = deleted.split_terminator('\0').collect();
        let mut edits = Vec::new();
        let mut skipped = Vec::new();
        for file in tracked.split_terminator('\0') {
            // Git lists a submodule as one path, which is a directory.
            if !glob.matches(file)
                || deleted.contains(file)
                || root.join(file).is_dir() && !root.join(file).is_symlink()
            {
                continue;
            }
            require_regular(root, file)?;
            let bytes = fs::read(root.join(file)).map_err(|error| {
                Error::from(error).context(format!("cannot read reference file {file}"))
            })?;
            // The pattern matches only UTF-8 text, and a broad glob can match images and other files.
            let edit = match String::from_utf8(bytes) {
                Ok(source) => self
                    .replace(regex, file, &source, version)?
                    .map(|updated| (file, source, updated)),
                Err(_) => None,
            };
            match edit {
                Some(edit) => edits.push(edit),
                None => skipped.push(file),
            }
        }
        if edits.is_empty() {
            return Err(Error::invalid(if skipped.is_empty() {
                format!("reference file {name} matches no file that Git tracks")
            } else {
                format!(
                    "the pattern for {name} does not match in any file: {}",
                    self.pattern
                )
            }));
        }
        if let Some((file, ..)) = edits
            .iter()
            .find(|(file, source, updated)| refused_workflow(file, source, updated, updates))
        {
            return Err(Error::invalid(format!(
                "reference file {name} sets a version in {file}, which the token of a workflow cannot push; use a glob that does not match it"
            )));
        }
        for (file, source, updated) in &edits {
            write_changed(root, file, source, updated)?;
        }
        let edited: Vec<_> = edits.iter().map(|(file, ..)| *file).collect();
        eprintln!("rcr: {name} sets {version} in {}.", edited.join(", "));
        if !skipped.is_empty() {
            eprintln!(
                "rcr: {name} skips files that the pattern does not match: {}.",
                skipped.join(", ")
            );
        }
        Ok(())
    }

    /// The updated text, or `None` when the pattern does not match.
    fn replace(
        &self,
        regex: &regex::Regex,
        file: &str,
        source: &str,
        version: &Version,
    ) -> Result<Option<String>> {
        let ranges = regex
            .captures_iter(source)
            .map(|captures| captures.get(1).map(|group| group.range()))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                Error::invalid(format!(
                    "the capture group of the pattern for {file} must take part in every match: {}",
                    self.pattern
                ))
            })?;
        if ranges.is_empty() {
            return Ok(None);
        }
        let mut updated = source.to_owned();
        for range in ranges.into_iter().rev() {
            updated.replace_range(range, &version.to_string());
        }
        Ok(Some(updated))
    }
}

/// GitHub refuses a push that changes a workflow with the token of a workflow.
/// A reference to one stops also when it has the version already, because a later version would change it.
/// A tag-only release accepts such a file, because its version is set on the branch before the release.
fn refused_workflow(file: &str, source: &str, updated: &str, updates: BranchUpdates) -> bool {
    Path::new(file).starts_with(".github/workflows")
        && (updates == BranchUpdates::Push || updated != source)
}

/// Writing through a link could change a file outside the release, which Git would never commit.
fn require_regular(root: &Path, file: &str) -> Result {
    if !fs::symlink_metadata(root.join(file)).is_ok_and(|metadata| metadata.is_file()) {
        return Err(Error::invalid(format!(
            "reference file {file} must be a regular file"
        )));
    }
    Ok(())
}

fn write_changed(root: &Path, file: &str, source: &str, updated: &str) -> Result {
    if updated != source {
        fs::write(root.join(file), updated)?;
    }
    Ok(())
}

#[derive(Clone)]
struct ReferenceEdits {
    root: PathBuf,
    version: Vec<Reference>,
    release: Vec<Reference>,
    updates: BranchUpdates,
}

impl LifecycleHook<Analyzed, Edited> for ReferenceEdits {
    fn id(&self) -> &str {
        "references"
    }
    fn after(&self, output: &Edited, _: &ExecutionContext) -> Result {
        let release = output.release().version();
        // A rerun after the next development version already keeps that version in version references.
        let current = match output.next_version() {
            Some(next) if output.development() => next,
            _ => release,
        };
        for reference in &self.version {
            reference.update_with(&self.root, current, self.updates)?;
        }
        // A prerelease, such as a channel build, never changes what users get by default.
        if release.pre.is_empty() {
            for reference in &self.release {
                reference.update_with(&self.root, release, self.updates)?;
            }
        }
        Ok(())
    }
}

impl LifecycleHook<Hosted, NextEdited> for ReferenceEdits {
    fn id(&self) -> &str {
        "references"
    }
    fn after(&self, output: &NextEdited, _: &ExecutionContext) -> Result {
        if let Some(next) = output.next_version() {
            for reference in &self.version {
                reference.update(&self.root, next)?;
            }
        }
        Ok(())
    }
}

struct EditCommand {
    root: PathBuf,
    argv: Vec<String>,
}

impl LifecycleHook<Analyzed, Edited> for EditCommand {
    fn id(&self) -> &str {
        "prepare-command"
    }
    fn after(&self, output: &Edited, _: &ExecutionContext) -> Result {
        execute_phase(
            &self.root,
            &self.argv,
            &[(
                "RCR_RELEASE_VERSION",
                &output.release().version().to_string(),
            )],
        )
    }
}

impl LifecycleHook<Hosted, NextEdited> for EditCommand {
    fn id(&self) -> &str {
        "bump-command"
    }
    fn after(&self, output: &NextEdited, _: &ExecutionContext) -> Result {
        if let Some(next) = output.next_version() {
            execute_phase(
                &self.root,
                &self.argv,
                &[
                    (
                        "RCR_RELEASE_VERSION",
                        &output.release().version().to_string(),
                    ),
                    ("RCR_NEXT_VERSION", &next.to_string()),
                ],
            )?;
        }
        Ok(())
    }
}

struct CommandPublisher {
    root: PathBuf,
    argv: Vec<String>,
    inner: Arc<dyn PackagePublisher>,
}

impl PackagePublisher for CommandPublisher {
    fn lookup(
        &self,
        name: &str,
        version: &Version,
    ) -> Result<Option<crate::registry::PublishedCrate>> {
        self.inner.lookup(name, version)
    }
    fn download(&self, name: &str, version: &Version) -> Result<Vec<u8>> {
        self.inner.download(name, version)
    }
    fn publish(
        &self,
        artifact: &Artifact,
        _: &dyn crate::execution::ExecutionProvider,
    ) -> Result<crate::registry::PublishOutcome> {
        artifact.verify()?;
        let existing = self.lookup(artifact.name(), artifact.version())?;
        if existing.is_none() {
            execute_phase(
                &self.root,
                &self.argv,
                &[
                    (
                        "CRATE_ARCHIVE",
                        artifact
                            .path()
                            .to_str()
                            .ok_or_else(|| Error::invalid("archive path must be UTF-8"))?,
                    ),
                    ("RCR_RELEASE_VERSION", &artifact.version().to_string()),
                ],
            )?;
        }
        let published = self.lookup(artifact.name(), artifact.version())?
                .ok_or_else(|| Error::invalid("publish command did not expose the released version; reconcile before retrying"))?;
        if published.checksum != artifact.checksum()
            || self.download(artifact.name(), artifact.version())? != artifact.validated_bytes()?
        {
            return Err(Error::invalid(
                "publish command did not publish the exact retained archive",
            ));
        }
        Ok(if existing.is_some() {
            crate::registry::PublishOutcome::Reused
        } else {
            crate::registry::PublishOutcome::Published
        })
    }
}

impl Configuration {
    /// Whether builds of `channel` also go to crates.io, besides GitHub prereleases.
    pub(crate) fn channel_publishes_crates(&self, channel: &PrereleaseChannel) -> bool {
        self.channels
            .get(channel.name())
            .is_some_and(|declared| declared.destinations.contains(&Destination::CratesIo))
    }

    /// A declared channel by name; an undeclared name lists the declared ones.
    pub(crate) fn declared_channel(&self, name: &str) -> Result<PrereleaseChannel> {
        if self.channels.contains_key(name) {
            return PrereleaseChannel::new(name);
        }
        let declared: Vec<_> = self.channels.keys().map(String::as_str).collect();
        Err(Error::invalid(if declared.is_empty() {
            format!(
                "version {name:?} is not a SemVer version, and rcr.toml declares no channels; declare it with [channels.{name}]"
            )
        } else {
            format!(
                "version {name:?} is not a SemVer version or a declared channel; declared channels: {}",
                declared.join(", ")
            )
        }))
    }

    /// The explicit version and channel that a version request selects.
    ///
    /// A channel name builds its next version; an exact version that is a build of a declared channel,
    /// such as `0.2.0-next.14` with `[channels.next]`, is that channel's build; any other version is a release.
    pub(crate) fn resolve(
        &self,
        request: Option<&VersionRequest>,
    ) -> Result<(Option<Version>, Option<PrereleaseChannel>)> {
        match request {
            None => Ok((None, None)),
            Some(VersionRequest::Channel(name)) => Ok((None, Some(self.declared_channel(name)?))),
            Some(VersionRequest::Version(version)) => {
                Ok((Some(version.clone()), self.channel_of(version).transpose()?))
            }
        }
    }

    /// The declared channel whose builds include `version`, such as `next` for `0.2.0-next.14`.
    pub(crate) fn channel_of(&self, version: &Version) -> Option<Result<PrereleaseChannel>> {
        self.channels.keys().find_map(|name| {
            let channel = PrereleaseChannel::new(name).ok()?;
            channel
                .parse_tag(&format!("v{version}"))
                .map(|_| Ok(channel))
        })
    }

    fn check_channel(&self, channel: &PrereleaseChannel) -> Result {
        if matches!(self.workflow, Mode::Semantic) {
            return Err(Error::invalid(format!(
                "the {} prerelease channel needs the numeric workflow",
                channel.name()
            )));
        }
        Ok(())
    }

    pub(crate) fn declared_channels(&self) -> Result<Vec<PrereleaseChannel>> {
        self.channels
            .keys()
            .map(|name| PrereleaseChannel::new(name))
            .collect()
    }

    /// Refuses the settings that always need a release commit. Preparation refuses any other change.
    fn check_tag_updates(&self) -> Result {
        if self.tag_updates == TagUpdates::Commit {
            return Ok(());
        }
        let refused = |reason: &str| {
            Err(Error::invalid(format!(
                "tag-updates = \"none\" releases the source commit as it is, so {reason}"
            )))
        };
        if self.branch_updates != BranchUpdates::None {
            return refused("branch-updates must be \"none\"");
        }
        if matches!(self.changelog_format(), ChangelogFormat::Generated) {
            return refused(
                "a generated changelog needs changelog-format = \"disabled\" or \"github-release-notes\"",
            );
        }
        Ok(())
    }

    /// The package whose version a release sets, without the builds of a binary release.
    fn version_package(&self, root: &Path) -> Result<Arc<dyn PackageProject>> {
        let manifest = root.join(&self.manifest);
        if self.github_only() {
            return Ok(Arc::new(CargoPackage::for_github_release(root, manifest)?));
        }
        let package = CargoPackage::from_manifest(manifest)?;
        if self.crates.is_empty() {
            Ok(Arc::new(package))
        } else {
            Ok(Arc::new(crate::package::CrateSet::new(
                package,
                &self.crates,
            )?))
        }
    }

    fn changelog_format(&self) -> ChangelogFormat {
        match self.changelog_format.unwrap_or(ChangelogFormat::Automatic) {
            ChangelogFormat::Automatic if matches!(self.workflow, Mode::Semantic) => {
                ChangelogFormat::Generated
            }
            format => format,
        }
    }

    pub(crate) fn changelog_provider(&self) -> Result<Arc<dyn Changelog>> {
        let template = || ChangelogTemplate::new(self.placeholder.clone(), self.sections.clone());
        Ok(match self.changelog_format() {
            ChangelogFormat::Automatic => Arc::new(AutomaticChangelog::new(template()?)),
            ChangelogFormat::Disabled | ChangelogFormat::GithubReleaseNotes => {
                Arc::new(NoChangelog)
            }
            ChangelogFormat::Intridea => {
                if !self.sections.is_empty() {
                    return Err(Error::invalid("Intridea sections are not configurable"));
                }
                Arc::new(IntrideaChangelog::new(
                    self.placeholder
                        .clone()
                        .unwrap_or_else(|| "- Your contribution here.".into()),
                )?)
            }
            ChangelogFormat::Generated => Arc::new(GeneratedChangelog),
            ChangelogFormat::KeepAChangelog => Arc::new(KeepAChangelog::new(template()?)),
        })
    }

    /// Writes `version` into the manifest, `Cargo.lock` and the version references. A stable release version
    /// also goes into the release references, as in its release commit.
    fn write_version(&self, root: &Path, version: &Version) -> Result {
        self.version_package(root)?.set_version(version)?;
        let release = self.release_references.iter();
        let release = release.filter(|_| version.pre.is_empty());
        for reference in self.version_references.iter().chain(release) {
            reference.update_with(root, version, self.branch_updates)?;
        }
        Ok(())
    }

    fn verifier(&self) -> Result<RegistryVerifier> {
        RegistryVerifier::new(
            self.verification_attempts,
            Duration::from_secs(self.verification_delay_seconds),
        )
    }

    fn next(&self) -> Result<NextVersion> {
        Ok(match self.next_version.as_deref() {
            Some("patch") => NextVersion::Patch,
            Some("minor") => NextVersion::Minor,
            Some("major") => NextVersion::Major,
            Some("disabled") => NextVersion::Disabled,
            Some(version) => NextVersion::Exact(Version::parse(version).map_err(|_| {
                Error::invalid("next-version must be patch, minor, major, disabled, or SemVer")
            })?),
            None if matches!(self.workflow, Mode::Semantic)
                || self.branch_updates == BranchUpdates::None =>
            {
                NextVersion::Disabled
            }
            None => NextVersion::Patch,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    repository: String,
    run: String,
    attempt: String,
    workflow: String,
}

fn binding() -> Result<Option<Binding>> {
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
        return Ok(None);
    }
    let value = |key| {
        std::env::var(key)
            .ok()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                Error::invalid("GitHub source-input transport requires complete run identity")
            })
    };
    Ok(Some(Binding {
        repository: value("GITHUB_REPOSITORY")?,
        run: value("GITHUB_RUN_ID")?,
        attempt: value("GITHUB_RUN_ATTEMPT")?,
        workflow: value("GITHUB_WORKFLOW_REF")?,
    }))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputFile {
    inputs: CapturedInputs,
    binding: Option<Binding>,
}

fn load_inputs(path: &Path) -> Result<CapturedInputs> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(Error::invalid("source inputs must be a regular file"));
    }
    let file: InputFile = serde_json::from_slice(&fs::read(path)?)?;
    if let Some(current) = binding()?
        && file.binding.as_ref() != Some(&current)
    {
        return Err(Error::invalid(
            "source inputs belong to another GitHub run or attempt",
        ));
    }
    Ok(file.inputs)
}

struct SaveInputs(PathBuf);

impl LifecycleHook<Captured, Analyzed> for SaveInputs {
    fn id(&self) -> &str {
        "save-source-inputs"
    }

    fn after(&self, output: &Analyzed, _: &ExecutionContext) -> Result {
        let bytes = serde_json::to_vec_pretty(&InputFile {
            inputs: output.captured().clone(),
            binding: binding()?,
        })?;
        let parent = self
            .0
            .parent()
            .ok_or_else(|| Error::invalid("input file needs a parent"))?;
        fs::create_dir_all(parent)?;
        if self.0.exists() || fs::symlink_metadata(&self.0).is_ok() {
            if fs::symlink_metadata(&self.0)?.is_file() && fs::read(&self.0)? == bytes {
                return Ok(());
            }
            return Err(Error::invalid(
                "existing source inputs differ; refusing to overwrite",
            ));
        }
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&bytes)?;
        temporary
            .persist_noclobber(&self.0)
            .map_err(|error| error.error)?;
        Ok(())
    }
}

fn publisher(
    root: &Path,
    test: Option<&Path>,
    readonly: bool,
) -> Result<Arc<dyn PackagePublisher>> {
    if let Some(path) = test {
        let path = root.join(path);
        if readonly && !path.is_dir() {
            return Err(Error::invalid(
                "verification requires an existing test registry",
            ));
        }
        return Ok(Arc::new(SimulatedRegistry::new(path)?));
    }
    Ok(Arc::new(CratesIoPublisher::new()?))
}

fn archive_option(root: &Path, explicit: Option<PathBuf>) -> Option<PathBuf> {
    explicit
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("CRATE_ARCHIVE")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .map(|path| root.join(path))
}

/// Runs a built-in command. Successful output is one JSON value; progress uses stderr.
pub fn run(cli: Cli) -> Result<Value> {
    if matches!(
        cli.command,
        Command::Actions {
            command: crate::actions::ActionCommand::Notify
                | crate::actions::ActionCommand::Setup
                | crate::actions::ActionCommand::Preflight
        }
    ) || matches!(
        cli.command,
        Command::Channel { .. }
            | Command::SetVersion { .. }
            | Command::Reserve(_)
            | Command::Trust { .. }
            | Command::Bootstrap(_)
    ) {
        return run_with(cli, &|_| Ok(()));
    }
    let root = dunce::canonicalize(&cli.root)?;
    let config_path = cli.config.clone().or_else(|| {
        std::env::var_os("RCR_CONFIG")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let config = Configuration::load(&root, config_path.as_deref())?;
    let runner = std::env::var("RCR_RUNNER")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|value| {
            serde_json::from_str::<Vec<String>>(&value)
                .map_err(|_| Error::invalid("RCR_RUNNER must be JSON argv"))
        })
        .transpose()?
        .or(config.runner);
    if let Some(argv) = runner {
        if std::env::var_os("RCR_RUNNER_ACTIVE").is_some() {
            return Err(Error::invalid(
                "project runners must call cli::main_with or cli::run_with",
            ));
        }
        let (program, prefix) = argv
            .split_first()
            .filter(|(program, _)| !program.is_empty())
            .ok_or_else(|| Error::invalid("runner requires nonempty program argv"))?;
        let output = std::process::Command::new(program)
            .args(prefix)
            .args(forward_arguments(&cli, &root))
            .current_dir(&root)
            .env("RCR_RUNNER_ACTIVE", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()?;
        std::io::stderr().write_all(&output.stderr)?;
        if !output.status.success() {
            return Err(Error::invalid(format!(
                "project runner failed ({})",
                output.status
            )));
        }
        return serde_json::from_slice(&output.stdout)
            .map_err(|_| Error::invalid("project runner must return one JSON value"));
    }
    run_with(cli, &|_| Ok(()))
}

fn forward_arguments(cli: &Cli, root: &Path) -> Vec<std::ffi::OsString> {
    let mut args = vec!["--root".into(), root.as_os_str().to_owned()];
    let mut option = |flag: &str, value: Option<&Path>| {
        if let Some(value) = value {
            args.extend([flag.into(), value.as_os_str().to_owned()]);
        }
    };
    option("--config", cli.config.as_deref());
    option("--artifact-directory", cli.artifact_directory.as_deref());
    option("--test-registry", cli.test_registry.as_deref());
    option("--test-host", cli.test_host.as_deref());
    if let Some(id) = cli.github_artifact_id {
        args.extend(["--github-artifact-id".into(), id.to_string().into()]);
    }
    if let Some(endpoint) = &cli.test_artifact_api {
        args.extend(["--test-artifact-api".into(), endpoint.into()]);
    }
    if let Some(endpoint) = &cli.test_container_registry {
        args.extend(["--test-container-registry".into(), endpoint.into()]);
    }
    match &cli.command {
        Command::Actions { command } => args.extend([
            "actions".into(),
            match command {
                crate::actions::ActionCommand::Guard => "guard",
                crate::actions::ActionCommand::Setup => "setup",
                crate::actions::ActionCommand::Preflight => "preflight",
                crate::actions::ActionCommand::Prepare => "prepare",
                crate::actions::ActionCommand::Release => "release",
                crate::actions::ActionCommand::Notify => "notify",
            }
            .into(),
        ]),
        Command::Prepare(release) | Command::Release(release) => {
            args.push(
                if matches!(cli.command, Command::Prepare(_)) {
                    "prepare"
                } else {
                    "release"
                }
                .into(),
            );
            if let Some(version) = &release.release_version {
                args.extend(["--release-version".into(), version.to_string().into()]);
            }
            for (flag, value) in [
                ("--archive", &release.archive),
                ("--inputs", &release.inputs),
                ("--save-inputs", &release.save_inputs),
            ] {
                if let Some(path) = value {
                    args.extend([flag.into(), path.as_os_str().to_owned()]);
                }
            }
        }
        Command::Verify {
            name,
            release_version,
            archive,
            attestations,
        } => {
            args.extend([
                "verify".into(),
                "--name".into(),
                name.into(),
                "--release-version".into(),
                release_version.to_string().into(),
                "--archive".into(),
                archive.as_os_str().to_owned(),
            ]);
            for attestation in attestations {
                args.extend(["--attestations".into(), attestation.as_str().into()]);
            }
        }
        Command::Channel { version } => {
            args.extend(["channel".into(), version.to_string().into()]);
        }
        Command::SetVersion { version } => {
            args.extend(["set-version".into(), version.to_string().into()]);
        }
        // Setup commands run in rcr itself, never through a project runner.
        Command::Reserve(_) | Command::Trust { .. } | Command::Bootstrap(_) => unreachable!(),
    }
    args
}

/// Project runner entry point retaining stock parsing, output, and safety checks.
pub fn main_with(configure: impl Fn(&mut ReleaseWorkflow) -> Result) -> std::process::ExitCode {
    match run_with(Cli::parse(), &configure) {
        Ok(output) => {
            println!("{output}");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rcr: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Builds only the fetchers that `downloads` use, so each source's requirements apply only when used.
fn downloader(
    test_artifact_api: Option<&str>,
    test_github_api: Option<&str>,
    downloads: &[Download],
    repository: Option<String>,
) -> Result<Option<Arc<dyn Fetch>>> {
    if downloads.is_empty() {
        return Ok(None);
    }
    let uses = |kind: fn(&Source) -> bool| downloads.iter().any(|download| kind(&download.source));
    // A retry with retained assets downloads nothing, so a missing run identity matters only when used.
    let artifacts = if uses(|source| matches!(source, Source::Artifact { .. })) {
        crate::actions::RunArtifacts::from_environment(test_artifact_api)
            .map_err(|error| error.to_string())
    } else {
        Err("no artifact downloads are configured".into())
    };
    let releases = if uses(|source| matches!(source, Source::Release { .. })) {
        let repository = repository
            .ok_or_else(|| Error::invalid("release downloads require a GitHub repository"))?;
        Some(match test_github_api {
            Some(endpoint) => GitHubReleaseHost::for_test_server(repository, endpoint)?,
            None => GitHubReleaseHost::new(repository)?,
        })
    } else {
        None
    };
    Ok(Some(Arc::new(GitHubFetch {
        artifacts,
        releases,
        web: Web::new()?,
    })))
}

/// What the manifest's package gives setup commands, if it has one.
#[derive(Default)]
struct PackageDefaults(Option<crate::package::Defaults>);

impl PackageDefaults {
    /// Empty without a manifest, or with a virtual workspace one, so that options describe a crate.
    fn load(root: &Path, config: &Configuration) -> Result<Self> {
        let manifest = root.join(&config.manifest);
        if !manifest.exists() {
            return Ok(Self::default());
        }
        let source: toml::Table = toml::from_str(&std::fs::read_to_string(&manifest)?)
            .map_err(|error| Error::invalid(format!("invalid manifest: {}", error.message())))?;
        if !source.contains_key("package") {
            return Ok(Self::default());
        }
        crate::package::defaults(&manifest).map(|package| Self(Some(package)))
    }

    fn repository(&self) -> Option<&str> {
        self.0.as_ref()?.repository.as_deref()
    }

    fn name(&self, option: Option<&str>) -> Result<String> {
        let package = self.0.as_ref().map(|package| package.name.as_str());
        let name = option.or(package).ok_or_else(|| {
            Error::invalid("pass --name, or run in a directory with a Cargo.toml package.")
        })?;
        crate::package::validate_name(name)?;
        Ok(name.into())
    }

    fn placeholder(
        &self,
        name: Option<&str>,
        license: Option<&str>,
    ) -> Result<crate::setup::Placeholder> {
        let name = self.name(name)?;
        if let Some(package) = &self.0
            && package.name == name
            && !package.publishable
        {
            return Err(Error::invalid(format!(
                "{name} sets publish in Cargo.toml to exclude crates.io, so its name is not reserved."
            )));
        }
        let manifest_license = self
            .0
            .as_ref()
            .and_then(|package| package.license.as_deref());
        let license = license.or(manifest_license).ok_or_else(|| {
            Error::invalid("pass --license, or set license in Cargo.toml; crates.io requires one.")
        })?;
        crate::setup::Placeholder::new(&name, license, self.repository())
    }
}

/// A trusted publisher to add, checked before anything is contacted.
struct TrustPlan {
    name: String,
    repository: String,
    workflow: String,
    environment: String,
}

impl TrustPlan {
    fn new(
        root: &Path,
        config: &Configuration,
        name: String,
        package: &PackageDefaults,
        repo: Option<&str>,
        (file, environment): (&str, &str),
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let repository = match repo {
            Some(repository) => repository.to_owned(),
            None => {
                // The configured repository and Actions come first, then, as npr does, the
                // manifest's `repository`, then the remote.
                let configured = config.github_repository.is_some()
                    || env("GITHUB_ACTIONS").as_deref() == Some("true");
                let manifest = package
                    .repository()
                    .filter(|_| !configured)
                    .and_then(|url| repository_from_remote(url).ok().flatten());
                match manifest {
                    Some(repository) => repository,
                    None => config.github_repository_of(root, env)?.ok_or_else(|| {
                        Error::invalid("trust needs a GitHub repository: pass --repo owner/name")
                    })?,
                }
            }
        };
        crate::trust::validate(&repository, file, environment)?;
        Ok(Self {
            name,
            repository,
            workflow: file.into(),
            environment: environment.into(),
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "repository": self.repository,
            "workflow": self.workflow,
            "environment": self.environment,
        })
    }

    fn add(&self, publishers: &crate::trust::TrustedPublishers) -> Result<Value> {
        let added = publishers.add(
            &self.name,
            &self.repository,
            &self.workflow,
            &self.environment,
        )?;
        Ok(json!({
            "operation": "trust",
            "action": "add",
            "crate": self.name,
            "created": added.created,
            "publisher": added.publisher.to_json(),
        }))
    }
}

fn trusted_publishers(
    test_api: Option<&str>,
    token: &str,
) -> Result<crate::trust::TrustedPublishers> {
    match test_api {
        Some(endpoint) => crate::trust::TrustedPublishers::with_endpoint(endpoint, token),
        None => crate::trust::TrustedPublishers::new(token),
    }
}

fn publisher_list(publishers: &crate::trust::TrustedPublishers, name: &str) -> Result<Vec<Value>> {
    Ok(publishers
        .list(name)?
        .iter()
        .map(crate::trust::TrustedPublisher::to_json)
        .collect())
}

/// `rcr trust`, `rcr trust list` and `rcr trust add`: the crates.io trusted publishers of the crate.
pub(crate) fn trust_command(
    root: &Path,
    config: &Configuration,
    action: Option<&TrustAction>,
    args: &TrustArgs,
    test_api: Option<&str>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Value> {
    let args = match action {
        Some(TrustAction::List(_) | TrustAction::Add(_)) if !args.is_default() => {
            return Err(Error::invalid(
                "put the options of rcr trust after list or add, not before.",
            ));
        }
        Some(TrustAction::List(args) | TrustAction::Add(args)) => args,
        None => args,
    };
    let package = PackageDefaults::load(root, config)?;
    let name = package.name(args.name.as_deref())?;
    let connect = || {
        let token = crate::trust::read_token(args.token_file.as_deref(), env)?;
        trusted_publishers(test_api, &token)
    };
    if matches!(action, Some(TrustAction::List(_))) {
        let mut result = json!({"operation": "trust", "action": "list", "crate": name});
        if args.dry_run {
            eprintln!("rcr: would list the trusted publishers of {name}");
            result["dry_run"] = true.into();
        } else {
            result["publishers"] = publisher_list(&connect()?, &name)?.into();
        }
        return Ok(result);
    }
    let plan = TrustPlan::new(
        root,
        config,
        name,
        &package,
        args.repo.as_deref(),
        (&args.file, &args.env),
        env,
    )?;
    if args.dry_run {
        eprintln!(
            "rcr: would trust {} {} ({}) to publish {}",
            plan.repository, plan.workflow, plan.environment, plan.name
        );
        return Ok(json!({
            "operation": "trust",
            "action": "add",
            "crate": plan.name,
            "dry_run": true,
            "publisher": plan.to_json(),
        }));
    }
    let publishers = connect()?;
    let mut result = plan.add(&publishers)?;
    if action.is_none() {
        result["publishers"] = publisher_list(&publishers, &plan.name)?.into();
    }
    Ok(result)
}

/// Tells the person who set up trusted publishing when `branch-updates` does not fit the rules of the release branch.
///
/// This is only advice, so rules that cannot be read never fail the command.
fn advise_branch_updates(cli: &Cli, config: &Configuration, result: &Value) {
    // A dry run contacts nothing, a list has no publisher, and a release that pushes only its tag fits any rule.
    let (Some(repository), None) = (
        result["publisher"]["repository"].as_str(),
        result.get("dry_run"),
    ) else {
        return;
    };
    if config.branch_updates == BranchUpdates::None {
        return;
    }
    let host = match (&cli.test_github_api, &cli.test_crates_api) {
        (Some(endpoint), _) => {
            crate::hosting::GitHubReleaseHost::for_test_server(repository, endpoint)
        }
        // A simulated crates.io must not reach the real GitHub.
        (None, Some(_)) => return,
        (None, None) => crate::hosting::GitHubReleaseHost::new(repository),
    };
    let branches = if config.branches.is_empty() && !config.default_branch.is_empty() {
        std::slice::from_ref(&config.default_branch)
    } else {
        &config.branches
    };
    match host.and_then(|host| host.branch_updates_advice(config.branch_updates, branches)) {
        Ok(advice) => {
            for advice in advice {
                eprintln!("rcr: {advice}");
            }
        }
        Err(error) => eprintln!(
            "rcr: could not read whether the rules of {repository} let a release update its branch, so check them yourself. {}. {error}",
            crate::hosting::TAG_ONLY_ADVICE
        ),
    }
}

fn reserver(test_api: Option<&str>) -> Result<crate::setup::Reserver> {
    match test_api {
        Some(endpoint) => crate::setup::Reserver::with_endpoint(endpoint),
        None => crate::setup::Reserver::new(),
    }
}

/// Prints the placeholder and Cargo commands of a dry run.
fn log_reservation(
    reserver: &crate::setup::Reserver,
    placeholder: &crate::setup::Placeholder,
) -> Result {
    eprintln!("rcr: placeholder Cargo.toml:\n{}", placeholder.manifest()?);
    for command in reserver.commands(placeholder) {
        eprintln!("rcr: would run: cargo {}", command.join(" "));
    }
    Ok(())
}

fn reserved_json(name: &str, reservation: crate::setup::Reservation) -> Value {
    json!({
        "operation": "reserve",
        "crate": name,
        "version": crate::setup::PLACEHOLDER_VERSION,
        "yanked": reservation == crate::setup::Reservation::Yanked,
    })
}

fn dry_reservation_json(name: &str) -> Value {
    json!({
        "operation": "reserve",
        "crate": name,
        "version": crate::setup::PLACEHOLDER_VERSION,
        "dry_run": true,
    })
}

/// `rcr reserve`: the placeholder that creates a new crate on crates.io.
pub(crate) fn reserve_command(
    root: &Path,
    config: &Configuration,
    args: &ReserveArgs,
    test_api: Option<&str>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Value> {
    let placeholder = PackageDefaults::load(root, config)?
        .placeholder(args.name.as_deref(), args.license.as_deref())?;
    let mut reserver = reserver(test_api)?;
    if args.dry_run {
        log_reservation(&reserver, &placeholder)?;
        return Ok(dry_reservation_json(placeholder.name()));
    }
    // Without a token of its own, Cargo uses its environment or its saved login.
    let set = |key: &str| env(key).is_some_and(|value| !value.trim().is_empty());
    let token = if args.token_file.is_some() {
        Some(crate::trust::read_token(args.token_file.as_deref(), env)?)
    } else if set("CARGO_REGISTRY_TOKEN") && !set("CRATES_IO_TOKEN") {
        None
    } else {
        crate::trust::saved_token(env)?
    };
    if let Some(token) = token {
        reserver = reserver.token(&token);
    }
    let reservation = reserver.reserve(&placeholder)?;
    Ok(reserved_json(placeholder.name(), reservation))
}

/// `rcr bootstrap`: `reserve`, then `trust`, with both checked before anything is published.
pub(crate) fn bootstrap_command(
    root: &Path,
    config: &Configuration,
    args: &BootstrapArgs,
    test_api: Option<&str>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Value> {
    let package = PackageDefaults::load(root, config)?;
    let placeholder = package.placeholder(args.name.as_deref(), args.license.as_deref())?;
    let name = placeholder.name().to_owned();
    let plan = TrustPlan::new(
        root,
        config,
        name.clone(),
        &package,
        args.repo.as_deref(),
        (&args.file, &args.env),
        env,
    )?;
    let reserver = reserver(test_api)?;
    if args.dry_run {
        log_reservation(&reserver, &placeholder)?;
        eprintln!(
            "rcr: would trust {} {} ({}) to publish {name}",
            plan.repository, plan.workflow, plan.environment
        );
        return Ok(json!({
            "operation": "bootstrap",
            "crate": name,
            "dry_run": true,
            "reserve": dry_reservation_json(&name),
            "publisher": plan.to_json(),
        }));
    }
    // Trusting needs a token that rcr reads, so fail before publishing without one.
    let token = crate::trust::read_token(args.token_file.as_deref(), env)?;
    let publishers = trusted_publishers(test_api, &token)?;
    let reservation = reserver.token(&token).reserve(&placeholder)?;
    let trusted = plan.add(&publishers).map_err(|error| {
        let mut retry = format!(
            "rcr trust --name {name} --repo {} --file {} --env {}",
            plan.repository, plan.workflow, plan.environment
        );
        if let Some(path) = &args.token_file {
            retry.push_str(&format!(" --token-file {}", path.display()));
        }
        Error::invalid(format!(
            "Reserved {name}@{}, but Trusted Publishing setup failed; rerun {retry}. {error}",
            crate::setup::PLACEHOLDER_VERSION
        ))
    })?;
    Ok(json!({
        "operation": "bootstrap",
        "crate": name,
        "reserve": reserved_json(&name, reservation),
        "publisher": trusted["publisher"],
        "created": trusted["created"],
    }))
}

/// Writes the version of a channel build, or of a release that pushes only its tag, into the checkout.
fn set_version_command(
    root: &Path,
    config: &Configuration,
    request: &VersionRequest,
) -> Result<Value> {
    if config.tag_updates == TagUpdates::None {
        return Err(Error::invalid(
            "tag-updates = \"none\" never writes a version into the checkout; package-command gets it as RCR_RELEASE_VERSION",
        ));
    }
    let version = match config.resolve(Some(request))? {
        (Some(version), None) if config.branch_updates == BranchUpdates::None => version,
        _ => return channel_command(root, config, request, true),
    };
    if !version.build.is_empty() {
        return Err(Error::invalid("build-metadata versions are unsupported"));
    }
    if matches!(config.workflow, Mode::Semantic) && !version.pre.is_empty() {
        return Err(Error::invalid(format!(
            "a semantic release needs a stable version, not {version}"
        )));
    }
    config.write_version(root, &version)?;
    Ok(json!({
        "operation": "set-version",
        "version": version,
        "tag": format!("v{version}"),
        "applied": true,
    }))
}

/// Selects the next channel build without releasing it, and optionally applies its version to the checkout.
pub(crate) fn channel_command(
    root: &Path,
    config: &Configuration,
    request: &VersionRequest,
    apply: bool,
) -> Result<Value> {
    let (expected, channel) = config.resolve(Some(request))?;
    let channel = channel.ok_or_else(|| {
        Error::invalid(format!(
            "{request} is not a build of a channel declared in rcr.toml, such as 0.2.0-next.1"
        ))
    })?;
    let package = config.version_package(root)?;
    let manifest = package.metadata()?.version;
    let branch = config.channel_branch(root, &|key| std::env::var(key).ok())?;
    let git = Git::new(root, branch, &config.remote)?;
    let source = crate::command::text(crate::command::run(root, "git", &["rev-parse", "HEAD"])?)?;
    let selected = channel.next_build(
        &git,
        (config.branch_updates, config.tag_updates),
        &manifest,
        &source,
        expected.as_ref(),
    )?;
    if let Some(expected) = expected
        && expected != selected.version
    {
        return Err(Error::invalid(format!(
            "the next build on the {} channel is {}, not {expected}; another build or a new stable release was published meanwhile, or the manifest version changed",
            channel.name(),
            selected.version
        )));
    }
    if apply {
        config.write_version(root, &selected.version)?;
    }
    Ok(json!({
        "operation": "channel",
        "channel": channel.name(),
        "version": selected.version,
        "tag": format!("v{}", selected.version),
        "number": selected.number,
        "existing": selected.existing,
        "source": source,
        "applied": apply,
    }))
}

/// The repository that `container` names, or the one of that name on a loopback test registry.
fn container_registry(
    container: &ContainerTarget,
    test_registry: Option<&str>,
) -> Result<crate::container::registry::HttpRegistry> {
    use crate::container::registry::HttpRegistry;
    match test_registry {
        Some(origin) => HttpRegistry::for_test_server(origin, &container.repository, None),
        None => HttpRegistry::new(
            &container.registry,
            &container.repository,
            container.credentials(),
        ),
    }
}

/// Read-only verification of an explicit released identity and archive.
fn verify(
    cli: &Cli,
    root: &Path,
    config: &Configuration,
    name: &str,
    release_version: &Version,
    archive: &Path,
) -> Result<Value> {
    let github_only = config.github_only();
    if github_only && config.assets.is_empty() {
        return Err(Error::invalid(
            "verify --archive is registry-only; GitHub releases are verified during release",
        ));
    }
    if config.github_only() {
        let artifact = Artifact::open_assets(&root.join(archive))?;
        if artifact.name() != name || artifact.version() != release_version {
            return Err(Error::invalid(
                "binary asset identity differs from explicit release",
            ));
        }
        if let Some(path) = &cli.test_host {
            use crate::hosting::ReleaseHost;
            let directory = root.join(path);
            let metadata: Value = serde_json::from_slice(&fs::read(
                directory
                    .join(format!("v{release_version}"))
                    .join("release.json"),
            )?)?;
            let commit = artifact
                .vcs_commit()?
                .ok_or_else(|| Error::invalid("missing binary source commit"))?;
            let release = crate::Release::new(
                name,
                release_version.clone(),
                release_version.clone(),
                &commit,
                "2000/01/01",
            )?;
            crate::testing::SimulatedReleaseHost::new(directory)?.verify(
                &release,
                &commit,
                metadata["notes"]
                    .as_str()
                    .ok_or_else(|| Error::invalid("missing hosted release notes"))?,
                &artifact,
            )?;
        } else {
            let repository = config
                .hosting_repository(root, &|key| std::env::var(key).ok())?
                .ok_or_else(|| {
                    Error::invalid("binary verification requires a GitHub repository")
                })?;
            GitHubReleaseHost::new(repository)?.verify_archive(name, release_version, &artifact)?;
        }
        return Ok(
            json!({"operation":"verify","name":name,"version":release_version,
            "verification":crate::store::Verification::Verified { checksum: artifact.checksum().into() }}),
        );
    }
    let artifact = Artifact::open(&root.join(archive))?;
    let publisher = publisher(root, cli.test_registry.as_deref(), true)?;
    let verification =
        config
            .verifier()?
            .verify_archive(name, release_version, &artifact, publisher.as_ref())?;
    Ok(
        json!({"operation":"verify","name":name,"version":release_version,"verification":verification}),
    )
}

/// Configures trusted project providers/hooks without replacing CLI orchestration.
pub fn run_with(cli: Cli, configure: &dyn Fn(&mut ReleaseWorkflow) -> Result) -> Result<Value> {
    if let Command::Actions { command } = &cli.command {
        return crate::actions::run(&cli, *command, configure);
    }
    let root = dunce::canonicalize(&cli.root)?;
    let config = Configuration::load(&root, cli.config.as_deref())?;
    let environment = |key: &str| std::env::var(key).ok();
    match &cli.command {
        Command::Channel { version } => return channel_command(&root, &config, version, false),
        Command::SetVersion { version } => return set_version_command(&root, &config, version),
        Command::Reserve(args) => {
            return reserve_command(
                &root,
                &config,
                args,
                cli.test_crates_api.as_deref(),
                &environment,
            );
        }
        Command::Trust { action, args } => {
            let result = trust_command(
                &root,
                &config,
                action.as_ref(),
                args,
                cli.test_crates_api.as_deref(),
                &environment,
            )?;
            advise_branch_updates(&cli, &config, &result);
            return Ok(result);
        }
        Command::Bootstrap(args) => {
            let result = bootstrap_command(
                &root,
                &config,
                args,
                cli.test_crates_api.as_deref(),
                &environment,
            )?;
            advise_branch_updates(&cli, &config, &result);
            return Ok(result);
        }
        _ => {}
    }
    let (operation, args) = match cli.command.clone() {
        Command::Prepare(args) => ("prepare", args),
        Command::Release(args) => ("release", args),
        Command::Verify { .. } => ("verify", ReleaseArgs::default()),
        Command::Actions { .. }
        | Command::Channel { .. }
        | Command::SetVersion { .. }
        | Command::Reserve(_)
        | Command::Trust { .. }
        | Command::Bootstrap(_) => {
            unreachable!()
        }
    };
    let captured = args
        .inputs
        .as_ref()
        .map(|path| load_inputs(&root.join(path)))
        .transpose()?;
    let (explicit, mut channel) = config.resolve(args.release_version.as_ref())?;
    // The publishing run of a channel build finds its channel in the source inputs of its preparation.
    if channel.is_none()
        && let Some(version) = captured
            .as_ref()
            .and_then(|inputs| inputs.channel_version.as_ref())
    {
        channel = Some(config.channel_of(version).ok_or_else(|| {
            Error::invalid(format!(
                "source inputs of the channel build {version} need its channel declared in rcr.toml"
            ))
        })??);
    }
    let binary = config.github_only() && !config.assets.is_empty();
    let sbom = config.sbom_filename().map(str::to_owned);
    // A channel build publishes a GitHub prerelease, and a registry version only when its channel says so.
    let github_only = config.github_only()
        || channel
            .as_ref()
            .is_some_and(|channel| !config.channel_publishes_crates(channel));
    if cli.test_registry.is_none()
        && (cli.test_host.is_some() && !github_only
            || cli.test_artifact_api.is_some() && (!github_only || cli.test_host.is_none()))
    {
        return Err(Error::invalid(
            "isolated hosting requires isolated publication",
        ));
    }
    if cli.test_container_registry.is_some() && cli.test_host.is_none() {
        return Err(Error::invalid(
            "an isolated container registry requires isolated hosting",
        ));
    }
    if let Command::Verify {
        name,
        release_version,
        archive,
        attestations,
    } = &cli.command
    {
        let mut verified = verify(&cli, &root, &config, name, release_version, archive)?;
        if !attestations.is_empty() {
            crate::actions::require_sbom(attestations, &config)?;
            let mut artifact = if config.github_only() {
                Artifact::open_assets(&root.join(archive))?
            } else {
                Artifact::open(&root.join(archive))?
            };
            // A release from before the project had an SBOM can still have its provenance checked.
            if attestations.contains(&crate::actions::Attestation::Sbom) {
                artifact = config.attach_sbom(artifact)?;
            }
            let repository = config
                .github_repository_of(&root, &|key| std::env::var(key).ok())?
                .ok_or_else(|| {
                    Error::invalid(
                        "attestation verification requires github-repository or a GitHub remote",
                    )
                })?;
            let signer = crate::actions::attestation_signer(&repository);
            // The digest is compared with the registry, so an image that lacks a platform still fails.
            let images = config
                .container_indexes(release_version, &artifact, Unmatched::Ignore)?
                .into_iter()
                .map(|(container, index)| {
                    let registry =
                        container_registry(container, cli.test_container_registry.as_deref())?
                            .read_only();
                    Ok(crate::actions::PublishedImage {
                        name: container.name(),
                        tag: release_version.to_string(),
                        index,
                        registry: Box::new(registry),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            verified["attestations"] = crate::actions::verify_attestations(
                &artifact,
                &images,
                attestations,
                &repository,
                &|file, predicate_type| {
                    let file = file
                        .to_str()
                        .ok_or_else(|| Error::invalid("non-UTF-8 release file path"))?;
                    let mut args = vec![
                        "attestation",
                        "verify",
                        file,
                        "--repo",
                        &repository,
                        "--cert-identity-regex",
                        &signer,
                    ];
                    // Without a type, `gh` checks build provenance.
                    if let Some(predicate_type) = predicate_type {
                        // A file that stays the same across releases gets another SBOM each time, and `gh` reads only 30 by default.
                        args.extend(["--predicate-type", predicate_type]);
                        args.extend(["--limit", "1000", "--format", "json"]);
                    }
                    // These add colors to the JSON when they are set.
                    let plain = [("CLICOLOR_FORCE", ""), ("GH_FORCE_TTY", "")];
                    crate::command::run_with_env(&root, "gh", &args, &plain)
                        .map(|output| output.stdout)
                },
            )?;
        }
        return Ok(verified);
    }
    if config.github_only() && archive_option(&root, args.archive.clone()).is_some() {
        return Err(Error::invalid(
            "binary asset overrides are unsupported; use retained source-bound assets",
        ));
    }
    let values = |key: &str| std::env::var(key).ok();
    let default_branch = config.branch(&root, &values)?;
    let branch = config.release_branch(&root, &default_branch)?;
    let git = Git::new(&root, &branch, &config.remote)?;
    let repository = Arc::new(git.with_channels(config.declared_channels()?));
    let hosting_repository = if cli.test_registry.is_none() && cli.test_host.is_none() {
        // A channel's own publication decides its GitHub prereleases, whatever the release publication.
        if channel.is_some() {
            config.github_repository_of(&root, &values)?
        } else {
            config.hosting_repository(&root, &values)?
        }
    } else {
        None
    };
    if github_only && cli.test_host.is_none() && hosting_repository.is_none() {
        return Err(Error::invalid(
            "GitHub-only publication requires github-repository or a GitHub remote",
        ));
    }
    let package: Arc<dyn PackageProject> = if binary {
        let downloads = config
            .download
            .iter()
            .map(DownloadEntry::validate)
            .collect::<Result<Vec<_>>>()?;
        let fetch = downloader(
            cli.test_artifact_api.as_deref(),
            cli.test_github_api.as_deref(),
            &downloads,
            config
                .github_repository
                .clone()
                .or_else(|| hosting_repository.clone()),
        )?;
        if config.package_command.is_none() && downloads.is_empty() {
            return Err(Error::invalid(
                "binary releases require package-command or download",
            ));
        }
        let package = BinaryPackage::new(
            &root,
            &root.join(&config.manifest),
            config.package_command.clone(),
            config
                .artifact_check_command
                .clone()
                .ok_or_else(|| Error::invalid("artifact-check-command is required"))?,
            config.assets.clone(),
            downloads,
            fetch,
        )?;
        let package = match config.tag_updates {
            TagUpdates::Commit => package,
            TagUpdates::None => package.without_writing_version(),
        };
        Arc::new(match &config.sbom {
            Some(SbomSource::Path(sbom)) => package.sbom(sbom),
            Some(SbomSource::Generate(generated)) => package.generated_sbom(
                generated,
                config
                    .containers
                    .iter()
                    .map(|container| (container.name(), container.images.clone()))
                    .collect(),
            ),
            None => package,
        })
    } else {
        if config.package_command.is_some() || config.artifact_check_command.is_some() {
            return Err(Error::invalid("binary commands require nonempty assets"));
        }
        if !config.download.is_empty() {
            return Err(Error::invalid(
                "download requires destinations = [\"github\"] and nonempty assets",
            ));
        }
        if config.github_only() {
            let package = CargoPackage::for_github_release(&root, root.join(&config.manifest))?;
            Arc::new(match config.tag_updates {
                TagUpdates::Commit => package,
                TagUpdates::None => package.without_writing_version(),
            })
        } else {
            if !config.assets.is_empty() {
                return Err(Error::invalid(
                    "binary asset configuration requires destinations = [\"github\"]",
                ));
            }
            let package = CargoPackage::from_manifest(root.join(&config.manifest))?
                .generated_files(config.generated_files.clone())?;
            let package = match &config.sbom {
                Some(SbomSource::Path(sbom)) => package.sbom(SbomSource::Path(root.join(sbom))),
                Some(SbomSource::Generate(generated)) => {
                    package.sbom(SbomSource::Generate(generated.in_directory(&root)))
                }
                None => package,
            };
            let package = match config.tag_updates {
                TagUpdates::Commit => package,
                // A channel build that publishes no crate can have any version.
                TagUpdates::None if github_only => package.without_writing_version(),
                TagUpdates::None => package.with_version_of_manifest(),
            };
            if config.crates.is_empty() {
                Arc::new(package)
            } else {
                if archive_option(&root, args.archive.clone()).is_some() {
                    return Err(Error::invalid(
                        "a release of several crates does not accept an archive override",
                    ));
                }
                Arc::new(crate::package::CrateSet::new(package, &config.crates)?)
            }
        }
    };
    let directory = cli
        .artifact_directory
        .as_ref()
        .or(config.artifact_directory.as_ref())
        .map(|path| root.join(path))
        .map(Ok)
        .unwrap_or_else(|| repository.artifact_directory())?;
    let store = Arc::new(DirectoryReleaseStore::new(directory)?);
    let mut workflow = if github_only {
        ReleaseWorkflow::github(repository.clone(), package, store)
    } else {
        ReleaseWorkflow::new(
            repository.clone(),
            package,
            publisher(&root, cli.test_registry.as_deref(), false)?,
            store,
        )
    };
    let mut history = GitHistory::new((*repository).clone());
    if channel.is_none() && config.branch_updates != BranchUpdates::Push {
        history = history.tag_only();
    }
    if matches!(config.workflow, Mode::Semantic) {
        workflow = workflow.semantic(Arc::new(history));
    } else if matches!(
        config.changelog_format(),
        ChangelogFormat::GithubReleaseNotes
    ) {
        let name = config
            .github_repository
            .as_ref()
            .or(hosting_repository.as_ref())
            .ok_or_else(|| Error::invalid("GitHub release notes require a GitHub repository"))?;
        if (cli.test_host.is_some() || cli.test_registry.is_some()) && cli.test_github_api.is_none()
        {
            return Err(Error::invalid(
                "simulated publication requires a loopback GitHub notes API",
            ));
        }
        let github = if let Some(endpoint) = &cli.test_github_api {
            GitHubReleaseHost::for_test_server(name, endpoint)?
        } else {
            GitHubReleaseHost::new(name)?
        };
        workflow =
            workflow.release_notes(Arc::new(GitHubReleaseNotes::new(Arc::new(history), github)));
    } else if channel.is_some() {
        workflow = workflow.release_notes(Arc::new(CommitNotes::new(Arc::new(history))));
    }
    if config.branch_updates == BranchUpdates::PullRequest {
        let name = config.github_repository_of(&root, &values)?.ok_or_else(|| {
            Error::invalid(
                "branch-updates = \"pull-request\" requires github-repository or a GitHub remote",
            )
        })?;
        let provider = match &cli.test_github_api {
            Some(endpoint) => GitHubReleaseHost::for_test_server(name, endpoint)?,
            None if cli.test_host.is_some() || cli.test_registry.is_some() => {
                return Err(Error::invalid(
                    "simulated publication requires a loopback GitHub API for pull requests",
                ));
            }
            None => GitHubReleaseHost::new(name)?,
        };
        workflow = workflow.pull_requests(crate::pull_request::ReleasePullRequests {
            provider: Arc::new(provider),
            base: branch.clone(),
        });
    }
    workflow.components.changelog = config.changelog_provider()?;
    let next = config.next()?;
    let verifier = config.verifier()?;
    workflow.components.changelog_path = config.changelog;
    workflow.components.clock = Arc::new(SystemClock::new(&config.timezone)?);
    workflow.components.validator = Arc::new(CommandValidator {
        commands: {
            let mut commands = phase_command("RCR_VALIDATE_COMMAND", None)?
                .map(|command| vec![command])
                .unwrap_or(config.validation);
            if let Some(command) = phase_command("RCR_TEST_COMMAND", None)? {
                commands.push(command);
            }
            commands
        },
    });
    workflow.components.next_version = Arc::new(next);
    workflow.components.verifier = Arc::new(verifier);
    workflow.components.branch_updates = config.branch_updates;
    workflow.components.floating_tags = config.floating_tags.unwrap_or_default();
    if let Some(channel) = channel.clone() {
        workflow = workflow.prerelease_channel(channel);
    }
    let values = |key: &str| std::env::var(key).ok();
    workflow.components.execution = if channel.is_some()
        && values("GITHUB_ACTIONS").as_deref() == Some("true")
        && values("GITHUB_EVENT_NAME").as_deref() == Some("workflow_run")
    {
        // Accept the workflow_run event only for a successful push run of a release branch here.
        crate::actions::guard(&values, &config.branches, true)?;
        Arc::new(
            crate::execution::GitHubExecutionProvider::from_environment(&branch).channel_build(),
        )
    } else {
        Arc::from(execution_provider(&branch))
    };
    if let Some(id) = cli.github_artifact_id {
        let preserver = match cli.test_artifact_api {
            Some(endpoint) => crate::actions::GitHubArtifacts::for_test_server(id, &endpoint)?,
            None => crate::actions::GitHubArtifacts::new(id)?,
        };
        workflow.components.preserver = Arc::new(if github_only {
            if binary {
                preserver.binary_assets()
            } else {
                preserver.source_only()
            }
        } else {
            preserver.crates(config.crates.clone()).sbom(sbom)
        });
    }
    if let Some(repository) = hosting_repository {
        // A release from another listed branch must not replace the latest release.
        workflow.components.host = Some(Arc::new(
            GitHubReleaseHost::new(&repository)?.latest(branch == default_branch),
        ));
    }
    if let Some(path) = cli.test_host {
        workflow.components.host = Some(Arc::new(crate::testing::SimulatedReleaseHost::new(
            root.join(path),
        )?));
    }
    if !config.containers.is_empty() {
        let inner =
            workflow.components.host.take().ok_or_else(|| {
                Error::invalid("container publication needs a GitHub release host")
            })?;
        let mut targets = Vec::new();
        for container in &config.containers {
            targets.push(
                crate::container::host::Target::new(
                    container.name(),
                    Arc::new(container_registry(
                        container,
                        cli.test_container_registry.as_deref(),
                    )?),
                    &container.images,
                )?
                .missing_variables(&container.missing_variables(|name| std::env::var(name).ok())),
            );
        }
        workflow.components.host = Some(Arc::new(
            crate::container::host::ContainerReleaseHost::new(inner, targets),
        ));
    }
    if !config.version_references.is_empty() || !config.release_references.is_empty() {
        let references = ReferenceEdits {
            root: root.clone(),
            version: config.version_references.clone(),
            release: config.release_references.clone(),
            updates: config.branch_updates,
        };
        workflow.hooks.prepare = workflow.hooks.prepare.with(references.clone());
        workflow.hooks.next = workflow.hooks.next.with(references);
    }
    if let Some(argv) = phase_command("RCR_PREPARE_COMMAND", config.prepare_command)? {
        workflow.hooks.prepare = workflow.hooks.prepare.with(EditCommand {
            root: root.clone(),
            argv,
        });
    }
    if let Some(argv) = phase_command("RCR_BUMP_COMMAND", config.bump_command)? {
        workflow.hooks.next = workflow.hooks.next.with(EditCommand {
            root: root.clone(),
            argv,
        });
    }
    let configured_publisher = if cli.test_registry.is_some() {
        None
    } else {
        config.publish_command
    };
    if let Some(argv) = phase_command("RCR_PUBLISH_COMMAND", configured_publisher)? {
        if !config.crates.is_empty() {
            return Err(Error::invalid(
                "a release of several crates does not accept publish-command",
            ));
        }
        workflow.components.publisher =
            Some(Arc::new(CommandPublisher {
                root: root.clone(),
                argv,
                inner: workflow.components.publisher.clone().ok_or_else(|| {
                    Error::invalid("GitHub-only publication forbids publish-command")
                })?,
            }));
    }
    if operation == "release" && std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
        workflow
            .observers
            .push(Arc::new(crate::execution::CommandCallbacks {
                root: root.clone(),
                success_command: config.success_command,
                failure_command: config.failure_command,
            }));
    }
    configure(&mut workflow)?;
    if let Some(path) = args.save_inputs {
        workflow.hooks.analyze = workflow.hooks.analyze.with(SaveInputs(root.join(path)));
    }
    let version = explicit.or_else(|| {
        captured
            .as_ref()
            .and_then(|inputs| inputs.version_override.clone())
    });
    let request = ReleaseRequest {
        version,
        captured,
        archive: archive_option(&root, args.archive),
    };
    macro_rules! result {
        ($output:expr) => {{
            let output = $output?;
            let archive = output.artifact();
            let pull_request = output.pull_request().map(|found| found.url.clone());
            let crates = match archive {
                Some(_) => workflow
                    .components
                    .package
                    .companions(workflow.components.store.directory(), output.release().version())?
                    .iter()
                    .map(|companion| companion.path().to_owned())
                    .collect(),
                None => Vec::new(),
            };
            let mut result = json!({
                "crates":crates,
                "operation":operation,"name":output.release().name(),"version":output.release().version(),
                "commit":output.commit(),"archive":archive.map(Artifact::path),"checksum":archive.map(Artifact::checksum),
                "sbom":archive.and_then(Artifact::sbom).map(crate::package::Sbom::path),
                "bundle":workflow.components.store.directory().join(format!("{}-{}.bundle", output.release().name(), output.release().version())),
                "captured":output.captured(),"next_version":output.next_version(),
                "development_commit":output.development_commit(),"verification":output.verification(),
                "floating_tags":output.floating_tags(),
            });
            if workflow.components.pull_requests.is_some() {
                result["pull_request"] = json!(pull_request);
            }
            Ok::<Value, Error>(result)
        }}
    }
    if operation == "prepare" {
        return result!(workflow.prepare(request));
    }
    let keep = channel
        .as_ref()
        .and_then(|channel| config.channels.get(channel.name()))
        .and_then(|declared| declared.keep);
    let retention = match keep {
        Some(keep) => Some((
            workflow.components.host.clone().ok_or_else(|| {
                Error::invalid(
                    "keep deletes older GitHub prereleases, which needs a GitHub repository",
                )
            })?,
            keep,
        )),
        None => None,
    };
    let mut output: Value = result!(workflow.release(request))?;
    if let (Some(channel), Some((host, keep))) = (&channel, retention) {
        output["removed"] = json!(remove_expired_builds(
            host.as_ref(),
            &repository,
            channel,
            keep
        )?);
    }
    Ok(output)
}

/// Deletes the GitHub prereleases and tags of `channel` beyond its newest `keep` builds.
///
/// Only a prerelease whose tag is exactly a build of the channel is deleted; crates.io versions stay.
fn remove_expired_builds(
    host: &dyn crate::hosting::ReleaseHost,
    repository: &Git,
    channel: &PrereleaseChannel,
    keep: u64,
) -> Result<Vec<String>> {
    let expired = channel.expired(&host.prerelease_tags()?, keep);
    for tag in &expired {
        // The release goes first, so a failure never leaves a release without its tag.
        host.remove_prerelease(tag).map_err(|error| {
            error.context(format!(
                "the build was published, but removing the older build {tag} failed; run again to retry"
            ))
        })?;
        // Without its release, a rerun no longer lists the tag, so say how to delete it.
        repository.delete_tag(tag).map_err(|error| {
            error.context(format!(
                "the build was published and the older prerelease {tag} deleted, but its tag was not; delete it with git push origin :refs/tags/{tag}"
            ))
        })?;
        eprintln!("Removed the older {} build {tag}", channel.name());
    }
    Ok(expired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::GitProject;
    use std::collections::BTreeMap;

    #[test]
    fn references_replace_every_captured_version_and_fail_without_a_match() -> Result {
        let project = GitProject::new(&[
            (
                "README.md",
                "rust-crate-release = \"0.1.0\"\r\nuses: dblock/rust-crate-release@v0.1.0\r\n  version: 0.1.0\r\n",
            ),
            ("OTHER.md", "version 0.1.0\n"),
        ])?;
        let root = project.root();
        fs::write(root.join("UNTRACKED.md"), "version 0.1.0\n")?;
        let reference = |pattern: &str| Reference {
            file: "README.md".into(),
            pattern: pattern.into(),
        };
        reference(r#"^rust-crate-release = "([^"]+)"$"#).update(root, &Version::new(1, 2, 3))?;
        reference(r"@v([0-9.]+)").update(root, &Version::new(1, 2, 3))?;
        reference(r"^\s+version: (.+)$").update(root, &Version::new(10, 0, 0))?;
        assert_eq!(
            fs::read_to_string(root.join("README.md"))?,
            "rust-crate-release = \"1.2.3\"\r\nuses: dblock/rust-crate-release@v1.2.3\r\n  version: 10.0.0\r\n"
        );
        let error = |reference: Reference| match reference.validate(root) {
            Ok(()) => reference
                .update(root, &Version::new(1, 0, 0))
                .unwrap_err()
                .to_string(),
            Err(error) => error.to_string(),
        };
        assert_eq!(
            error(reference("missing (\\d+)")),
            r"the pattern for README.md does not match: missing (\d+)"
        );
        assert_eq!(
            error(reference("(?:missing(x))?uses")),
            "the capture group of the pattern for README.md must take part in every match: (?:missing(x))?uses"
        );
        assert_eq!(
            error(reference("v([0-9]+)\\.([0-9]+)")),
            r"the pattern for README.md must have exactly one capture group: v([0-9]+)\.([0-9]+)"
        );
        assert_eq!(
            error(reference("version")),
            "the pattern for README.md must have exactly one capture group: version"
        );
        assert!(error(reference("(")).contains("is not a valid regular expression"));
        for file in ["", "../README.md", "/etc/hosts", "./README.md"] {
            assert!(
                error(Reference {
                    file: file.into(),
                    pattern: "(x)".into()
                })
                .contains("must be a relative path inside the project"),
                "{file:?}"
            );
        }
        let file_error = |file: &str| {
            error(Reference {
                file: file.into(),
                pattern: "version (.+)".into(),
            })
        };
        assert_eq!(
            file_error("MISSING.md"),
            "reference file MISSING.md must be a regular file"
        );
        assert_eq!(
            file_error("UNTRACKED.md"),
            "reference file UNTRACKED.md must be tracked by Git, so the release commit includes it"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("OTHER.md", root.join("LINK.md"))?;
            assert_eq!(
                file_error("LINK.md"),
                "reference file LINK.md must be a regular file"
            );
        }
        let invalid = root.join("rcr.toml");
        let load = |source: &str| -> String {
            fs::write(&invalid, source).unwrap();
            Configuration::load(root, None).unwrap_err().to_string()
        };
        assert!(
            load("[[version-references]]\nfile = \"README.md\"\npattern = \"no group\"\n")
                .contains("must have exactly one capture group")
        );
        let unknown =
            load("[[release-references]]\nfile = \"README.md\"\npattern = \"(x)\"\nextra = 1\n");
        assert!(unknown.contains("unknown field `extra`"), "{unknown}");
        assert_eq!(
            load("[[version-references]]\nfile = \"docs/[a\"\npattern = \"(x)\"\n"),
            "reference file docs/[a is not a valid glob: unclosed character class; missing ']'"
        );
        Ok(())
    }

    #[test]
    fn reference_globs_edit_tracked_files_that_the_pattern_matches() -> Result {
        let project = GitProject::new(&[
            ("package.json", "\"version\": \"0.1.0\"\n"),
            ("web/package.json", "\"version\": \"0.1.0\"\n"),
            ("web/app/package.json", "\"private\": true\n"),
            ("web/[id].json", "\"version\": \"0.1.0\"\n"),
            ("web/i.json", "\"version\": \"0.1.0\"\n"),
            ("web/app.yml", "\"version\": \"0.1.0\"\n"),
            (".github/workflows/release.yml", "\"version\": \"4.0.0\"\n"),
        ])?;
        const LATIN: &[u8] = b"\"version\": \"0.1.0\" \xe9\n";
        let root = project.root();
        fs::write(root.join("web/latin.json"), LATIN)?;
        crate::command::run(root, "git", &["add", "web/latin.json"])?;
        fs::create_dir(root.join("node_modules"))?;
        fs::write(
            root.join("node_modules/package.json"),
            "\"version\": \"0.1.0\"\n",
        )?;
        let update = |file: &str, version: u64| {
            let reference = Reference {
                file: file.into(),
                pattern: r#""version": "([^"]+)""#.into(),
            };
            reference.validate(root)?;
            reference.update(root, &Version::new(version, 0, 0))
        };
        let read = |file: &str| fs::read_to_string(root.join(file)).unwrap();
        let version = |version: u64| format!("\"version\": \"{version}.0.0\"\n");

        update("**/package.json", 1)?;
        assert_eq!(read("package.json"), version(1));
        assert_eq!(read("web/package.json"), version(1));
        assert_eq!(read("web/app/package.json"), "\"private\": true\n");
        assert!(read("node_modules/package.json").contains("0.1.0"));

        // `*` stays in one directory.
        update("*/package.json", 2)?;
        assert_eq!(read("package.json"), version(1));
        assert_eq!(read("web/package.json"), version(2));

        // An existing file with exactly this name wins over the glob.
        update("web/[id].json", 3)?;
        assert_eq!(read("web/[id].json"), version(3));
        assert!(read("web/i.json").contains("0.1.0"));

        // An alternative can be empty.
        update("{,web/}pack[a-b]ge.jso?", 5)?;
        assert_eq!(read("package.json"), version(5));
        assert_eq!(read("web/package.json"), version(5));

        // A file that is not UTF-8 is skipped.
        assert_eq!(fs::read(root.join("web/latin.json"))?, LATIN);
        update("web/*.json", 6)?;
        assert_eq!(read("web/package.json"), version(6));
        assert_eq!(fs::read(root.join("web/latin.json"))?, LATIN);

        let error = |file: &str| update(file, 4).unwrap_err().to_string();
        // The workflow has the released version already, so only the next version would change it.
        assert_eq!(
            error("**/*.yml"),
            "reference file **/*.yml sets a version in .github/workflows/release.yml, which the token of a workflow cannot push; use a glob that does not match it"
        );
        assert_eq!(read("web/app.yml"), "\"version\": \"0.1.0\"\n");
        assert_eq!(
            error(".github/workflows/release.yml"),
            "reference file .github/workflows/release.yml is a workflow, which the token of a workflow cannot push; remove the reference"
        );
        assert_eq!(read(".github/workflows/release.yml"), version(4));
        for file in ["*.toml", "node_modules/*.json"] {
            assert_eq!(
                error(file),
                format!("reference file {file} matches no file that Git tracks")
            );
        }
        assert_eq!(
            error("web/*/package.json"),
            r#"the pattern for web/*/package.json does not match in any file: "version": "([^"]+)""#
        );
        for (file, reason) in [
            (r"web\*.json", "it has a backslash; separate paths with /"),
            ("**package.json", "** must be a whole path segment"),
            ("web/**.json", "** must be a whole path segment"),
        ] {
            assert_eq!(
                error(file),
                format!("reference file {file} is not a valid glob: {reason}")
            );
        }
        assert!(error("../*.json").contains("must be a relative path inside the project"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("package.json", root.join("z.json"))?;
            crate::command::run(root, "git", &["add", "z.json"])?;
            assert_eq!(
                error("*.json"),
                "reference file z.json must be a regular file"
            );
            // Nothing is written when one of the files stops the release.
            assert_eq!(read("package.json"), version(5));
        }
        Ok(())
    }

    #[test]
    fn reference_globs_skip_deleted_files_but_not_those_outside_a_sparse_checkout() -> Result {
        let project = GitProject::new(&[
            ("docs/deleted é.md", "0.1.0\n"),
            ("docs/kept.md", "0.1.0\n"),
            ("web/app.md", "0.1.0\n"),
        ])?;
        let root = project.root();
        let update = |file: &str| {
            Reference {
                file: file.into(),
                pattern: "([0-9.]+)".into(),
            }
            .update(root, &Version::new(1, 0, 0))
        };
        let error = |file: &str| update(file).unwrap_err().to_string();

        fs::remove_file(root.join("docs/deleted é.md"))?;
        update("docs/*.md")?;
        assert_eq!(fs::read_to_string(root.join("docs/kept.md"))?, "1.0.0\n");
        assert!(!root.join("docs/deleted é.md").exists());
        assert!(update("docs/deleted é.md").is_err());
        assert_eq!(
            error("docs/deleted*.md"),
            "reference file docs/deleted*.md matches no file that Git tracks"
        );

        // Git doesn't list this one as deleted, and the release commit would keep its old version.
        crate::command::run(
            root,
            "git",
            &["update-index", "--skip-worktree", "web/app.md"],
        )?;
        fs::remove_file(root.join("web/app.md"))?;
        assert!(update("web/*.md").is_err());
        Ok(())
    }

    #[test]
    fn isolated_hosting_and_artifact_flags_cannot_accidentally_enable_production_publication()
    -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root().to_str().unwrap();
        for options in [
            vec!["--test-host", "isolated-host"],
            vec![
                "--test-artifact-api",
                "http://127.0.0.1:1",
                "--github-artifact-id",
                "123",
            ],
        ] {
            let mut args = vec!["rcr", "--root", root];
            args.extend(options);
            args.push("release");
            let cli = Cli::try_parse_from(args).unwrap();
            let error = run_with(cli, &|_| {
                panic!("isolated flags must fail before configuring publication")
            })
            .unwrap_err();
            assert!(error.to_string().contains("isolated"));
        }
        assert!(!project.root().join("isolated-host").exists());
        assert!(!project.root().join(".git/rcr").exists());
        Ok(())
    }

    #[test]
    fn floating_tags_are_a_nonempty_list_of_distinct_kinds() -> Result {
        use crate::git::FloatingTag;
        let project = GitProject::cargo_library()?;
        let root = project.root();
        let load = |source: &str| {
            fs::write(root.join("rcr.toml"), source).unwrap();
            Configuration::load(root, None)
        };
        assert_eq!(load("")?.floating_tags, None);
        assert_eq!(
            load("floating-tags = [\"major\", \"minor\"]\n")?.floating_tags,
            Some(vec![FloatingTag::Major, FloatingTag::Minor])
        );
        for tags in ["[]", "[\"major\", \"major\"]"] {
            assert_eq!(
                load(&format!("floating-tags = {tags}\n"))
                    .unwrap_err()
                    .to_string(),
                "floating-tags must list \"major\", \"minor\" or both, each once"
            );
        }
        assert!(load("floating-tags = [\"patch\"]\n").is_err());
        assert!(load("floating-tags = true\n").is_err());
        Ok(())
    }

    #[test]
    fn only_a_stable_version_has_an_image_index_for_each_repository() -> Result {
        use crate::container::archive;

        let config: Configuration = toml::from_str(
            "destinations = [\"github\", \"container\"]\nassets = [\"dist/*\"]\n[[containers]]\nregistry = \"ghcr.io\"\nrepository = \"owner/image\"\nimages = [\"*-amd64.tar\", \"*-arm64.tar\"]\n[[containers]]\nregistry = \"ghcr.io\"\nrepository = \"owner/small\"\nimages = [\"*-amd64.tar\"]\n",
        )
.unwrap();
        let amd64 = archive::tests::archive("amd64", &[b"layer"], false);
        let arm64 = archive::tests::archive("arm64", &[b"layer"], false);
        let directory = tempfile::tempdir()?;
        let files: [(&str, &[u8]); 4] = [
            ("image-amd64.tar", &amd64),
            ("image-arm64.tar", &arm64),
            ("notes.txt", b"notes"),
            ("sbom.cdx.json", b"{}"),
        ];
        let mut records = Vec::new();
        for (name, bytes) in files {
            fs::write(directory.path().join(name), bytes)?;
            records.push(json!({"filename": name, "size": bytes.len(), "checksum": crate::package::checksum(bytes)}));
        }
        let inventory = directory.path().join("image-1.2.3.assets.json");
        fs::write(
            &inventory,
            serde_json::to_vec(
                &json!({"name": "image", "version": "1.2.3", "commit": "a".repeat(40), "assets": records}),
            )?,
        )?;
        let artifact = Artifact::open_assets(&inventory)?;
        let indexes: Vec<_> = config
            .container_indexes(&Version::new(1, 2, 3), &artifact, Unmatched::Stop)?
            .into_iter()
            .map(|(container, index)| (container.name(), index.digest))
            .collect();
        let (amd64, arm64) = (archive::read(&amd64)?, archive::read(&arm64)?);
        assert_eq!(
            indexes,
            [
                (
                    "ghcr.io/owner/image".to_owned(),
                    archive::index(&[amd64.clone(), arm64])?.digest
                ),
                (
                    "ghcr.io/owner/small".to_owned(),
                    archive::index(&[amd64])?.digest
                ),
            ]
        );
        for version in ["1.2.3-rc.1", "1.2.3-next.4"] {
            assert!(
                config
                    .container_indexes(&version.parse()?, &artifact, Unmatched::Stop)?
                    .is_empty()
            );
        }

        // Nothing attached the SBOM of the configuration to the artifact.
        let every = |sbom: &str, pattern: &str| -> Result<Configuration> {
            Ok(toml::from_str(&format!(
                "destinations = [\"github\", \"container\"]\nassets = [\"dist/*\"]\n{sbom}[[containers]]\nregistry = \"ghcr.io\"\nrepository = \"owner/image\"\nimages = [\"{pattern}\"]\n"
            ))
            .unwrap())
        };
        let sbom = "sbom = { generate = \"cyclonedx\" }\n";
        let digest = |config: Configuration| -> Result<String> {
            Ok(
                config.container_indexes(&Version::new(1, 2, 3), &artifact, Unmatched::Stop)?[0]
                    .1
                    .digest
                    .clone(),
            )
        };
        assert_eq!(digest(every(sbom, "image-*")?)?, indexes[0].1);
        for (sbom, pattern, message) in [
            (
                sbom,
                "*.json",
                "image pattern *.json matches no release asset",
            ),
            ("", "*.json", "reading sbom.cdx.json"),
            ("", "*.assets.json", "matches no release asset"),
        ] {
            let error = digest(every(sbom, pattern)?).unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }

        // A release can be older than a pattern, so checking it needs only one that matches.
        let older = every("", "image-*\", \"*-riscv64.tar")?;
        let version = Version::new(1, 2, 3);
        assert_eq!(
            older.container_indexes(&version, &artifact, Unmatched::Ignore)?[0]
                .1
                .digest,
            indexes[0].1
        );
        let none = every("", "*-riscv64.tar")?;
        for error in [
            older.container_indexes(&version, &artifact, Unmatched::Stop),
            none.container_indexes(&version, &artifact, Unmatched::Ignore),
        ] {
            let error = error.unwrap_err().to_string();
            assert!(
                error.contains("image pattern *-riscv64.tar matches no release asset"),
                "{error}"
            );
        }
        Ok(())
    }

    #[test]
    fn an_sbom_needs_published_files_to_describe()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let load = |source: &str| {
            fs::write(directory.path().join("rcr.toml"), source)?;
            Configuration::load(directory.path(), None)
        };
        let sbom = "sbom = \"target/release.spdx.json\"\n";
        for accepted in [
            "destinations = [\"crates-io\", \"github\"]\n",
            "destinations = [\"github\"]\nassets = [\"dist/*\"]\n",
        ] {
            let config = load(&format!("{accepted}{sbom}"))?;
            assert_eq!(config.sbom_filename(), Some("release.spdx.json"));
        }
        for refused in [
            "destinations = [\"crates-io\"]\n",
            "destinations = [\"github\"]\n",
        ] {
            let error = load(&format!("{refused}{sbom}")).unwrap_err().to_string();
            assert!(error.contains("sbom needs destinations to list"), "{error}");
        }
        let error =
            load("destinations = [\"crates-io\", \"github\"]\nsbom = \"../release.spdx.json\"\n")
                .unwrap_err()
                .to_string();
        assert!(error.contains("inside the repository"), "{error}");
        for name in ["release..json", "release."] {
            let error = load(&format!(
                "destinations = [\"crates-io\", \"github\"]\nsbom = \"target/{name}\"\n"
            ))
            .unwrap_err()
            .to_string();
            assert!(error.contains("GitHub would change"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn a_generated_sbom_describes_every_kind_of_release()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let load = |source: &str| {
            fs::write(directory.path().join("rcr.toml"), source)?;
            Configuration::load(directory.path(), None)
        };
        let both = "destinations = [\"crates-io\", \"github\"]\n";
        let sbom = "sbom = { generate = \"cyclonedx\" }\n";
        for destinations in [both, "destinations = [\"github\"]\nassets = [\"dist/*\"]\n"] {
            let config = load(&format!("{destinations}{sbom}"))?;
            assert_eq!(config.sbom_filename(), Some("sbom.cdx.json"));
        }
        let include = |files: &str| {
            format!("{both}sbom = {{ generate = \"cyclonedx\", include = [{files}] }}\n")
        };
        load(&include("\"portal.cdx.json\", \"target/linked.cdx.json\""))?;
        for (refused, message) in [
            (
                format!("{both}sbom = {{ generate = \"spdx\" }}\n"),
                "sbom must be a path",
            ),
            (
                format!("{both}sbom = {{ generate = \"cyclonedx\", all = true }}\n"),
                "sbom must be a path",
            ),
            (include("\"../portal.cdx.json\""), "must be a path inside"),
            (
                include("\"a/portal.cdx.json\", \"b/portal.cdx.json\""),
                "two files with the name portal.cdx.json",
            ),
            (include("\"target/my portal.json\""), "cannot be the name"),
        ] {
            let error = load(&refused).unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }
        Ok(())
    }

    #[test]
    fn container_repositories_are_configured_as_a_list_and_validated() -> Result {
        let project = GitProject::cargo_library()?;
        let load = |source: &str| {
            fs::write(project.root().join("rcr.toml"), source)?;
            Configuration::load(project.root(), None)
        };
        let head = "destinations = [\"github\", \"container\"]\nassets = [\"dist/*\"]\n";
        let ghcr = "[[containers]]\nregistry = \"ghcr.io\"\nrepository = \"owner/image\"\nimages = [\"*-amd64.tar.gz\", \"*-arm64.tar.gz\"]\n";
        let acr = "[[containers]]\nregistry = \"example.azurecr.io\"\nrepository = \"image\"\nimages = [\"*.tar.gz\"]\nauth = \"variables\"\nusername-variable = \"ACR_USER\"\ntoken-variable = \"ACR_TOKEN\"\n";
        let config = load(&format!("{head}{ghcr}{acr}"))?;
        assert_eq!(
            config.destinations,
            [Destination::Github, Destination::Container]
        );
        let names: Vec<String> = config
            .containers
            .iter()
            .map(ContainerTarget::name)
            .collect();
        assert_eq!(names, ["ghcr.io/owner/image", "example.azurecr.io/image"]);
        assert_eq!(config.containers[0].auth, ContainerAuth::GithubToken);
        assert_eq!(config.containers[1].auth, ContainerAuth::Variables);
        assert_eq!(config.containers[0].images.len(), 2);
        for (source, message) in [
            (
                head.to_owned(),
                "exactly when rcr.toml has [[containers]] tables",
            ),
            (
                format!("destinations = [\"github\"]\n{ghcr}"),
                "exactly when rcr.toml has [[containers]] tables",
            ),
            (
                format!(
                    "destinations = [\"crates-io\", \"container\"]\nassets = [\"dist/*\"]\n{ghcr}"
                ),
                "needs destinations to list",
            ),
            (
                format!("destinations = [\"github\", \"container\"]\n{ghcr}"),
                "needs destinations to list",
            ),
            (
                format!("{head}{ghcr}{ghcr}"),
                "ghcr.io/owner/image is listed twice",
            ),
            (
                format!("{head}{ghcr}{}", ghcr.replace("ghcr.io", "GHCR.io")),
                "is listed twice",
            ),
            (
                format!("{head}{}", ghcr.replace("owner/image", "Owner/Image")),
                "is not a repository name",
            ),
            (
                format!("{head}{}", ghcr.replace("ghcr.io", "https://ghcr.io")),
                "is not a registry host",
            ),
            (
                format!("{head}{}", ghcr.replace("*-amd64.tar.gz", "[")),
                "image pattern [ is invalid",
            ),
            (
                format!(
                    "{head}{}",
                    ghcr.replace(
                        "images = [\"*-amd64.tar.gz\", \"*-arm64.tar.gz\"]",
                        "images = []"
                    )
                ),
                "needs images patterns",
            ),
            (
                format!("{head}{ghcr}username-variable = \"X\"\n"),
                "only with auth = \"variables\"",
            ),
            (
                format!(
                    "{head}{}",
                    acr.replace("token-variable = \"ACR_TOKEN\"\n", "")
                ),
                "needs username-variable and token-variable",
            ),
            (format!("{head}{ghcr}colour = \"red\"\n"), "unknown field"),
        ] {
            let error = load(&source).expect_err(&source);
            assert!(error.to_string().contains(message), "{source}: {error}");
        }
        Ok(())
    }

    #[test]
    fn container_credentials_come_from_the_named_variables_only_when_both_are_set() {
        let container = |auth, user: Option<&str>, token: Option<&str>| ContainerTarget {
            registry: "example.com".to_owned(),
            repository: "image".to_owned(),
            images: vec!["*".to_owned()],
            auth,
            username_variable: user.map(str::to_owned),
            token_variable: token.map(str::to_owned),
        };
        let unset = container(
            ContainerAuth::Variables,
            Some("RCR_TEST_CONTAINER_USER_UNSET"),
            Some("RCR_TEST_CONTAINER_TOKEN_UNSET"),
        );
        assert!(unset.credentials().is_none());
        // PATH is set in every environment this runs in.
        let set = container(ContainerAuth::Variables, Some("PATH"), Some("PATH"));
        assert!(set.credentials().is_some());
        let half = container(
            ContainerAuth::Variables,
            Some("PATH"),
            Some("RCR_TEST_CONTAINER_TOKEN_UNSET"),
        );
        assert!(half.credentials().is_none());
    }

    #[test]
    fn a_container_names_the_login_variables_that_are_not_set() {
        let container = |auth, user: Option<&str>, token: Option<&str>| ContainerTarget {
            registry: "ghcr.io".to_owned(),
            repository: "image".to_owned(),
            images: vec!["*".to_owned()],
            auth,
            username_variable: user.map(str::to_owned),
            token_variable: token.map(str::to_owned),
        };
        let variables = container(ContainerAuth::Variables, Some("USER"), Some("TOKEN"));
        let github = container(ContainerAuth::GithubToken, None, None);
        // `EMPTY` lists variables that are set without a value.
        for (target, set, empty, missing) in [
            (&variables, vec![], vec![], vec!["USER", "TOKEN"]),
            (&variables, vec!["USER"], vec!["TOKEN"], vec!["TOKEN"]),
            (&variables, vec!["TOKEN"], vec![], vec!["USER"]),
            (&variables, vec!["USER", "TOKEN"], vec![], vec![]),
            (
                &github,
                vec![],
                vec![],
                vec!["GITHUB_ACTOR", "GITHUB_TOKEN"],
            ),
            (
                &github,
                vec!["GITHUB_ACTOR"],
                vec!["GH_TOKEN"],
                vec!["GITHUB_TOKEN"],
            ),
            (&github, vec!["GITHUB_ACTOR", "GH_TOKEN"], vec![], vec![]),
            (
                &github,
                vec!["GITHUB_ACTOR", "GITHUB_TOKEN"],
                vec!["GH_TOKEN"],
                vec![],
            ),
        ] {
            let value = |name: &str| {
                if set.contains(&name) {
                    Some("value".to_owned())
                } else {
                    empty.contains(&name).then(String::new)
                }
            };
            assert_eq!(target.missing_variables(value), missing);
            // Without a missing variable there is a login, and the other way around.
            assert_eq!(target.credentials_from(value).is_some(), missing.is_empty());
        }
    }

    #[test]
    fn the_github_token_goes_only_to_ghcr_io() -> Result {
        let project = GitProject::cargo_library()?;
        let head = "destinations = [\"github\", \"container\"]\nassets = [\"dist/*\"]\n";
        let variables =
            "auth = \"variables\"\nusername-variable = \"USER\"\ntoken-variable = \"TOKEN\"\n";
        let load = |registry: &str, auth: &str| {
            let source = format!(
                "{head}[[containers]]\nregistry = \"{registry}\"\nrepository = \"owner/image\"\nimages = [\"*.tar.gz\"]\n{auth}"
            );
            fs::write(project.root().join("rcr.toml"), source)?;
            Configuration::load(project.root(), None)
        };
        let environment = |name: &str| Some(name.to_owned());
        for registry in ["ghcr.io", "GHCR.io"] {
            for auth in ["", "auth = \"github-token\"\n"] {
                let container = load(registry, auth)?.containers.remove(0);
                assert!(container.credentials_from(environment).is_some());
            }
        }
        for registry in [
            "example.azurecr.io",
            "docker.io",
            "ghrc.io",
            "ghcr.io.example.com",
            "containers.ghcr.io",
            "ghcr.io.",
            "ghcr.io:443",
            "ghcr.io:5000",
        ] {
            for auth in ["", "auth = \"github-token\"\n"] {
                let error = load(registry, auth).expect_err(registry).to_string();
                let expected = format!(
                    "container {registry}/owner/image can't send the GitHub token to {registry}, which isn't ghcr.io; set auth = \"variables\" with username-variable and token-variable."
                );
                assert!(error.contains(&expected), "{error}");
            }
            let mut container = load(registry, variables)?.containers.remove(0);
            assert!(container.credentials_from(environment).is_some());
            // A configuration built in code skips validation.
            container.auth = ContainerAuth::GithubToken;
            assert!(container.credentials_from(environment).is_none());
        }
        Ok(())
    }

    #[test]
    fn destinations_list_where_a_release_goes() -> Result {
        let project = GitProject::cargo_library()?;
        let load = |source: &str| {
            fs::write(project.root().join("rcr.toml"), source)?;
            Configuration::load(project.root(), None)
        };
        let default = load("")?;
        assert_eq!(
            default.destinations,
            [Destination::CratesIo, Destination::Github]
        );
        assert!(!default.github_only() && default.github_release());
        let both = load("destinations = [\"github\", \"crates-io\"]\n")?;
        assert!(!both.github_only() && both.github_release());
        let github = load("destinations = [\"github\"]\n")?;
        assert!(github.github_only() && github.github_release());
        let crates_io = load("destinations = [\"crates-io\"]\n")?;
        assert!(!crates_io.github_only() && !crates_io.github_release());
        assert_eq!(
            destination_list(&default.destinations),
            "[\"crates-io\", \"github\"]"
        );
        for (source, message) in [
            (
                "destinations = []\n",
                "destinations lists each destination once, such as [\"crates-io\", \"github\"], not []",
            ),
            (
                "destinations = [\"crates-io\", \"crates-io\"]\n",
                "destinations lists each destination once, such as [\"crates-io\", \"github\"], not [\"crates-io\", \"crates-io\"]",
            ),
        ] {
            assert_eq!(load(source).unwrap_err().to_string(), message, "{source}");
        }
        for (source, key) in [
            ("publication = [\"github\"]\n", "publication"),
            ("github-release = false\n", "github-release"),
            ("success = [\"notify\"]\n", "success"),
            ("failure = [\"notify\"]\n", "failure"),
            ("[[container]]\n", "container"),
            (
                "[channels.next]\npublication = [\"github\"]\n",
                "publication",
            ),
        ] {
            let message = load(source).unwrap_err().to_string();
            assert!(
                message.contains(&format!("unknown field `{key}`")),
                "{message}"
            );
        }
        Ok(())
    }

    #[test]
    fn downloads_require_binary_github_releases_and_replace_the_package_command() -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root().to_str().unwrap();
        let github = "destinations = [\"github\"]\ngithub-repository = \"owner/repo\"\n";
        let check = "artifact-check-command = [\"true\"]\nassets = [\"target/in/*\"]\n";
        let artifact = "[[download]]\nartifact = \"binary-*\"\ninto = \"target/in\"\n";
        for (config, message) in [
            (
                artifact.to_owned(),
                "download requires destinations = [\"github\"]",
            ),
            (
                format!("{github}{artifact}"),
                "download requires destinations = [\"github\"]",
            ),
            (
                format!("{github}{check}"),
                "require package-command or download",
            ),
            (
                format!("{github}{check}[[download]]\nartifact = \"a\"\ninto = \"/tmp\"\n"),
                "repository-relative",
            ),
            (
                format!("{github}{check}[[download]]\nrelease = \"v1\"\ninto = \"target/in\"\n"),
                "requires asset",
            ),
        ] {
            let file = project.temporary_directory().join("download.toml");
            fs::write(&file, &config)?;
            let cli = Cli::try_parse_from([
                "rcr",
                "--root",
                root,
                "--config",
                file.to_str().unwrap(),
                "prepare",
            ])
            .unwrap();
            let error = run_with(cli, &|_| panic!("invalid downloads must fail first"))
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{config}: {error}");
        }
        Ok(())
    }

    #[test]
    fn repository_defaults_use_actions_metadata_and_respect_explicit_overrides() -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root();
        let mut config = Configuration::load(root, None)?;
        assert_eq!(config.branch(root, &|_| None)?, "master");
        assert!(Configuration::load(root, Some(Path::new("missing.toml"))).is_err());
        let mut values: BTreeMap<String, String> = [
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_REPOSITORY", "consumer/widget"),
            ("RCR_DEFAULT_BRANCH", "main"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        assert_eq!(
            config.branch(root, &|key| values.get(key).cloned())?,
            "main"
        );
        assert_eq!(
            config.hosting_repository(root, &|key| values.get(key).cloned())?,
            Some("consumer/widget".into())
        );
        values.remove("RCR_DEFAULT_BRANCH");
        let event = project.temporary_directory().join("event.json");
        fs::write(&event, r#"{"repository":{"default_branch":"trunk"}}"#)?;
        values.insert("GITHUB_EVENT_PATH".into(), event.to_string_lossy().into());
        assert_eq!(
            config.branch(root, &|key| values.get(key).cloned())?,
            "trunk"
        );
        config.default_branch = "release".into();
        config.github_repository = Some("override/project".into());
        assert_eq!(
            config.branch(root, &|key| values.get(key).cloned())?,
            "release"
        );
        assert_eq!(
            config.hosting_repository(root, &|key| values.get(key).cloned())?,
            Some("override/project".into())
        );
        config.destinations = vec![Destination::CratesIo];
        assert_eq!(config.hosting_repository(root, &|_| None)?, None);
        Ok(())
    }

    #[test]
    fn tag_updates_none_needs_settings_that_change_no_file() -> Result {
        let project = GitProject::cargo_library()?;
        let load = |source: &str| -> Result<Configuration> {
            fs::write(project.root().join("rcr.toml"), source)?;
            Configuration::load(project.root(), None)
        };
        let github = "branch-updates = \"none\"\ndestinations = [\"github\"]\n";
        assert_eq!(load(github)?.tag_updates, TagUpdates::Commit);
        for source in [
            "",
            "workflow = \"semantic\"\nchangelog-format = \"disabled\"\n",
            "version-references = [{ file = \"README.md\", pattern = 'v(\\d+\\.\\d+\\.\\d+)' }]\n",
        ] {
            let config = load(&format!("{github}tag-updates = \"none\"\n{source}"))?;
            assert_eq!(config.tag_updates, TagUpdates::None);
        }
        let crates = load("branch-updates = \"none\"\ntag-updates = \"none\"\n")?;
        assert_eq!(crates.tag_updates, TagUpdates::None);
        assert!(load(&format!("{github}tag-updates = \"push\"\n")).is_err());
        for (source, message) in [
            (
                "destinations = [\"github\"]\n".to_owned(),
                "branch-updates must be \"none\"",
            ),
            (
                format!("{github}workflow = \"semantic\"\n"),
                "a generated changelog needs",
            ),
            (
                "branch-updates = \"none\"\nchannels.next.destinations = [\"crates-io\", \"github\"]\n"
                    .into(),
                "channel \"next\" publishes to crates.io",
            ),
        ] {
            let error = load(&format!("{source}tag-updates = \"none\"\n"))
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{error}");
        }
        Ok(())
    }

    #[test]
    fn branch_updates_select_a_mode_and_none_disables_the_next_version() -> Result {
        let project = GitProject::cargo_library()?;
        let load = |source: &str| -> Result<Configuration> {
            fs::write(project.root().join("rcr.toml"), source)?;
            Configuration::load(project.root(), None)
        };
        assert_eq!(load("")?.branch_updates, BranchUpdates::Push);
        assert_eq!(
            load("branch-updates = \"push\"\n")?.next()?,
            NextVersion::Patch
        );
        for source in ["", "next-version = \"disabled\"\n"] {
            let config = load(&format!("branch-updates = \"none\"\n{source}"))?;
            assert_eq!(config.branch_updates, BranchUpdates::None);
            assert_eq!(config.next()?, NextVersion::Disabled);
        }
        for next in ["patch", "minor", "0.2.0"] {
            let error = load(&format!(
                "branch-updates = \"none\"\nnext-version = \"{next}\"\n"
            ))
            .unwrap_err()
            .to_string();
            assert!(error.contains("next-version must be disabled"), "{error}");
        }
        let config = load("branch-updates = \"pull-request\"\n")?;
        assert_eq!(config.branch_updates, BranchUpdates::PullRequest);
        assert_eq!(config.next()?, NextVersion::Patch);
        for source in ["branch-updates = \"pr\"\n", "branch-updates = true\n"] {
            assert!(load(source).is_err(), "{source}");
        }
        Ok(())
    }

    #[test]
    fn listed_branches_replace_the_default_branch_and_reject_other_checkouts() -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root();
        let mut config = Configuration::load(root, None)?;
        assert!(config.branches.is_empty());
        crate::command::run(root, "git", &["switch", "--create", "1-2-stable"])?;
        // Without a list, the default branch is selected whatever is checked out.
        assert_eq!(config.release_branch(root, "master")?, "master");
        config.branches = vec!["master".into(), "1-2-stable".into()];
        assert_eq!(config.release_branch(root, "master")?, "1-2-stable");
        crate::command::run(root, "git", &["switch", "master"])?;
        assert_eq!(config.release_branch(root, "master")?, "master");
        config.branches = vec!["1-2-stable".into()];
        let error = config.release_branch(root, "master").unwrap_err();
        assert!(error.to_string().contains("listed in branches"));
        config.branches = vec!["*".into(), "mast*".into(), "master-extra".into()];
        assert!(config.release_branch(root, "master").is_err());
        for (source, message) in [
            ("branches = [\"\"]\n", "nonempty branch names"),
            (
                "workflow = \"semantic\"\nbranches = [\"master\"]\n",
                "semantic releases do not accept branches",
            ),
            (
                "workflow = \"semantic\"\nnext-version = \"2.0.0-rc.1\"\n",
                "semantic releases do not accept a prerelease next-version",
            ),
            ("crates = [\"\"]\n", "crates lists an invalid package name"),
            (
                "workflow = \"semantic\"\ncrates = [\"core\"]\n",
                "crates needs the numeric workflow",
            ),
            (
                "destinations = [\"github\"]\ncrates = [\"core\"]\n",
                "crates.io publication",
            ),
            (
                "publish-command = [\"publish\"]\ncrates = [\"core\"]\n",
                "without publish-command",
            ),
        ] {
            fs::write(root.join("rcr.toml"), source)?;
            let error = Configuration::load(root, None).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
        fs::write(root.join("rcr.toml"), "branches = [\"1-2-stable\"]\n")?;
        assert_eq!(Configuration::load(root, None)?.branches, ["1-2-stable"]);
        Ok(())
    }

    #[test]
    fn channel_builds_use_the_releases_of_the_tested_branch_with_tag_only_releases() -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root();
        let event = project.temporary_directory().join("event.json");
        let tested = |branch: &str| {
            let run = json!({"workflow_run": {"head_branch": branch}});
            fs::write(&event, run.to_string())
        };
        let mut config = Configuration::load(root, None)?;
        config.default_branch = "master".into();
        let local = |_: &str| None;
        let run = |key: &str| match key {
            "GITHUB_EVENT_NAME" => Some("workflow_run".into()),
            "GITHUB_EVENT_PATH" => Some(event.display().to_string()),
            "GITHUB_REF" => Some("refs/heads/master".into()),
            _ => None,
        };
        let dispatch = |key: &str| (key == "GITHUB_REF").then(|| "refs/heads/1-2-stable".into());
        tested("1-2-stable")?;
        crate::command::run(root, "git", &["switch", "--create", "1-2-stable"])?;
        config.branches = vec!["master".into(), "1-2-stable".into()];
        // A build that a release pushes to the branch takes nothing from the branch here.
        assert_eq!(config.channel_branch(root, &run)?, "master");
        config.branch_updates = BranchUpdates::None;
        assert_eq!(config.channel_branch(root, &local)?, "1-2-stable");
        crate::command::run(root, "git", &["switch", "--detach", "HEAD"])?;
        assert_eq!(config.channel_branch(root, &run)?, "1-2-stable");
        assert_eq!(config.channel_branch(root, &dispatch)?, "1-2-stable");
        tested("topic")?;
        for error in [
            config.channel_branch(root, &run).unwrap_err(),
            config.channel_branch(root, &local).unwrap_err(),
        ] {
            assert!(error.to_string().contains("listed in branches"), "{error}");
        }
        config.branches.clear();
        assert_eq!(config.channel_branch(root, &run)?, "master");
        Ok(())
    }

    #[test]
    fn next_version_names_the_part_to_increase() -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root();
        for (value, expected) in [
            ("patch", NextVersion::Patch),
            ("minor", NextVersion::Minor),
            ("major", NextVersion::Major),
            ("disabled", NextVersion::Disabled),
        ] {
            fs::write(
                root.join("rcr.toml"),
                format!("next-version = \"{value}\"\n"),
            )?;
            let next = Configuration::load(root, None)?.next()?;
            assert_eq!(next, expected, "{value}");
        }
        fs::write(root.join("rcr.toml"), "next-version = \"huge\"\n")?;
        let error = Configuration::load(root, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("patch, minor, major, disabled, or SemVer"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn retention_deletes_older_builds_release_first_and_says_what_failed() -> Result {
        use crate::hosting::ReleaseHost;
        let project = GitProject::cargo_library()?;
        let root = project.root();
        let git = Git::new(root, "master", "origin")?;
        let host =
            crate::testing::SimulatedReleaseHost::new(project.temporary_directory().join("host"))?;
        let tags = ["v0.1.0-next.1", "v0.1.0-next.2", "v0.1.0-next.3", "v0.1.0"];
        for tag in tags {
            crate::command::run(root, "git", &["tag", tag])?;
            crate::command::run(root, "git", &["push", "origin", tag])?;
            let directory = project.temporary_directory().join("host").join(tag);
            fs::create_dir_all(&directory)?;
            fs::write(
                directory.join("release.json"),
                json!({"prerelease": tag.contains("-next.")}).to_string(),
            )?;
        }
        let next = PrereleaseChannel::new("next")?;
        let removed = remove_expired_builds(&host, &git, &next, 1)?;
        assert_eq!(removed, ["v0.1.0-next.2", "v0.1.0-next.1"]);
        for tag in removed {
            assert_eq!(git.remote_tag(&tag)?, None);
            assert_eq!(git.local_tag(&tag)?, None);
            assert!(
                !project
                    .temporary_directory()
                    .join("host")
                    .join(&tag)
                    .exists()
            );
        }
        for tag in ["v0.1.0-next.3", "v0.1.0"] {
            assert!(git.remote_tag(tag)?.is_some());
        }
        assert!(host.remove_prerelease("../host").is_err());
        assert!(
            host.remove_prerelease("v0.1.0")
                .unwrap_err()
                .to_string()
                .contains("not a prerelease")
        );

        // A release that can't be deleted keeps its tag, and the error says the build was published.
        struct Refusing;
        impl ReleaseHost for Refusing {
            fn publish(
                &self,
                _: &crate::release::Release,
                _: &str,
                _: &str,
                _: &Artifact,
            ) -> Result {
                Err(Error::invalid("unused"))
            }
            fn prerelease_tags(&self) -> Result<Vec<String>> {
                Ok(vec!["v0.1.0-next.3".into(), "v0.1.0-next.4".into()])
            }
            fn remove_prerelease(&self, _: &str) -> Result {
                Err(Error::invalid("refused"))
            }
        }
        let error = remove_expired_builds(&Refusing, &git, &next, 1)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("the build was published, but removing the older build v0.1.0-next.3 failed; run again to retry"),
            "{error}"
        );
        assert!(git.remote_tag("v0.1.0-next.3")?.is_some());
        Ok(())
    }

    #[test]
    fn channels_are_declared_and_selected_by_the_version() -> Result {
        let project = GitProject::cargo_library()?;
        let root = project.root();
        for (source, message) in [
            (
                "[channels.Next]\n",
                "lowercase letters, digits, and hyphens",
            ),
            ("[channels.patch]\n", "reserved version word"),
            ("[channels.next]\nkeep = \"all\"\n", "invalid type"),
            ("[channels.next]\nretain = 2\n", "unknown field"),
            (
                "[channels.next]\ndestinations = [\"crates-io\", \"github\"]\nkeep = 3\n",
                "channel \"next\" publishes to crates.io, whose versions point at their build tags, so it keeps every build; remove keep",
            ),
            (
                "[channels.next]\nkeep = 0\n",
                "channel \"next\" needs keep = 1 or more, the number of newest builds to keep; leave keep out to keep every build",
            ),
            (
                "[channels.next]\ndestinations = [\"crates-io\"]\n",
                "channel \"next\" publishes GitHub prereleases: destinations = [\"github\"], the default, or [\"crates-io\", \"github\"], not [\"crates-io\"]",
            ),
            ("[channels.next]\ndestinations = []\n", "not []"),
            (
                "[channels.next]\ndestinations = [\"github\", \"github\"]\n",
                "not [\"github\", \"github\"]",
            ),
            (
                "destinations = [\"github\"]\n[channels.next]\ndestinations = [\"crates-io\", \"github\"]\n",
                "channel \"next\" publishes to crates.io, which needs crates-io in destinations",
            ),
            (
                "[channels.next]\ndestinations = [\"registry\"]\n",
                "unknown variant",
            ),
            (
                "workflow = \"semantic\"\n[channels.next]\n",
                "needs the numeric workflow",
            ),
        ] {
            fs::write(root.join("rcr.toml"), source)?;
            let error = Configuration::load(root, None).unwrap_err();
            assert!(error.to_string().contains(message), "{source}: {error}");
        }
        let request = |value: &str| value.parse::<VersionRequest>();
        assert_eq!(request("next")?, VersionRequest::Channel("next".into()));
        assert_eq!(request("1.2.0-rc.1")?.to_string(), "1.2.0-rc.1");
        assert!(
            request("Next")
                .unwrap_err()
                .to_string()
                .contains("SemVer version such as 1.2.3")
        );
        // Without declarations, a channel name fails and says how to declare it.
        fs::write(root.join("rcr.toml"), "")?;
        let config = Configuration::load(root, None)?;
        let error = config
            .resolve(Some(&request("next")?))
            .unwrap_err()
            .to_string();
        assert!(error.contains("declare it with [channels.next]"), "{error}");
        // An empty declaration is a GitHub-only channel.
        fs::write(
            root.join("rcr.toml"),
            "[channels.next]\n[channels.nightly]\ndestinations = [\"github\"]\n",
        )?;
        let config = Configuration::load(root, None)?;
        assert_eq!(config.channels["next"], Channel::default());
        assert_eq!(config.channels["next"].keep, None);
        let next = PrereleaseChannel::new("next")?;
        assert!(!config.channel_publishes_crates(&next));
        // A channel may also publish its builds to crates.io, in either order.
        for destinations in ["[\"crates-io\", \"github\"]", "[\"github\", \"crates-io\"]"] {
            fs::write(
                root.join("rcr.toml"),
                format!("[channels.next]\ndestinations = {destinations}\n"),
            )?;
            assert!(Configuration::load(root, None)?.channel_publishes_crates(&next));
        }
        fs::write(root.join("rcr.toml"), "[channels.next]\nkeep = 5\n")?;
        assert_eq!(
            Configuration::load(root, None)?.channels["next"].keep,
            Some(5)
        );
        fs::write(
            root.join("rcr.toml"),
            "[channels.next]\n[channels.nightly]\ndestinations = [\"github\"]\n",
        )?;
        let config = Configuration::load(root, None)?;
        assert_eq!(config.resolve(None)?, (None, None));
        assert_eq!(
            config.resolve(Some(&request("next")?))?,
            (None, Some(next.clone()))
        );
        let error = config
            .resolve(Some(&request("beta")?))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("declared channels: next, nightly"),
            "{error}"
        );
        // An exact build version of a declared channel is that channel's build; other versions are releases.
        let build = Version::parse("0.2.0-next.4")?;
        assert_eq!(
            config.resolve(Some(&VersionRequest::Version(build.clone())))?,
            (Some(build), Some(next))
        );
        let candidate = Version::parse("0.2.0-rc.1")?;
        assert_eq!(
            config.resolve(Some(&VersionRequest::Version(candidate.clone())))?,
            (Some(candidate), None)
        );
        Ok(())
    }

    #[test]
    fn local_repository_inference_uses_the_configured_remote_without_actions_environment() -> Result
    {
        let project = GitProject::cargo_library()?;
        crate::command::run(
            project.root(),
            "git",
            &["remote", "rename", "origin", "upstream"],
        )?;
        fs::write(project.root().join("rcr.toml"), "remote = \"upstream\"\n")?;
        let config = Configuration::load(project.root(), None)?;
        let values = |key: &str| match key {
            "RCR_DEFAULT_BRANCH" => Some("not-the-default".into()),
            "GITHUB_REPOSITORY" => Some("not-the/project".into()),
            _ => None,
        };
        assert_eq!(config.branch(project.root(), &values)?, "master");
        assert_eq!(config.hosting_repository(project.root(), &values)?, None);
        crate::command::run(
            project.root(),
            "git",
            &[
                "remote",
                "set-url",
                "upstream",
                "git@github.com:acme/widget.git",
            ],
        )?;
        assert_eq!(
            config.hosting_repository(project.root(), &values)?,
            Some("acme/widget".into())
        );
        let enterprise = |key: &str| match key {
            "GITHUB_ACTIONS" => Some("true".into()),
            "GITHUB_SERVER_URL" => Some("https://github.example.com".into()),
            "GITHUB_REPOSITORY" => Some("not-the/project".into()),
            _ => None,
        };
        assert_eq!(
            config.hosting_repository(project.root(), &enterprise)?,
            Some("acme/widget".into())
        );
        Ok(())
    }

    #[test]
    fn hosting_inference_accepts_only_literal_github_repository_urls() -> Result {
        for remote in [
            "https://github.com/acme/widget",
            "https://github.com/acme/widget.git",
            "git@github.com:acme/widget.git",
            "ssh://git@github.com/acme/widget.git",
            "git://github.com/acme/widget.git",
        ] {
            assert_eq!(repository_from_remote(remote)?, Some("acme/widget".into()));
        }
        for remote in [
            "/tmp/remote.git",
            "https://gitlab.com/acme/widget.git",
            "git@github.example.com:acme/widget.git",
            "https://github.com.example.com/acme/widget.git",
            "https://github.com/acme/widget?query",
            "https://github.com/acme/widget#fragment",
        ] {
            assert_eq!(repository_from_remote(remote)?, None);
        }
        for remote in [
            "https://github.com/acme",
            "https://github.com/acme/widget/extra",
            "git@github.com:acme/widget%2fother.git",
        ] {
            assert!(repository_from_remote(remote).is_err());
        }
        Ok(())
    }
}
