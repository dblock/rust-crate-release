use super::*;
use crate::changelog::IntrideaChangelog;
use crate::git::{Git, GitHistory};
use crate::package::{CargoPackage, PackageMetadata};
use crate::registry::{PublishOutcome, PublishedCrate};
use crate::store::DirectoryReleaseStore;
use crate::testing::{GitProject, SimulatedRegistry, SimulatedReleaseHost};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

mod pull_requests;

struct FixedClock;
impl ReleaseClock for FixedClock {
    fn date(&self) -> Result<String> {
        Ok("2026/11/11".into())
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<ExecutionContext>>);
impl WorkflowObserver for Events {
    fn after(&self, execution: &ExecutionContext) -> Result {
        self.0.lock().unwrap().push(execution.clone());
        Ok(())
    }
}

struct Fixture {
    project: GitProject,
    git: Arc<Git>,
    package: Arc<CargoPackage>,
    publisher: Arc<SimulatedRegistry>,
    host: Arc<SimulatedReleaseHost>,
    store: Arc<DirectoryReleaseStore>,
    engine: ReleaseWorkflow,
}

impl Fixture {
    fn new() -> Result<Self> {
        let project = GitProject::cargo_library()?;
        let git = Arc::new(Git::new(project.root(), "master", "origin")?);
        let package = Arc::new(CargoPackage::new(project.root())?);
        let publisher = Arc::new(SimulatedRegistry::new(
            project.temporary_directory().join("registry"),
        )?);
        let host = Arc::new(SimulatedReleaseHost::new(
            project.temporary_directory().join("host"),
        )?);
        let store = Arc::new(DirectoryReleaseStore::new(git.artifact_directory()?)?);
        let mut engine = ReleaseWorkflow::new(
            git.clone(),
            package.clone(),
            publisher.clone(),
            store.clone(),
        );
        engine.components.changelog = Arc::new(IntrideaChangelog::default());
        engine.components.host = Some(host.clone());
        engine.components.clock = Arc::new(FixedClock);
        engine.components.verifier = Arc::new(RegistryVerifier::new(3, Duration::ZERO)?);
        Ok(Self {
            project,
            git,
            package,
            publisher,
            host,
            store,
            engine,
        })
    }

    fn request(prepared: &Packaged) -> ReleaseRequest {
        ReleaseRequest {
            captured: Some(prepared.captured().clone()),
            ..ReleaseRequest::default()
        }
    }
}

#[test]
fn numeric_release_reconciles_real_outputs_and_verifies_after_manifest_advances() -> Result {
    let mut fixture = Fixture::new()?;
    let events = Arc::new(Events::default());
    fixture.engine.observers.push(events.clone());
    fixture.store.write(&ReleaseReceipt {
        phase: Phase::Complete,
        ..ReleaseReceipt::default()
    })?;
    let original = fixture.git.inspect()?.head;
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert_eq!(fixture.git.remote_head()?, original);
    assert_eq!(
        prepared.artifact().unwrap().vcs_commit()?.as_deref(),
        prepared.commit()
    );
    let request = Fixture::request(&prepared);
    let output = fixture.engine.release(request.clone())?;
    let next_head = fixture.git.inspect()?.head;
    assert_ne!(next_head, output.commit().unwrap());
    assert_eq!(fixture.package.metadata()?.version, Version::new(0, 1, 1));
    assert!(
        fs::read_to_string(fixture.project.root().join("Cargo.lock"))?
            .contains("version = \"0.1.1\"")
    );
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);
    assert!(matches!(
        output.verification(),
        Verification::Verified { .. }
    ));
    let again = fixture.engine.release(request)?;
    assert_eq!(again.commit(), output.commit());
    assert_eq!(fixture.git.inspect()?.head, next_head);
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);
    let archive = output.artifact().unwrap();
    assert_eq!(
        fixture.engine.components.verifier.verify(
            output.release(),
            archive,
            fixture.publisher.as_ref()
        )?,
        *output.verification(),
    );
    let receipt = fixture.store.read()?.unwrap();
    assert_eq!(receipt.phase, Phase::Complete);
    assert_eq!(receipt.release.unwrap().version, Version::new(0, 1, 0));
    let events = events.0.lock().unwrap();
    let history = &events.last().unwrap().history;
    assert_eq!(
        history
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        [
            "capture", "analyze", "prepare", "validate", "commit", "build", "preserve", "publish",
            "push", "host", "next", "verify"
        ],
    );
    Ok(())
}

#[test]
fn disabled_changelog_preserves_existing_files_and_releases_without_any_path() -> Result {
    use crate::changelog::NoChangelog;

    struct Notes(AtomicUsize);
    impl ReleaseNotes for Notes {
        fn generate(&self, _: &str, _: &Version) -> Result<String> {
            assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 0);
            Ok("- release without a changelog, from the PR description".into())
        }
    }

    for mode in 0..3 {
        let semantic = mode == 1;
        let mut fixture = Fixture::new()?;
        let path = fixture.project.root().join("CHANGELOG.md");
        if semantic {
            fs::remove_file(&path)?;
            fixture.engine = fixture
                .engine
                .semantic(Arc::new(GitHistory::new((*fixture.git).clone())));
            fixture.engine.components.next_version = Arc::new(NextVersion::Patch);
            fixture.engine.components.changelog_path = "absent-parent/CHANGELOG.md".into();
        } else {
            fs::write(&path, "Not a valid changelog.\n")?;
        }
        if mode == 2 {
            fixture.engine = fixture
                .engine
                .release_notes(Arc::new(Notes(AtomicUsize::new(0))));
        }
        let original = fs::read(&path).ok();
        let tree = fixture.git.stage_changes()?;
        fixture
            .git
            .commit(&tree, "feat: release without a changelog")?;
        command::run(fixture.project.root(), "git", &["push", "origin", "master"])?;
        fixture.engine.components.changelog = Arc::new(NoChangelog);
        let output = fixture.engine.release(ReleaseRequest::default())?;
        assert_eq!(fs::read(&path).ok(), original);
        assert!(output.notes().contains(if mode != 0 {
            "release without a changelog"
        } else {
            "Release 0.1.0."
        }));
        assert_eq!(
            output.release().version(),
            &Version::new(
                if semantic { 1 } else { 0 },
                if semantic { 0 } else { 1 },
                0
            )
        );
        assert!(matches!(
            output.verification(),
            Verification::Verified { .. }
        ));
        assert!(output.development_commit().is_some());
        fixture.git.assert_clean()?;
        fixture.engine.release(ReleaseRequest {
            captured: Some(output.captured().clone()),
            ..ReleaseRequest::default()
        })?;
        assert_eq!(fixture.publisher.publication_count(), 1);
        assert_eq!(fs::read(&path).ok(), original);
        if mode == 2 {
            let rejected = |engine: &ReleaseWorkflow, captured: CapturedInputs| {
                engine
                    .release(ReleaseRequest {
                        captured: Some(captured),
                        ..ReleaseRequest::default()
                    })
                    .unwrap_err()
                    .to_string()
            };
            let mut missing = output.captured().clone();
            missing.release_notes = None;
            assert!(
                rejected(&fixture.engine, missing)
                    .contains("captured source inputs are missing generated release notes")
            );
            let provider = fixture.engine.components.release_notes.take();
            assert!(
                rejected(&fixture.engine, output.captured().clone())
                    .contains("captured release notes require a release notes provider")
            );
            fixture.engine.components.release_notes = provider;
            fixture.engine = fixture
                .engine
                .semantic(Arc::new(GitHistory::new((*fixture.git).clone())));
            assert!(
                rejected(&fixture.engine, output.captured().clone())
                    .contains("custom release notes require a numeric workflow")
            );
            assert_eq!(fixture.publisher.publication_count(), 1);
        }
        NoChangelog.release_file(
            fixture.project.root(),
            &Version::new(0, 1, 0),
            "2026/11/11",
            None,
        )?;
        NoChangelog.next_file(
            fixture.project.root(),
            &Version::new(0, 1, 0),
            &Version::new(0, 1, 1),
        )?;
    }
    Ok(())
}

#[test]
fn generated_notes_live_in_the_annotated_tag_and_reruns_reuse_them() -> Result {
    use crate::changelog::NoChangelog;

    const NOTES: &str = "- Notes from pull requests.\n\nWith a second paragraph.";
    struct Notes(AtomicUsize);
    impl ReleaseNotes for Notes {
        fn generate(&self, _: &str, _: &Version) -> Result<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(NOTES.into())
        }
    }
    let mut fixture = Fixture::new()?;
    let notes = Arc::new(Notes(AtomicUsize::new(0)));
    fixture.engine = fixture.engine.release_notes(notes.clone());
    fixture.engine.components.changelog = Arc::new(NoChangelog);
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    assert_eq!(notes.0.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.git.tag_message("v0.1.0")?,
        Some(format!("Release 0.1.0.\n\n{NOTES}\n"))
    );
    // A release that pushed its commit and tag, then stopped, runs again from the tagged commit.
    let root = fixture.project.root();
    command::run(
        root,
        "git",
        &["push", "origin", "master", "refs/tags/v0.1.0"],
    )?;
    let rerun = fixture.engine.prepare(ReleaseRequest::default())?;
    assert_eq!(notes.0.load(Ordering::SeqCst), 1);
    assert_eq!(rerun.captured().release_notes.as_deref(), Some(NOTES));
    assert_eq!(rerun.commit(), prepared.commit());
    let mut different = rerun.captured().clone();
    different.release_notes = Some("- Other notes.".into());
    let error = fixture
        .engine
        .prepare(ReleaseRequest {
            captured: Some(different),
            ..ReleaseRequest::default()
        })
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("captured release notes differ from the notes kept in release tag v0.1.0"),
        "{error}"
    );
    // A lightweight tag from an earlier version keeps no notes, so they are generated again.
    command::run(root, "git", &["tag", "--force", "v0.1.0", "HEAD"])?;
    for entry in fs::read_dir(fixture.store.directory())? {
        fs::remove_file(entry?.path())?;
    }
    fixture.engine.prepare(ReleaseRequest::default())?;
    assert_eq!(notes.0.load(Ordering::SeqCst), 2);
    command::run(
        root,
        "git",
        &[
            "tag",
            "--force",
            "--annotate",
            "--message",
            "Other.",
            "v0.1.0",
            "HEAD",
        ],
    )?;
    let error = fixture
        .engine
        .prepare(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("annotated release tag v0.1.0 keeps no generated release notes"),
        "{error}"
    );
    assert_eq!(notes.0.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn automatic_default_releases_existing_changelog_and_reconciles_development() -> Result {
    let fixture = Fixture::new()?;
    let engine = ReleaseWorkflow::new(
        fixture.git.clone(),
        fixture.package.clone(),
        fixture.publisher.clone(),
        fixture.store.clone(),
    );
    let output = engine.release(ReleaseRequest::default())?;
    assert_eq!(output.notes(), "- Initial fixture.");
    let path = fixture.project.root().join("CHANGELOG.md");
    let next = fs::read_to_string(&path)?;
    assert!(next.contains("## 0.1.1 (Next)"));
    engine.release(ReleaseRequest {
        captured: Some(output.captured().clone()),
        ..ReleaseRequest::default()
    })?;
    assert_eq!(fs::read_to_string(path)?, next);
    assert_eq!(fixture.publisher.publication_count(), 1);
    fixture.git.assert_clean()?;
    Ok(())
}

struct EditHook(PathBuf);

struct FineHook {
    name: &'static str,
    events: Arc<Mutex<Vec<String>>>,
    fail_after: bool,
}

impl<I, O> crate::hooks::LifecycleHook<I, O> for FineHook {
    fn id(&self) -> &str {
        self.name
    }
    fn before(&self, _: &I, _: &ExecutionContext) -> Result {
        self.events
            .lock()
            .unwrap()
            .push(format!("{} before", self.name));
        Ok(())
    }
    fn after(&self, _: &O, _: &ExecutionContext) -> Result {
        self.events
            .lock()
            .unwrap()
            .push(format!("{} after", self.name));
        if self.fail_after {
            return Err(Error::invalid("fine-grained hook failed"));
        }
        Ok(())
    }
}

#[test]
fn fine_grained_hooks_follow_real_tag_authentication_and_development_boundaries() -> Result {
    let mut fixture = Fixture::new()?;
    let events = Arc::new(Mutex::new(Vec::new()));
    let hook = |name| FineHook {
        name,
        events: events.clone(),
        fail_after: false,
    };
    fixture.engine.hooks.tag = fixture.engine.hooks.tag.with(hook("tag"));
    fixture.engine.hooks.authenticate =
        fixture.engine.hooks.authenticate.with(hook("authenticate"));
    fixture.engine.hooks.commit_next = fixture.engine.hooks.commit_next.with(hook("commit_next"));
    fixture.engine.hooks.push_next = fixture.engine.hooks.push_next.with(hook("push_next"));
    fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(
        *events.lock().unwrap(),
        [
            "tag before",
            "tag after",
            "authenticate before",
            "authenticate after",
            "commit_next before",
            "commit_next after",
            "push_next before",
            "push_next after",
        ]
    );
    assert_eq!(fixture.publisher.publication_count(), 1);
    fixture.git.assert_clean()?;

    for authenticate in [true, false] {
        let mut fixture = Fixture::new()?;
        let hook = FineHook {
            name: "blocked",
            events: Arc::new(Mutex::new(Vec::new())),
            fail_after: true,
        };
        if authenticate {
            fixture.engine.hooks.authenticate = fixture.engine.hooks.authenticate.with(hook);
        } else {
            fixture.engine.hooks.commit_next = fixture.engine.hooks.commit_next.with(hook);
        }
        let source = fixture.git.remote_head()?;
        let error = fixture
            .engine
            .release(ReleaseRequest::default())
            .unwrap_err();
        assert!(error.to_string().contains("blocked"));
        assert_eq!(
            fixture.publisher.publication_count(),
            usize::from(!authenticate)
        );
        if authenticate {
            assert_eq!(fixture.git.remote_head()?, source);
        } else {
            assert_ne!(fixture.git.remote_head()?, fixture.git.inspect()?.head);
            assert!(fixture.git.remote_tag("v0.1.0")?.is_some());
        }
    }
    Ok(())
}
impl crate::hooks::LifecycleHook<Analyzed, Edited> for EditHook {
    fn id(&self) -> &str {
        "trusted-readme"
    }
    fn before(&self, _: &Analyzed, _: &ExecutionContext) -> Result {
        fs::write(self.0.join("README.md"), "Prepared by trusted hook.\n")?;
        Ok(())
    }
    fn after(&self, _: &Edited, _: &ExecutionContext) -> Result {
        fs::write(
            self.0.join("README.md"),
            "Prepared by trusted after hook.\n",
        )?;
        Ok(())
    }
}

struct NextEditHook(PathBuf);
impl crate::hooks::LifecycleHook<Hosted, NextEdited> for NextEditHook {
    fn id(&self) -> &str {
        "development-readme"
    }
    fn after(&self, _: &NextEdited, _: &ExecutionContext) -> Result {
        fs::write(self.0.join("README.md"), "Prepared for development.\n")?;
        Ok(())
    }
}

#[test]
fn after_preparation_and_next_hooks_finish_before_trusted_staging_and_real_validation() -> Result {
    let mut fixture = Fixture::new()?;
    fixture.engine.hooks.prepare = fixture
        .engine
        .hooks
        .prepare
        .with(EditHook(fixture.project.root().into()));
    fixture.engine.hooks.next = fixture
        .engine
        .hooks
        .next
        .with(NextEditHook(fixture.project.root().into()));
    let output = fixture.engine.release(ReleaseRequest::default())?;
    let released = command::text(command::run(
        fixture.project.root(),
        "git",
        &["show", &format!("{}:README.md", output.commit().unwrap())],
    )?)?;
    assert_eq!(released, "Prepared by trusted after hook.");
    assert_eq!(
        fs::read_to_string(fixture.project.root().join("README.md"))?,
        "Prepared for development.\n"
    );
    fixture.git.assert_clean()?;
    assert_eq!(fixture.git.remote_head()?, fixture.git.inspect()?.head);
    Ok(())
}

struct TamperValidator;
impl ReleaseValidator for TamperValidator {
    fn validate(&self, input: ValidationInput<'_>, execution: &ExecutionContext) -> Result {
        let root = input.package.root().to_path_buf();
        CommandValidator::default().validate(input, execution)?;
        fs::write(root.join("README.md"), "Unexpected validator edit.\n")?;
        Ok(())
    }
}

#[test]
fn trusted_hook_edits_are_staged_but_validator_changes_are_preserved_and_rejected() -> Result {
    let mut fixture = Fixture::new()?;
    let original = fixture.git.inspect()?.head;
    fixture.engine.hooks.prepare = fixture
        .engine
        .hooks
        .prepare
        .with(EditHook(fixture.project.root().into()));
    fixture.engine.components.validator = Arc::new(TamperValidator);
    let error = fixture
        .engine
        .prepare(ReleaseRequest::default())
        .unwrap_err();
    assert!(error.to_string().contains("validation changed"));
    assert_eq!(fixture.git.inspect()?.head, original);
    assert_eq!(fixture.git.local_tag("v0.1.0")?, None);
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert_eq!(
        fs::read_to_string(fixture.project.root().join("README.md"))?,
        "Unexpected validator edit.\n"
    );
    // The release edits are put back, and only the validator's change is left.
    let remaining = command::text(command::run(
        fixture.project.root(),
        "git",
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?)?;
    assert!(
        remaining.ends_with("README.md") && remaining.lines().count() == 1,
        "{remaining}"
    );
    let receipt = fixture.store.read()?.unwrap();
    assert_eq!(receipt.phase, Phase::Validate);
    assert!(receipt.error.unwrap().contains("validation changed"));
    Ok(())
}

struct RejectPreservation;
impl ArtifactPreserver for RejectPreservation {
    fn preserve(&self, release: &Release, directory: &Path, _: &dyn ExecutionProvider) -> Result {
        assert!(
            directory
                .join(format!("{}-{}.crate", release.name(), release.version()))
                .is_file()
        );
        assert!(
            directory
                .join(format!("{}-{}.bundle", release.name(), release.version()))
                .is_file()
        );
        assert!(directory.join("release.json").is_file());
        assert!(directory.join("execution.json").is_file());
        Err(Error::invalid("durable upload failed"))
    }
}

#[test]
fn failed_durable_preservation_prevents_publication_and_retry_reconciles_local_artifacts() -> Result
{
    let mut fixture = Fixture::new()?;
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    let request = Fixture::request(&prepared);
    fixture.engine.components.preserver = Arc::new(RejectPreservation);
    assert!(
        fixture
            .engine
            .release(request.clone())
            .unwrap_err()
            .to_string()
            .contains("durable upload failed")
    );
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert_eq!(fixture.host.publication_count(), 0);
    assert_eq!(fixture.git.remote_tag("v0.1.0")?, None);
    fixture.engine.components.preserver = Arc::new(LocalArtifacts);
    fixture.engine.release(request)?;
    assert_eq!(fixture.publisher.publication_count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn failed_atomic_push_is_recoverable_without_republishing_or_moving_the_tag() -> Result {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new()?;
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    let request = Fixture::request(&prepared);
    let hooks = fixture.project.temporary_directory().join("reject-push");
    fs::create_dir(&hooks)?;
    let hook = hooks.join("pre-receive");
    fs::write(&hook, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    command::run(
        fixture.project.remote(),
        "git",
        &[
            "--git-dir",
            fixture.project.remote().to_str().unwrap(),
            "config",
            "core.hooksPath",
            hooks.to_str().unwrap(),
        ],
    )?;
    assert!(fixture.engine.release(request.clone()).is_err());
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 0);
    assert_eq!(fixture.git.remote_tag("v0.1.0")?, None);
    assert_eq!(fixture.store.read()?.unwrap().phase, Phase::Push);
    fs::write(hook, "#!/bin/sh\nexit 0\n")?;
    let output = fixture.engine.release(request)?;
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);
    assert_eq!(
        fixture.git.remote_tag("v0.1.0")?.as_deref(),
        output.commit()
    );
    Ok(())
}

struct FailNextOnce(AtomicBool);
impl ReleaseValidator for FailNextOnce {
    fn validate(&self, input: ValidationInput<'_>, execution: &ExecutionContext) -> Result {
        let next = input.stage == ValidationStage::Development;
        CommandValidator::default().validate(input, execution)?;
        if next && self.0.swap(false, Ordering::SeqCst) {
            return Err(Error::invalid("next validation failed"));
        }
        Ok(())
    }
}

#[test]
fn failed_next_validation_retains_accepted_release_and_retries_after_explicit_clean_repair()
-> Result {
    let mut fixture = Fixture::new()?;
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    let request = Fixture::request(&prepared);
    fixture.engine.components.validator = Arc::new(FailNextOnce(AtomicBool::new(true)));
    assert!(
        fixture
            .engine
            .release(request.clone())
            .unwrap_err()
            .to_string()
            .contains("next validation failed")
    );
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);
    assert!(fixture.git.remote_tag("v0.1.0")?.is_some());
    assert_eq!(fixture.store.read()?.unwrap().phase, Phase::Next);
    assert!(
        fixture
            .engine
            .release(request.clone())
            .unwrap_err()
            .to_string()
            .contains("clean checkout")
    );
    let tree = fixture.git.stage_changes()?;
    fixture
        .git
        .commit(&tree, "Retain repaired development changes")?;
    fixture.engine.release(request)?;
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.package.metadata()?.version, Version::new(0, 1, 1));
    Ok(())
}

struct DelayedRegistry {
    registry: Arc<SimulatedRegistry>,
    missing: AtomicUsize,
    fail: bool,
    wrong_bytes: bool,
}
impl PackagePublisher for DelayedRegistry {
    fn lookup(&self, name: &str, version: &Version) -> Result<Option<PublishedCrate>> {
        if self.fail {
            return Err(Error::invalid("registry authentication failed"));
        }
        if self
            .missing
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Ok(None);
        }
        self.registry.lookup(name, version)
    }
    fn publish(
        &self,
        artifact: &Artifact,
        execution: &dyn ExecutionProvider,
    ) -> Result<PublishOutcome> {
        self.registry.publish(artifact, execution)
    }
    fn download(&self, name: &str, version: &Version) -> Result<Vec<u8>> {
        let mut bytes = self.registry.download(name, version)?;
        if self.wrong_bytes {
            bytes.push(0);
        }
        Ok(bytes)
    }
}

