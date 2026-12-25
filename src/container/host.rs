//! Publishes the container images of a release to the registries a project configures.
//!
//! [`ContainerReleaseHost`] wraps the host of the release, so the images follow the GitHub
//! Release: it publishes the release first, then each registry. The images are files among the
//! release's retained assets, selected by name, so the registries get the files that passed the
//! project's own checks. Registries are independent. A failure in one doesn't stop the others,
//! and the error lists every registry that failed, so a rerun completes what is missing.

use std::sync::Arc;

use globset::{Glob, GlobSet, GlobSetBuilder};

use super::archive::{self, Document, Image};
use super::registry::Registry;
use super::{publish, verify};
use crate::hosting::ReleaseHost;
use crate::package::Artifact;
use crate::{Error, Release, Result};

/// One repository of one registry, and the retained files that hold its images.
pub struct Target {
    name: String,
    registry: Arc<dyn Registry>,
    images: GlobSet,
    missing: Vec<String>,
}

impl Target {
    /// A target called `name`, such as `ghcr.io/azure/double`, whose images are the assets named
    /// by one of the `patterns`.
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
            images: glob_set(patterns)?,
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

pub(crate) fn glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut images = GlobSetBuilder::new();
    for pattern in patterns {
        images.add(Glob::new(pattern).map_err(|error| {
            Error::invalid(format!(
                "container image pattern {pattern} is invalid: {error}"
            ))
        })?);
    }
    images
        .build()
        .map_err(|error| Error::invalid(format!("container image patterns: {error}")))
}

/// The images among the retained `assets` that `selected` names, for the repository `name`.
fn images(name: &str, selected: &GlobSet, assets: &[(String, Vec<u8>)]) -> Result<Vec<Image>> {
    let files: Vec<&(String, Vec<u8>)> = assets
        .iter()
        .filter(|(file, _)| selected.is_match(file))
        .collect();
    if files.is_empty() {
        return Err(Error::invalid(format!(
            "no retained file is a container image for {name}"
        )));
    }
    files
        .into_iter()
        .map(|(file, bytes)| {
            archive::read(bytes).map_err(|error| error.context(format!("reading {file}")))
        })
        .collect()
}

/// The index that publishing the images among `assets` pushes to the repository `name`.
///
/// Its digest is the one the registry reports, so it is known before anything is pushed.
pub(crate) fn index(
    name: &str,
    patterns: &[String],
    assets: &[(String, Vec<u8>)],
) -> Result<Document> {
    archive::index(&images(name, &glob_set(patterns)?, assets)?)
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
        let assets = artifact.asset_bytes()?;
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

    /// A release of 1.2.3 whose retained assets are two images and a file that isn't one.
    fn release() -> (tempfile::TempDir, Artifact, Release) {
        let directory = tempfile::tempdir().expect("a directory");
        let release = Release::new(
            "product",
            semver::Version::new(1, 2, 3),
            semver::Version::new(1, 2, 3),
            "a".repeat(40),
            "2026/12/15",
        )
        .expect("a release");
        let files = [
            (
                "product-1.2.3-linux-amd64.tar.gz",
                archive("amd64", &[b"shared", b"amd"], true),
            ),
            (
                "product-1.2.3-linux-arm64.tar.gz",
                archive("arm64", &[b"shared", b"arm"], true),
            ),
            ("SHA256SUMS", b"checksums".to_vec()),
        ];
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
                .contains("no retained file is a container image"),
            "{error}"
        );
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
