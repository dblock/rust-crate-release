#![doc = include_str!("../docs/releases.md")]

use crate::changelog::{AutomaticChangelog, Changelog, GeneratedChangelog, NoChangelog};
use crate::channel::PrereleaseChannel;
use crate::command;
use crate::execution::{ExecutionContext, ExecutionProvider, LocalExecutionProvider, StepOutcome};
use crate::git::{BranchUpdates, FloatingTag, ReleaseRepository, RepositoryState, TagUpdates};
use crate::hooks::LifecycleHooks;
use crate::hosting::{ReleaseHost, ReleaseNotes};
use crate::package::{Artifact, PackageProject};
use crate::pull_request::{Proposal, PullRequest, ReleasePullRequests, release_branch};
use crate::registry::PackagePublisher;
use crate::semantic::{SemanticDecision, SemanticHistory, SemanticRelease};
use crate::store::{Phase, ReleaseReceipt, ReleaseStore, Verification};
use crate::{Error, Release, Result, RunOptions, Step, Workflow, WorkflowObserver};
use chrono::Utc;
use chrono_tz::Tz;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub trait ReleaseClock: Send + Sync {
    fn date(&self) -> Result<String>;
}

#[derive(Clone, Debug)]
pub struct SystemClock(Tz);

impl SystemClock {
    pub fn new(timezone: &str) -> Result<Self> {
        Ok(Self(timezone.parse().map_err(|_| {
            Error::invalid("unknown IANA release timezone")
        })?))
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self(chrono_tz::UTC)
    }
}

impl ReleaseClock for SystemClock {
    fn date(&self) -> Result<String> {
        Ok(Utc::now()
            .with_timezone(&self.0)
            .format("%Y/%m/%d")
            .to_string())
    }
}

pub trait DevelopmentVersionPolicy: Send + Sync {
    fn next(&self, release: &Release) -> Result<Option<Version>>;
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum NextVersion {
    #[default]
    Patch,
    /// The next minor version, `1.3.0` after `1.2.4`.
    Minor,
    /// The next major version, `2.0.0` after `1.2.4`.
    Major,
    Disabled,
    Exact(Version),
}

impl DevelopmentVersionPolicy for NextVersion {
    fn next(&self, release: &Release) -> Result<Option<Version>> {
        let next = match self {
            Self::Disabled => return Ok(None),
            Self::Exact(version) => version.clone(),
            Self::Patch if release.is_prerelease() => next_prerelease(release.version())?,
            Self::Patch => Version::new(
                release.version().major,
                release.version().minor,
                release
                    .version()
                    .patch
                    .checked_add(1)
                    .ok_or_else(|| Error::invalid("next version overflows SemVer"))?,
            ),
            Self::Minor => Version::new(
                release.version().major,
                release
                    .version()
                    .minor
                    .checked_add(1)
                    .ok_or_else(|| Error::invalid("next version overflows SemVer"))?,
                0,
            ),
            Self::Major => Version::new(
                release
                    .version()
                    .major
                    .checked_add(1)
                    .ok_or_else(|| Error::invalid("next version overflows SemVer"))?,
                0,
                0,
            ),
        };
        if next <= *release.version() || !next.build.is_empty() {
            return Err(Error::invalid(
                "next version must be increasing and have no build metadata",
            ));
        }
        Ok(Some(next))
    }
}

/// The next prerelease of the same version: `1.2.0-rc.1` becomes `1.2.0-rc.2`.
///
/// A prerelease whose last identifier is not a number gains one: `1.2.0-beta` becomes `1.2.0-beta.1`.
fn next_prerelease(version: &Version) -> Result<Version> {
    let pre = version.pre.as_str();
    let (stem, last) = pre.rsplit_once('.').unwrap_or(("", pre));
    let pre = match last.parse::<u64>() {
        // A leading zero is not a SemVer number, so `1.2.0-rc.01` cannot occur.
        Ok(number) => {
            let number = number
                .checked_add(1)
                .ok_or_else(|| Error::invalid("next version overflows SemVer"))?;
            if stem.is_empty() {
                number.to_string()
            } else {
                format!("{stem}.{number}")
            }
        }
        Err(_) => format!("{pre}.1"),
    };
    let mut next = version.clone();
    next.pre = semver::Prerelease::new(&pre)?;
    Ok(next)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValidationStage {
    Source,
    Development,
}

pub struct ValidationInput<'a> {
    pub release: &'a Release,
    pub stage: ValidationStage,
    pub package: &'a dyn PackageProject,
    pub archive: Option<&'a Path>,
}

pub trait ReleaseValidator: Send + Sync {
    fn validate(&self, input: ValidationInput<'_>, execution: &ExecutionContext) -> Result;
}

#[derive(Clone, Debug)]
pub struct CommandValidator {
    pub commands: Vec<Vec<String>>,
}

impl Default for CommandValidator {
    fn default() -> Self {
        Self {
            commands: [
                vec!["cargo", "fmt", "--all", "--", "--check"],
                vec!["cargo", "test", "--locked"],
                vec![
                    "cargo",
                    "clippy",
                    "--locked",
                    "--all-targets",
                    "--",
                    "-D",
                    "warnings",
                ],
            ]
            .into_iter()
            .map(|command| command.into_iter().map(str::to_owned).collect())
            .collect(),
        }
    }
}

impl ReleaseValidator for CommandValidator {
    fn validate(&self, input: ValidationInput<'_>, _: &ExecutionContext) -> Result {
        if self.commands.is_empty() {
            return Err(Error::invalid(
                "at least one validation command is required",
            ));
        }
        let archive = input
            .archive
            .filter(|_| input.stage == ValidationStage::Source)
            .map(|path| {
                path.to_str()
                    .ok_or_else(|| Error::invalid("archive path must be UTF-8"))
            })
            .transpose()?;
        let version = input.release.version().to_string();
        let mut environment: Vec<_> = archive
            .into_iter()
            .map(|path| ("CRATE_ARCHIVE", path))
            .collect();
        // The checkout has the next development version by then, not the released one.
        if input.stage == ValidationStage::Source {
            environment.push(("RCR_RELEASE_VERSION", &version));
        }
        for command in &self.commands {
            let (program, args) = command
                .split_first()
                .filter(|(program, _)| !program.is_empty())
                .ok_or_else(|| Error::invalid("validation command must not be empty"))?;
            eprintln!("> {}", command.join(" "));
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            let output = command::run_with_env_and_remove(
                input.package.root(),
                program,
                &args,
                &environment,
                &["CRATE_ARCHIVE", "RCR_RELEASE_VERSION"],
            )?;
            std::io::stderr().write_all(&output.stdout)?;
            std::io::stderr().write_all(&output.stderr)?;
        }
        Ok(())
    }
}

pub trait ArtifactPreserver: Send + Sync {
    fn preserve(
        &self,
        release: &Release,
        directory: &Path,
        execution: &dyn ExecutionProvider,
    ) -> Result;
}

#[derive(Clone, Debug, Default)]
pub struct LocalArtifacts;

impl ArtifactPreserver for LocalArtifacts {
    fn preserve(&self, _: &Release, _: &Path, execution: &dyn ExecutionProvider) -> Result {
        if execution.metadata().platform == "github" {
            return Err(Error::invalid(
                "GitHub publication requires a durable artifact uploader before registry mutation",
            ));
        }
        Ok(())
    }
}

pub trait ReleaseVerifier: Send + Sync {
    fn verify(
        &self,
        release: &Release,
        artifact: &Artifact,
        publisher: &dyn PackagePublisher,
    ) -> Result<Verification>;
    /// Waits until the registry lists the archive's version and checksum, without downloading it.
    ///
    /// A release of several crates waits for each crate before it publishes the crates that depend on it.
    fn indexed(
        &self,
        release: &Release,
        artifact: &Artifact,
        publisher: &dyn PackagePublisher,
    ) -> Result<Verification> {
        self.verify(release, artifact, publisher)
    }
}

#[derive(Clone, Debug)]
pub struct RegistryVerifier {
    attempts: usize,
    delay: Duration,
}

impl RegistryVerifier {
    pub fn new(attempts: usize, delay: Duration) -> Result<Self> {
        if !(1..=60).contains(&attempts) || delay > Duration::from_secs(60) {
            return Err(Error::invalid("verification retries must be bounded"));
        }
        Ok(Self { attempts, delay })
    }
}

impl Default for RegistryVerifier {
    fn default() -> Self {
        Self {
            attempts: 6,
            delay: Duration::from_secs(5),
        }
    }
}

impl ReleaseVerifier for RegistryVerifier {
    fn verify(
        &self,
        release: &Release,
        artifact: &Artifact,
        publisher: &dyn PackagePublisher,
    ) -> Result<Verification> {
        self.verify_archive(release.name(), release.version(), artifact, publisher)
    }