#[test]
fn visibility_timeouts_do_not_block_hosting_or_next_and_verification_is_explicit_and_readonly()
-> Result {
    for missing in [2, 3] {
        let mut fixture = Fixture::new()?;
        let registry = Arc::new(DelayedRegistry {
            registry: fixture.publisher.clone(),
            missing: AtomicUsize::new(missing),
            fail: false,
            wrong_bytes: false,
        });
        fixture.engine.components.publisher = Some(registry.clone());
        let output = fixture.engine.release(ReleaseRequest::default())?;
        assert_eq!(fixture.publisher.publication_count(), 1);
        assert_eq!(fixture.host.publication_count(), 1);
        assert_eq!(fixture.package.metadata()?.version, Version::new(0, 1, 1));
        if missing == 3 {
            assert_eq!(
                output.verification(),
                &Verification::NotVisible { attempts: 3 }
            );
        } else {
            assert!(matches!(
                output.verification(),
                Verification::Verified { .. }
            ));
        }
        let head = fixture.git.inspect()?.head;
        assert!(matches!(
            fixture.engine.components.verifier.verify(
                output.release(),
                output.artifact().unwrap(),
                registry.as_ref()
            )?,
            Verification::Verified { .. }
        ));
        assert_eq!(fixture.git.inspect()?.head, head);
        assert_eq!(fixture.publisher.publication_count(), 1);
    }
    Ok(())
}

#[test]
fn verification_errors_and_wrong_download_bytes_are_not_visibility_timeouts() -> Result {
    let fixture = Fixture::new()?;
    let output = fixture.engine.release(ReleaseRequest::default())?;
    for (fail, wrong_bytes) in [(true, false), (false, true)] {
        let publisher = DelayedRegistry {
            registry: fixture.publisher.clone(),
            missing: AtomicUsize::new(0),
            fail,
            wrong_bytes,
        };
        assert!(
            fixture
                .engine
                .components
                .verifier
                .verify(output.release(), output.artifact().unwrap(), &publisher)
                .is_err()
        );
    }
    assert_eq!(fixture.publisher.publication_count(), 1);
    Ok(())
}

struct CountingHistory {
    history: GitHistory,
    reads: AtomicUsize,
}
impl SemanticHistory for CountingHistory {
    fn read(&self, source: &str) -> Result<crate::semantic::SemanticHistoryData> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.history.read(source)
    }
}

/// A host whose check refuses, and that counts what else it is asked to do.
struct RefusingHost(AtomicUsize);

impl ReleaseHost for RefusingHost {
    fn publish(&self, _: &Release, _: &str, _: &str, _: &Artifact) -> Result {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn check(&self, _: &Release, _: &Artifact) -> Result {
        Err(Error::invalid("the host refuses before publication"))
    }
}

#[test]
fn a_host_that_fails_its_check_stops_the_build_before_the_tag_exists() -> Result {
    let mut fixture = Fixture::new()?;
    let host = Arc::new(RefusingHost(AtomicUsize::new(0)));
    fixture.engine.components.host = Some(host.clone());
    let error = fixture
        .engine
        .prepare(ReleaseRequest::default())
        .expect_err("the check refuses");
    assert!(
        error
            .to_string()
            .contains("the host refuses before publication"),
        "{error}"
    );
    let tags = command::run(fixture.project.root(), "git", &["tag", "--list"])?;
    assert!(
        String::from_utf8_lossy(&tags.stdout).trim().is_empty(),
        "no tag exists after a failed check"
    );
    assert_eq!(
        host.0.load(Ordering::SeqCst),
        0,
        "a check publishes nothing"
    );
    Ok(())
}

#[test]
fn semantic_preparation_captures_analysis_once_and_skips_optional_host_and_next() -> Result {
    let mut fixture = Fixture::new()?;
    fs::write(fixture.project.root().join("CHANGELOG.md"), "# Changelog\n")?;
    let tree = fixture.git.stage_changes()?;
    fixture.git.commit(&tree, "feat: support releases")?;
    command::run(fixture.project.root(), "git", &["push", "origin", "master"])?;
    let history = Arc::new(CountingHistory {
        history: GitHistory::new((*fixture.git).clone()),
        reads: AtomicUsize::new(0),
    });
    fixture.engine = fixture.engine.semantic(history.clone());
    fixture.engine.components.host = None;
    let events = Arc::new(Events::default());
    fixture.engine.observers.push(events.clone());
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    assert_eq!(prepared.release().version(), &Version::new(1, 0, 0));
    let request = Fixture::request(&prepared);
    let output = fixture.engine.release(request.clone())?;
    assert_eq!(history.reads.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.package.metadata()?.version, Version::new(1, 0, 0));
    assert!(output.notes().contains("support releases"));
    let events = events.0.lock().unwrap();
    let records = &events.last().unwrap().history;
    for id in ["host", "next"] {
        assert_eq!(
            records
                .iter()
                .find(|record| record.id == id)
                .unwrap()
                .outcome,
            StepOutcome::Skipped
        );
    }
    drop(events);
    let mut tampered = request;
    let version = Version::new(2, 0, 0);
    tampered.version = Some(version.clone());
    tampered.captured.as_mut().unwrap().version_override = Some(version);
    assert!(fixture.engine.release(tampered).is_err());
    assert_eq!(fixture.publisher.publication_count(), 1);
    Ok(())
}

#[test]
fn no_eligible_semantic_history_fails_before_edits_and_provider_guards_are_fail_closed() -> Result {
    let mut fixture = Fixture::new()?;
    let original = fs::read(fixture.project.root().join("CHANGELOG.md"))?;
    fixture.engine = fixture
        .engine
        .semantic(Arc::new(GitHistory::new((*fixture.git).clone())));
    assert!(fixture.engine.prepare(ReleaseRequest::default()).is_err());
    assert_eq!(
        fs::read(fixture.project.root().join("CHANGELOG.md"))?,
        original
    );
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert!(fixture.git.assert_clean().is_ok());
    assert!(SystemClock::new("Not/A_Timezone").is_err());
    assert!(RegistryVerifier::new(0, Duration::ZERO).is_err());
    Ok(())
}

struct CountingPackage {
    package: Arc<CargoPackage>,
    builds: AtomicUsize,
    consumers: AtomicUsize,
}
impl PackageProject for CountingPackage {
    fn root(&self) -> &Path {
        self.package.root()
    }
    fn metadata(&self) -> Result<PackageMetadata> {
        self.package.metadata()
    }
    fn set_version(&self, version: &Version) -> Result {
        self.package.set_version(version)
    }
    fn build(&self, directory: &Path, epoch: i64) -> Result<Artifact> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        self.package.build(directory, epoch)
    }
    fn verify_consumer(&self, artifact: &Artifact) -> Result {
        self.consumers.fetch_add(1, Ordering::SeqCst);
        self.package.verify_consumer(artifact)
    }
}

#[test]
fn archive_overrides_provided_unset_and_empty_use_the_real_retained_consumer_without_repacking()
-> Result {
    let mut fixture = Fixture::new()?;
    let package = Arc::new(CountingPackage {
        package: fixture.package.clone(),
        builds: AtomicUsize::new(0),
        consumers: AtomicUsize::new(0),
    });
    fixture.engine.components.package = package.clone();
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    for archive in [
        None,
        Some(PathBuf::new()),
        Some(prepared.artifact().unwrap().path().into()),
    ] {
        let mut request = Fixture::request(&prepared);
        request.archive = archive;
        fixture.engine.prepare(request)?;
    }
    assert_eq!(package.builds.load(Ordering::SeqCst), 1);
    assert_eq!(package.consumers.load(Ordering::SeqCst), 4);
    let bad = fixture.project.temporary_directory().join("invalid.crate");
    fs::write(&bad, b"not an archive")?;
    let mut request = Fixture::request(&prepared);
    request.archive = Some(bad);
    assert!(fixture.engine.prepare(request).is_err());
    assert_eq!(package.builds.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.publisher.publication_count(), 0);
    Ok(())
}

#[test]
fn content_audit_rejects_ignored_archive_files_before_publication_unless_allowed() -> Result {
    let mut fixture = Fixture::new()?;
    let root = fixture.project.root().to_path_buf();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        format!(
            "{}include = [\"src/**\", \"Cargo.toml\", \"generated.txt\"]\n",
            fs::read_to_string(&manifest)?
        ),
    )?;
    fs::write(
        root.join(".gitignore"),
        "/target/\n/.rcr/\n/generated.txt\n",
    )?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Include a generated file"],
        vec!["push", "origin", "master"],
    ] {
        crate::command::run(&root, "git", &args)?;
    }
    fs::write(root.join("generated.txt"), "built during release\n")?;
    let error = fixture
        .engine
        .prepare(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Cargo archive records dirty source"),
        "{error}"
    );
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert!(fixture.git.local_tag("v0.1.0")?.is_none());
    crate::command::run(&root, "git", &["reset", "--hard", "HEAD~1"])?;
    for entry in fs::read_dir(fixture.store.directory())? {
        fs::remove_file(entry?.path())?;
    }
    fixture.engine.components.package =
        Arc::new(CargoPackage::new(&root)?.generated_files(vec!["generated.txt".into()])?);
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    assert!(prepared.artifact().is_some());
    fs::write(root.join("generated.txt"), "different bytes\n")?;
    let mut request = Fixture::request(&prepared);
    request.archive = Some(prepared.artifact().unwrap().path().into());
    fixture.engine.prepare(request)?;
    fixture.engine.components.package = fixture.package.clone();
    let error = fixture
        .engine
        .prepare(Fixture::request(&prepared))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Cargo archive records dirty source"),
        "{error}"
    );
    Ok(())
}

