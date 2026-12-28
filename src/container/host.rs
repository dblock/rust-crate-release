//! Publishes the container images of a release to the registries a project configures.
//!
//! [`ContainerReleaseHost`] wraps the host of the release, so the images follow the GitHub
//! Release: it publishes the release first, then each registry. The images are files among the
//! release's retained assets, selected by name, so the registries get the files that passed the
//! project's own checks. Registries are independent. A failure in one doesn't stop the others,
//! and the error lists every registry that failed, so a rerun completes what is missing.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::archive::{self, Document, Image};
use super::registry::Registry;
use super::{publish, verify};
use crate::globs::{self, Entry};
use crate::hosting::ReleaseHost;
use crate::package::{Artifact, Sbom};
use crate::{Error, Release, Result};

/// One repository of one registry, and the retained files that hold its images.
pub struct Target {
    name: String,
    registry: Arc<dyn Registry>,
    images: Vec<Entry>,
    missing: Vec<String>,
}

impl Target {
    /// A target called `name`, such as `ghcr.io/azure/double`, whose images are the assets that
    /// the `patterns` select. Each pattern is a name or a glob, and must select an asset. The
    /// inventory and the SBOM of the release are not selected.
    ///
    /// # Errors
    ///
    /// Returns an error when a pattern isn't a valid glob.
    pub fn new(
        name: impl Into<String>,
        registry: Arc<dyn Registry>,
        patterns: &[String],
    ) -> Result<Self> {
        Ok(Self {
            name: name.into(),
            registry,
            images: Entry::all(patterns)?,
            missing: Vec::new(),
        })
    }

    /// Names the variables of the login that aren't set, for which the check before a release fails.
    #[must_use]
    pub(crate) fn missing_variables(mut self, names: &[&str]) -> Self {
        self.missing = names.iter().map(|&name| name.to_owned()).collect();
        self
    }
}

/// The names of the files that `patterns` select for the repository `name`.
///
/// A pattern without a file stops the release, because the index would lack a platform.
pub(crate) fn select<'a>(
    name: &str,
    patterns: &[Entry],
    files: &[&'a str],
) -> Result<BTreeSet<&'a str>> {
    globs::select(patterns, files).map_err(|pattern| {
        Error::invalid(format!(
            "container {name} image pattern {pattern} matches no release asset"
        ))
    })
}

/// The images among the retained `assets` that `patterns` select, for the repository `name`.
fn images(name: &str, patterns: &[Entry], assets: &[(String, Vec<u8>)]) -> Result<Vec<Image>> {
    let files: Vec<_> = assets.iter().map(|(file, _)| file.as_str()).collect();
    let selected = select(name, patterns, &files)?;
    // The order of the assets is the order of the index.
    assets
        .iter()
        .filter(|(file, _)| selected.contains(file.as_str()))
        .map(|(file, bytes)| {
            archive::read(bytes).map_err(|error| error.context(format!("reading {file}")))
        })
        .collect()
}

/// What a pattern without a file does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unmatched {
    /// It stops the release, because the index would lack a platform.
    Stop,
    /// It is ignored when another pattern matches. A published release can be older than the pattern.
    Ignore,
}

/// The index that publishing the images among `assets` pushes to the repository `name`.
///
/// Its digest is the one the registry reports, so it is known before anything is pushed.
pub(crate) fn index(
    name: &str,
    patterns: &[String],
    assets: &[(String, Vec<u8>)],
    unmatched: Unmatched,
) -> Result<Document> {
    let mut entries = Entry::all(patterns)?;
    let matches = |entry: &Entry| assets.iter().any(|(file, _)| entry.matches(file));
    if unmatched == Unmatched::Ignore && entries.iter().any(matches) {
        entries.retain(matches);
    }
    archive::index(&images(name, &entries, assets)?)
}

/// A release host that publishes the images of the release after the host it wraps.
pub struct ContainerReleaseHost {
    inner: Arc<dyn ReleaseHost>,
    targets: Vec<Target>,
}

impl ContainerReleaseHost {
    #[must_use]
    pub fn new(inner: Arc<dyn ReleaseHost>, targets: Vec<Target>) -> Self {
        Self { inner, targets }
    }