    fn indexed(
        &self,
        release: &Release,
        artifact: &Artifact,
        publisher: &dyn PackagePublisher,
    ) -> Result<Verification> {
        for attempt in 1..=self.attempts {
            if let Some(published) = publisher.lookup(release.name(), release.version())? {
                if published.checksum != artifact.checksum() {
                    return Err(Error::invalid(
                        "published identity or checksum conflicts with release",
                    ));
                }
                return Ok(Verification::Verified {
                    checksum: artifact.checksum().into(),
                });
            }
            if attempt < self.attempts {
                std::thread::sleep(self.delay);
            }
        }
        Ok(Verification::NotVisible {
            attempts: self.attempts,
        })
    }
}

impl RegistryVerifier {
    /// Verifies an explicit released identity without inspecting a checkout.
    pub fn verify_archive(
        &self,
        name: &str,
        version: &Version,
        artifact: &Artifact,
        publisher: &dyn PackagePublisher,
    ) -> Result<Verification> {
        if artifact.is_binary() {
            return Err(Error::invalid(
                "binary assets require hosting verification, not a Cargo registry",
            ));
        }
        artifact.verify()?;
        if artifact.name() != name || artifact.version() != version {
            return Err(Error::invalid(
                "archive identity differs from explicit release",
            ));
        }
        for attempt in 1..=self.attempts {
            if let Some(published) = publisher.lookup(name, version)? {
                if published.name != name
                    || &published.version != version
                    || published.checksum != artifact.checksum()
                {
                    return Err(Error::invalid(
                        "published identity or checksum conflicts with release",
                    ));
                }
                if publisher.download(name, version)? != artifact.validated_bytes()? {
                    return Err(Error::invalid(
                        "published archive bytes differ from retained release",
                    ));
                }
                return Ok(Verification::Verified {
                    checksum: artifact.checksum().into(),
                });
            }
            if attempt < self.attempts {
                std::thread::sleep(self.delay);
            }
        }
        Ok(Verification::NotVisible {
            attempts: self.attempts,
        })
    }
}

/// Explicit captured inputs, not a workflow descriptor or completion journal.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturedInputs {
    pub name: String,
    pub manifest_version: Version,
    pub source_commit: String,
    pub remote_source: String,
    pub source_date_epoch: i64,
    pub date: String,
    pub version_override: Option<Version>,
    pub semantic: Option<SemanticDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    /// The prerelease channel build version, such as `0.2.0-next.14`, selected once before edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_version: Option<Version>,
}

#[derive(Clone, Debug, Default)]
pub struct ReleaseRequest {
    pub version: Option<Version>,
    pub captured: Option<CapturedInputs>,
    pub archive: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Captured {
    inputs: CapturedInputs,
    repository: RepositoryState,
    actual_version: Version,
    /// The release commit of a rerun from its source commit, which the checkout moves to after analysis.
    released: Option<String>,
    archive: Option<PathBuf>,
    /// The commit that the run started at, which a release through a pull request returns to.
    start: String,
}

impl Captured {
    pub fn inputs(&self) -> &CapturedInputs {
        &self.inputs
    }
}

#[derive(Clone, Debug)]
struct RunData {
    source_date_epoch: i64,
    capture: Captured,
    release: Release,
    notes: String,
    tree: Option<String>,
    commit: Option<String>,
    artifact: Option<Artifact>,
    next: Option<Version>,
    development_commit: Option<String>,
    verification: Verification,
    development: bool,
    floating_tags: Vec<String>,
    pull_request: Option<PullRequest>,
}

macro_rules! states {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Clone, Debug)]
        pub struct $name(RunData);
        impl $name {
            pub fn release(&self) -> &Release { &self.0.release }
            pub fn captured(&self) -> &CapturedInputs { &self.0.capture.inputs }
            pub fn notes(&self) -> &str { &self.0.notes }
            pub fn commit(&self) -> Option<&str> { self.0.commit.as_deref() }
            pub fn artifact(&self) -> Option<&Artifact> { self.0.artifact.as_ref() }
            pub fn verification(&self) -> &Verification { &self.0.verification }
            pub fn development_commit(&self) -> Option<&str> { self.0.development_commit.as_deref() }
            /// The floating tags that this run left at the release commit.
            pub fn floating_tags(&self) -> &[String] { &self.0.floating_tags }
            /// The pull request that brings this release to its branch, if one is open or was before.
            pub fn pull_request(&self) -> Option<&PullRequest> { self.0.pull_request.as_ref() }
            pub fn next_version(&self) -> Option<&Version> { self.0.next.as_ref() }
            /// Whether the checkout already holds the next development version of this existing release.
            pub fn development(&self) -> bool { self.0.development }
        }
    )+};
}

states!(
    Analyzed,
    Edited,
    Prepared,
    Validated,
    Committed,
    Packaged,
    Preserved,
    Published,
    Pushed,
    Hosted,
    NextEdited,
    Development,
    Completed
);

#[derive(Clone)]
pub struct ReleaseComponents {
    pub repository: Arc<dyn ReleaseRepository>,
    pub package: Arc<dyn PackageProject>,
    pub publisher: Option<Arc<dyn PackagePublisher>>,
    pub changelog: Arc<dyn Changelog>,
    pub changelog_path: PathBuf,
    pub store: Arc<dyn ReleaseStore>,
    pub execution: Arc<dyn ExecutionProvider>,
    pub clock: Arc<dyn ReleaseClock>,
    pub validator: Arc<dyn ReleaseValidator>,
    pub preserver: Arc<dyn ArtifactPreserver>,
    pub verifier: Arc<dyn ReleaseVerifier>,
    pub next_version: Arc<dyn DevelopmentVersionPolicy>,
    pub host: Option<Arc<dyn ReleaseHost>>,
    pub semantic: Option<Arc<SemanticRelease>>,
    pub history: Option<Arc<dyn SemanticHistory>>,
    pub release_notes: Option<Arc<dyn ReleaseNotes>>,
    /// Releases an automatic channel build that pushes only its tag; see `ReleaseWorkflow::prerelease_channel`.
    pub channel: Option<PrereleaseChannel>,
    /// Tags moved to each stable release; empty moves none.
    pub floating_tags: Vec<FloatingTag>,
    /// Whether a release pushes its commit to the branch, or only its tag. A channel build always pushes only its tag.
    pub branch_updates: BranchUpdates,
    /// The pull requests of `BranchUpdates::PullRequest`; see `ReleaseWorkflow::pull_requests`.
    pub pull_requests: Option<ReleasePullRequests>,
}

impl ReleaseComponents {
    /// Whether this release, which is not a channel build, pushes only its tag, so that only its source commit
    /// has to be on the branch.
    fn tag_only(&self) -> bool {
        self.channel.is_none() && self.branch_updates != BranchUpdates::Push
    }

    /// Whether the branch never gets this release.
    fn leaves_branch(&self) -> bool {
        self.channel.is_none() && self.branch_updates == BranchUpdates::None
    }

    /// The pull requests that bring this release to its branch. A channel build never reaches a branch.
    fn branch_pull_requests(&self) -> Option<&ReleasePullRequests> {
        self.pull_requests
            .as_ref()
            .filter(|_| self.channel.is_none() && self.branch_updates == BranchUpdates::PullRequest)
    }

    fn tag_updates(&self) -> TagUpdates {
        if self.package.writes_version() {
            TagUpdates::Commit
        } else {
            TagUpdates::None
        }
    }
}

#[derive(Clone, Default)]
pub struct ReleaseHooks {
    pub capture: LifecycleHooks<ReleaseRequest, Captured>,
    pub analyze: LifecycleHooks<Captured, Analyzed>,
    pub prepare: LifecycleHooks<Analyzed, Edited>,
    pub validate: LifecycleHooks<Prepared, Validated>,
    pub commit: LifecycleHooks<Validated, Committed>,
    pub build: LifecycleHooks<Committed, Packaged>,
    pub tag: LifecycleHooks<Committed, Committed>,
    pub preserve: LifecycleHooks<Packaged, Preserved>,
    pub publish: LifecycleHooks<Preserved, Published>,
    pub authenticate: LifecycleHooks<Preserved, Preserved>,
    pub push: LifecycleHooks<Published, Pushed>,
    pub host: LifecycleHooks<Pushed, Hosted>,
    /// Runs only when floating tags are configured.
    pub floating_tags: LifecycleHooks<Hosted, Hosted>,
    pub next: LifecycleHooks<Hosted, NextEdited>,
    pub commit_next: LifecycleHooks<NextEdited, Development>,
    pub push_next: LifecycleHooks<Development, Development>,
    pub verify: LifecycleHooks<Development, Completed>,
}

pub struct ReleaseWorkflow {
    pub components: ReleaseComponents,
    pub hooks: ReleaseHooks,
    pub observers: Vec<Arc<dyn WorkflowObserver>>,
}

impl ReleaseWorkflow {
    pub fn new(
        repository: Arc<dyn ReleaseRepository>,
        package: Arc<dyn PackageProject>,
        publisher: Arc<dyn PackagePublisher>,
        store: Arc<dyn ReleaseStore>,
    ) -> Self {
        Self::with_publisher(repository, package, Some(publisher), store)
    }

    /// Releases source and GitHub metadata without building or publishing a crate.
    pub fn github(
        repository: Arc<dyn ReleaseRepository>,
        package: Arc<dyn PackageProject>,
        store: Arc<dyn ReleaseStore>,
    ) -> Self {
        Self::with_publisher(repository, package, None, store)
    }

    fn with_publisher(
        repository: Arc<dyn ReleaseRepository>,
        package: Arc<dyn PackageProject>,
        publisher: Option<Arc<dyn PackagePublisher>>,
        store: Arc<dyn ReleaseStore>,
    ) -> Self {
        Self {
            components: ReleaseComponents {
                repository,
                package,
                publisher,
                store,
                changelog: Arc::new(AutomaticChangelog::default()),
                changelog_path: "CHANGELOG.md".into(),
                execution: Arc::new(LocalExecutionProvider),
                clock: Arc::new(SystemClock::default()),
                validator: Arc::new(CommandValidator::default()),
                preserver: Arc::new(LocalArtifacts),
                verifier: Arc::new(RegistryVerifier::default()),
                next_version: Arc::new(NextVersion::Patch),
                host: None,
                semantic: None,
                history: None,
                release_notes: None,
                channel: None,
                floating_tags: Vec::new(),
                branch_updates: BranchUpdates::Push,
                pull_requests: None,
            },
            hooks: ReleaseHooks::default(),
            observers: Vec::new(),
        }
    }

    pub fn semantic(mut self, history: Arc<dyn SemanticHistory>) -> Self {
        self.components.semantic = Some(Arc::new(SemanticRelease::default()));
        self.components.history = Some(history);
        self.components.changelog = Arc::new(GeneratedChangelog);
        self.components.next_version = Arc::new(NextVersion::Disabled);
        self
    }

    /// Captures generated notes without changing numeric version selection.
    /// Leaves changelog files untouched and retains the notes for recovery.
    pub fn release_notes(mut self, provider: Arc<dyn ReleaseNotes>) -> Self {
        self.components.release_notes = Some(provider);
        self.components.changelog = Arc::new(NoChangelog);
        self
    }

    /// Releases a build of the manifest version on `channel`, such as `0.2.0-next.14`, instead of the manifest version.
    ///
    /// The build commit holds only the version change on top of the source commit and is never pushed to a branch:
    /// only its tag is. The changelog is untouched and no next development version is prepared.
    pub fn prerelease_channel(mut self, channel: PrereleaseChannel) -> Self {
        self.components.channel = Some(channel);
        self.components.changelog = Arc::new(NoChangelog);
        self.components.next_version = Arc::new(NextVersion::Disabled);
        self
    }

    /// Pushes only the tag of a release, and opens one pull request after publication that brings the release
    /// commit and the next development version to the branch.
    ///
    /// The `push_next` hooks do not run, because nothing is pushed to the branch.
    pub fn pull_requests(mut self, pull_requests: ReleasePullRequests) -> Self {
        self.components.branch_updates = BranchUpdates::PullRequest;
        self.components.pull_requests = Some(pull_requests);
        self
    }

    pub fn prepare_workflow(&self) -> Result<Workflow<ReleaseRequest, Packaged>> {
        self.prepare_with_components(self.resolved_components()?)
    }

    fn resolved_components(&self) -> Result<Arc<ReleaseComponents>> {
        let mut components = self.components.clone();
        if components.branch_updates == BranchUpdates::PullRequest
            && components.pull_requests.is_none()
        {
            return Err(Error::invalid(
                "a release through a pull request needs a pull request provider",
            ));
        }
        if components.changelog.enabled()
            && let Some(changelog) = components
                .changelog
                .resolve_file(&changelog_path(&components)?)?
        {
            components.changelog = changelog;
        }
        Ok(Arc::new(components))
    }