#[test]
fn numeric_override_updates_archive_and_next_without_decreasing_source() -> Result {
    let fixture = Fixture::new()?;
    let output = fixture.engine.release(ReleaseRequest {
        version: Some(Version::new(0, 2, 0)),
        ..ReleaseRequest::default()
    })?;
    assert_eq!(output.artifact().unwrap().version(), &Version::new(0, 2, 0));
    assert_eq!(fixture.package.metadata()?.version, Version::new(0, 2, 1));
    let source = fs::read_to_string(fixture.project.root().join("CHANGELOG.md"))?;
    assert!(source.contains("## 0.2.0 (2026/11/11)"));
    assert!(source.contains("## 0.2.1 (Next)"));
    let other = Fixture::new()?;
    let before = fs::read(other.project.root().join("CHANGELOG.md"))?;
    assert!(
        other
            .engine
            .prepare(ReleaseRequest {
                version: Some(Version::new(0, 0, 1)),
                ..ReleaseRequest::default()
            })
            .is_err()
    );
    assert_eq!(fs::read(other.project.root().join("CHANGELOG.md"))?, before);
    other.git.assert_clean()?;
    Ok(())
}

#[test]
fn tampered_inputs_and_shallow_or_escaping_projects_fail_before_edits() -> Result {
    let mut fixture = Fixture::new()?;
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    for kind in ["name", "timestamp", "source", "override"] {
        let mut request = Fixture::request(&prepared);
        let inputs = request.captured.as_mut().unwrap();
        match kind {
            "name" => inputs.name = "different-crate".into(),
            "timestamp" => inputs.source_date_epoch += 1,
            "source" => inputs.source_commit = "f".repeat(40),
            "override" => request.version = Some(Version::new(0, 2, 0)),
            _ => unreachable!(),
        }
        assert!(fixture.engine.prepare(request).is_err());
        fixture.git.assert_clean()?;
    }
    fixture.engine.components.changelog_path = "../outside.md".into();
    assert!(fixture.engine.prepare(Fixture::request(&prepared)).is_err());
    fixture.git.assert_clean()?;
    fixture.engine.components.changelog_path = "CHANGELOG.md".into();
    let clone = fixture.project.temporary_directory().join("shallow");
    let url = reqwest::Url::from_file_path(fixture.project.remote())
        .unwrap()
        .to_string();
    command::run(
        fixture.project.temporary_directory(),
        "git",
        &[
            "clone",
            "--depth",
            "1",
            "--branch",
            "master",
            &url,
            clone.to_str().unwrap(),
        ],
    )?;
    fixture.engine.components.repository = Arc::new(Git::new(&clone, "master", "origin")?);
    fixture.engine.components.package = Arc::new(CargoPackage::new(&clone)?);
    assert!(
        fixture
            .engine
            .prepare(ReleaseRequest::default())
            .unwrap_err()
            .to_string()
            .contains("full Git history")
    );
    assert_eq!(fixture.publisher.publication_count(), 0);
    Ok(())
}

#[test]
fn same_version_archive_from_another_vcs_commit_is_never_published() -> Result {
    let fixture = Fixture::new()?;
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    let other = Fixture::new()?;
    let archive = other
        .package
        .build(other.store.directory(), other.git.inspect()?.timestamp)?;
    assert_ne!(archive.vcs_commit()?.as_deref(), prepared.commit());
    fs::remove_file(prepared.artifact().unwrap().path())?;
    let mut request = Fixture::request(&prepared);
    request.archive = Some(archive.path().into());
    assert!(
        fixture
            .engine
            .release(request)
            .unwrap_err()
            .to_string()
            .contains("VCS identity")
    );
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert_eq!(fixture.git.remote_tag("v0.1.0")?, None);
    Ok(())
}

#[test]
fn github_without_a_real_durable_uploader_fails_before_publication() -> Result {
    let mut fixture = Fixture::new()?;
    let values = [
        (
            "GITHUB_EVENT_NAME".to_owned(),
            "workflow_dispatch".to_owned(),
        ),
        ("GITHUB_REF".to_owned(), "refs/heads/master".to_owned()),
        (
            "GITHUB_STEP_SUMMARY".to_owned(),
            fixture
                .project
                .temporary_directory()
                .join("summary")
                .to_str()
                .unwrap()
                .to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    fixture.engine.components.execution = Arc::new(
        crate::execution::GitHubExecutionProvider::from_values(values, "master".into()),
    );
    assert!(
        fixture
            .engine
            .release(ReleaseRequest::default())
            .unwrap_err()
            .to_string()
            .contains("durable artifact uploader")
    );
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert_eq!(fixture.store.read()?.unwrap().phase, Phase::Preserve);
    Ok(())
}

struct UntrustedHostEdit(PathBuf);
impl crate::hooks::LifecycleHook<Pushed, Hosted> for UntrustedHostEdit {
    fn id(&self) -> &str {
        "unexpected-host-edit"
    }
    fn after(&self, _: &Hosted, _: &ExecutionContext) -> Result {
        fs::write(self.0.join("README.md"), "Unexpected host edit.\n")?;
        Ok(())
    }
}

#[test]
fn next_preparation_never_stages_unexpected_edits_from_an_earlier_phase() -> Result {
    let mut fixture = Fixture::new()?;
    fixture.engine.hooks.host = fixture
        .engine
        .hooks
        .host
        .with(UntrustedHostEdit(fixture.project.root().into()));
    assert!(
        fixture
            .engine
            .release(ReleaseRequest::default())
            .unwrap_err()
            .to_string()
            .contains("clean checkout")
    );
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.package.metadata()?.version, Version::new(0, 1, 0));
    assert!(
        command::text(command::run(
            fixture.project.root(),
            "git",
            &["diff", "--cached", "--name-only"]
        )?)?
        .is_empty()
    );
    assert_eq!(
        fs::read_to_string(fixture.project.root().join("README.md"))?,
        "Unexpected host edit.\n"
    );
    Ok(())
}

#[test]
fn next_patch_version_after_a_prerelease_is_the_next_prerelease() -> Result {
    let next = |version: &str| -> Result<Option<Version>> {
        let version = Version::parse(version)?;
        NextVersion::Patch.next(&Release::new(
            "widget",
            version.clone(),
            version,
            "a".repeat(40),
            "2026/11/11",
        )?)
    };
    for (released, expected) in [
        ("1.2.0", "1.2.1"),
        ("1.2.0-rc.1", "1.2.0-rc.2"),
        ("1.2.0-rc.9", "1.2.0-rc.10"),
        ("1.2.0-beta", "1.2.0-beta.1"),
        ("1.2.0-1", "1.2.0-2"),
        ("1.2.0-alpha.beta", "1.2.0-alpha.beta.1"),
        ("1.2.0-rc.1.alpha", "1.2.0-rc.1.alpha.1"),
    ] {
        assert_eq!(
            next(released)?,
            Some(Version::parse(expected)?),
            "{released}"
        );
    }
    let overflow = format!("1.2.0-rc.{}", u64::MAX);
    assert!(next(&overflow).is_err());
    // An exact next version may be the final release or another prerelease, but must be greater.
    let release = Release::new(
        "widget",
        Version::parse("1.2.0-rc.1")?,
        Version::parse("1.2.0-rc.1")?,
        "a".repeat(40),
        "2026/11/11",
    )?;
    for exact in ["1.2.0", "1.2.0-rc.2"] {
        let version = Version::parse(exact)?;
        assert_eq!(
            NextVersion::Exact(version.clone()).next(&release)?,
            Some(version)
        );
    }
    for invalid in ["1.2.0-rc.1", "1.2.0-beta", "1.2.0+build"] {
        assert!(
            NextVersion::Exact(Version::parse(invalid)?)
                .next(&release)
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn next_minor_and_major_versions_reset_the_lower_parts() -> Result {
    let next = |policy: NextVersion, version: &str| -> Result<Option<Version>> {
        let version = Version::parse(version)?;
        policy.next(&Release::new(
            "widget",
            version.clone(),
            version,
            "a".repeat(40),
            "2026/11/11",
        )?)
    };
    for (released, minor, major) in [
        ("1.2.4", "1.3.0", "2.0.0"),
        ("0.1.0", "0.2.0", "1.0.0"),
        ("1.2.0-rc.1", "1.3.0", "2.0.0"),
    ] {
        assert_eq!(
            next(NextVersion::Minor, released)?,
            Some(Version::parse(minor)?),
            "minor after {released}"
        );
        assert_eq!(
            next(NextVersion::Major, released)?,
            Some(Version::parse(major)?),
            "major after {released}"
        );
    }
    let minor = format!("1.{}.0", u64::MAX);
    assert!(next(NextVersion::Minor, &minor).is_err());
    let major = format!("{}.0.0", u64::MAX);
    assert!(next(NextVersion::Major, &major).is_err());
    Ok(())
}

#[test]
fn indexed_waits_for_the_registry_listing_without_downloading() -> Result {
    let project = GitProject::cargo_library()?;
    let artifact = CargoPackage::new(project.root())?.build(
        &project.temporary_directory().join("artifacts"),
        1_762_000_000,
    )?;
    let release = Release::new(
        artifact.name(),
        artifact.version().clone(),
        artifact.version().clone(),
        "a".repeat(40),
        "2026/11/11",
    )?;
    let registry = SimulatedRegistry::new(project.temporary_directory().join("registry"))?;
    let verifier = RegistryVerifier::new(2, Duration::ZERO)?;
    assert!(matches!(
        verifier.indexed(&release, &artifact, &registry)?,
        Verification::NotVisible { attempts: 2 }
    ));
    registry.publish(&artifact, &crate::execution::LocalExecutionProvider)?;
    assert_eq!(
        verifier.indexed(&release, &artifact, &registry)?,
        Verification::Verified {
            checksum: artifact.checksum().into()
        }
    );
    // Another archive of the same version conflicts with the listed checksum.
    let other = GitProject::cargo_library()?;
    fs::write(
        other.root().join("src/lib.rs"),
        "pub fn answer() -> u8 {\n    43\n}\n",
    )?;
    let conflicting = CargoPackage::new(other.root())?.build(
        &other.temporary_directory().join("artifacts"),
        1_762_000_000,
    )?;
    assert!(verifier.indexed(&release, &conflicting, &registry).is_err());
    Ok(())
}

/// A GitHub-only source release of the fixture on the `next` channel, as a fresh CI checkout would run it.
fn channel_fixture() -> Result<(Fixture, ReleaseWorkflow)> {
    let fixture = Fixture::new()?;
    let mut engine = ReleaseWorkflow::github(
        fixture.git.clone(),
        fixture.package.clone(),
        fixture.store.clone(),
    )
    .prerelease_channel(crate::channel::PrereleaseChannel::new("next")?);
    engine.components.host = Some(fixture.host.clone());
    engine.components.clock = Arc::new(FixedClock);
    engine.components.validator = Arc::new(CommandValidator {
        commands: vec![vec!["git".into(), "--version".into()]],
    });
    Ok((fixture, engine))
}

fn push_change(root: &Path, file: &str) -> Result<String> {
    fs::write(root.join(file), file)?;
    command::run(root, "git", &["add", "--all"])?;
    command::run(root, "git", &["commit", "-m", &format!("Add {file}")])?;
    command::run(root, "git", &["push", "origin", "master"])?;
    command::text(command::run(root, "git", &["rev-parse", "HEAD"])?)
}

fn hosted(fixture: &Fixture, tag: &str) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&fs::read(
        fixture
            .project
            .temporary_directory()
            .join("host")
            .join(tag)
            .join("release.json"),
    )?)?)
}

#[test]
fn channel_builds_push_only_a_new_tag_and_leave_the_branch_and_changelog_alone() -> Result {
    let (fixture, engine) = channel_fixture()?;
    let root = fixture.project.root();
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    let source = fixture.git.inspect()?.head;
    let output = engine.release(ReleaseRequest::default())?;
    assert_eq!(output.release().version(), &Version::parse("0.1.0-next.1")?);
    let commit = output.commit().unwrap().to_owned();
    assert_eq!(output.next_version(), None);
    // The build commit holds only the version change on top of the source, and no branch has it.
    assert_eq!(
        command::text(command::run(
            root,
            "git",
            &["rev-parse", &format!("{commit}^")]
        )?)?,
        source
    );
    assert_eq!(
        command::text(command::run(
            root,
            "git",
            &["diff", "--name-only", &source, &commit]
        )?)?,
        "Cargo.lock\nCargo.toml"
    );
    assert_eq!(fixture.git.remote_head()?, source);
    assert_eq!(
        fixture.git.remote_tag("v0.1.0-next.1")?,
        Some(commit.clone())
    );
    assert_eq!(
        command::text(command::run(
            fixture.project.remote(),
            "git",
            &["branch", "--contains", &commit]
        )?)?,
        ""
    );
    assert_eq!(
        command::text(command::run(
            root,
            "git",
            &["show", &format!("{commit}:CHANGELOG.md")]
        )?)? + "\n",
        changelog
    );
    let release = hosted(&fixture, "v0.1.0-next.1")?;
    assert_eq!(release["prerelease"], true);
    assert_eq!(release["commit"], commit.as_str());
    assert_eq!(fixture.host.publication_count(), 1);

    // A rerun on a fresh checkout of the same source reconciles the same build.
    command::run(root, "git", &["reset", "--hard", &source])?;
    command::run(root, "git", &["tag", "--delete", "v0.1.0-next.1"])?;
    let again = engine.release(ReleaseRequest::default())?;
    assert_eq!(again.release().version(), output.release().version());
    assert_eq!(again.commit(), Some(commit.as_str()));
    assert_eq!(fixture.host.publication_count(), 1);

    // The next tested commit gets the next build number, even after the branch moves past it.
    command::run(root, "git", &["reset", "--hard", &source])?;
    let tested = push_change(root, "first.txt")?;
    push_change(root, "second.txt")?;
    command::run(root, "git", &["reset", "--hard", &tested])?;
    let second = engine.release(ReleaseRequest::default())?;
    assert_eq!(second.release().version(), &Version::parse("0.1.0-next.2")?);
    assert_eq!(
        command::text(command::run(
            root,
            "git",
            &["rev-parse", &format!("{}^", second.commit().unwrap())]
        )?)?,
        tested
    );
    assert_ne!(fixture.git.remote_head()?, tested);
    assert_eq!(hosted(&fixture, "v0.1.0-next.2")?["prerelease"], true);
    Ok(())
}

#[test]
fn channel_builds_fail_clearly_on_taken_tags_wrong_versions_and_released_bases() -> Result {
    let (fixture, engine) = channel_fixture()?;
    let root = fixture.project.root();
    let source = fixture.git.inspect()?.head;
    // Another run pushes the same build number between preparation and publication.
    let prepared = engine.prepare(ReleaseRequest::default())?;
    assert_eq!(
        prepared.release().version(),
        &Version::parse("0.1.0-next.1")?
    );
    command::run(root, "git", &["reset", "--hard", &source])?;
    let other = push_change(root, "other.txt")?;
    command::run(
        root,
        "git",
        &[
            "push",
            "origin",
            &format!("{other}:refs/tags/v0.1.0-next.1"),
        ],
    )?;
    command::run(
        root,
        "git",
        &["reset", "--hard", prepared.commit().unwrap()],
    )?;
    let error = engine
        .release(Fixture::request(&prepared))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("v0.1.0-next.1 already exists for another build"),
        "{error}"
    );
    assert!(error.contains("concurrency group"), "{error}");
    assert_eq!(
        fixture.git.remote_tag("v0.1.0-next.1")?,
        Some(other.clone())
    );
    assert_eq!(fixture.host.publication_count(), 0);

    // An explicit version must be the build that the channel selects.
    command::run(root, "git", &["reset", "--hard", &other])?;
    command::run(root, "git", &["tag", "--delete", "v0.1.0-next.1"])?;
    let error = engine
        .prepare(ReleaseRequest {
            version: Some(Version::parse("0.1.0-next.9")?),
            ..ReleaseRequest::default()
        })
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("is not the next build on the next channel, 0.1.0-next.2"),
        "{error}"
    );
    command::run(root, "git", &["reset", "--hard", &other])?;
    let explicit = engine.release(ReleaseRequest {
        version: Some(Version::parse("0.1.0-next.2")?),
        ..ReleaseRequest::default()
    })?;
    assert_eq!(
        explicit.release().version(),
        &Version::parse("0.1.0-next.2")?
    );

    // A release of the base pushed while a build runs stops the build before its push.
    command::run(root, "git", &["reset", "--hard", &other])?;
    let third = push_change(root, "third.txt")?;
    let racing = engine.prepare(ReleaseRequest::default())?;
    assert_eq!(racing.release().version(), &Version::parse("0.1.0-next.3")?);
    command::run(
        root,
        "git",
        &["push", "origin", &format!("{other}:refs/tags/v0.1.0")],
    )?;
    let error = engine
        .release(Fixture::request(&racing))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "v0.1.0 was released while this next build ran; nothing was pushed or published"
        ),
        "{error}"
    );
    assert_eq!(fixture.git.remote_tag("v0.1.0-next.3")?, None);

    // A released base needs the next version in the manifest first, for a commit without a build.
    command::run(root, "git", &["reset", "--hard", &third])?;
    let error = engine
        .prepare(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("v0.1.0 is already released"), "{error}");
    assert_eq!(fixture.git.remote_head()?, third);
    Ok(())
}

