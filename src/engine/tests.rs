use super::*;
use crate::changelog::IntrideaChangelog;
use crate::git::{Git, GitHistory};
use crate::package::{CargoPackage, PackageMetadata};
use crate::registry::{PublishOutcome, PublishedCrate};
use crate::store::DirectoryReleaseStore;
use crate::testing::{GitProject, SimulatedRegistry, SimulatedReleaseHost};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

    // A released base needs the next version in the manifest first.
    command::run(root, "git", &["reset", "--hard", &other])?;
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