    fn prepare_with_components(
        &self,
        components: Arc<ReleaseComponents>,
    ) -> Result<Workflow<ReleaseRequest, Packaged>> {
        Workflow::start()
            .then(
                self.hooks
                    .capture
                    .clone()
                    .wrap(CaptureStep(components.clone())),
            )?
            .then(
                self.hooks
                    .analyze
                    .clone()
                    .wrap(AnalyzeStep(components.clone())),
            )?
            .then(PrepareStep {
                components: components.clone(),
                hooks: self.hooks.prepare.clone(),
            })?
            .then(
                self.hooks
                    .validate
                    .clone()
                    .wrap(ValidateStep(components.clone())),
            )?
            .then(
                self.hooks
                    .commit
                    .clone()
                    .wrap(CommitStep(components.clone())),
            )?
            .then(self.hooks.build.clone().wrap(BuildStep {
                components,
                tag_hooks: self.hooks.tag.clone(),
            }))
    }

    pub fn release_workflow(&self) -> Result<Workflow<ReleaseRequest, Completed>> {
        let components = self.resolved_components()?;
        let hosted = self
            .prepare_with_components(components.clone())?
            .then(
                self.hooks
                    .preserve
                    .clone()
                    .wrap(PreserveStep(components.clone())),
            )?
            .then(self.hooks.publish.clone().wrap(PublishStep {
                components: components.clone(),
                authentication_hooks: self.hooks.authenticate.clone(),
            }))?
            .then(self.hooks.push.clone().wrap(PushStep(components.clone())))?
            .then(self.hooks.host.clone().wrap(HostStep(components.clone())))?;
        let hosted = if components.floating_tags.is_empty() {
            hosted
        } else {
            hosted.then(
                self.hooks
                    .floating_tags
                    .clone()
                    .wrap(FloatingTagsStep(components.clone())),
            )?
        };
        let completed = hosted
            .then(NextStep {
                components: components.clone(),
                hooks: self.hooks.next.clone(),
                commit_hooks: self.hooks.commit_next.clone(),
                push_hooks: self.hooks.push_next.clone(),
            })?
            .then(
                self.hooks
                    .verify
                    .clone()
                    .wrap(VerifyStep(components.clone())),
            )?;
        if components.branch_pull_requests().is_some() {
            completed.then(PullRequestStep(components))
        } else {
            Ok(completed)
        }
    }

    fn options(&self) -> RunOptions {
        // Restoring comes before the observers that report the failure.
        let mut observers: Vec<Arc<dyn WorkflowObserver>> = vec![
            Arc::new(Diagnostics(self.components.clone())),
            Arc::new(RestoreEdits {
                repository: self.components.repository.clone(),
                edits: Mutex::default(),
                head: Mutex::default(),
            }),
        ];
        if self.components.branch_pull_requests().is_some() {
            observers.push(Arc::new(RestoreCheckout {
                repository: self.components.repository.clone(),
                start: Mutex::default(),
            }));
        }
        observers.extend(self.observers.iter().cloned());
        RunOptions {
            metadata: self.components.execution.metadata(),
            observers,
        }
    }

    pub fn prepare(&self, request: ReleaseRequest) -> Result<Packaged> {
        self.prepare_workflow()?.run_with(request, self.options())
    }

    pub fn release(&self, request: ReleaseRequest) -> Result<Completed> {
        self.release_workflow()?.run_with(request, self.options())
    }
}

fn phase(execution: &ExecutionContext) -> Phase {
    match execution.current_step.as_deref() {
        Some("analyze") => Phase::Analyze,
        Some("prepare") => Phase::Prepare,
        Some("validate") => Phase::Validate,
        Some("commit") => Phase::Commit,
        Some("build") => Phase::Build,
        Some("preserve") => Phase::Preserve,
        Some("publish") => Phase::Publish,
        Some("push") => Phase::Push,
        Some("host") => Phase::Host,
        Some("floating-tags") => Phase::FloatingTags,
        Some("next") => Phase::Next,
        Some("verify") => Phase::Verify,
        Some("pull-request") => Phase::PullRequest,
        _ => Phase::Capture,
    }
}