#[test]
fn channel_builds_can_also_publish_to_the_registry_after_claiming_their_tag() -> Result {
    let fixture = Fixture::new()?;
    let root = fixture.project.root();
    let mut engine = ReleaseWorkflow::new(
        fixture.git.clone(),
        fixture.package.clone(),
        fixture.publisher.clone(),
        fixture.store.clone(),
    )
    .prerelease_channel(crate::channel::PrereleaseChannel::new("next")?);
    engine.components.host = Some(fixture.host.clone());
    engine.components.clock = Arc::new(FixedClock);
    engine.components.verifier = Arc::new(RegistryVerifier::new(3, Duration::ZERO)?);
    engine.components.validator = Arc::new(CommandValidator {
        commands: vec![vec!["git".into(), "--version".into()]],
    });
    let source = fixture.git.inspect()?.head;
    let first = engine.release(ReleaseRequest::default())?;
    assert_eq!(first.release().version(), &Version::parse("0.1.0-next.1")?);
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);
    assert_eq!(fixture.git.remote_head()?, source);
    assert_eq!(hosted(&fixture, "v0.1.0-next.1")?["prerelease"], true);

    // The next commit gets the next number, with its tag pushed before its crate is published.
    command::run(root, "git", &["reset", "--hard", &source])?;
    let second_source = push_change(root, "second.txt")?;
    let second = engine.release(ReleaseRequest::default())?;
    assert_eq!(second.release().version(), &Version::parse("0.1.0-next.2")?);
    assert_eq!(fixture.publisher.publication_count(), 2);
    assert_eq!(
        fixture.git.remote_tag("v0.1.0-next.2")?.as_deref(),
        second.commit()
    );

    // A release of the base pushed while a build runs stops it before its tag and its crate.
    command::run(root, "git", &["reset", "--hard", &second_source])?;
    let third_source = push_change(root, "third.txt")?;
    let racing = engine.prepare(ReleaseRequest::default())?;
    assert_eq!(racing.release().version(), &Version::parse("0.1.0-next.3")?);
    command::run(
        root,
        "git",
        &[
            "push",
            "origin",
            &format!("{third_source}:refs/tags/v0.1.0"),
        ],
    )?;
    let error = engine
        .release(Fixture::request(&racing))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "v0.1.0 was released while this next build ran; nothing was pushed or published"
        ),
        "{error}"
    );
    assert_eq!(fixture.publisher.publication_count(), 2);
    assert_eq!(fixture.git.remote_tag("v0.1.0-next.3")?, None);
    Ok(())
}

#[test]
fn a_version_below_a_release_on_the_branch_is_refused_before_any_change() -> Result {
    let fixture = Fixture::new()?;
    let root = fixture.project.root();
    let head = fixture.git.inspect()?.head;
    // A higher release outside the history of the branch leaves an older line free to release.
    let other = command::text(command::run(
        root,
        "git",
        &["commit-tree", "HEAD^{tree}", "-m", "Another line"],
    )?)?;
    command::run(
        root,
        "git",
        &["push", "origin", &format!("{other}:refs/tags/v9.0.0")],
    )?;
    command::run(
        root,
        "git",
        &["push", "origin", &format!("{head}:refs/tags/v0.1.0-rc.1")],
    )?;
    fixture.engine.prepare(ReleaseRequest::default())?;
    command::run(root, "git", &["reset", "--hard", &head])?;

    // A release on the history, on the remote or only in this checkout, is refused.
    for push in [true, false] {
        command::run(root, "git", &["tag", "v0.9.0", &head])?;
        if push {
            command::run(root, "git", &["push", "origin", "v0.9.0"])?;
            command::run(root, "git", &["tag", "--delete", "v0.9.0"])?;
        }
        for version in [None, Some(Version::parse("0.8.0")?)] {
            let error = fixture
                .engine
                .prepare(ReleaseRequest {
                    version,
                    ..ReleaseRequest::default()
                })
                .unwrap_err()
                .to_string();
            assert!(error.contains("is not higher than v0.9.0"), "{error}");
        }
        assert_eq!(fixture.git.inspect()?.head, head);
        fixture.git.assert_clean()?;
        if push {
            command::run(root, "git", &["push", "origin", ":refs/tags/v0.9.0"])?;
        }
    }
    assert_eq!(fixture.publisher.publication_count(), 0);
    Ok(())
}

struct EditThenFail(PathBuf);
impl ReleaseValidator for EditThenFail {
    fn validate(&self, _: ValidationInput<'_>, _: &ExecutionContext) -> Result {
        Err(crate::Error::invalid("validation failed"))
    }
}
impl crate::hooks::LifecycleHook<Analyzed, Edited> for EditThenFail {
    fn id(&self) -> &str {
        "edit-files"
    }
    fn after(&self, _: &Edited, _: &ExecutionContext) -> Result {
        fs::write(self.0.join("src/lib.rs"), "// Release edit.\n")?;
        fs::write(self.0.join("generated.txt"), "New file.\n")?;
        command::run(&self.0, "git", &["mv", "notes.txt", "renamed.txt"])?;
        Ok(())
    }
}

struct FailAfterCommit(PathBuf);
impl crate::hooks::LifecycleHook<Validated, Committed> for FailAfterCommit {
    fn id(&self) -> &str {
        "fail-after-commit"
    }
    fn after(&self, _: &Committed, _: &ExecutionContext) -> Result {
        fs::write(self.0.join("src/lib.rs"), "// Hook edit.\n")?;
        Err(crate::Error::invalid("after commit"))
    }
}

#[test]
fn a_failure_after_the_release_commit_restores_nothing() -> Result {
    let mut fixture = Fixture::new()?;
    let root = fixture.project.root().to_path_buf();
    fixture.engine.hooks.commit = fixture
        .engine
        .hooks
        .commit
        .with(FailAfterCommit(root.clone()));
    let request = ReleaseRequest {
        version: Some(Version::parse("0.2.0")?),
        ..ReleaseRequest::default()
    };
    fixture.engine.release(request).unwrap_err();
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs"))?,
        "// Hook edit.\n"
    );
    Ok(())
}

struct FailCommit;
impl crate::hooks::LifecycleHook<Validated, Committed> for FailCommit {
    fn id(&self) -> &str {
        "fail-commit"
    }
    fn before(&self, _: &Validated, _: &ExecutionContext) -> Result {
        Err(crate::Error::invalid("commit refused"))
    }
}

#[test]
fn a_failure_before_the_release_commit_restores_the_edited_files() -> Result {
    for validation in [true, false] {
        let mut fixture = Fixture::new()?;
        let root = fixture.project.root().to_path_buf();
        let head = push_change(&root, "notes.txt")?;
        let before = fs::read_to_string(root.join("Cargo.toml"))?;
        if validation {
            fixture.engine.hooks.prepare = fixture
                .engine
                .hooks
                .prepare
                .with(EditThenFail(root.clone()));
            fixture.engine.components.validator = Arc::new(EditThenFail(root.clone()));
        } else {
            fixture.engine.hooks.commit = fixture.engine.hooks.commit.with(FailCommit);
        }
        let request = ReleaseRequest {
            version: Some(Version::parse("0.2.0")?),
            ..ReleaseRequest::default()
        };
        fixture.engine.release(request).unwrap_err();
        assert_eq!(fixture.git.inspect()?.head, head);
        assert_eq!(fs::read_to_string(root.join("Cargo.toml"))?, before);
        if validation {
            // New files stay, so only they keep the checkout dirty.
            assert!(
                !root.join("README.md").exists()
                    || !fs::read_to_string(root.join("README.md"))?.contains("Release edit.")
            );
            assert!(root.join("notes.txt").exists());
            for new in ["generated.txt", "renamed.txt"] {
                assert!(root.join(new).exists());
                fs::remove_file(root.join(new))?;
            }
        }
        fixture.git.assert_clean()?;
    }
    Ok(())
}

#[test]
fn a_failed_release_keeps_the_changes_it_found() -> Result {
    let fixture = Fixture::new()?;
    let readme = fixture.project.root().join("README.md");
    fs::write(&readme, "Work in progress.\n")?;
    fixture
        .engine
        .prepare(ReleaseRequest::default())
        .unwrap_err();
    assert_eq!(fs::read_to_string(readme)?, "Work in progress.\n");
    Ok(())
}

#[test]
fn a_channel_build_is_compared_with_stable_releases_on_the_remote_branch_only() -> Result {
    let (fixture, engine) = channel_fixture()?;
    let root = fixture.project.root();
    let head = fixture.git.inspect()?.head;
    command::run(root, "git", &["tag", "v0.1.0-rc.1", &head])?;
    command::run(root, "git", &["push", "origin", "v0.1.0-rc.1"])?;
    engine.prepare(ReleaseRequest::default())?;
    command::run(root, "git", &["checkout", "--force", "master"])?;

    // A release made on the branch after the source of the build counts too.
    let later = push_change(root, "later")?;
    command::run(root, "git", &["tag", "v0.9.0", &later])?;
    command::run(root, "git", &["push", "origin", "v0.9.0"])?;
    command::run(root, "git", &["reset", "--hard", &head])?;
    let error = engine
        .prepare(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("is not higher than v0.9.0"), "{error}");
    fixture.git.assert_clean()?;
    Ok(())
}

#[test]
fn a_rerun_from_the_release_commit_keeps_the_source_commit_time() -> Result {
    let fixture = Fixture::new()?;
    let source = fixture.git.inspect()?.head;
    let released = fixture.engine.release(ReleaseRequest::default())?;
    let commit = released.commit().unwrap();
    let version = released.release().version();
    assert_eq!(fixture.git.release_source(commit, version)?, source);
    // Any other commit is its own source.
    assert_eq!(fixture.git.release_source(&source, version)?, source);
    assert_eq!(
        fixture
            .git
            .release_source(commit, &Version::parse("9.0.0")?)?,
        commit
    );
    Ok(())
}

struct LaterClock;

impl crate::engine::ReleaseClock for LaterClock {
    fn date(&self) -> Result<String> {
        Ok("2099/01/01".into())
    }
}

#[test]
fn a_rerun_from_the_source_commit_reuses_the_release_commit() -> Result {
    let mut fixture = Fixture::new()?;
    let root = fixture.project.root().to_path_buf();
    let source = fixture.git.inspect()?.head;
    let released = fixture.engine.release(ReleaseRequest::default())?;
    let commit = released.commit().unwrap().to_owned();
    let head = fixture.git.remote_head()?;
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    // A rerun on a later day, as separate preparation and release steps.
    fixture.engine.components.clock = Arc::new(LaterClock);
    command::run(&root, "git", &["reset", "--hard", &source])?;
    assert_eq!(fixture.git.check_push()?, "Verified push access to master");
    let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
    assert_eq!(prepared.commit(), Some(commit.as_str()));
    let again = fixture.engine.release(Fixture::request(&prepared))?;
    assert_eq!(again.commit(), Some(commit.as_str()));
    assert_eq!(fixture.git.remote_head()?, head);
    assert_eq!(fs::read_to_string(root.join("CHANGELOG.md"))?, changelog);
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);

    // The release commit of another version is not a rerun of this one.
    command::run(&root, "git", &["reset", "--hard", &source])?;
    let error = fixture
        .engine
        .prepare(ReleaseRequest {
            version: Some(Version::parse("2.0.0")?),
            ..ReleaseRequest::default()
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("which does not release 2.0.0"), "{error}");
    assert_eq!(fixture.git.inspect()?.head, source);
    assert_eq!(fixture.git.remote_head()?, head);

    // Work merged after the next development commit does not stop the rerun, also without the local tag.
    command::run(&root, "git", &["reset", "--hard", &head])?;
    let merged = push_change(&root, "merged.txt")?;
    command::run(&root, "git", &["reset", "--hard", &source])?;
    command::run(&root, "git", &["tag", "--delete", "v0.1.0"])?;
    let again = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(again.commit(), Some(commit.as_str()));
    assert_eq!(fixture.git.remote_head()?, merged);

    // A build of a declared channel does not either, although any other prerelease does.
    command::run(&root, "git", &["reset", "--hard", &source])?;
    push_tag(&fixture, &merged, "v0.2.0-next.1")?;
    let error = fixture.git.check_push().unwrap_err().to_string();
    assert!(
        error.contains("v0.2.0-next.1 was released after v0.1.0"),
        "{error}"
    );
    let channel = crate::channel::PrereleaseChannel::new("next")?;
    (*fixture.git)
        .clone()
        .with_channels(vec![channel])
        .check_push()?;
    command::run(&root, "git", &["push", "origin", ":v0.2.0-next.1"])?;

    // A later release on the branch does.
    command::run(&root, "git", &["reset", "--hard", &merged])?;
    let pending = fs::read_to_string(root.join("CHANGELOG.md"))?;
    fs::write(
        root.join("CHANGELOG.md"),
        pending.replace(
            "- Your contribution here.",
            "- Merged.\n- Your contribution here.",
        ),
    )?;
    push_change(&root, "entry.txt")?;
    fixture.engine.release(ReleaseRequest::default())?;
    command::run(&root, "git", &["reset", "--hard", &source])?;
    let error = fixture.git.check_push().unwrap_err().to_string();
    assert!(error.contains("was released after v0.1.0"), "{error}");
    let error = fixture
        .engine
        .prepare(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("was released after v0.1.0"), "{error}");
    Ok(())
}

#[test]
fn a_branch_that_moved_without_a_release_of_the_source_stays_refused() -> Result {
    let fixture = Fixture::new()?;
    let root = fixture.project.root();
    let source = fixture.git.inspect()?.head;
    let moved = push_change(root, "moved.txt")?;
    // A release made from a later commit is not a rerun of the source commit.
    fixture.engine.release(ReleaseRequest::default())?;
    command::run(root, "git", &["reset", "--hard", &source])?;
    assert_eq!(fixture.git.released_from(&source)?, None);
    assert!(fixture.git.released_from(&moved)?.is_some());
    let error = fixture.git.check_push().unwrap_err().to_string();
    assert!(error.contains("no pushed release tag"), "{error}");
    let error = fixture
        .engine
        .prepare(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("must match its remote"), "{error}");

    // Without its pushed tag, a release commit shows nothing.
    command::run(root, "git", &["push", "origin", ":refs/tags/v0.1.0"])?;
    assert_eq!(fixture.git.released_from(&moved)?, None);
    Ok(())
}

/// Fails the first time that it runs, before or after a phase.
struct FailOnce {
    after: bool,
    failed: AtomicBool,
}

impl FailOnce {
    fn before() -> Self {
        Self {
            after: false,
            failed: AtomicBool::new(false),
        }
    }
    fn after() -> Self {
        Self {
            after: true,
            failed: AtomicBool::new(false),
        }
    }
    fn fail(&self, now: bool) -> Result {
        if now && !self.failed.swap(true, Ordering::SeqCst) {
            return Err(Error::invalid("expected failure"));
        }
        Ok(())
    }
}

impl<I, O> crate::hooks::LifecycleHook<I, O> for FailOnce {
    fn id(&self) -> &str {
        "fail-once"
    }
    fn before(&self, _: &I, _: &ExecutionContext) -> Result {
        self.fail(!self.after)
    }
    fn after(&self, _: &O, _: &ExecutionContext) -> Result {
        self.fail(self.after)
    }
}