    /// Runs `action` for every target and fails with the errors of all that failed.
    fn each(&self, artifact: &Artifact, action: impl Fn(&Target, &[Image]) -> Result) -> Result {
        let assets = artifact.image_candidates(artifact.sbom().map(Sbom::filename))?;
        let mut failures = Vec::new();
        for target in &self.targets {
            let outcome = images(&target.name, &target.images, &assets)
                .and_then(|images| action(target, &images));
            if let Err(error) = outcome {
                failures.push(format!("{}: {error}", target.name));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::invalid(format!(
                "container publication failed for {} of {} registries; read each registry before retrying: {}",
                failures.len(),
                self.targets.len(),
                failures.join("; ")
            )))
        }
    }
}

impl ReleaseHost for ContainerReleaseHost {
    fn publish(&self, release: &Release, commit: &str, notes: &str, artifact: &Artifact) -> Result {
        self.inner.publish(release, commit, notes, artifact)?;
        self.each(artifact, |target, images| {
            publish(&*target.registry, images, release.version()).map(|_| ())
        })
    }

    fn publish_source(&self, release: &Release, commit: &str, notes: &str) -> Result {
        self.inner.publish_source(release, commit, notes)
    }

    fn verify_source(&self, release: &Release, commit: &str, notes: &str) -> Result {
        self.inner.verify_source(release, commit, notes)
    }

    fn verify(&self, release: &Release, commit: &str, notes: &str, artifact: &Artifact) -> Result {
        self.inner.verify(release, commit, notes, artifact)?;
        self.each(artifact, |target, images| {
            verify(&*target.registry, images, release.version())
        })
    }

    /// Reads every image and each registry before anything is published, so a dry run finds an
    /// unreadable image, a missing login, an unreachable registry, or a version tag that holds
    /// another index.
    fn check(&self, release: &Release, artifact: &Artifact) -> Result {
        self.inner.check(release, artifact)?;
        self.each(artifact, |target, images| {
            // Some registries let anyone read a public repository, so reading it proves no login.
            if super::tags::is_stable(release.version()) && !target.missing.is_empty() {
                return Err(Error::invalid(format!(
                    "set {} to log in to the registry",
                    target.missing.join(" and ")
                )));
            }
            super::check(&*target.registry, images, release.version())
        })
    }

    fn prerelease_tags(&self) -> Result<Vec<String>> {
        self.inner.prerelease_tags()
    }