fn write_atomic(directory: &Path, name: &str, bytes: &[u8]) -> Result {
    let destination = directory.join(name);
    if fs::symlink_metadata(&destination).is_ok_and(|metadata| !metadata.is_file()) {
        return Err(Error::invalid("release output must be a regular file"));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary
        .persist(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

/// What a failure before the release commit puts back.
#[derive(Default)]
enum Edits {
    /// Nothing: the release has not edited files yet, or has committed them.
    #[default]
    None,
    /// Preparation started on a clean checkout, so every change is one of its edits.
    Preparing,
    /// The files that preparation edited.
    Prepared(Vec<String>),
}

/// Restores the files of a release that fails before its commit, leaving new files and other changes.
struct RestoreEdits {
    repository: Arc<dyn ReleaseRepository>,
    edits: Mutex<Edits>,
    /// The commit that preparation started from.
    head: Mutex<String>,
}

impl RestoreEdits {
    fn restore(&self) -> Result {
        let paths = match std::mem::take(&mut *self.edits.lock().unwrap()) {
            Edits::None => return Ok(()),
            Edits::Preparing => self.repository.edited_files()?,
            Edits::Prepared(paths) => paths,
        };
        // A step can fail after the release commit exists, which keeps the files.
        if paths.is_empty() || self.repository.inspect()?.head != *self.head.lock().unwrap() {
            return Ok(());
        }
        let left = self.repository.restore_files(&paths)?;
        eprintln!("rcr: restored the release files");
        if !left.is_empty() {
            eprintln!(
                "rcr: left these other changes in the checkout:\n{}",
                left.join("\n")
            );
        }
        Ok(())
    }
}

impl WorkflowObserver for RestoreEdits {
    fn before(&self, execution: &ExecutionContext) -> Result {
        if phase(execution) == Phase::Prepare && self.repository.assert_clean().is_ok() {
            *self.head.lock().unwrap() = self.repository.inspect()?.head;
            *self.edits.lock().unwrap() = Edits::Preparing;
        }
        Ok(())
    }

    fn after(&self, execution: &ExecutionContext) -> Result {
        match phase(execution) {
            Phase::Prepare => {
                let paths = self.repository.edited_files()?;
                *self.edits.lock().unwrap() = Edits::Prepared(paths);
            }
            Phase::Commit => *self.edits.lock().unwrap() = Edits::None,
            _ => {}
        }
        Ok(())
    }

    fn on_failure(&self, _: &ExecutionContext, _: &Error) -> Result {
        self.restore()
    }
}

/// Returns the checkout of a failed release through a pull request to the commit that the run started at.
///
/// The release commit stays in its tag, where a rerun finds it, and the branch still matches its remote.
struct RestoreCheckout {
    repository: Arc<dyn ReleaseRepository>,
    start: Mutex<String>,
}

impl WorkflowObserver for RestoreCheckout {
    fn before(&self, execution: &ExecutionContext) -> Result {
        if phase(execution) == Phase::Capture {
            *self.start.lock().unwrap() = self.repository.inspect()?.head;
        }
        Ok(())
    }

    fn on_failure(&self, _: &ExecutionContext, _: &Error) -> Result {
        let start = self.start.lock().unwrap().clone();
        if !start.is_empty()
            && self.repository.assert_clean().is_ok()
            && self.repository.inspect()?.head != start
        {
            self.repository.fast_forward(&start)?;
        }
        Ok(())
    }
}

struct Diagnostics(ReleaseComponents);

impl WorkflowObserver for Diagnostics {
    fn before(&self, execution: &ExecutionContext) -> Result {
        let phase = phase(execution);
        let mut receipt = if phase == Phase::Capture {
            ReleaseReceipt::default()
        } else {
            self.0.store.read()?.unwrap_or_default()
        };
        receipt.phase = phase;
        self.0.store.write(&receipt)?;
        eprintln!("rcr: {}", phase.as_str());
        Ok(())
    }

    fn after(&self, execution: &ExecutionContext) -> Result {
        write_atomic(
            self.0.store.directory(),
            "execution.json",
            &serde_json::to_vec_pretty(execution)?,
        )
    }

    fn on_failure(&self, execution: &ExecutionContext, error: &Error) -> Result {
        let mut receipt = if phase(execution) == Phase::Capture {
            ReleaseReceipt::default()
        } else {
            self.0.store.read()?.unwrap_or_default()
        };
        receipt.phase = phase(execution);
        receipt.error = Some(error.to_string());
        self.0.store.write(&receipt)?;
        write_atomic(
            self.0.store.directory(),
            "execution.json",
            &serde_json::to_vec_pretty(execution)?,
        )?;
        self.0.execution.summary(&format!(
            "## Release Failed\n\nPhase: `{}`.\n\nSee retained diagnostics; no automatic upload retry was attempted.",
            receipt.phase.as_str()
        ))
    }
}

fn check_head(components: &ReleaseComponents, expected: &str) -> Result {
    let head = components.repository.head()?;
    if head != expected {
        return Err(Error::invalid(format!(
            "a hook or a command moved HEAD from {expected} to {head}; change it so that it makes no commit, remove that commit if the branch still has it, and read docs/recovery.md of rcr before running the release again"
        )));
    }
    Ok(())
}

impl RunData {
    fn persist(&self, components: &ReleaseComponents, phase: Phase) -> Result {
        let mut receipt = ReleaseReceipt::capture(
            &self.release,
            &self.capture.inputs.remote_source,
            self.capture.inputs.source_date_epoch,
        );
        receipt.phase = phase;
        receipt.prepared_tree = self.tree.clone();
        receipt.release_commit = self.commit.clone();
        receipt.next_version = self.next.clone();
        receipt.development_commit = self.development_commit.clone();
        receipt.verification = self.verification.clone();
        receipt.floating_tags = self.floating_tags.clone();
        if let Some(artifact) = &self.artifact {
            receipt.record_artifact(artifact)?;
        }
        components.store.write(&receipt)
    }

    fn archive(&self) -> Result<&Artifact> {
        self.artifact
            .as_ref()
            .ok_or_else(|| Error::invalid("release archive was not built"))
    }

    /// Where a release through a pull request leaves the checkout: the commit that the run started at, or the
    /// source when it started at a prepared release commit, which the branch does not have.
    fn branch_commit(&self) -> Result<&str> {
        Ok(if self.capture.start == self.release_commit()? {
            &self.capture.inputs.source_commit
        } else {
            &self.capture.start
        })
    }

    /// Checks that no hook or command made a commit, which the assets would be built from or the branch would get.
    fn check_head(&self, components: &ReleaseComponents) -> Result {
        // A finished release can have its next development version checked out.
        let expected = match &self.commit {
            Some(commit) if !self.development => commit,
            _ => &self.capture.repository.head,
        };
        check_head(components, expected)
    }

    fn release_commit(&self) -> Result<&str> {
        self.commit
            .as_deref()
            .ok_or_else(|| Error::invalid("release was not committed"))
    }
}

fn assert_artifact(release: &Release, artifact: &Artifact) -> Result {
    artifact.verify()?;
    if artifact.name() != release.name() || artifact.version() != release.version() {
        return Err(Error::invalid(
            "archive identity differs from captured release",
        ));
    }
    Ok(())
}

fn changelog_path(components: &ReleaseComponents) -> Result<PathBuf> {
    if components.changelog_path.as_os_str().is_empty()
        || components
            .changelog_path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(Error::invalid(
            "changelog must be a relative path inside the Git root",
        ));
    }
    let path = components
        .repository
        .root()
        .join(&components.changelog_path);
    if !dunce::canonicalize(path.parent().unwrap())?.starts_with(components.repository.root())
        || fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file())
    {
        return Err(Error::invalid("changelog must not traverse symbolic links"));
    }
    Ok(path)
}

fn generated_notes(
    components: &ReleaseComponents,
    inputs: &CapturedInputs,
) -> Result<Option<String>> {
    if components.release_notes.is_some() {
        return inputs
            .release_notes
            .clone()
            .ok_or_else(|| Error::invalid("missing captured release notes"))
            .map(Some);
    }
    inputs
        .semantic
        .as_ref()
        .map(|decision| {
            decision
                .require_release()
                .map(|(_, notes)| notes.to_owned())
        })
        .transpose()
}

fn read_changelog(components: &ReleaseComponents) -> Result<String> {
    if !components.changelog.enabled() {
        return Ok(String::new());
    }
    match fs::read_to_string(changelog_path(components)?) {
        Ok(source) => Ok(source),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && components.changelog.allows_missing_file() =>
        {
            Ok(String::new())
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone)]
pub struct CaptureStep(pub Arc<ReleaseComponents>);

impl Step<ReleaseRequest> for CaptureStep {
    type Output = Captured;
    fn id(&self) -> &str {
        "capture"
    }
    fn run(&self, request: ReleaseRequest, execution: &ExecutionContext) -> Result<Captured> {
        let components = &self.0;
        components.execution.validate()?;
        if components.publisher.is_none()
            && (components.host.is_none()
                || request
                    .archive
                    .as_ref()
                    .is_some_and(|path| !path.as_os_str().is_empty()))
        {
            return Err(Error::invalid(
                "GitHub-only releases require a host and do not accept crate archives",
            ));
        }
        if components.leaves_branch() && components.semantic.is_none() && request.version.is_none()
        {
            return Err(missing_version());
        }
        components.repository.assert_clean()?;
        if components.changelog.enabled() {
            let changelog = changelog_path(components)?;
            if !changelog.exists() && !components.changelog.allows_missing_file() {
                return Err(Error::invalid("handwritten changelog file is missing"));
            }
        }
        let mut repository = components.repository.inspect()?;
        if repository.shallow {
            return Err(Error::invalid("release requires full Git history"));
        }
        let mut package = components.package.metadata()?;
        if components.publisher.is_none()
            && !dunce::canonicalize(&package.manifest_path)?
                .starts_with(dunce::canonicalize(components.repository.root())?)
        {
            return Err(Error::invalid(
                "source release manifest must be inside the Git root",
            ));
        }
        let start = repository.head.clone();
        let mut released = None;
        let inputs = if let Some(inputs) = request.captured {
            if components.release_notes.is_some() && inputs.release_notes.is_none() {
                return Err(Error::invalid(
                    "captured source inputs are missing generated release notes",
                ));
            }
            if inputs.name != package.name
                || inputs.version_override != request.version
                || inputs.source_date_epoch
                    != components.repository.timestamp(&inputs.source_commit)?
                || !components
                    .repository
                    .contains(&inputs.source_commit, &repository.head)?
                || !components
                    .repository
                    .contains(&inputs.remote_source, &repository.head)?
            {
                return Err(Error::invalid(
                    "captured source inputs do not match this checkout or invocation",
                ));
            }
            inputs
        } else {
            if components.branch_pull_requests().is_some() {
                let existing = released_through_pull_request(
                    components.repository.as_ref(),
                    request.version.as_ref(),
                    components.semantic.is_none().then_some(&package.version),
                    &repository,
                )?;
                if let Some((commit, source)) = existing {
                    eprintln!("rcr: finishing the release at {commit}");
                    if repository.head != source {
                        components.repository.fast_forward(&source)?;
                        repository = components.repository.inspect()?;
                        package = components.package.metadata()?;
                    }
                } else if repository.head != repository.remote_head && !rerun(execution) {
                    return Err(Error::invalid(
                        "release checkout must match its remote before preparation",
                    ));
                }
            }
            // A release that the branch never gets leaves the checkout at its release commit.
            let source_commit = if components.leaves_branch() {
                components.repository.branch_commit(&repository.head)?
            } else {
                repository.head.clone()
            };
            // A channel build may release a tested commit that the branch has since moved past.
            if components.channel.is_some() {
                if !components
                    .repository
                    .contains(&repository.head, &repository.remote_head)?
                {
                    return Err(Error::invalid(
                        "a channel build's source commit must be on the remote release branch",
                    ));
                }
            } else if components.tag_only() {
                if !components
                    .repository
                    .contains(&source_commit, &repository.remote_head)?
                {
                    return Err(source_not_on_branch());
                }
            } else if repository.head != repository.remote_head {
                // A rerun from the source commit of a pushed release continues from its release commit.
                released = components.repository.released_from(&repository.head)?;
                if released.is_none() {
                    return Err(Error::invalid(
                        "release checkout must match its remote before preparation",
                    ));
                }
            }
            let inputs = CapturedInputs {
                source_date_epoch: components.repository.timestamp(&source_commit)?,
                name: package.name,
                manifest_version: package.version.clone(),
                source_commit: source_commit.clone(),
                // Without a push to the branch, the source is the remote state that the release depends on.
                remote_source: if components.channel.is_some() || components.tag_only() {
                    source_commit
                } else {
                    repository.remote_head.clone()
                },
                date: components.clock.date()?,
                version_override: request.version,
                semantic: None,
                release_notes: None,
                channel_version: None,
            };
            // A rerun has the inputs of the run that it repeats, whose branch was at its source.
            match released {
                Some(_) => CapturedInputs {
                    remote_source: inputs.source_commit.clone(),
                    ..inputs
                },
                None => inputs,
            }
        };
        let archive = request.archive.filter(|path| !path.as_os_str().is_empty());
        Ok(Captured {
            inputs,
            repository,
            actual_version: package.version,
            released,
            archive,
            start,
        })
    }
}

/// The error for a release that pushes only its tag from a commit that the branch does not have.
pub(crate) fn source_not_on_branch() -> Error {
    Error::invalid(
        "the source commit of a release that pushes only its tag must be on the remote release branch",
    )
}

/// The error for a release that pushes only its tag and has no version to release.
pub(crate) fn missing_version() -> Error {
    Error::invalid(
        "a release with branch-updates = \"none\" needs an explicit version, because the branch does not keep the released version; give the version to release",
    )
}

/// Decides a semantic release. Without a given version, a tag-only release finishes the highest stable release
/// that was already made from the source commit, because a new one would release the same changes again.
fn semantic_decision(
    components: &ReleaseComponents,
    semantic: &SemanticRelease,
    inputs: &CapturedInputs,
) -> Result<SemanticDecision> {
    let source = &inputs.source_commit;
    let history = components
        .history
        .as_ref()
        .ok_or_else(|| Error::invalid("semantic history provider is required"))?
        .read(source)?;
    let analyze = |version| semantic.analyze(source, &inputs.manifest_version, version, &history);
    let given = inputs.version_override.as_ref();
    if given.is_none()
        && components.tag_only()
        && let Some(released) = components.repository.latest_release_from(source)?
    {
        return match analyze(None) {
            Ok(decision) if decision.version() == Some(&released) => Ok(decision),
            _ => analyze(Some(&released)),
        };
    }
    analyze(given)
}

/// The version that `decision` must have been given: that of the inputs, or of the existing release that a
/// tag-only release finishes without a given version.
fn decided_version(
    components: &ReleaseComponents,
    inputs: &CapturedInputs,
    decision: &SemanticDecision,
) -> Result<Option<Version>> {
    if inputs.version_override.is_none()
        && components.tag_only()
        && let Some(version) = decision.input_override()
        && components
            .repository
            .release_of(version, &inputs.source_commit)?
            .is_some()
    {
        return Ok(Some(version.clone()));
    }
    Ok(inputs.version_override.clone())
}

/// Finds the tagged release of the same version that a tag-only release repeats, before anything is edited.
/// Several versions can be released from one source commit, so any other version is a new release.
fn tag_only_rerun(
    components: &ReleaseComponents,
    capture: &Captured,
    release: &Release,
) -> Result<Option<String>> {
    let repository = &components.repository;
    let head = &capture.repository.head;
    let source = release.source_commit();
    if head != source && repository.release_source(head, release.version())? != source {
        return Err(Error::invalid(format!(
            "the checkout is at the release commit of another version; run `git reset --keep {source}` before releasing {}",
            release.version()
        )));
    }
    let released = repository.release_of(release.version(), source)?;
    if released.is_none() {
        if let Some(pull_requests) = components.branch_pull_requests() {
            pull_requests.check_merged(repository.as_ref())?;
        }
        if repository.remote_tag(release.tag())?.is_some() {
            return Err(crate::git::taken_release_tag(release.tag()));
        }
        if repository.local_tag(release.tag())?.is_some() {
            return Err(crate::git::local_release_tag(release.tag()));
        }
    }
    Ok(released)
}

/// Whether this is a later attempt of the same GitHub Actions run.
fn rerun(execution: &ExecutionContext) -> bool {
    execution
        .run
        .attempt
        .as_ref()
        .and_then(|attempt| attempt.parse::<u64>().ok())
        .is_some_and(|attempt| attempt > 1)
}

/// The commit and the source of the existing release that this run finishes, if there is one. `version` is the one
/// that a numeric release has without an explicit version.
pub(crate) fn released_through_pull_request(
    repository: &dyn ReleaseRepository,
    explicit: Option<&Version>,
    version: Option<&Version>,
    state: &RepositoryState,
) -> Result<Option<(String, String)>> {
    let version = match explicit.or(version) {
        Some(version) => Some(version.clone()),
        None => repository.latest_release_from(&repository.branch_commit(&state.head)?)?,
    };
    let Some(version) = version else {
        return Ok(None);
    };
    let found = repository.released(&version)?;
    // Without an explicit version, a run from a later commit is a new release, although the branch still has the
    // version of the last one.
    Ok(found.filter(|(commit, source)| {
        explicit.is_some() || state.head == *commit || state.head == *source
    }))
}

/// Selects the channel build version once, before edits, and keeps it in the source inputs.
///
/// The second value is whether the version must still be compared with the stable releases of the branch.
/// An existing build is finished whatever was released since. With `BranchUpdates::None`, the selection
/// already follows the releases, and one made after it does not change the version.
fn channel_version(
    components: &ReleaseComponents,
    channel: &PrereleaseChannel,
    inputs: &mut CapturedInputs,
) -> Result<(Version, bool)> {
    let manifest = &inputs.manifest_version;
    let updates = components.branch_updates;
    let (version, existing) = if let Some(version) = &inputs.channel_version {
        let tag = format!("v{version}");
        let existing = components.repository.remote_tag(&tag)?.is_some();
        let follows_manifest = updates != BranchUpdates::None && !existing;
        if follows_manifest || channel.parse_tag(&tag).is_none() {
            channel.check(manifest, version)?;
        }
        (version.clone(), existing)
    } else {
        let selected = channel.next_build(
            components.repository.as_ref(),
            (updates, components.tag_updates()),
            manifest,
            &inputs.source_commit,
            inputs.version_override.as_ref(),
        );
        // The branch still has the released version while the pull request of the last release is open, so name
        // that pull request first. An existing build needs no new version.
        if updates == BranchUpdates::PullRequest
            && !selected.as_ref().is_ok_and(|selected| selected.existing)
            && let Some(pull_requests) = &components.pull_requests
        {
            pull_requests.check_channel(components.repository.as_ref())?;
        }
        let selected = selected?;
        (selected.version, selected.existing)
    };
    if let Some(explicit) = &inputs.version_override
        && *explicit != version
    {
        return Err(Error::invalid(format!(
            "the explicit version {explicit} is not the next build on the {} channel, {version}; leave the version empty or pass {version}",
            channel.name()
        )));
    }
    if existing && inputs.channel_version.is_none() {
        components.repository.fetch_build(&format!("v{version}"))?;
    }
    inputs.channel_version = Some(version.clone());
    Ok((version, updates != BranchUpdates::None && !existing))
}

/// Pushes a channel build's tag, unless the remote already has it at the build commit.
fn push_channel_tag(
    components: &ReleaseComponents,
    channel: &PrereleaseChannel,
    data: &RunData,
) -> Result {
    let commit = data.release_commit()?;
    if components
        .repository
        .remote_tag(data.release.tag())?
        .as_deref()
        == Some(commit)
    {
        return Ok(());
    }
    // A release of the base may have been pushed since analysis, by a run in another group. With
    // `BranchUpdates::None`, the build keeps the version it was given, as `channel_version` explains.
    let stable = format!("v{}", data.capture.inputs.manifest_version);
    if components.branch_updates != BranchUpdates::None
        && components.repository.remote_tag(&stable)?.is_some()
    {
        return Err(Error::invalid(format!(
            "{stable} was released while this {} build ran; nothing was pushed or published",
            channel.name()
        )));
    }
    components.repository.push_tag(commit, data.release.tag())
}

/// The annotated tag message that keeps generated notes: a `Release X.Y.Z.` subject, an empty line, and the notes.
fn tag_message(release: &Release, notes: &str) -> String {
    format!("Release {}.\n\n{notes}\n", release.version())
}

/// Generated notes kept in an existing release tag by `tag_message`.
///
/// A lightweight tag, such as one from an earlier version or a repository provider without messages,
/// keeps nothing, so its notes are generated again; an annotated tag without notes is a conflict.
fn retained_notes(repository: &dyn ReleaseRepository, release: &Release) -> Result<Option<String>> {
    let Some(message) = repository.tag_message(release.tag())? else {
        return Ok(None);
    };
    let notes = message
        .strip_prefix(&format!("Release {}.\n\n", release.version()))
        .map(|notes| notes.strip_suffix('\n').unwrap_or(notes))
        .unwrap_or_default();
    if notes.trim().is_empty() {
        return Err(Error::invalid(format!(
            "annotated release tag {} keeps no generated release notes; pass the run's source inputs with --inputs, or release it with the changelog-format it was prepared with",
            release.tag()
        )));
    }
    Ok(Some(notes.into()))
}

#[derive(Clone)]
pub struct AnalyzeStep(pub Arc<ReleaseComponents>);

impl Step<Captured> for AnalyzeStep {
    type Output = Analyzed;
    fn id(&self) -> &str {
        "analyze"
    }
    fn run(&self, mut capture: Captured, _: &ExecutionContext) -> Result<Analyzed> {
        let components = &self.0;
        if components.release_notes.is_some() && components.semantic.is_some() {
            return Err(Error::invalid(
                "custom release notes require a numeric workflow",
            ));
        }
        if components.release_notes.is_none() && capture.inputs.release_notes.is_some() {
            return Err(Error::invalid(
                "captured release notes require a release notes provider",
            ));
        }
        if components.channel.is_some() && components.semantic.is_some() {
            return Err(Error::invalid(
                "prerelease channels need the numeric workflow",
            ));
        }
        if components.channel.is_some() && components.changelog.enabled() {
            return Err(Error::invalid("a channel build never edits the changelog"));
        }
        if components.channel.is_none() && capture.inputs.channel_version.is_some() {
            return Err(Error::invalid(
                "captured source inputs of a channel build need its prerelease channel",
            ));
        }
        let mut compare = true;
        let version = if let Some(semantic) = &components.semantic {
            let decision = if let Some(decision) = &capture.inputs.semantic {
                decision.clone()
            } else {
                semantic_decision(components, semantic, &capture.inputs)?
            };
            let (version, _) = decision.require_release()?;
            let version = version.clone();
            decision.check(
                &capture.inputs.source_commit,
                &capture.inputs.manifest_version,
                Some(&version),
                decided_version(components, &capture.inputs, &decision)?.as_ref(),
            )?;
            capture.inputs.semantic = Some(decision);
            version
        } else {
            if capture.inputs.semantic.is_some() {
                return Err(Error::invalid(
                    "semantic inputs cannot be used with a numeric workflow",
                ));
            }
            match &components.channel {
                Some(channel) => {
                    let (version, new) = channel_version(components, channel, &mut capture.inputs)?;
                    compare = new;
                    version
                }
                None => capture
                    .inputs
                    .version_override
                    .clone()
                    .unwrap_or_else(|| capture.inputs.manifest_version.clone()),
            }
        };
        let release = Release::new(
            &capture.inputs.name,
            version,
            capture.inputs.manifest_version.clone(),
            &capture.inputs.source_commit,
            &capture.inputs.date,
        )?;
        // A release of its own base is what the channel checks report.
        let base = components
            .channel
            .is_some()
            .then_some(&capture.inputs.manifest_version);
        let repeated = if components.tag_only() {
            tag_only_rerun(components, &capture, &release)?
        } else if components.channel.is_none() {
            components
                .repository
                .release_of(release.version(), release.source_commit())?
        } else {
            None
        };
        // Before the comparison with higher releases, which would not name the release commit.
        if let Some(released) = &capture.released
            && components.repository.local_tag(release.tag())?.as_ref() != Some(released)
        {
            return Err(Error::invalid(format!(
                "the branch has release commit {released} of this source commit, which does not release {}; rerun with its version or release from the latest commit",
                release.version()
            )));
        }
        // A release that already has its tag is finished, also after a higher one.
        if compare && repeated.is_none() {
            components
                .repository
                .check_newer_than_releases(release.version(), base)?;
        }
        if components.tag_only() {
            capture.released = repeated.filter(|commit| *commit != capture.repository.head);
            // Notes from commits take nothing from the changelog.
            if components.leaves_branch()
                && components.semantic.is_none()
                && components.changelog.enabled()
            {
                crate::changelog::check_dated(
                    components.changelog.as_ref(),
                    &read_changelog(components)?,
                    &components.changelog_path,
                    release.version(),
                )?;
            }
        }
        let next = components.next_version.next(&release)?;
        if components.channel.is_some() && next.is_some() {
            return Err(Error::invalid(
                "a channel build prepares no next development version",
            ));
        }
        // Before publication, so that a tag rcr will not move cannot strand a published release.
        if !components.floating_tags.is_empty() && release.version().pre.is_empty() {
            components
                .repository
                .check_floating_tags(release.version(), &components.floating_tags)?;
        }
        let existing = components.repository.local_tag(release.tag())?;
        if components
            .repository
            .remote_tag(release.tag())?
            .is_some_and(|remote| Some(remote) != existing)
        {
            if components.channel.is_some() {
                return Err(crate::git::taken_tag(release.tag()));
            }
            return Err(Error::invalid(
                "remote release tag conflicts with local release identity",
            ));
        }
        if existing.is_none() && components.branch_pull_requests().is_some() {
            let branch = release_branch(release.version());
            if components
                .repository
                .pull_request_branch(&branch)?
                .is_some()
            {
                return Err(Error::invalid(format!(
                    "the branch {branch} exists, but {} is not released; delete the branch before the release",
                    release.version()
                )));
            }
        }
        // The commit of a channel build or a tag-only release may never be on the branch, so only its source must stay there.
        let contained = if components.channel.is_some() || components.tag_only() {
            &capture.inputs.source_commit
        } else {
            existing.as_deref().unwrap_or(&capture.repository.head)
        };
        if capture.repository.remote_head != capture.inputs.remote_source
            && !components
                .repository
                .contains(contained, &capture.repository.remote_head)?
        {
            return Err(Error::invalid(
                "remote changed concurrently before preparation",
            ));
        }
        if let Some(provider) = &components.release_notes {
            // A run on an existing annotated tag reuses the notes it keeps, which generation could no longer reproduce.
            let retained = match &existing {
                Some(_) => retained_notes(components.repository.as_ref(), &release)?,
                None => None,
            };
            match (&capture.inputs.release_notes, retained) {
                (Some(captured), Some(retained)) if *captured != retained => {
                    return Err(Error::invalid(format!(
                        "captured release notes differ from the notes kept in release tag {}",
                        release.tag()
                    )));
                }
                (Some(_), _) => {}
                (None, Some(retained)) => capture.inputs.release_notes = Some(retained),
                (None, None) => {
                    capture.inputs.release_notes =
                        Some(provider.generate(&capture.inputs.source_commit, release.version())?);
                }
            }
        }
        // The time of the commit the release is made from, also on a rerun at its release commit.
        let source = components.repository.release_source(
            existing.as_deref().unwrap_or(&capture.inputs.source_commit),
            release.version(),
        )?;
        // Only now, so that a refused run leaves the checkout where it was.
        if let Some(released) = &capture.released {
            components.repository.fast_forward(released)?;
            capture.repository = components.repository.inspect()?;
            capture.actual_version = components.package.metadata()?.version;
        }
        let data = RunData {
            source_date_epoch: components.repository.timestamp(&source)?,
            capture,
            release,
            next,
            notes: String::new(),
            tree: None,
            commit: None,
            artifact: None,
            floating_tags: Vec::new(),
            development_commit: None,
            verification: Verification::Pending,
            development: false,
            pull_request: None,
        };
        data.persist(components, Phase::Analyze)?;
        Ok(Analyzed(data))
    }
}

#[derive(Clone)]
struct EditStep(Arc<ReleaseComponents>);

impl Step<Analyzed> for EditStep {
    type Output = Edited;
    fn id(&self) -> &str {
        "prepare"
    }
    fn run(&self, input: Analyzed, _: &ExecutionContext) -> Result<Edited> {
        let mut data = input.0;
        let components = &self.0;
        let existing = components.repository.local_tag(data.release.tag())?;
        data.development =
            existing.is_some() && data.next.as_ref() == Some(&data.capture.actual_version);
        if !data.development {
            if data.capture.actual_version != data.capture.inputs.manifest_version
                && data.capture.actual_version != *data.release.version()
            {
                return Err(Error::invalid(
                    "working manifest conflicts with release inputs",
                ));
            }
            // A channel build of 0.2.0, such as 0.2.0-next.1, precedes 0.2.0 by design.
            // A release that the branch never gets takes nothing from the version on the branch.
            if components.semantic.is_none()
                && components.channel.is_none()
                && !components.leaves_branch()
                && data.release.version() < &data.capture.inputs.manifest_version
            {
                return Err(Error::invalid(
                    "numeric release cannot decrease its source manifest version",
                ));
            }
            components.package.set_version(data.release.version())?;
        }
        let source = read_changelog(components)?;
        let generated = generated_notes(components, &data.capture.inputs)?;
        let edit = components.changelog.release(
            &source,
            data.release.version(),
            data.release.date(),
            generated.as_deref(),
        )?;
        if let Some(decision) = &data.capture.inputs.semantic {
            decision.validate_prepared(
                data.release.source_commit(),
                data.release.version(),
                &edit.notes,
            )?;
        }
        if components.changelog.enabled() && edit.source != source {
            if data.development {
                return Err(Error::invalid(
                    "existing development state conflicts with released changelog",
                ));
            }
            fs::write(changelog_path(components)?, &edit.source)?;
        }
        data.notes = edit.notes;
        Ok(Edited(data))
    }
}

#[derive(Clone)]
pub struct PrepareStep {
    pub components: Arc<ReleaseComponents>,
    pub hooks: LifecycleHooks<Analyzed, Edited>,
}

impl Step<Analyzed> for PrepareStep {
    type Output = Prepared;
    fn id(&self) -> &str {
        "prepare"
    }
    fn run(&self, input: Analyzed, execution: &ExecutionContext) -> Result<Prepared> {
        let components = &self.components;
        let _source_date = command::SourceDate::set(input.0.source_date_epoch);
        components.repository.assert_clean()?;
        if components.repository.inspect()?.head != input.0.capture.repository.head
            || components.package.metadata()?.version != input.0.capture.actual_version
        {
            return Err(Error::invalid("source changed after capture"));
        }
        let mut data = self
            .hooks
            .clone()
            .wrap(EditStep(components.clone()))
            .run(input, execution)?
            .0;
        if components.repository.inspect()?.head != data.capture.repository.head {
            return Err(Error::invalid("preparation hooks must not move HEAD"));
        }
        let package = components.package.metadata()?;
        let expected = if data.development {
            &data.capture.actual_version
        } else {
            data.release.version()
        };
        if package.name != data.release.name() || &package.version != expected {
            return Err(Error::invalid(
                "preparation hook changed captured package identity",
            ));
        }
        let source = read_changelog(components)?;
        let generated = generated_notes(components, &data.capture.inputs)?;
        let edit = components.changelog.release(
            &source,
            data.release.version(),
            data.release.date(),
            generated.as_deref(),
        )?;
        if edit.source != source {
            return Err(Error::invalid(
                "preparation hook left inconsistent release metadata",
            ));
        }
        data.notes = edit.notes;
        if let Some(decision) = &data.capture.inputs.semantic {
            decision.validate_prepared(
                data.release.source_commit(),
                data.release.version(),
                &data.notes,
            )?;
        }
        data.tree = Some(components.repository.stage_changes()?);
        if !components.package.writes_version()
            && data.tree.as_deref() != Some(&data.capture.repository.tree)
        {
            return Err(Error::invalid(format!(
                "tag-updates = \"none\" releases the source commit as it is, but preparing the release changed {}",
                components.repository.edited_files()?.join(", ")
            )));
        }
        let existing = components.repository.local_tag(data.release.tag())?;
        let head = &data.capture.repository.head;
        let conflict = match &existing {
            // The checkout is at the untagged commit of this tag-only release, which must not get a second one.
            None => {
                components.tag_only()
                    && head != data.release.source_commit()
                    && data.tree.as_deref() != Some(&data.capture.repository.tree)
            }
            // An existing channel build is either checked out already, or a child of this source that
            // the commit step adopts after checking its tree.
            Some(commit) if components.channel.is_some() => {
                if commit == head {
                    data.tree.as_deref() != Some(&data.capture.repository.tree)
                } else {
                    !components.repository.contains(head, commit)?
                }
            }
            Some(commit) => {
                data.tree.as_deref() != Some(&data.capture.repository.tree)
                    || (!data.development && commit != head)
                    || !components.repository.contains(commit, head)?
            }
        };
        if conflict {
            return Err(Error::invalid(
                "prepared source conflicts with immutable release tag",
            ));
        }
        data.persist(components, Phase::Prepare)?;
        Ok(Prepared(data))
    }
}

#[derive(Clone)]
pub struct ValidateStep(pub Arc<ReleaseComponents>);

impl Step<Prepared> for ValidateStep {
    type Output = Validated;
    fn id(&self) -> &str {
        "validate"
    }
    fn run(&self, input: Prepared, execution: &ExecutionContext) -> Result<Validated> {
        let data = input.0;
        let components = &self.0;
        let _source_date = command::SourceDate::set(data.source_date_epoch);
        components.validator.validate(
            ValidationInput {
                release: &data.release,
                stage: if data.development {
                    ValidationStage::Development
                } else {
                    ValidationStage::Source
                },
                package: components.package.as_ref(),
                archive: data.capture.archive.as_deref(),
            },
            execution,
        )?;
        components
            .repository
            .assert_prepared(data.tree.as_deref().unwrap())?;
        data.check_head(components)?;
        data.persist(components, Phase::Validate)?;
        Ok(Validated(data))
    }
}

#[derive(Clone)]
pub struct CommitStep(pub Arc<ReleaseComponents>);

impl Step<Validated> for CommitStep {
    type Output = Committed;
    fn id(&self) -> &str {
        "commit"
    }
    fn run(&self, input: Validated, _: &ExecutionContext) -> Result<Committed> {
        let mut data = input.0;
        let components = &self.0;
        components
            .repository
            .assert_prepared(data.tree.as_deref().unwrap())?;
        data.check_head(components)?;
        data.commit = Some(
            if let Some(existing) = components.repository.local_tag(data.release.tag())? {
                // A rerun on a fresh checkout reconciles the channel build commit that the tag keeps.
                if components.channel.is_some() && components.repository.inspect()?.head != existing
                {
                    components
                        .repository
                        .adopt(&existing, data.tree.as_deref().unwrap())?;
                }
                existing
            } else {
                let tree = data.tree.as_deref().unwrap();
                let message = format!(
                    "Release {}\n\nRelease-Source: {}",
                    data.release.version(),
                    data.release.source_commit()
                );
                match components
                    .branch_updates
                    .trailer()
                    .filter(|_| components.tag_only())
                {
                    Some(updates) => components
                        .repository
                        .commit_for_tag(tree, &format!("{message}\nBranch-Updates: {updates}"))?,
                    None => components.repository.commit(tree, &message)?,
                }
            },
        );
        data.persist(components, Phase::Commit)?;
        Ok(Committed(data))
    }
}

#[derive(Clone)]
pub struct BuildStep {
    pub components: Arc<ReleaseComponents>,
    pub tag_hooks: LifecycleHooks<Committed, Committed>,
}

impl Step<Committed> for BuildStep {
    type Output = Packaged;
    fn id(&self) -> &str {
        "build"
    }
    fn outcome(&self, output: &Packaged) -> StepOutcome {
        if output.artifact().is_none() {
            StepOutcome::Skipped
        } else {
            StepOutcome::Success
        }
    }
    fn run(&self, input: Committed, execution: &ExecutionContext) -> Result<Packaged> {
        let mut data = input.0;
        let components = &self.components;
        let _source_date = command::SourceDate::set(data.source_date_epoch);
        components.repository.assert_clean()?;
        data.check_head(components)?;
        let directory = components.store.directory();
        if components.publisher.is_some() || components.package.builds_assets() {
            let path = directory.join(
                components
                    .package
                    .artifact_filename(data.release.name(), data.release.version()),
            );
            // An archive that is already retained or provided was packaged with its SBOM. An advanced checkout
            // would build the SBOM of the next version.
            if !path.exists() && (data.capture.archive.is_some() || !data.development) {
                components.package.retain_sbom(
                    &path,
                    data.capture.archive.as_deref(),
                    data.source_date_epoch,
                )?;
            }
            let artifact = if let Some(override_path) = &data.capture.archive {
                let provided = components.package.open_artifact(override_path)?;
                if provided.is_binary() {
                    return Err(Error::invalid(
                        "binary asset overrides are unsupported; use retained source-bound assets",
                    ));
                }
                assert_artifact(&data.release, &provided)?;
                let bytes = provided.validated_bytes()?;
                if path.exists() {
                    if fs::read(&path)? != bytes {
                        return Err(Error::invalid(
                            "archive override conflicts with retained artifact",
                        ));
                    }
                } else {
                    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
                    temporary.write_all(&bytes)?;
                    temporary
                        .persist_noclobber(&path)
                        .map_err(|error| error.error)?;
                }
                components.package.open_artifact(&path)?
            } else if path.exists() {
                // Packaging again restores a missing archive of another crate and keeps identical ones.
                if !data.development
                    && components
                        .package
                        .companions(directory, data.release.version())
                        .is_err()
                {
                    components
                        .package
                        .build(directory, data.source_date_epoch)?;
                }
                components.package.open_artifact(&path)?
            } else {
                if data.development {
                    return Err(Error::invalid(
                        "cannot rebuild an old release from the advanced manifest",
                    ));
                }
                components
                    .package
                    .build(directory, data.source_date_epoch)?
            };
            data.check_head(components)?;
            assert_artifact(&data.release, &artifact)?;
            let artifact = components.package.attach_sbom(artifact)?;
            let commit = match artifact.vcs_source()? {
                Some((_, true)) if !components.package.allows_generated_files() => {
                    return Err(Error::invalid("Cargo archive records dirty source"));
                }
                Some((commit, _)) => Some(commit),
                None => None,
            };
            if commit.as_deref() != Some(data.release_commit()?) {
                return Err(Error::invalid(
                    "archive VCS identity differs from prepared release commit",
                ));
            }
            components
                .package
                .audit_contents(&artifact, data.release_commit()?)?;
            components.package.verify_consumer(&artifact)?;
            for companion in components
                .package
                .companions(directory, data.release.version())?
            {
                if companion.vcs_source()? != Some((data.release_commit()?.to_owned(), false)) {
                    return Err(Error::invalid(format!(
                        "the archive of {} differs from the prepared release commit",
                        companion.name()
                    )));
                }
                components
                    .package
                    .audit_contents(&companion, data.release_commit()?)?;
                components.package.verify_consumer(&companion)?;
            }
            components.repository.assert_clean()?;
            data.artifact = Some(artifact);
        }
        // The check of the assets runs project commands too.
        data.check_head(components)?;
        let state = Committed(data);
        // A dry run stops after this step, so what the host needs for publication is checked here,
        // before the tag exists.
        if let (Some(host), Some(artifact)) = (&components.host, &state.0.artifact) {
            host.check(&state.0.release, artifact)?;
        }
        self.tag_hooks.before(&state, execution, "tag")?;
        components.repository.assert_clean()?;
        let data = &state.0;
        data.check_head(components)?;
        match &data.capture.inputs.release_notes {
            Some(notes) => components.repository.ensure_tag_with_message(
                data.release.tag(),
                data.release_commit()?,
                &tag_message(&data.release, notes),
            )?,
            None => components
                .repository
                .ensure_tag(data.release.tag(), data.release_commit()?)?,
        }
        self.tag_hooks.after(&state, execution, "tag")?;
        components.repository.assert_clean()?;
        data.check_head(components)?;
        components.repository.preserve_bundle(
            &directory.join(format!(
                "{}-{}.bundle",
                data.release.name(),
                data.release.version()
            )),
            data.release.tag(),
            data.release_commit()?,
        )?;
        data.persist(components, Phase::Build)?;
        Ok(Packaged(state.0))
    }
}

macro_rules! operation {
    ($name:ident, $input:ident, $output:ident, $id:literal, $phase:ident, [$($mutable:tt)*], |$components:ident, $data:ident, $execution:ident| $body:block $(, skipped = $skip:expr)?) => {
        #[derive(Clone)]
        pub struct $name(pub Arc<ReleaseComponents>);
        impl Step<$input> for $name {
            type Output = $output;
            fn id(&self) -> &str { $id }
            fn run(&self, input: $input, $execution: &ExecutionContext) -> Result<$output> {
                let $($mutable)* $data = input.0;
                let $components = &self.0;
                $body
                $data.persist($components, Phase::$phase)?;
                Ok($output($data))
            }
            $(fn outcome(&self, output: &Self::Output) -> StepOutcome {
                if ($skip)(output, self.0.as_ref()) { StepOutcome::Skipped } else { StepOutcome::Success }
            })?
        }
    };
}

operation!(
    PreserveStep,
    Packaged,
    Preserved,
    "preserve",
    Preserve,
    [],
    |components, data, _execution| {
        data.check_head(components)?;
        data.persist(components, Phase::Preserve)?;
        components.repository.preserve_bundle(
            &components.store.directory().join(format!(
                "{}-{}.bundle",
                data.release.name(),
                data.release.version()
            )),
            data.release.tag(),
            data.release_commit()?,
        )?;
        components.preserver.preserve(
            &data.release,
            components.store.directory(),
            components.execution.as_ref(),
        )?;
    }
);

#[derive(Clone)]
pub struct PublishStep {
    pub components: Arc<ReleaseComponents>,
    pub authentication_hooks: LifecycleHooks<Preserved, Preserved>,
}

impl Step<Preserved> for PublishStep {
    type Output = Published;
    fn id(&self) -> &str {
        "publish"
    }
    fn run(&self, input: Preserved, execution: &ExecutionContext) -> Result<Published> {
        let components = &self.components;
        let data = &input.0;
        // A publish command may package again.
        let _source_date = command::SourceDate::set(data.source_date_epoch);
        if let Some(artifact) = &data.artifact {
            assert_artifact(&data.release, artifact)?;
        }
        components.repository.assert_clean()?;
        data.check_head(components)?;
        if components
            .repository
            .local_tag(data.release.tag())?
            .as_deref()
            != Some(data.release_commit()?)
            || components
                .repository
                .remote_tag(data.release.tag())?
                .is_some_and(|commit| Some(commit.as_str()) != data.commit.as_deref())
        {
            return Err(Error::invalid("release tag changed before publication"));
        }
        let remote = components.repository.inspect()?.remote_head;
        let contained = if components.channel.is_some() || components.tag_only() {
            &data.capture.inputs.source_commit
        } else {
            data.release_commit()?
        };
        if remote != data.capture.inputs.remote_source
            && !components.repository.contains(contained, &remote)?
        {
            return Err(Error::invalid(
                "remote changed concurrently before publication",
            ));
        }
        let check_authentication = || {
            components.repository.assert_clean()?;
            data.check_head(components)?;
            if components
                .repository
                .local_tag(data.release.tag())?
                .as_deref()
                != Some(data.release_commit()?)
            {
                return Err(Error::invalid(
                    "authentication hooks must not change release refs",
                ));
            }
            Ok(())
        };
        if let Some(publisher) = &components.publisher {
            if data.archive()?.is_binary() {
                return Err(Error::invalid(
                    "binary assets cannot be published to a Cargo registry",
                ));
            }
            // Registry versions are permanent, so a channel build claims its number with its tag
            // first. A rerun of the same commit then reconciles the same version.
            if let Some(channel) = &components.channel {
                push_channel_tag(components, channel, data)?;
            }
            let companions = components
                .package
                .companions(components.store.directory(), data.release.version())?;
            let crates = if companions.is_empty() {
                vec![data.archive()?.clone()]
            } else {
                let mut crates = vec![data.archive()?.clone()];
                crates.extend(companions);
                crate::package::publication_order(crates)?
            };
            for (index, artifact) in crates.iter().enumerate() {
                publisher.publish_with_authentication(
                    artifact,
                    components.execution.as_ref(),
                    &|| {
                        self.authentication_hooks
                            .before(&input, execution, "authenticate")?;
                        check_authentication()
                    },
                    &|| {
                        self.authentication_hooks
                            .after(&input, execution, "authenticate")?;
                        check_authentication()
                    },
                )?;
                // crates.io rejects a crate whose dependency it doesn't know yet.
                if index + 1 < crates.len()
                    && !matches!(
                        components.verifier.indexed(
                            &data.release.for_crate(artifact.name())?,
                            artifact,
                            publisher.as_ref(),
                        )?,
                        Verification::Verified { .. }
                    )
                {
                    return Err(Error::invalid(format!(
                        "{} {} is not visible in the registry yet; run the release again to publish the crates that depend on it",
                        artifact.name(),
                        artifact.version()
                    )));
                }
            }
        }
        data.persist(components, Phase::Publish)?;
        Ok(Published(input.0))
    }
    fn outcome(&self, _: &Published) -> StepOutcome {
        if self.components.publisher.is_none() {
            StepOutcome::Skipped
        } else {
            StepOutcome::Success
        }
    }
}

operation!(
    PushStep,
    Published,
    Pushed,
    "push",
    Push,
    [],
    |components, data, _execution| {
        // Names the release commit, so a commit of a hook does not matter here. The next step refuses it, after
        // the tag and the GitHub Release of what may already be published exist.
        if let Some(channel) = &components.channel {
            push_channel_tag(components, channel, &data)?;
        } else if components.tag_only() {
            components
                .repository
                .push_tag(data.release_commit()?, data.release.tag())?;
        } else {
            components.repository.push_release(
                data.release_commit()?,
                data.release.tag(),
                &data.capture.inputs.remote_source,
            )?;
        }
    }
);

operation!(
    HostStep,
    Pushed,
    Hosted,
    "host",
    Host,
    [],
    |components, data, _execution| {
        if let Some(host) = &components.host {
            if let Some(artifact) = &data.artifact {
                host.publish(&data.release, data.release_commit()?, &data.notes, artifact)?;
                if components.publisher.is_none() {
                    host.verify(&data.release, data.release_commit()?, &data.notes, artifact)?;
                }
            } else {
                host.publish_source(&data.release, data.release_commit()?, &data.notes)?;
                host.verify_source(&data.release, data.release_commit()?, &data.notes)?;
            }
        }
    },
    skipped = |_: &Hosted, components: &ReleaseComponents| components.host.is_none()
);

/// Moves `vX` and `vX.Y` to a stable release after its release tag and GitHub Release exist.
#[derive(Clone)]
pub struct FloatingTagsStep(pub Arc<ReleaseComponents>);

impl Step<Hosted> for FloatingTagsStep {
    type Output = Hosted;
    fn id(&self) -> &str {
        "floating-tags"
    }
    fn outcome(&self, output: &Hosted) -> StepOutcome {
        if output.release().version().pre.is_empty() {
            StepOutcome::Success
        } else {
            StepOutcome::Skipped
        }
    }
    fn run(&self, input: Hosted, _: &ExecutionContext) -> Result<Hosted> {
        let components = &self.0;
        let mut data = input.0;
        let version = data.release.version().clone();
        if !version.pre.is_empty() {
            eprintln!("rcr: floating tags not moved for prerelease v{version}");
            return Ok(Hosted(data));
        }
        data.floating_tags = components.repository.move_floating_tags(
            &version,
            data.release_commit()?,
            &components.floating_tags,
        )?;
        data.persist(components, Phase::FloatingTags)?;
        let moved = if data.floating_tags.is_empty() {
            "none".to_owned()
        } else {
            data.floating_tags.join(", ")
        };
        eprintln!("rcr: floating tags at v{version}: {moved}");
        Ok(Hosted(data))
    }
}

#[derive(Clone)]
struct EditNextStep(Arc<ReleaseComponents>);

impl Step<Hosted> for EditNextStep {
    type Output = NextEdited;
    fn id(&self) -> &str {
        "next"
    }
    fn run(&self, input: Hosted, _: &ExecutionContext) -> Result<NextEdited> {
        let data = input.0;
        let components = &self.0;
        if let Some(next) = &data.next {
            let current = components.package.metadata()?.version;
            if current == *data.release.version() {
                components.package.set_version(next)?;
                if components.changelog.enabled() {
                    let path = changelog_path(components)?;
                    let source = fs::read_to_string(&path)?;
                    let updated =
                        components
                            .changelog
                            .next(&source, data.release.version(), next)?;
                    if source != updated {
                        fs::write(path, updated)?;
                    }
                }
            } else if current != *next {
                return Err(Error::invalid(
                    "development manifest conflicts with captured next version",
                ));
            }
        }
        Ok(NextEdited(data))
    }
}

#[derive(Clone)]
pub struct NextStep {
    pub components: Arc<ReleaseComponents>,
    pub hooks: LifecycleHooks<Hosted, NextEdited>,
    pub commit_hooks: LifecycleHooks<NextEdited, Development>,
    pub push_hooks: LifecycleHooks<Development, Development>,
}

impl Step<Hosted> for NextStep {
    type Output = Development;
    fn id(&self) -> &str {
        "next"
    }
    fn outcome(&self, output: &Development) -> StepOutcome {
        if output.0.next.is_none() || output.0.development_commit.is_none() {
            StepOutcome::Skipped
        } else {
            StepOutcome::Success
        }
    }
    fn run(&self, input: Hosted, execution: &ExecutionContext) -> Result<Development> {
        let components = &self.components;
        components.repository.assert_clean()?;
        input.0.check_head(components)?;
        let pull_requests = components.branch_pull_requests();
        if let Some(pull_requests) = pull_requests {
            let mut data = input.0;
            let version = data.release.version();
            data.pull_request = pull_requests.of(version).map_err(|error| {
                crate::pull_request::not_opened(&format!("Release {version}"), &error)
            })?;
            let commit = data.release_commit()?;
            // A release that its branch already has, or was asked to merge, prepares nothing again.
            if data.pull_request.is_some()
                || (commit != data.capture.inputs.source_commit
                    && components
                        .repository
                        .contains(commit, &components.repository.inspect()?.remote_head)?)
            {
                data.persist(components, Phase::Next)?;
                components.repository.fast_forward(data.branch_commit()?)?;
                return Ok(Development(data));
            }
            return self.next(Hosted(data), execution);
        }
        self.next(input, execution)
    }
}

impl NextStep {
    fn next(&self, input: Hosted, execution: &ExecutionContext) -> Result<Development> {
        let components = &self.components;
        let pull_requests = components.branch_pull_requests();
        let head = components.repository.inspect()?.head;
        let mut data = self
            .hooks
            .clone()
            .wrap(EditNextStep(components.clone()))
            .run(input, execution)?
            .0;
        if components.repository.inspect()?.head != head {
            return Err(Error::invalid("next hooks must not move HEAD"));
        }
        if let Some(next) = &data.next {
            let package = components.package.metadata()?;
            if package.name != data.release.name() || &package.version != next {
                return Err(Error::invalid(
                    "next hook changed captured package identity",
                ));
            }
            let source = read_changelog(components)?;
            let edit = components.changelog.release(
                &source,
                data.release.version(),
                data.release.date(),
                Some(&data.notes),
            )?;
            if edit.source != source
                || components
                    .changelog
                    .next(&source, data.release.version(), next)?
                    != source
            {
                return Err(Error::invalid(
                    "next hook changed immutable release notes or pending metadata",
                ));
            }
            let tree = components.repository.stage_changes()?;
            let _source_date = command::SourceDate::set(data.source_date_epoch);
            components.validator.validate(
                ValidationInput {
                    release: &data.release,
                    stage: ValidationStage::Development,
                    package: components.package.as_ref(),
                    archive: None,
                },
                execution,
            )?;
            // A commit of the staged edits would pass as the development commit.
            check_head(components, &head)?;
            components.repository.assert_prepared(&tree)?;
            let message = format!("Prepare {} development", next);
            let state = NextEdited(data);
            self.commit_hooks.before(&state, execution, "commit_next")?;
            check_head(components, &head)?;
            components.repository.assert_prepared(&tree)?;
            // The branch of an earlier attempt has this commit with another time.
            let existing = match pull_requests {
                Some(_) => components
                    .repository
                    .pull_request_branch(&release_branch(state.0.release.version()))?,
                None => None,
            };
            let commit = match existing {
                Some(existing)
                    if components
                        .repository
                        .reuse_commit(&existing, &tree, &message)? =>
                {
                    existing
                }
                // The branch may have a rebased copy of an earlier attempt, which is not this commit.
                _ if pull_requests.is_some() => {
                    components.repository.commit_for_tag(&tree, &message)?
                }
                _ => components.repository.commit(&tree, &message)?,
            };
            data = state.0;
            data.development_commit = Some(commit.clone());
            data.persist(components, Phase::Next)?;
            let state = Development(data);
            self.commit_hooks.after(&state, execution, "commit_next")?;
            if pull_requests.is_none() {
                self.push_hooks.before(&state, execution, "push_next")?;
            }
            components.repository.assert_clean()?;
            if components.repository.inspect()?.head != commit {
                return Err(Error::invalid("development hooks must not move HEAD"));
            }
            if pull_requests.is_none() {
                components
                    .repository
                    .push_development(&commit, state.0.release_commit()?)?;
                self.push_hooks.after(&state, execution, "push_next")?;
                components.repository.assert_clean()?;
            }
            data = state.0;
        } else {
            components.repository.assert_clean()?;
        }
        data.persist(components, Phase::Next)?;
        if pull_requests.is_some() {
            components.repository.fast_forward(data.branch_commit()?)?;
        }
        Ok(Development(data))
    }
}

/// Opens the pull request that brings the published release to its branch.
#[derive(Clone)]
struct PullRequestStep(Arc<ReleaseComponents>);

impl PullRequestStep {
    /// The pull request of the release, or `None` when its branch already has every commit.
    fn proposal(
        &self,
        data: &RunData,
        pull_requests: &ReleasePullRequests,
    ) -> Result<Option<Proposal>> {
        let components = &self.0;
        let repository = &components.repository;
        let version = data.release.version();
        let base = &pull_requests.base;
        let source = &data.capture.inputs.source_commit;
        let release = data.release_commit()?;
        let commit = data.development_commit.as_deref().unwrap_or(release);
        if repository.contains(commit, &repository.inspect()?.remote_head)? {
            return Ok(None);
        }
        let mut body = format!(
            "This pull request brings release {version} to `{base}`. The release is already published.\n\n"
        );
        if release != source {
            body.push_str(&format!(
                "- {release} is the release commit, tagged `{}`.\n",
                data.release.tag()
            ));
        }
        if let (Some(development), Some(next)) = (&data.development_commit, &data.next) {
            body.push_str(&format!("- {development} prepares {next} development.\n"));
        }
        body.push_str("\nMerge it before the next release. Any merge method works.\n");
        if components.changelog.enabled()
            && repository.changed_since(source, &components.changelog_path)?
        {
            let path = components.changelog_path.display();
            eprintln!(
                "rcr: warning: {path} changed on {base} after the source commit of the release; move any entry that merges into the {version} section before merging the pull request"
            );
            body.push_str(&format!(
                "\n> [!WARNING]\n> `{path}` changed on `{base}` after the source commit of this release. An entry that was added since then can merge into the {version} section without a conflict. Move such an entry to the unreleased section before merging.\n"
            ));
        }
        Ok(Some(Proposal {
            branch: release_branch(version),
            base: base.clone(),
            commit: commit.into(),
            title: format!("Release {version}"),
            body,
        }))
    }
}

impl Step<Completed> for PullRequestStep {
    type Output = Completed;
    fn id(&self) -> &str {
        "pull-request"
    }
    fn outcome(&self, output: &Completed) -> StepOutcome {
        if output.pull_request().is_some() {
            StepOutcome::Success
        } else {
            StepOutcome::Skipped
        }
    }
    fn run(&self, input: Completed, _: &ExecutionContext) -> Result<Completed> {
        let mut data = input.0;
        let components = &self.0;
        let pull_requests = components
            .branch_pull_requests()
            .ok_or_else(|| Error::invalid("release pull requests are not configured"))?;
        if data.pull_request.is_none()
            && let Some(proposal) = self.proposal(&data, pull_requests)?
        {
            data.pull_request = Some(
                crate::pull_request::open(
                    components.repository.as_ref(),
                    pull_requests.provider.as_ref(),
                    &proposal,
                )
                .map_err(|error| crate::pull_request::not_opened(&proposal.title, &error))?,
            );
        }
        if let Some(found) = &data.pull_request {
            components
                .execution
                .summary(&format!("Pull request: {}", found.url))?;
        }
        data.persist(components, Phase::PullRequest)?;
        Ok(Completed(data))
    }
}

operation!(VerifyStep, Development, Completed, "verify", Complete, [mut], |components, data, _execution| {
    components.repository.assert_clean()?;
    if !data.floating_tags.is_empty() {
        components.repository.verify_floating_tags(data.release.version(), &data.floating_tags)?;
    }
    data.verification = if let Some(publisher) = &components.publisher {
        let mut verification = components.verifier.verify(&data.release, data.archive()?, publisher.as_ref())?;
        // The release is verified only when every crate is.
        for companion in components.package.companions(components.store.directory(), data.release.version())? {
            let checked = components.verifier.verify(&data.release.for_crate(companion.name())?, &companion, publisher.as_ref())?;
            if matches!(checked, Verification::NotVisible { .. }) {
                verification = checked;
            }
        }
        verification
    } else {
        if components.repository.remote_tag(data.release.tag())?.as_deref() != Some(data.release_commit()?) {
            return Err(Error::invalid("remote source release tag differs from released commit"));
        }
        let host = components.host.as_ref().ok_or_else(|| Error::invalid("GitHub-only release has no host"))?;
        if let Some(artifact) = &data.artifact {
            artifact.verify()?;
            host.verify(&data.release, data.release_commit()?, &data.notes, artifact)?;
            Verification::Verified { checksum: artifact.checksum().into() }
        } else {
            host.verify_source(&data.release, data.release_commit()?, &data.notes)?;
            Verification::Hosted { commit: data.release_commit()?.into() }
        }
    };
    data.persist(components, Phase::Verify)?;
    let status = match data.verification {
        Verification::Verified { .. } | Verification::Hosted { .. } => "Verified",
        Verification::NotVisible { .. } => "Release could not be verified (registry visibility timed out)",
        Verification::Pending => return Err(Error::invalid("verification provider returned pending")),
    };
    components.execution.summary(&format!("## Release {}\n\nPackage: `{}`.\n\n{status}.", data.release.version(), data.release.name()))?;
});

#[cfg(test)]
mod tests;