/// A fixture that pushes only release tags, with dated changelog sections for `versions`, oldest first.
fn tag_only_fixture(versions: &[&str]) -> Result<Fixture> {
    let mut fixture = Fixture::new()?;
    fixture.engine.components.branch_updates = BranchUpdates::None;
    fixture.engine.components.next_version = Arc::new(NextVersion::Disabled);
    date_versions(fixture.project.root(), versions)?;
    push_change(fixture.project.root(), "dated.txt")?;
    Ok(fixture)
}

fn date_versions(root: &Path, versions: &[&str]) -> Result {
    let sections: String = versions
        .iter()
        .rev()
        .map(|version| format!("## {version} (2026/11/10)\n\n- Changes of {version}.\n\n"))
        .collect();
    fs::write(
        root.join("CHANGELOG.md"),
        format!("# Changelog\n\n{sections}"),
    )?;
    Ok(())
}

fn explicit(version: &str) -> ReleaseRequest {
    ReleaseRequest {
        version: Some(Version::parse(version).unwrap()),
        ..ReleaseRequest::default()
    }
}

/// The message of a refused release, which must not change the checkout.
fn refused(fixture: &Fixture, request: ReleaseRequest) -> Result<String> {
    let before = fixture.git.inspect()?;
    let error = fixture.engine.prepare(request).unwrap_err().to_string();
    let after = fixture.git.inspect()?;
    assert_eq!((after.head, after.tree), (before.head, before.tree));
    fixture.git.assert_clean()?;
    Ok(error)
}

fn reset(fixture: &Fixture, commit: &str) -> Result {
    command::run(fixture.project.root(), "git", &["reset", "--hard", commit])?;
    Ok(())
}

#[test]
fn a_tag_only_release_needs_a_version_and_pushes_only_its_tag() -> Result {
    let mut fixture = tag_only_fixture(&["0.1.0", "0.3.0"])?;
    fixture.engine.components.floating_tags = vec![FloatingTag::Major];
    let root = fixture.project.root();
    let source = fixture.git.inspect()?.head;
    let error = refused(&fixture, ReleaseRequest::default())?;
    assert!(error.contains("needs an explicit version"), "{error}");

    let output = fixture.engine.release(explicit("0.3.0"))?;
    let commit = output.commit().unwrap().to_owned();
    assert_eq!(output.next_version(), None);
    assert_eq!(output.development_commit(), None);
    assert_eq!(fixture.git.remote_head()?, source);
    assert_eq!(fixture.git.remote_tag("v0.3.0")?, Some(commit.clone()));
    assert_eq!(fixture.git.remote_tag("v0")?, Some(commit.clone()));
    assert_eq!(
        command::text(command::run(
            root,
            "git",
            &["show", "-s", "--format=%P%n%B", &commit]
        )?)?
        .trim_end(),
        format!("{source}\nRelease 0.3.0\n\nRelease-Source: {source}\nBranch-Updates: none")
    );
    assert_eq!(
        command::text(command::run(
            root,
            "git",
            &["diff", "--name-only", &source, &commit]
        )?)?,
        "Cargo.lock\nCargo.toml"
    );
    assert_eq!(hosted(&fixture, "v0.3.0")?["commit"], commit.as_str());

    // The manifest on the branch still has 0.1.0, which is not higher than the release.
    reset(&fixture, &source)?;
    let error = refused(&fixture, explicit("0.1.0"))?;
    assert!(error.contains("0.1.0 is not higher than v0.3.0"), "{error}");
    Ok(())
}

#[test]
fn a_tag_only_release_of_the_manifest_version_tags_the_source_commit() -> Result {
    let fixture = tag_only_fixture(&["0.1.0"])?;
    let source = fixture.git.inspect()?.head;
    for _ in 0..2 {
        let output = fixture.engine.release(explicit("0.1.0"))?;
        assert_eq!(output.commit(), Some(source.as_str()));
        command::run(
            fixture.project.root(),
            "git",
            &["tag", "--delete", "v0.1.0"],
        )?;
    }
    assert_eq!(fixture.git.remote_head()?, source);
    assert_eq!(fixture.git.remote_tag("v0.1.0")?, Some(source.clone()));
    assert_eq!(fixture.publisher.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);

    // The rerun also works after the branch moved.
    push_change(fixture.project.root(), "moved.txt")?;
    reset(&fixture, &source)?;
    fixture.engine.release(explicit("0.1.0"))?;
    assert_eq!(fixture.publisher.publication_count(), 1);
    Ok(())
}

#[test]
fn a_tag_only_release_needs_a_dated_changelog_section() -> Result {
    let mut fixture = tag_only_fixture(&["0.1.0"])?;
    let root = fixture.project.root().to_path_buf();
    let undated = "has no dated section for 0.2.0";
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(error.contains(undated), "{error}");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.2.0 (Next)\n\n- Pending.\n- Your contribution here.\n",
    )?;
    push_change(&root, "pending.txt")?;
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(error.contains(undated), "{error}");
    // Without a changelog there is nothing to date, whether it is disabled or has no file.
    let source = fixture.git.inspect()?.head;
    fixture.engine.components.changelog = Arc::new(crate::changelog::NoChangelog);
    fixture.engine.release(explicit("0.2.0"))?;
    reset(&fixture, &source)?;
    fs::remove_file(root.join("CHANGELOG.md"))?;
    push_change(&root, "removed.txt")?;
    fixture.engine.components.changelog = Arc::new(crate::changelog::AutomaticChangelog::default());
    let output = fixture.engine.release(explicit("0.3.0"))?;
    assert_eq!(output.notes(), "Release 0.3.0.");
    assert!(!root.join("CHANGELOG.md").exists());
    Ok(())
}

#[test]
fn several_versions_can_be_released_from_one_source_commit() -> Result {
    let fixture = tag_only_fixture(&["0.2.0-rc.1", "0.2.0"])?;
    let source = fixture.git.inspect()?.head;
    let candidate = fixture.engine.release(explicit("0.2.0-rc.1"))?;
    // The checkout stays at the release commit, which is not a source commit.
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(
        error.contains(&format!("git reset --keep {source}")),
        "{error}"
    );
    reset(&fixture, &source)?;
    let complete = fixture.engine.release(explicit("0.2.0"))?;
    assert_ne!(candidate.commit(), complete.commit());
    assert_eq!(complete.release().source_commit(), source);
    assert_eq!(fixture.publisher.publication_count(), 2);
    // The highest one is still a rerun, on a checkout without its tag.
    reset(&fixture, &source)?;
    command::run(
        fixture.project.root(),
        "git",
        &["tag", "--delete", "v0.2.0", "v0.2.0-rc.1"],
    )?;
    let again = fixture.engine.release(explicit("0.2.0"))?;
    assert_eq!(again.commit(), complete.commit());
    assert_eq!(fixture.publisher.publication_count(), 2);
    Ok(())
}

#[test]
fn a_tag_only_release_can_start_behind_the_branch_tip() -> Result {
    let fixture = tag_only_fixture(&["0.2.0", "0.3.0", "0.4.0"])?;
    let root = fixture.project.root();
    let older = fixture.git.inspect()?.head;
    let newer = push_change(root, "newer.txt")?;
    fixture.engine.release(explicit("0.3.0"))?;
    // A fresh checkout of the older commit has neither the later release nor its tag.
    reset(&fixture, &older)?;
    command::run(root, "git", &["tag", "--delete", "v0.3.0"])?;
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(error.contains("0.2.0 is not higher than v0.3.0"), "{error}");
    let output = fixture.engine.release(explicit("0.4.0"))?;
    assert_eq!(output.release().source_commit(), older);
    assert_eq!(fixture.git.remote_head()?, newer);

    // A commit that the branch does not have is no source commit.
    command::run(root, "git", &["commit", "--allow-empty", "-m", "Local"])?;
    let local = command::text(command::run(root, "git", &["rev-parse", "HEAD"])?)?;
    reset(&fixture, &local)?;
    let error = refused(&fixture, explicit("0.5.0"))?;
    assert!(
        error.contains("must be on the remote release branch"),
        "{error}"
    );
    Ok(())
}

#[test]
fn a_tag_only_release_never_takes_a_tag_of_another_commit() -> Result {
    let fixture = tag_only_fixture(&["0.2.0"])?;
    let source = fixture.git.inspect()?.head;
    let output = fixture.engine.release(explicit("0.2.0"))?;
    reset(&fixture, &source)?;
    push_change(fixture.project.root(), "later.txt")?;
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(
        error.contains("v0.2.0 is already released from another commit"),
        "{error}"
    );
    assert_eq!(
        fixture.git.remote_tag("v0.2.0")?.as_deref(),
        output.commit()
    );
    Ok(())
}

#[test]
fn a_tag_only_release_resumes_after_a_failure_at_each_stage_and_a_moved_branch() -> Result {
    type Break = fn(&mut ReleaseHooks);
    let stages: [(&str, bool, Break); 9] = [
        ("before commit", false, |hooks| {
            hooks.commit = std::mem::take(&mut hooks.commit).with(FailOnce::before())
        }),
        ("after commit", false, |hooks| {
            hooks.commit = std::mem::take(&mut hooks.commit).with(FailOnce::after())
        }),
        ("after build", false, |hooks| {
            hooks.build = std::mem::take(&mut hooks.build).with(FailOnce::after())
        }),
        ("after tag", false, |hooks| {
            hooks.tag = std::mem::take(&mut hooks.tag).with(FailOnce::after())
        }),
        ("before publish", false, |hooks| {
            hooks.publish = std::mem::take(&mut hooks.publish).with(FailOnce::before())
        }),
        ("after publish", false, |hooks| {
            hooks.publish = std::mem::take(&mut hooks.publish).with(FailOnce::after())
        }),
        ("after push", true, |hooks| {
            hooks.push = std::mem::take(&mut hooks.push).with(FailOnce::after())
        }),
        ("before host", true, |hooks| {
            hooks.host = std::mem::take(&mut hooks.host).with(FailOnce::before())
        }),
        ("after host", true, |hooks| {
            hooks.host = std::mem::take(&mut hooks.host).with(FailOnce::after())
        }),
    ];
    for (stage, tagged, fail) in stages {
        let mut fixture = tag_only_fixture(&["0.2.0"])?;
        let source = fixture.git.inspect()?.head;
        fail(&mut fixture.engine.hooks);
        let error = fixture.engine.release(explicit("0.2.0")).unwrap_err();
        assert!(
            error.to_string().contains("expected failure"),
            "{stage}: {error}"
        );
        let tag = fixture.git.remote_tag("v0.2.0")?;
        assert_eq!(tag.is_some(), tagged, "{stage}");
        // The branch moves before the rerun.
        let other = fixture.project.temporary_directory().join("other");
        command::run(
            fixture.project.temporary_directory(),
            "git",
            &[
                "clone",
                "--quiet",
                fixture.project.remote().to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        )?;
        for args in [
            ["config", "user.name", "Other"],
            ["config", "user.email", "other@example.com"],
            ["config", "commit.gpgsign", "false"],
        ] {
            command::run(&other, "git", &args)?;
        }
        let moved = push_change(&other, "moved.txt")?;
        if tagged {
            // A pushed release is found again from a fresh checkout of the source commit.
            reset(&fixture, &source)?;
            command::run(
                fixture.project.root(),
                "git",
                &["tag", "--delete", "v0.2.0"],
            )?;
        }
        let output = fixture.engine.release(explicit("0.2.0"))?;
        assert_eq!(output.release().source_commit(), source, "{stage}");
        assert_eq!(
            fixture.git.remote_tag("v0.2.0")?.as_deref(),
            output.commit(),
            "{stage}"
        );
        assert!(
            tag.is_none() || tag.as_deref() == output.commit(),
            "{stage}"
        );
        assert_eq!(fixture.git.remote_head()?, moved, "{stage}");
        assert_eq!(fixture.publisher.publication_count(), 1, "{stage}");
        assert_eq!(fixture.host.publication_count(), 1, "{stage}");
    }
    Ok(())
}

#[test]
fn a_branch_may_move_between_preparation_and_publication_of_a_tag_only_release() -> Result {
    let fixture = tag_only_fixture(&["0.2.0"])?;
    let source = fixture.git.inspect()?.head;
    let prepared = fixture.engine.prepare(explicit("0.2.0"))?;
    let request = ReleaseRequest {
        captured: Some(prepared.captured().clone()),
        ..explicit("0.2.0")
    };
    reset(&fixture, &source)?;
    let moved = push_change(fixture.project.root(), "moved.txt")?;
    reset(&fixture, prepared.commit().unwrap())?;
    let output = fixture.engine.release(request)?;
    assert_eq!(output.commit(), prepared.commit());
    assert_eq!(fixture.git.remote_head()?, moved);

    // A branch that lost the source commit stops the release before publication.
    let fixture = tag_only_fixture(&["0.2.0"])?;
    let prepared = fixture.engine.prepare(explicit("0.2.0"))?;
    let request = ReleaseRequest {
        captured: Some(prepared.captured().clone()),
        ..explicit("0.2.0")
    };
    command::run(
        fixture.project.remote(),
        "git",
        &["update-ref", "refs/heads/master", "refs/heads/master~1"],
    )?;
    fixture.engine.release(request).unwrap_err();
    assert_eq!(fixture.publisher.publication_count(), 0);
    assert_eq!(fixture.git.remote_tag("v0.2.0")?, None);
    Ok(())
}

#[test]
fn a_tag_only_release_still_belongs_to_the_branch_after_branch_updates_is_push() -> Result {
    let mut fixture = tag_only_fixture(&["0.2.0"])?;
    let root = fixture.project.root().to_path_buf();
    let source = fixture.git.inspect()?.head;
    fixture.engine.release(explicit("0.2.0"))?;
    reset(&fixture, &source)?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.3.0 (Next)\n\n- Pending.\n- Your contribution here.\n",
    )?;
    let later = push_change(&root, "later.txt")?;
    let history = GitHistory::new((*fixture.git).clone()).read(&later)?;
    assert_eq!(history.last_release.unwrap().tag, "v0.2.0");
    assert_eq!(history.commits.len(), 1);

    fixture.engine.components.branch_updates = BranchUpdates::Push;
    let error = refused(&fixture, explicit("0.1.0"))?;
    assert!(error.contains("0.1.0 is not higher than v0.2.0"), "{error}");
    let output = fixture.engine.release(explicit("0.3.0"))?;
    assert_eq!(fixture.git.remote_head()?, output.commit().unwrap());
    Ok(())
}

#[test]
fn a_semantic_tag_only_release_needs_no_version_or_dated_section() -> Result {
    let fixture = semantic_tag_only_fixture()?;
    let root = fixture.project.root().to_path_buf();
    let feature = |name: &str| -> Result<String> {
        fs::write(root.join(name), name)?;
        for args in [
            vec!["add", "--all"],
            vec!["commit", "-m", "feat: add a file"],
            vec!["push", "origin", "master"],
        ] {
            command::run(&root, "git", &args)?;
        }
        command::text(command::run(&root, "git", &["rev-parse", "HEAD"])?)
    };
    let source = feature("first.txt")?;
    let first = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(first.release().version(), &Version::new(1, 0, 0));
    assert_eq!(fixture.git.remote_head()?, source);
    // A rerun repeats the same analysis.
    reset(&fixture, &source)?;
    let again = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(again.commit(), first.commit());
    assert_eq!(fixture.publisher.publication_count(), 1);
    // The next release starts after the first one, also without its tag in the checkout.
    reset(&fixture, &source)?;
    let next = feature("second.txt")?;
    command::run(&root, "git", &["tag", "--delete", "v1.0.0"])?;
    let second = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(second.release().version(), &Version::new(1, 1, 0));
    assert_eq!(fixture.git.remote_head()?, next);
    Ok(())
}

/// A tag-only fixture with the semantic workflow.
fn semantic_tag_only_fixture() -> Result<Fixture> {
    let mut fixture = tag_only_fixture(&[])?;
    fixture.engine = fixture
        .engine
        .semantic(Arc::new(GitHistory::new((*fixture.git).clone()).tag_only()));
    Ok(fixture)
}