    fn remove_prerelease(&self, tag: &str) -> Result {
        self.inner.remove_prerelease(tag)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::container::archive::tests::archive;
    use crate::container::tests::Memory;
    use crate::package::checksum;

    /// A host that records what it is asked to do.
    #[derive(Default)]
    struct Recording(Mutex<Vec<String>>);

    impl ReleaseHost for Recording {
        fn publish(&self, _: &Release, _: &str, _: &str, _: &Artifact) -> Result {
            self.0.lock().expect("lock").push("publish".to_owned());
            Ok(())
        }
        fn verify(&self, _: &Release, _: &str, _: &str, _: &Artifact) -> Result {
            self.0.lock().expect("lock").push("verify".to_owned());
            Ok(())
        }
        fn check(&self, _: &Release, _: &Artifact) -> Result {
            self.0.lock().expect("lock").push("check".to_owned());
            Ok(())
        }
    }

    fn images() -> [(&'static str, Vec<u8>); 2] {
        [
            (
                "product-1.2.3-linux-amd64.tar.gz",
                archive("amd64", &[b"shared", b"amd"], true),
            ),
            (
                "product-1.2.3-linux-arm64.tar.gz",
                archive("arm64", &[b"shared", b"arm"], true),
            ),
        ]
    }

    /// A release of 1.2.3 whose retained assets are two images and a file that isn't one.
    fn release() -> (tempfile::TempDir, Artifact, Release) {
        let mut files = images().to_vec();
        files.push(("SHA256SUMS", b"checksums".to_vec()));
        release_of(&files)
    }

    fn release_of(files: &[(&str, Vec<u8>)]) -> (tempfile::TempDir, Artifact, Release) {
        let directory = tempfile::tempdir().expect("a directory");
        let release = Release::new(
            "product",
            semver::Version::new(1, 2, 3),
            semver::Version::new(1, 2, 3),
            "a".repeat(40),
            "2026/12/15",
        )
        .expect("a release");
        let records: Vec<_> = files
            .iter()
            .map(|(name, bytes)| {
                std::fs::write(directory.path().join(name), bytes).expect("written");
                json!({"filename": name, "size": bytes.len(), "checksum": checksum(bytes)})
            })
            .collect();
        let path = directory.path().join("product-1.2.3.assets.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "name": "product", "version": "1.2.3", "commit": "a".repeat(40), "assets": records,
            }))
            .expect("json"),
        )
        .expect("written");
        let artifact = Artifact::open_assets(&path).expect("an artifact");
        (directory, artifact, release)
    }

    fn target(name: &str, registry: &Arc<Memory>) -> Target {
        let registry: Arc<dyn Registry> = registry.clone();
        Target::new(name, registry, &["*-linux-*.tar.gz".to_owned()]).expect("a target")
    }

    #[test]
    fn the_release_is_published_first_and_then_every_registry_gets_the_images() {
        let (_directory, artifact, release) = release();
        let inner = Arc::new(Recording::default());
        let (first, second) = (Arc::new(Memory::default()), Arc::new(Memory::default()));
        let host = ContainerReleaseHost::new(
            inner.clone(),
            vec![
                target("ghcr.io/o/a", &first),
                target("example.com/o/a", &second),
            ],
        );
        host.publish(&release, "commit", "notes", &artifact)
            .expect("publishes");
        assert_eq!(*inner.0.lock().expect("lock"), ["publish"]);
        for registry in [&first, &second] {
            let manifests = registry.manifests.lock().expect("lock");
            assert!(
                ["1.2.3", "1.2", "latest"]
                    .iter()
                    .all(|tag| manifests.contains_key(*tag))
            );
            assert_eq!(
                registry.blobs.lock().expect("lock").len(),
                5,
                "the non-image file isn't a blob"
            );
        }
        host.verify(&release, "commit", "notes", &artifact)
            .expect("verifies");
        assert_eq!(*inner.0.lock().expect("lock"), ["publish", "verify"]);
    }

    #[test]
    fn a_registry_that_fails_doesnt_stop_the_others_and_the_error_names_it() {
        let (_directory, artifact, release) = release();
        let (broken, healthy) = (Arc::new(Memory::default()), Arc::new(Memory::default()));
        *broken.fail_writes.lock().expect("lock") = true;
        let host = ContainerReleaseHost::new(
            Arc::new(Recording::default()),
            vec![
                target("ghcr.io/o/broken", &broken),
                target("example.com/o/healthy", &healthy),
            ],
        );
        let error = host
            .publish(&release, "commit", "notes", &artifact)
            .expect_err("one failed");
        let message = error.to_string();
        assert!(message.contains("1 of 2 registries"), "{message}");
        assert!(
            message.contains("ghcr.io/o/broken: the registry refused the write"),
            "{message}"
        );
        assert!(!message.contains("example.com/o/healthy"), "{message}");
        assert!(
            healthy
                .manifests
                .lock()
                .expect("lock")
                .contains_key("latest")
        );
        assert!(broken.manifests.lock().expect("lock").is_empty());
    }

    #[test]
    fn verify_fails_for_a_registry_that_lacks_a_tag_and_writes_nothing() {
        let (_directory, artifact, release) = release();
        let registry = Arc::new(Memory::default());
        let host = ContainerReleaseHost::new(
            Arc::new(Recording::default()),
            vec![target("ghcr.io/o/a", &registry)],
        );
        let error = host
            .verify(&release, "commit", "notes", &artifact)
            .expect_err("unpublished");
        assert!(error.to_string().contains("ghcr.io/o/a"), "{error}");
        assert!(registry.writes.lock().expect("lock").is_empty());
    }

    #[test]
    fn the_check_reads_the_images_and_the_registry_and_writes_nothing() {
        let (_directory, artifact, release) = release();
        let inner = Arc::new(Recording::default());
        let registry = Arc::new(Memory::default());
        let host = ContainerReleaseHost::new(inner.clone(), vec![target("ghcr.io/o/a", &registry)]);
        host.check(&release, &artifact).expect("checks");
        assert_eq!(*inner.0.lock().expect("lock"), ["check"]);
        assert!(registry.writes.lock().expect("lock").is_empty());
        let none =
            Target::new("ghcr.io/o/a", registry.clone(), &["*.zip".to_owned()]).expect("a target");
        let host = ContainerReleaseHost::new(inner, vec![none]);
        let error = host
            .check(&release, &artifact)
            .expect_err("no image matches");
        assert!(
            error
                .to_string()
                .contains("image pattern *.zip matches no release asset"),
            "{error}"
        );
    }

    #[test]
    fn every_image_pattern_must_match_before_anything_is_pushed() {
        let (_directory, artifact, release) = release_of(&images()[..1]);
        let registry = Arc::new(Memory::default());
        let patterns = ["*-linux-amd64.tar.gz", "*-linux-arm64.tar.gz"].map(str::to_owned);
        let host = ContainerReleaseHost::new(
            Arc::new(Recording::default()),
            vec![Target::new("ghcr.io/o/a", registry.clone(), &patterns).expect("a target")],
        );
        for outcome in [
            host.check(&release, &artifact),
            host.publish(&release, "commit", "notes", &artifact),
            host.verify(&release, "commit", "notes", &artifact),
        ] {
            let error = outcome.expect_err("no arm64 image").to_string();
            assert!(
                error.contains(
                    "container ghcr.io/o/a image pattern *-linux-arm64.tar.gz matches no release asset"
                ),
                "{error}"
            );
        }
        assert!(registry.writes.lock().expect("lock").is_empty());
    }

    #[test]
    fn image_patterns_do_not_select_the_inventory_or_the_sbom() {
        let mut files = images().to_vec();
        files.push((
            "sbom.cdx.json",
            br#"{"bomFormat":"CycloneDX","specVersion":"1.6","serialNumber":"urn:uuid:0"}"#
                .to_vec(),
        ));
        let (_directory, artifact, release) = release_of(&files);
        let artifact = artifact.with_sbom("sbom.cdx.json").expect("an SBOM");
        let registry = Arc::new(Memory::default());
        let host = |pattern: &str| {
            let target = Target::new("ghcr.io/o/a", registry.clone(), &[pattern.to_owned()]);
            ContainerReleaseHost::new(
                Arc::new(Recording::default()),
                vec![target.expect("a target")],
            )
        };
        for pattern in ["*", "product-*"] {
            host(pattern).check(&release, &artifact).expect(pattern);
        }
        for pattern in ["*.json", "product-1.2.3.assets.json", "sbom.cdx.json"] {
            let error = host(pattern)
                .check(&release, &artifact)
                .expect_err(pattern)
                .to_string();
            assert!(error.contains("matches no release asset"), "{error}");
        }
    }

    #[test]
    fn the_check_refuses_a_missing_login_that_reading_the_registry_does_not_show() {
        let (_directory, artifact, release) = release();
        let registry = Arc::new(Memory::default());
        let host = ContainerReleaseHost::new(
            Arc::new(Recording::default()),
            vec![
                target("docker.io/o/a", &registry).missing_variables(&["USER", "TOKEN"]),
                target("quay.io/o/a", &registry).missing_variables(&["QUAY_TOKEN"]),
                target("ghcr.io/o/a", &registry),
            ],
        );
        let message = host
            .check(&release, &artifact)
            .expect_err("no login")
            .to_string();
        assert!(message.contains("2 of 3 registries"), "{message}");
        assert!(
            message.contains("docker.io/o/a: set USER and TOKEN to log in to the registry"),
            "{message}"
        );
        assert!(
            message.contains("quay.io/o/a: set QUAY_TOKEN to log in to the registry"),
            "{message}"
        );
        // Verification only reads, so it needs no login.
        let verified = host
            .verify(&release, "commit", "notes", &artifact)
            .expect_err("unpublished");
        assert!(!verified.to_string().contains("log in"), "{verified}");
        // A prerelease publishes no image.
        let prerelease = Release::new(
            "product",
            semver::Version::parse("1.2.3-rc.1").expect("a version"),
            semver::Version::new(1, 2, 3),
            "a".repeat(40),
            "2026/12/15",
        )
        .expect("a release");
        host.check(&prerelease, &artifact).expect("checks");
    }

    #[test]
    fn a_pattern_that_isnt_a_glob_is_refused() {
        let registry: Arc<dyn Registry> = Arc::new(Memory::default());
        assert!(Target::new("ghcr.io/o/a", registry, &["[".to_owned()]).is_err());
    }
}