/// Commits everything as `message`, pushes it and returns the commit.
fn push_all(root: &Path, message: &str) -> Result<String> {
    for args in [
        vec!["add", "--all"],
        vec!["commit", "--allow-empty", "-m", message],
        vec!["push", "origin", "HEAD"],
    ] {
        command::run(root, "git", &args)?;
    }
    command::text(command::run(root, "git", &["rev-parse", "HEAD"])?)
}

#[test]
fn a_semantic_rerun_after_another_version_names_the_existing_release_commit() -> Result {
    let mut fixture = semantic_tag_only_fixture()?;
    fixture.engine.components.branch_updates = BranchUpdates::Push;
    let source = push_all(fixture.project.root(), "feat: add a file")?;
    let output = fixture.engine.release(explicit("1.0.1"))?;
    // The commits select 1.0.0, which is lower than the release of the same source.
    reset(&fixture, &source)?;
    let error = refused(&fixture, ReleaseRequest::default())?;
    let commit = output.commit().unwrap();
    assert!(
        error.contains(&format!("the branch has release commit {commit}"))
            && error.contains("does not release 1.0.0; rerun with its version"),
        "{error}"
    );
    let again = fixture.engine.release(explicit("1.0.1"))?;
    assert_eq!(again.commit(), output.commit());
    Ok(())
}

#[test]
fn a_semantic_release_is_finished_with_its_inputs_after_a_higher_one_from_an_older_commit() -> Result
{
    let mut fixture = semantic_tag_only_fixture()?;
    let root = fixture.project.root().to_path_buf();
    let older = push_all(&root, "feat: add a file")?;
    let source = push_all(&root, "feat: add another file")?;
    fixture.engine.hooks.host =
        std::mem::take(&mut fixture.engine.hooks.host).with(FailOnce::before());
    let request = Fixture::request(&fixture.engine.prepare(ReleaseRequest::default())?);
    fixture.engine.release(request.clone()).unwrap_err();
    let commit = fixture.git.remote_tag("v1.0.0")?;
    assert!(commit.is_some());
    reset(&fixture, &older)?;
    fixture.engine.release(explicit("2.0.0"))?;
    reset(&fixture, &source)?;
    refused(&fixture, ReleaseRequest::default())?;
    let output = fixture.engine.release(request)?;
    assert_eq!(output.commit(), commit.as_deref());
    assert_eq!(
        hosted(&fixture, "v1.0.0")?["commit"].as_str(),
        commit.as_deref()
    );
    Ok(())
}

#[test]
fn a_pushed_release_is_finished_after_a_higher_release() -> Result {
    // In push mode, from the release commit with the saved inputs.
    let mut fixture = Fixture::new()?;
    let root = fixture.project.root().to_path_buf();
    fixture.engine.components.next_version = Arc::new(NextVersion::Disabled);
    fixture.engine.hooks.host =
        std::mem::take(&mut fixture.engine.hooks.host).with(FailOnce::before());
    let request = Fixture::request(&fixture.engine.prepare(ReleaseRequest::default())?);
    let error = fixture.engine.release(request.clone()).unwrap_err();
    assert!(error.to_string().contains("expected failure"), "{error}");
    let commit = fixture.git.inspect()?.head;
    assert_eq!(fixture.git.remote_tag("v0.1.0")?, Some(commit.clone()));
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    fs::write(
        root.join("CHANGELOG.md"),
        changelog.replacen(
            "## 0.1.0",
            "## 0.2.0 (Next)\n\n- Later.\n- Your contribution here.\n\n## 0.1.0",
            1,
        ),
    )?;
    push_all(&root, "Later")?;
    fixture.engine.release(explicit("0.2.0"))?;
    let head = fixture.git.remote_head()?;
    reset(&fixture, &commit)?;
    let output = fixture.engine.release(request)?;
    assert_eq!(output.commit(), Some(commit.as_str()));
    assert_eq!(hosted(&fixture, "v0.1.0")?["commit"], commit.as_str());
    assert_eq!(fixture.git.remote_head()?, head);
    assert_eq!(fixture.publisher.publication_count(), 2);

    // In tag-only mode, with and without the saved inputs.
    for saved in [true, false] {
        let mut fixture = tag_only_fixture(&["0.2.0", "0.3.0"])?;
        let root = fixture.project.root().to_path_buf();
        let source = fixture.git.inspect()?.head;
        fixture.engine.hooks.host =
            std::mem::take(&mut fixture.engine.hooks.host).with(FailOnce::before());
        let prepared = fixture.engine.prepare(explicit("0.2.0"))?;
        let request = ReleaseRequest {
            captured: saved.then(|| prepared.captured().clone()),
            ..explicit("0.2.0")
        };
        fixture.engine.release(request.clone()).unwrap_err();
        reset(&fixture, &source)?;
        push_change(&root, "later.txt")?;
        fixture.engine.release(explicit("0.3.0"))?;
        reset(&fixture, &source)?;
        let output = fixture.engine.release(request)?;
        assert_eq!(output.commit(), prepared.commit(), "{saved}");
        assert_eq!(
            hosted(&fixture, "v0.2.0")?["commit"],
            prepared.commit().unwrap()
        );
        assert_eq!(fixture.publisher.publication_count(), 2);
    }

    // Also when the version comes from commits.
    let mut fixture = semantic_tag_only_fixture()?;
    let root = fixture.project.root().to_path_buf();
    let source = push_all(&root, "feat: first")?;
    fixture.engine.hooks.host =
        std::mem::take(&mut fixture.engine.hooks.host).with(FailOnce::before());
    fixture
        .engine
        .release(ReleaseRequest::default())
        .unwrap_err();
    reset(&fixture, &source)?;
    push_all(&root, "feat: second")?;
    let second = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(second.release().version(), &Version::new(1, 1, 0));
    reset(&fixture, &source)?;
    let first = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(first.release().version(), &Version::new(1, 0, 0));
    assert_eq!(
        hosted(&fixture, "v1.0.0")?["commit"],
        first.commit().unwrap()
    );
    Ok(())
}

#[test]
fn a_semantic_tag_only_release_directly_on_its_source_commit_can_be_repeated() -> Result {
    for given in [None, Some("1.0.0")] {
        for pushed in [false, true] {
            let mut fixture = semantic_tag_only_fixture()?;
            let root = fixture.project.root().to_path_buf();
            fixture.engine.components.changelog = Arc::new(crate::changelog::NoChangelog);
            fixture.package.set_version(&Version::new(1, 0, 0))?;
            let source = push_all(&root, "feat: first")?;
            let request = given.map(explicit).unwrap_or_default();
            if pushed {
                fixture.engine.release(request.clone())?;
                command::run(&root, "git", &["tag", "--delete", "v1.0.0"])?;
            } else {
                fixture.engine.hooks.push =
                    std::mem::take(&mut fixture.engine.hooks.push).with(FailOnce::before());
                fixture.engine.release(request.clone()).unwrap_err();
                assert_eq!(fixture.git.remote_tag("v1.0.0")?, None);
                assert_eq!(fixture.git.local_tag("v1.0.0")?, Some(source.clone()));
            }
            let output = fixture.engine.release(request)?;
            assert_eq!(output.commit(), Some(source.as_str()));
            assert_eq!(output.release().version(), &Version::new(1, 0, 0));
            assert_eq!(fixture.git.remote_tag("v1.0.0")?, Some(source.clone()));
            assert_eq!(fixture.publisher.publication_count(), 1);
            // Later commits start after that release.
            let later = push_all(&root, "fix: second")?;
            let history = GitHistory::new((*fixture.git).clone()).tag_only();
            assert_eq!(history.read(&later)?.last_release.unwrap().tag, "v1.0.0");
        }
    }
    // With pushes to the branch, a tag on the source commit still is the last release.
    let fixture = Fixture::new()?;
    let source = fixture.git.inspect()?.head;
    fixture.git.ensure_tag("v1.0.0", &source)?;
    let history = GitHistory::new((*fixture.git).clone()).read(&source)?;
    assert_eq!(history.last_release.unwrap().tag, "v1.0.0");
    assert!(history.commits.is_empty());
    Ok(())
}

#[test]
fn a_semantic_tag_only_release_without_a_version_finishes_the_release_of_its_source() -> Result {
    for given in ["1.0.1", "1.5.0"] {
        let fixture = semantic_tag_only_fixture()?;
        let root = fixture.project.root();
        let source = push_all(root, "feat: first")?;
        let first = fixture.engine.release(explicit("1.0.0"))?;
        reset(&fixture, &source)?;
        let second = fixture.engine.release(explicit(given))?;
        assert_ne!(first.commit(), second.commit());
        reset(&fixture, &source)?;
        command::run(root, "git", &["tag", "--delete", &format!("v{given}")])?;
        let prepared = fixture.engine.prepare(ReleaseRequest::default())?;
        assert_eq!(prepared.commit(), second.commit(), "{given}");
        // Its saved inputs need no version either.
        let output = fixture.engine.release(Fixture::request(&prepared))?;
        assert_eq!(output.commit(), second.commit(), "{given}");
        assert_eq!(output.notes(), second.notes(), "{given}");
        assert_eq!(fixture.publisher.publication_count(), 2);
        // A given version that is not released yet is a new release.
        reset(&fixture, &source)?;
        let third = fixture.engine.release(explicit("1.6.0"))?;
        assert_eq!(third.release().version(), &Version::new(1, 6, 0));
        // Saved inputs cannot name a version that nobody gave or released.
        reset(&fixture, &source)?;
        let mut inputs = third.captured().clone();
        inputs.version_override = None;
        let mut decision = inputs.semantic.unwrap().into_data();
        decision.input_override = Some(Version::new(1, 7, 0));
        decision.version = decision.input_override.clone();
        inputs.semantic = Some(decision.try_into()?);
        let error = refused(
            &fixture,
            ReleaseRequest {
                captured: Some(inputs),
                ..ReleaseRequest::default()
            },
        )?;
        assert!(error.contains("Explicit version changed"), "{error}");
    }
    Ok(())
}

#[test]
fn inputs_saved_at_the_commit_of_a_tag_only_release_have_the_time_of_its_source() -> Result {
    let fixture = tag_only_fixture(&["0.2.0"])?;
    let root = fixture.project.root();
    let amended = std::process::Command::new("git")
        .current_dir(root)
        .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05Z")
        .args(["commit", "--amend", "--no-edit"])
        .output()?;
    assert!(amended.status.success());
    command::run(root, "git", &["push", "--force", "origin", "master"])?;
    let source = fixture.git.inspect()?.head;
    let first = fixture.engine.prepare(explicit("0.2.0"))?;
    let commit = first.commit().unwrap();
    assert_ne!(
        fixture.git.timestamp(commit)?,
        fixture.git.timestamp(&source)?
    );
    let again = fixture.engine.prepare(explicit("0.2.0"))?;
    let inputs = again.captured();
    assert_eq!(inputs.source_commit, source);
    assert_eq!(inputs.source_date_epoch, fixture.git.timestamp(&source)?);
    fixture.engine.release(ReleaseRequest {
        captured: Some(inputs.clone()),
        ..explicit("0.2.0")
    })?;
    Ok(())
}

#[test]
fn a_tag_that_only_this_checkout_has_is_reported_as_local() -> Result {
    let fixture = tag_only_fixture(&["0.2.0"])?;
    let source = fixture.git.inspect()?.head;
    let other = push_change(fixture.project.root(), "other.txt")?;
    fixture.git.ensure_tag("v0.2.0", &source)?;
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(
        error.contains("tag v0.2.0 is only in this checkout")
            && error.contains("check that this version is not published")
            && error.contains("`git tag --delete v0.2.0`"),
        "{error}"
    );
    command::run(
        fixture.project.root(),
        "git",
        &["tag", "--delete", "v0.2.0"],
    )?;
    let output = fixture.engine.release(explicit("0.2.0"))?;
    assert_eq!(output.release().source_commit(), other);
    Ok(())
}

#[test]
fn a_release_tag_that_is_not_on_a_commit_is_ignored() -> Result {
    let fixture = semantic_tag_only_fixture()?;
    let root = fixture.project.root();
    push_all(root, "feat: first")?;
    // One is only in the checkout, one only on the remote, and one is annotated.
    command::run(root, "git", &["tag", "v7.0.0", "HEAD^{tree}"])?;
    command::run(root, "git", &["tag", "v8.0.0", "HEAD:Cargo.toml"])?;
    command::run(
        root,
        "git",
        &["tag", "-a", "-m", "Tree", "v9.0.0", "HEAD^{tree}"],
    )?;
    command::run(root, "git", &["push", "origin", "v8.0.0", "v9.0.0"])?;
    command::run(root, "git", &["tag", "--delete", "v8.0.0"])?;
    let output = fixture.engine.release(ReleaseRequest::default())?;
    assert_eq!(output.release().version(), &Version::new(1, 0, 0));
    fixture
        .git
        .check_newer_than_releases(&Version::new(1, 0, 1), None)?;
    let error = fixture
        .git
        .check_newer_than_releases(&Version::new(0, 9, 0), None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not higher than v1.0.0"), "{error}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn missing_higher_releases_are_fetched_together() -> Result {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new()?;
    let root = fixture.project.root();
    let remote = fixture.project.remote();
    let tree = fixture.git.inspect()?.tree;
    for patch in 0..60 {
        // Releases of another branch, which this checkout does not have.
        let commit = command::text(command::run(
            remote,
            "git",
            &[
                "-c",
                "user.name=Other",
                "-c",
                "user.email=other@example.com",
                "commit-tree",
                "-m",
                &format!("Release 5.0.{patch}"),
                &tree,
            ],
        )?)?;
        command::run(
            remote,
            "git",
            &["update-ref", &format!("refs/tags/v5.0.{patch}"), &commit],
        )?;
    }
    let log = fixture.project.temporary_directory().join("calls");
    let script = fixture.project.temporary_directory().join("upload-pack");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho call >> '{}'\nexec git-upload-pack \"$@\"\n",
            log.display()
        ),
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    command::run(
        root,
        "git",
        &[
            "config",
            "remote.origin.uploadpack",
            script.to_str().unwrap(),
        ],
    )?;
    fixture
        .git
        .check_newer_than_releases(&Version::new(0, 1, 0), None)?;
    let calls = fs::read_to_string(&log)?.lines().count();
    assert!((2..10).contains(&calls), "{calls} calls of the remote");
    // Only the commits are fetched.
    assert_eq!(fixture.git.local_tag("v5.0.0")?, None);
    Ok(())
}

#[test]
fn a_tag_only_release_of_a_maintenance_branch_is_compared_with_its_own_releases() -> Result {
    let mut fixture = tag_only_fixture(&["0.2.0", "0.2.1", "0.3.0"])?;
    let root = fixture.project.root().to_path_buf();
    let source = fixture.git.inspect()?.head;
    fixture.engine.release(explicit("0.2.0"))?;
    reset(&fixture, &source)?;
    push_change(&root, "newer.txt")?;
    fixture.engine.release(explicit("0.3.0"))?;
    let master = fixture.git.remote_head()?;

    command::run(&root, "git", &["switch", "-c", "0.2.x", &source])?;
    let fixed = push_all(&root, "Fix")?;
    let git = Arc::new(Git::new(&root, "0.2.x", "origin")?);
    fixture.engine.components.repository = git.clone();
    fixture.git = git;
    let error = refused(&fixture, explicit("0.1.5"))?;
    assert!(error.contains("0.1.5 is not higher than v0.2.0"), "{error}");
    let output = fixture.engine.release(explicit("0.2.1"))?;
    assert_eq!(output.release().source_commit(), fixed);
    assert_eq!(
        fixture.git.remote_tag("v0.2.1")?.as_deref(),
        output.commit()
    );
    assert_eq!(fixture.git.remote_head()?, fixed);
    assert_eq!(Git::new(&root, "master", "origin")?.remote_head()?, master);
    Ok(())
}

/// Pushes the release tag for another commit, as another run would.
struct TakeTag {
    root: std::path::PathBuf,
    commit: String,
}

impl<I, O> crate::hooks::LifecycleHook<I, O> for TakeTag {
    fn id(&self) -> &str {
        "take-tag"
    }
    fn before(&self, _: &I, _: &ExecutionContext) -> Result {
        let spec = format!("{}:refs/tags/v0.2.0", self.commit);
        command::run(&self.root, "git", &["push", "origin", &spec])?;
        Ok(())
    }
}

#[test]
fn a_tag_only_release_stops_when_another_run_takes_its_tag() -> Result {
    for (published, message) in [
        (0, "release tag changed before publication"),
        (1, "another run created it meanwhile"),
    ] {
        let mut fixture = tag_only_fixture(&["0.2.0"])?;
        let other = fixture.git.inspect()?.head;
        push_change(fixture.project.root(), "later.txt")?;
        let hook = TakeTag {
            root: fixture.project.root().to_path_buf(),
            commit: other.clone(),
        };
        let hooks = &mut fixture.engine.hooks;
        if published == 0 {
            hooks.publish = std::mem::take(&mut hooks.publish).with(hook);
        } else {
            hooks.push = std::mem::take(&mut hooks.push).with(hook);
        }
        let error = fixture
            .engine
            .release(explicit("0.2.0"))
            .unwrap_err()
            .to_string();
        assert!(error.contains(message), "{error}");
        assert_eq!(fixture.git.remote_tag("v0.2.0")?, Some(other));
        assert_eq!(fixture.publisher.publication_count(), published);
        assert_eq!(fixture.host.publication_count(), 0);
    }
    Ok(())
}

#[test]
fn a_channel_build_is_the_same_with_tag_only_releases() -> Result {
    let (fixture, mut engine) = channel_fixture()?;
    engine.components.branch_updates = BranchUpdates::None;
    let source = fixture.git.inspect()?.head;
    let output = engine.release(ReleaseRequest::default())?;
    assert_eq!(output.release().version(), &Version::parse("0.1.0-next.1")?);
    let message = command::text(command::run(
        fixture.project.root(),
        "git",
        &["show", "-s", "--format=%B", output.commit().unwrap()],
    )?)?;
    assert!(!message.contains("Branch-Updates"), "{message}");
    // A rerun keeps the version after the release of its base. The next commit builds on the next patch.
    push_tag(&fixture, &source, "v0.1.0")?;
    reset(&fixture, &source)?;
    let again = engine.release(ReleaseRequest::default())?;
    assert_eq!(again.commit(), output.commit());
    assert_eq!(fixture.host.publication_count(), 1);
    reset(&fixture, &source)?;
    push_change(fixture.project.root(), "later.txt")?;
    let later = engine.release(ReleaseRequest::default())?;
    assert_eq!(later.release().version(), &Version::parse("0.1.1-next.1")?);
    Ok(())
}

fn push_tag(fixture: &Fixture, commit: &str, tag: &str) -> Result {
    let target = format!("{commit}:refs/tags/{tag}");
    command::run(fixture.project.root(), "git", &["push", "origin", &target])?;
    Ok(())
}

/// Commits the manifest version on the branch, as a pull request would, and returns the commit.
fn set_manifest(fixture: &Fixture, version: &str) -> Result<String> {
    fixture.package.set_version(&Version::parse(version)?)?;
    push_change(fixture.project.root(), &format!("manifest-{version}.txt"))
}

/// The commit of a tag-only release of `version` from `source`, tagged on the remote.
fn push_tag_only_release(fixture: &Fixture, source: &str, version: &str) -> Result {
    let tree = format!("{source}^{{tree}}");
    let message = format!("Release {version}\n\nRelease-Source: {source}\nBranch-Updates: none");
    let args = ["commit-tree", &tree, "-p", source, "-m", &message];
    let commit = command::text(command::run(fixture.project.root(), "git", &args)?)?;
    push_tag(fixture, &commit, &format!("v{version}"))
}

/// The version that `engine` selects at `source`, without keeping the build.
fn selects(
    fixture: &Fixture,
    engine: &ReleaseWorkflow,
    source: &str,
    version: Option<&str>,
) -> Result<String> {
    reset(fixture, source)?;
    let request = version.map(explicit).unwrap_or_default();
    let prepared = engine.prepare(request);
    reset(fixture, source)?;
    let version = prepared?.release().version().to_string();
    // The next job runs on a new runner, without the retained files. The engine still uses its own directory.
    for entry in fs::read_dir(fixture.project.root().join(".git/rcr"))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(".tmp") {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    let tag = format!("v{version}");
    command::run(fixture.project.root(), "git", &["tag", "--delete", &tag])?;
    Ok(version)
}

#[test]
fn a_rerun_finishes_a_channel_build_after_a_newer_stable_release() -> Result {
    let (fixture, engine) = channel_fixture()?;
    let source = fixture.git.inspect()?.head;
    let output = engine.release(ReleaseRequest::default())?;
    push_tag(&fixture, &source, "v0.1.0")?;
    push_tag(&fixture, &source, "v0.2.0")?;
    for request in [ReleaseRequest::default(), explicit("0.1.0-next.1")] {
        reset(&fixture, &source)?;
        let again = engine.release(request)?;
        assert_eq!(again.release().version(), output.release().version());
        assert_eq!(again.commit(), output.commit());
    }
    assert_eq!(fixture.host.publication_count(), 1);
    // The existing build is the only version of its commit.
    let error = selects(&fixture, &engine, &source, Some("0.2.1-next.1")).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("is not the next build on the next channel, 0.1.0-next.1"),
        "{error}"
    );
    Ok(())
}

#[test]
fn channel_builds_with_tag_only_releases_follow_the_stable_releases_of_their_branch() -> Result {
    let (fixture, mut engine) = channel_fixture()?;
    engine.components.branch_updates = BranchUpdates::None;
    let placeholder = set_manifest(&fixture, "0.0.0")?;
    let next = |source: &str| selects(&fixture, &engine, source, None);
    assert_eq!(next(&placeholder)?, "0.0.0-next.1");
    // Prereleases and releases of another line do not count.
    push_tag(&fixture, &placeholder, "v0.5.0-rc.1")?;
    let orphan = command::text(command::run(
        fixture.project.root(),
        "git",
        &["commit-tree", "HEAD^{tree}", "-m", "Another line"],
    )?)?;
    push_tag_only_release(&fixture, &orphan, "9.0.0")?;
    assert_eq!(next(&placeholder)?, "0.0.0-next.1");
    // A tag-only release belongs to the branch through its trailer.
    push_tag_only_release(&fixture, &placeholder, "0.1.0")?;
    assert_eq!(next(&placeholder)?, "0.1.1-next.1");
    // The manifest counts only while it is higher.
    let higher = set_manifest(&fixture, "0.2.0")?;
    assert_eq!(next(&higher)?, "0.2.0-next.1");
    push_tag_only_release(&fixture, &higher, "0.2.0")?;
    assert_eq!(next(&higher)?, "0.2.1-next.1");
    // An older commit does not have the code of the last release.
    let error = next(&placeholder).unwrap_err().to_string();
    assert!(
        error.contains("does not have the code of v0.2.0"),
        "{error}"
    );
    // Another branch has released the version, so its builds would come after it.
    push_tag(&fixture, &orphan, "v0.2.1")?;
    let error = next(&higher).unwrap_err().to_string();
    assert!(error.contains("v0.2.1 is already released"), "{error}");
    let error = selects(&fixture, &engine, &higher, Some("0.2.1-next.1")).unwrap_err();
    assert!(
        error.to_string().contains("v0.2.1 is already released"),
        "{error}"
    );
    let prerelease = set_manifest(&fixture, "0.3.0-rc.1")?;
    let error = next(&prerelease).unwrap_err().to_string();
    assert!(error.contains("needs a stable manifest version"), "{error}");
    Ok(())
}

#[test]
fn a_channel_build_has_the_code_of_the_release_before_it() -> Result {
    // The manifest has a placeholder, the released version, or a higher one.
    for (manifest, next) in [
        ("0.0.0", "1.4.1-next.1"),
        ("1.4.0", "1.4.1-next.1"),
        ("1.5.0", "1.5.0-next.2"),
    ] {
        for updates in [TagUpdates::Commit, TagUpdates::None] {
            let (fixture, mut engine) = channel_fixture()?;
            engine.components.branch_updates = BranchUpdates::None;
            let root = fixture.project.root();
            let channel = crate::channel::PrereleaseChannel::new("next")?;
            let built = set_manifest(&fixture, manifest)?;
            let build = format!("{manifest}-next.1");
            let late = push_change(root, "late.txt")?;
            let source = push_change(root, "release.txt")?;
            if updates == TagUpdates::Commit {
                push_tag_only_release(&fixture, &built, &build)?;
                push_tag_only_release(&fixture, &source, "1.4.0")?;
            } else {
                push_tag(&fixture, &built, &format!("v{build}"))?;
                push_tag(&fixture, &source, "v1.4.0")?;
            }
            let after = push_change(root, "after.txt")?;
            let select = |source: &str, requested: Option<&str>| -> Result<String> {
                let requested = requested.map(Version::parse).transpose()?;
                let selected = channel.next_build(
                    fixture.git.as_ref(),
                    (BranchUpdates::None, updates),
                    &Version::parse(manifest)?,
                    source,
                    requested.as_ref(),
                )?;
                Ok(selected.version.to_string())
            };
            for requested in [None, Some(next)] {
                let error = select(&late, requested).unwrap_err().to_string();
                assert!(
                    error.contains("does not have the code of v1.4.0"),
                    "{manifest} {updates:?}: {error}"
                );
            }
            // A build of the release or of a later commit, and one that exists.
            assert_eq!(select(&source, None)?, next);
            assert_eq!(select(&after, None)?, next);
            assert_eq!(select(&built, None)?, build);
            // An earlier job selected a version that is lower than the release.
            if manifest != "1.5.0" {
                let earlier = format!("{manifest}-next.2");
                assert_eq!(select(&late, Some(&earlier))?, earlier);
            }

            // It stays refused after a release that is higher than the build.
            push_tag(&fixture, &after, "v2.0.0")?;
            let error = select(&late, Some(next)).unwrap_err().to_string();
            assert!(
                error.contains("does not have the code of v1.4.0"),
                "{manifest} {updates:?}: {error}"
            );

            reset(&fixture, &late)?;
            let error = engine.release(ReleaseRequest::default()).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("does not have the code of v2.0.0"),
                "{error}"
            );
            assert_eq!(fixture.git.remote_tag(&format!("v{next}"))?, None);
            assert_eq!(fixture.host.publication_count(), 0);
        }
    }
    Ok(())
}

#[test]
fn a_channel_build_of_a_release_that_moved_the_branch_has_its_code() -> Result {
    let (fixture, _) = channel_fixture()?;
    let root = fixture.project.root();
    let source = fixture.git.inspect()?.head;
    let message = format!("Release 1.4.0\n\nRelease-Source: {source}");
    command::run(root, "git", &["commit", "--allow-empty", "-m", &message])?;
    let released = push_change(root, "after.txt")?;
    push_tag(&fixture, &format!("{released}~1"), "v1.4.0")?;
    let selected = crate::channel::PrereleaseChannel::new("next")?.next_build(
        fixture.git.as_ref(),
        (BranchUpdates::None, TagUpdates::Commit),
        &Version::new(0, 0, 0),
        &source,
        None,
    )?;
    assert_eq!(selected.version, Version::parse("1.4.1-next.1")?);
    Ok(())
}

#[test]
fn other_local_tags_do_not_stop_a_channel_build() -> Result {
    for updates in [BranchUpdates::Push, BranchUpdates::None] {
        let (fixture, mut engine) = channel_fixture()?;
        engine.components.branch_updates = updates;
        let root = fixture.project.root();
        let parent = fixture.git.inspect()?.head;
        let source = push_change(root, "more.txt")?;
        push_tag(&fixture, &parent, "v0.0.1-next.1")?;
        command::run(root, "git", &["tag", "v0.0.1-next.1", &source])?;
        let output = engine.release(ReleaseRequest::default())?;
        assert_eq!(
            output.release().version(),
            &Version::parse("0.1.0-next.1")?,
            "{updates:?}"
        );
        assert_eq!(
            fixture.git.local_tag("v0.0.1-next.1")?,
            Some(source.clone())
        );

        // On a new checkout, a rerun gets only the tag of its own build.
        for tag in ["v0.0.1-next.1", "v0.1.0-next.1"] {
            command::run(root, "git", &["tag", "--delete", tag])?;
        }
        reset(&fixture, &source)?;
        let again = engine.release(ReleaseRequest::default())?;
        assert_eq!(again.commit(), output.commit());
        assert_eq!(fixture.git.local_tag("v0.0.1-next.1")?, None);

        // A different local tag of that build is named.
        reset(&fixture, &source)?;
        command::run(root, "git", &["tag", "--force", "v0.1.0-next.1", &source])?;
        let error = engine.release(ReleaseRequest::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("remove it with `git tag --delete v0.1.0-next.1`"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn a_build_tag_that_is_not_on_a_commit_takes_its_number() -> Result {
    use crate::channel::ChannelBuild;

    let (fixture, _) = channel_fixture()?;
    let root = fixture.project.root();
    let channel = crate::channel::PrereleaseChannel::new("next")?;
    let source = fixture.git.inspect()?.head;
    // Only the remote has this object at first.
    let input = fixture.project.temporary_directory().join("blob");
    fs::write(&input, "not a commit")?;
    let args = ["hash-object", "-w", input.to_str().unwrap()];
    let blob = command::text(command::run(fixture.project.remote(), "git", &args)?)?;
    let args = ["update-ref", "refs/tags/v0.1.0-next.1", &blob];
    command::run(fixture.project.remote(), "git", &args)?;
    let builds = [ChannelBuild {
        tag: "v0.1.0-next.1".into(),
        commit: blob,
        parent: None,
    }];
    let select = || -> Result<Version> {
        assert_eq!(fixture.git.builds(&channel)?, builds);
        let manifest = Version::new(0, 1, 0);
        let next = channel.next_build(
            fixture.git.as_ref(),
            (BranchUpdates::Push, TagUpdates::Commit),
            &manifest,
            &source,
            None,
        );
        Ok(next?.version)
    };
    assert_eq!(select()?, Version::parse("0.1.0-next.2")?);
    assert_eq!(select()?, Version::parse("0.1.0-next.2")?);
    command::run(root, "git", &["fetch", "--tags", "origin"])?;
    assert_eq!(select()?, Version::parse("0.1.0-next.2")?);
    Ok(())
}

#[test]
fn a_channel_build_reads_many_tags_with_few_git_processes() -> Result {
    let (fixture, _) = channel_fixture()?;
    let root = fixture.project.root();
    let source = fixture.git.inspect()?.head;
    let mut refs = String::new();
    for number in 1..=400 {
        refs += &format!("create refs/tags/v0.1.0-next.{number} {source}\n");
    }
    for patch in 1..=60 {
        refs += &format!("create refs/tags/v0.0.{patch} {source}\n");
    }
    for directory in [root, fixture.project.remote()] {
        command::run_with_input(directory, "git", &["update-ref", "--stdin"], &refs)?;
    }
    let channel = crate::channel::PrereleaseChannel::new("next")?;
    let before = command::COMMANDS.get();
    let selected = channel.next_build(
        fixture.git.as_ref(),
        (BranchUpdates::None, TagUpdates::Commit),
        &Version::new(0, 0, 0),
        &source,
        None,
    )?;
    let commands = command::COMMANDS.get() - before;
    assert_eq!(selected.version, Version::parse("0.0.61-next.1")?);
    assert!(commands < 20, "{commands} commands for 460 tags");
    Ok(())
}

#[test]
fn a_channel_build_keeps_the_version_of_an_earlier_job_after_a_stable_release() -> Result {
    let (fixture, mut engine) = channel_fixture()?;
    engine.components.branch_updates = BranchUpdates::None;
    let source = set_manifest(&fixture, "0.0.0")?;
    let select = |version: &str| selects(&fixture, &engine, &source, Some(version));
    push_tag(&fixture, &source, "v0.1.0")?;
    // The earlier job selected a build of the manifest version, or of the next patch.
    assert_eq!(select("0.0.0-next.1")?, "0.0.0-next.1");
    assert_eq!(select("0.1.1-next.1")?, "0.1.1-next.1");
    push_tag(&fixture, &source, "v0.1.1")?;
    assert_eq!(select("0.1.1-next.1")?, "0.1.1-next.1");
    push_tag(&fixture, &source, "v0.3.0")?;
    assert_eq!(select("0.1.1-next.1")?, "0.1.1-next.1");
    assert_eq!(select("0.1.2-next.1")?, "0.1.2-next.1");
    assert_eq!(select("0.3.1-next.1")?, "0.3.1-next.1");
    // No job could have selected these.
    for version in [
        "0.1.1-next.2",
        "0.2.0-next.1",
        "0.3.0-next.1",
        "0.4.0-next.1",
    ] {
        let error = select(version).unwrap_err().to_string();
        assert!(
            error.contains("is not the next build on the next channel, 0.3.1-next.1"),
            "{version}: {error}"
        );
    }
    // The manifest comes first while it is higher, so no job could have selected a patch of 0.3.0.
    let higher = set_manifest(&fixture, "0.4.0")?;
    let error = selects(&fixture, &engine, &higher, Some("0.3.1-next.1")).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("is not the next build on the next channel, 0.4.0-next.1"),
        "{error}"
    );
    // A stable release between preparation and publication changes nothing either.
    reset(&fixture, &source)?;
    let prepared = engine.prepare(ReleaseRequest::default())?;
    push_tag(&fixture, &source, "v0.3.1")?;
    let released = engine.release(Fixture::request(&prepared))?;
    assert_eq!(
        released.release().version(),
        &Version::parse("0.3.1-next.1")?
    );
    assert_eq!(
        fixture.git.remote_tag("v0.3.1-next.1")?.as_deref(),
        released.commit()
    );
    Ok(())
}

/// Makes the fixture release a GitHub-only package without writing its version. Each release needs a new package.
fn unwritten(fixture: &mut Fixture) -> Result {
    let root = fixture.project.root();
    let package = CargoPackage::for_github_release(root, root.join("Cargo.toml"))?;
    fixture.engine.components.package = Arc::new(package.without_writing_version());
    fixture.engine.components.publisher = None;
    Ok(())
}

#[test]
fn an_unwritten_version_is_released_from_the_source_commit() -> Result {
    let mut fixture = tag_only_fixture(&["0.3.0"])?;
    let root = fixture.project.root().to_path_buf();
    let source = fixture.git.inspect()?.head;
    for _ in 0..2 {
        unwritten(&mut fixture)?;
        let output = fixture.engine.release(explicit("0.3.0"))?;
        assert_eq!(output.commit(), Some(source.as_str()));
        assert_eq!(output.release().version(), &Version::new(0, 3, 0));
        fixture.git.assert_clean()?;
        command::run(&root, "git", &["tag", "--delete", "v0.3.0"])?;
    }
    assert_eq!(fixture.git.remote_head()?, source);
    assert_eq!(fixture.git.remote_tag("v0.3.0")?, Some(source.clone()));
    assert_eq!(hosted(&fixture, "v0.3.0")?["commit"], source.as_str());
    assert_eq!(fixture.host.publication_count(), 1);

    // The same commit can have a second release, but not of a lower version.
    date_versions(&root, &["0.2.0", "0.3.0", "0.4.0"])?;
    let next = push_change(&root, "later.txt")?;
    unwritten(&mut fixture)?;
    let error = refused(&fixture, explicit("0.2.0"))?;
    assert!(error.contains("0.2.0 is not higher than v0.3.0"), "{error}");
    unwritten(&mut fixture)?;
    let output = fixture.engine.release(explicit("0.4.0"))?;
    assert_eq!(output.commit(), Some(next.as_str()));
    Ok(())
}

#[test]
fn an_unwritten_version_refuses_a_hook_that_changes_a_tracked_file() -> Result {
    let mut fixture = tag_only_fixture(&["0.3.0"])?;
    unwritten(&mut fixture)?;
    let edit = EditHook(fixture.project.root().to_path_buf());
    fixture.engine.hooks.prepare = fixture.engine.hooks.prepare.with(edit);
    let error = fixture
        .engine
        .prepare(explicit("0.3.0"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("preparing the release changed README.md"),
        "{error}"
    );
    assert_eq!(fixture.git.remote_tag("v0.3.0")?, None);
    Ok(())
}

#[test]
fn channel_builds_with_an_unwritten_version_tag_the_source_commit() -> Result {
    let (mut fixture, mut engine) = channel_fixture()?;
    engine.components.branch_updates = BranchUpdates::None;
    let root = fixture.project.root().to_path_buf();
    let mut release = |fixture: &mut Fixture| -> Result<(String, String)> {
        unwritten(fixture)?;
        engine.components.package = fixture.engine.components.package.clone();
        let output = engine.release(ReleaseRequest::default())?;
        Ok((
            output.release().version().to_string(),
            output.commit().unwrap().to_owned(),
        ))
    };
    let untagged = fixture.git.inspect()?.head;
    let first = push_change(&root, "first.txt")?;
    let build = ("0.1.0-next.1".to_owned(), first.clone());
    assert_eq!(release(&mut fixture)?, build);
    // A rerun finds the build, also in a checkout without its tag, and after the branch moved.
    command::run(&root, "git", &["tag", "--delete", "v0.1.0-next.1"])?;
    let second = push_change(&root, "second.txt")?;
    reset(&fixture, &first)?;
    assert_eq!(release(&mut fixture)?, build);
    // The build belongs to its own commit, not to the parent or the child of it.
    reset(&fixture, &second)?;
    assert_eq!(
        release(&mut fixture)?,
        ("0.1.0-next.2".into(), second.clone())
    );
    reset(&fixture, &untagged)?;
    assert_eq!(release(&mut fixture)?, ("0.1.0-next.3".into(), untagged));

    // Builds with a commit for the version have their own numbers, and each setting finds its own build again.
    engine.components.package = fixture.package.clone();
    let mut committed = Vec::new();
    for _ in 0..2 {
        reset(&fixture, &second)?;
        let output = engine.release(ReleaseRequest::default())?;
        assert_eq!(output.release().version(), &Version::parse("0.1.0-next.4")?);
        committed.push(output.commit().unwrap().to_owned());
    }
    assert_eq!(committed[0], committed[1]);
    assert_ne!(committed[0], second);
    reset(&fixture, &second)?;
    unwritten(&mut fixture)?;
    engine.components.package = fixture.engine.components.package.clone();
    let output = engine.release(ReleaseRequest::default())?;
    assert_eq!(output.release().version(), &Version::parse("0.1.0-next.2")?);
    assert_eq!(fixture.git.remote_head()?, second);
    Ok(())
}

#[test]
fn a_release_is_not_compared_with_builds_of_a_declared_channel() -> Result {
    let mut fixture = tag_only_fixture(&["0.3.0"])?;
    let source = fixture.git.inspect()?.head;
    push_tag(&fixture, &source, "v0.4.0-next.1")?;
    // Without the channel, the tag is an ordinary prerelease of the branch.
    let error = refused(&fixture, explicit("0.3.0"))?;
    assert!(
        error.contains("0.3.0 is not higher than v0.4.0-next.1"),
        "{error}"
    );
    let channel = crate::channel::PrereleaseChannel::new("next")?;
    fixture.engine.components.repository =
        Arc::new((*fixture.git).clone().with_channels(vec![channel]));
    fixture.engine.hooks.host =
        std::mem::take(&mut fixture.engine.hooks.host).with(FailOnce::before());
    fixture.engine.release(explicit("0.3.0")).unwrap_err();
    // A build that appears before the rerun doesn't stop it either.
    push_tag(&fixture, &source, "v0.4.0-next.2")?;
    reset(&fixture, &source)?;
    let output = fixture.engine.release(explicit("0.3.0"))?;
    assert_eq!(
        fixture.git.remote_tag("v0.3.0")?.as_deref(),
        output.commit()
    );
    // Another prerelease of the branch still counts.
    push_tag(&fixture, &source, "v0.4.0-rc.1")?;
    reset(&fixture, &source)?;
    date_versions(fixture.project.root(), &["0.3.0", "0.3.1"])?;
    push_change(fixture.project.root(), "later.txt")?;
    let error = refused(&fixture, explicit("0.3.1"))?;
    assert!(
        error.contains("0.3.1 is not higher than v0.4.0-rc.1"),
        "{error}"
    );
    Ok(())
}

#[test]
fn a_semantic_release_with_an_unwritten_version_tags_the_source_commit() -> Result {
    let mut fixture = semantic_tag_only_fixture()?;
    fixture.engine.components.changelog = Arc::new(crate::changelog::NoChangelog);
    let root = fixture.project.root().to_path_buf();
    for (file, version) in [
        ("first.txt", Version::new(1, 0, 0)),
        ("second.txt", Version::new(1, 1, 0)),
    ] {
        fs::write(root.join(file), file)?;
        let source = push_all(&root, "feat: add a file")?;
        // A rerun repeats the analysis, although the tag is on the source.
        for _ in 0..2 {
            unwritten(&mut fixture)?;
            let output = fixture.engine.release(ReleaseRequest::default())?;
            assert_eq!(output.release().version(), &version);
            assert_eq!(output.commit(), Some(source.as_str()));
        }
        assert_eq!(fixture.git.remote_head()?, source);
    }
    assert_eq!(fixture.host.publication_count(), 2);
    Ok(())
}

#[test]
fn validation_commands_get_the_released_version_of_the_source() -> Result {
    let fixture = tag_only_fixture(&["0.3.0"])?;
    let prepared = fixture.engine.prepare(explicit("0.3.0"))?;
    let expects = |value: &str| CommandValidator {
        commands: vec![vec![
            "git".into(),
            "-c".into(),
            format!("alias.expects=!test \"$RCR_RELEASE_VERSION\" = \"{value}\""),
            "expects".into(),
        ]],
    };
    for (stage, version) in [
        (ValidationStage::Source, "0.3.0"),
        (ValidationStage::Development, ""),
    ] {
        let input = || ValidationInput {
            release: prepared.release(),
            stage,
            package: fixture.package.as_ref(),
            archive: None,
        };
        let execution = ExecutionContext {
            current_step: None,
            history: Vec::new(),
            workflow: Vec::new(),
            run: LocalExecutionProvider.metadata(),
        };
        expects(version).validate(input(), &execution)?;
        assert!(expects("0.1.0").validate(input(), &execution).is_err());
    }
    Ok(())
}

/// Makes a commit before or after a step.
struct CommitHook {
    root: PathBuf,
    after: bool,
}

impl CommitHook {
    fn commit(&self) -> Result {
        command::run(&self.root, "git", COMMIT)?;
        Ok(())
    }
}

/// An empty commit has the released files, so only its ID shows it.
const COMMIT: &[&str] = &["commit", "--allow-empty", "-m", "Commit from a hook"];

impl<I, O> crate::hooks::LifecycleHook<I, O> for CommitHook {
    fn id(&self) -> &str {
        "commit"
    }
    fn before(&self, _: &I, _: &ExecutionContext) -> Result {
        if self.after { Ok(()) } else { self.commit() }
    }
    fn after(&self, _: &O, _: &ExecutionContext) -> Result {
        if self.after { self.commit() } else { Ok(()) }
    }
}

struct NoValidation;
impl ReleaseValidator for NoValidation {
    fn validate(&self, _: ValidationInput<'_>, _: &ExecutionContext) -> Result {
        Ok(())
    }
}

/// Checks that a commit of a hook or a command is refused, and which of the tag and the development commit are pushed.
fn refuses_a_commit(
    fixture: &Fixture,
    request: ReleaseRequest,
    tag: &str,
    pushed: bool,
    place: &str,
) -> Result {
    let error = match fixture.engine.release(request) {
        Ok(_) => panic!("{place}: the release succeeded"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("a hook or a command moved HEAD from"),
        "{place}: {error}"
    );
    let remote = fixture.git.remote_tag(tag)?;
    assert_eq!(remote.is_some(), pushed, "{place}");
    let commit = fixture.git.inspect()?.head;
    assert_ne!(remote.as_ref(), Some(&commit), "{place}");
    assert!(
        !fixture.git.contains(&commit, &fixture.git.remote_head()?)?,
        "{place}"
    );
    Ok(())
}

#[test]
fn a_commit_of_a_hook_is_never_released() -> Result {
    macro_rules! check {
        ($($hooks:ident $after:literal $pushed:literal),* $(,)?) => {$(
            for (crates, tag_only) in [(true, false), (false, false), (false, true)] {
                let place = format!(
                    "{} after={} crates={crates} tag_only={tag_only}",
                    stringify!($hooks),
                    $after
                );
                let (mut fixture, request, tag) = if tag_only {
                    (tag_only_fixture(&["0.3.0"])?, explicit("0.3.0"), "v0.3.0")
                } else {
                    (Fixture::new()?, ReleaseRequest::default(), "v0.1.0")
                };
                fixture.engine.components.validator = Arc::new(NoValidation);
                if !crates {
                    fixture.engine.components.publisher = None;
                }
                let root = fixture.project.root().to_path_buf();
                let hooks = &mut fixture.engine.hooks.$hooks;
                *hooks = std::mem::take(hooks).with(CommitHook { root, after: $after });
                refuses_a_commit(&fixture, request, tag, $pushed, &place)?;
            }
        )*};
    }
    check!(
        validate false false,
        validate true false,
        commit false false,
        commit true false,
        build false false,
        build true false,
        tag false false,
        tag true false,
        preserve false false,
        preserve true false,
        publish false false,
        publish true true,
        push false true,
        push true true,
        host false true,
        host true true,
    );
    Ok(())
}

/// Commits the staged edits of the next development version.
struct CommitNext(PathBuf);
impl ReleaseValidator for CommitNext {
    fn validate(&self, input: ValidationInput<'_>, _: &ExecutionContext) -> Result {
        if input.stage == ValidationStage::Development {
            command::run(&self.0, "git", COMMIT)?;
        }
        Ok(())
    }
}

#[test]
fn a_commit_is_never_pushed_as_the_next_development_version() -> Result {
    for hook in [true, false] {
        let mut fixture = Fixture::new()?;
        let root = fixture.project.root().to_path_buf();
        if hook {
            fixture.engine.components.validator = Arc::new(NoValidation);
            fixture.engine.hooks.commit_next =
                LifecycleHooks::default().with(CommitHook { root, after: false });
        } else {
            fixture.engine.components.validator = Arc::new(CommitNext(root));
        }
        let place = if hook { "commit_next" } else { "validation" };
        refuses_a_commit(&fixture, ReleaseRequest::default(), "v0.1.0", true, place)?;
        assert_eq!(
            Some(fixture.git.remote_head()?),
            fixture.git.remote_tag("v0.1.0")?,
            "{place}"
        );
    }
    Ok(())
}

#[test]
fn a_commit_of_an_authentication_hook_is_never_released() -> Result {
    for after in [false, true] {
        let mut fixture = Fixture::new()?;
        fixture.engine.components.validator = Arc::new(NoValidation);
        let root = fixture.project.root().to_path_buf();
        fixture.engine.hooks.authenticate =
            LifecycleHooks::default().with(CommitHook { root, after });
        refuses_a_commit(
            &fixture,
            ReleaseRequest::default(),
            "v0.1.0",
            false,
            "authenticate",
        )?;
        assert_eq!(fixture.publisher.publication_count(), 0);
    }
    Ok(())
}

#[test]
fn a_commit_of_a_package_or_check_command_is_never_released() -> Result {
    for package in [true, false] {
        let mut fixture = Fixture::new()?;
        let root = fixture.project.root().to_path_buf();
        let argv = |args: &[&str]| -> Vec<String> {
            ["git"]
                .iter()
                .chain(args)
                .map(|arg| (*arg).into())
                .collect()
        };
        let (packages, checks) = if package {
            (argv(COMMIT), argv(&["--version"]))
        } else {
            (argv(&["--version"]), argv(COMMIT))
        };
        fixture.engine.components.validator = Arc::new(NoValidation);
        fixture.engine.components.publisher = None;
        fixture.engine.components.package = Arc::new(crate::package::BinaryPackage::new(
            &root,
            &root.join("Cargo.toml"),
            Some(packages),
            checks,
            vec!["Cargo.toml".into()],
            Vec::new(),
            None,
        )?);
        let place = if package { "package" } else { "check" };
        refuses_a_commit(&fixture, ReleaseRequest::default(), "v0.1.0", false, place)?;
        assert_eq!(fixture.git.local_tag("v0.1.0")?, None);
    }
    Ok(())
}
