//! Publishing container images to registries that speak the OCI distribution protocol.
//!
//! The pieces are independent of any one registry: [`archive`] reads the image files a release
//! retains, [`tags`] chooses the tags a version takes, and [`registry`] pushes images and an
//! index to one repository of one registry. A release can publish to several registries, each
//! with its own repository and credentials.
//!
//! ```no_run
//! use rust_crate_release::container::{self, archive, registry::{Credentials, HttpRegistry}};
//! use semver::Version;
//!
//! fn main() -> rust_crate_release::Result {
//!     let images = ["image-amd64.tar.gz", "image-arm64.tar.gz"]
//!         .into_iter()
//!         .map(|file| archive::read(&std::fs::read(file)?))
//!         .collect::<Result<Vec<_>, _>>()?;
//!     let credentials = Credentials::new("octocat", std::env::var("REGISTRY_TOKEN").unwrap_or_default());
//!     let registry = HttpRegistry::new("ghcr.io", "octocat/example", Some(credentials))?;
//!     match container::publish(&registry, &images, &Version::parse("1.2.3")?)? {
//!         Some(published) => println!("Published {} as {:?}.", published.digest, published.tags),
//!         None => println!("A version with a suffix takes no tags, so nothing was published."),
//!     }
//!     Ok(())
//! }
//! ```

pub mod archive;
pub mod host;
pub(crate) mod packages;
pub mod registry;
pub mod tags;

use std::collections::BTreeSet;

use semver::Version;

use archive::{Document, Image};
use registry::Registry;

use crate::{Error, Result};

/// What publishing did for one tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The registry held the index already, so nothing was written for the tag.
    Reused,
    /// The tag now points at the index.
    Pushed,
}

/// The index that publishing left at each tag of a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The digest of the index.
    pub digest: String,
    pub tags: Vec<(String, Action)>,
}

/// Publishes `images` to `registry` as one index under the tags `version` takes.
///
/// It writes only what the registry lacks, in the order that leaves it consistent at every step:
/// blobs, then each image's manifest by digest, then the index by digest, then the tags. A rerun
/// after a failure reuses what exists. The version's own tag is never overwritten with another
/// index, so a published version stays what it was. The last step reads every tag back. Returns
/// `None` when the version takes no tags, as a pre-release doesn't, and writes nothing.
///
/// # Errors
///
/// Returns an error when the registry can't be read or written, the version's tag holds another
/// index, or a tag doesn't hold the index afterwards.
pub fn publish(
    registry: &dyn Registry,
    images: &[Image],
    version: &Version,
) -> Result<Option<Published>> {
    let index = archive::index(images)?;
    if plan(registry, &index, version)?.is_empty() {
        return Ok(None);
    }
    let mut written = BTreeSet::new();
    for blob in images.iter().flat_map(Image::blobs) {
        if written.insert(&blob.digest) && !registry.has_blob(&blob.digest)? {
            registry.put_blob(blob)?;
        }
    }
    for image in images {
        let manifest = image.manifest()?;
        put(registry, &manifest.digest, &manifest)?;
    }
    put(registry, &index.digest, &index)?;
    // Uploads take a while, so decide the tags again from what the registry holds now. A
    // release that landed meanwhile keeps its tags, and the version's own tag is checked again
    // right before it is written.
    let wanted = plan(registry, &index, version)?;
    let mut actions = Vec::new();
    for tag in wanted {
        let action = if registry.manifest_digest(&tag)?.as_deref() == Some(index.digest.as_str()) {
            Action::Reused
        } else {
            registry.put_manifest(&tag, &index)?;
            Action::Pushed
        };
        actions.push((tag, action));
    }
    for (tag, _) in &actions {
        if registry.manifest_digest(tag)?.as_deref() != Some(index.digest.as_str()) {
            return Err(Error::invalid(format!(
                "{tag} doesn't hold {} after it was written; read the registry before retrying",
                index.digest
            )));
        }
    }
    Ok(Some(Published {
        digest: index.digest,
        tags: actions,
    }))
}

/// The tags `index` takes for `version` given what the registry holds now, which is none for a
/// version with a suffix. Fails when the version's own tag holds another index.
fn plan(registry: &dyn Registry, index: &Document, version: &Version) -> Result<Vec<String>> {
    let wanted = tags::tags(version, &tags::versions(&registry.tags()?));
    if wanted.is_empty() {
        return Ok(wanted);
    }
    let version_tag = version.to_string();
    if let Some(existing) = registry.manifest_digest(&version_tag)?
        && existing != index.digest
    {
        return Err(Error::invalid(format!(
            "{version_tag} already holds {existing}, not {}; a published version is never replaced",
            index.digest
        )));
    }
    Ok(wanted)
}

/// Checks, without writing, that publishing `images` as `version` would succeed: the images
/// make an index, the registry can be read, and the version's tag doesn't hold another index. A
/// version with a suffix publishes nothing, so only the images are checked and the registry isn't
/// read.
///
/// # Errors
///
/// Returns an error when an index can't be built, the registry can't be read, or the version's tag
/// holds another index.
pub fn check(registry: &dyn Registry, images: &[Image], version: &Version) -> Result {
    let index = archive::index(images)?;
    // A version with a suffix publishes nothing, so it needs no registry at all.
    if !tags::is_stable(version) {
        return Ok(());
    }
    plan(registry, &index, version).map(|_| ())
}

/// Checks, without writing, that `registry` holds `images` as one index under every tag that
/// `version` takes. A version with a suffix takes none, so nothing is checked.
///
/// # Errors
///
/// Returns an error when the registry can't be read or a tag doesn't hold the index.
pub fn verify(registry: &dyn Registry, images: &[Image], version: &Version) -> Result {
    let index = archive::index(images)?;
    for tag in tags::tags(version, &tags::versions(&registry.tags()?)) {
        if registry.manifest_digest(&tag)?.as_deref() != Some(index.digest.as_str()) {
            return Err(Error::invalid(format!(
                "{tag} doesn't hold the index {} of this release",
                index.digest
            )));
        }
    }
    Ok(())
}

fn put(registry: &dyn Registry, reference: &str, document: &Document) -> Result {
    if registry.manifest_digest(reference)?.as_deref() != Some(document.digest.as_str()) {
        registry.put_manifest(reference, document)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::archive::{Blob, read};
    use super::*;

    /// A registry in memory that records what it is asked to write.
    #[derive(Default)]
    pub(crate) struct Memory {
        pub blobs: Mutex<BTreeMap<String, Vec<u8>>>,
        pub manifests: Mutex<BTreeMap<String, String>>,
        pub writes: Mutex<Vec<String>>,
        pub drop_tag: Mutex<Option<String>>,
        /// Tags to add when the first manifest is written, as a concurrent release would.
        pub concurrent: Mutex<Vec<(String, String)>>,
        pub fail_writes: Mutex<bool>,
    }

    impl Registry for Memory {
        fn tags(&self) -> Result<Vec<String>> {
            Ok(self
                .manifests
                .lock()
                .expect("lock")
                .keys()
                .filter(|reference| !reference.starts_with("sha256:"))
                .cloned()
                .collect())
        }
        fn has_blob(&self, digest: &str) -> Result<bool> {
            Ok(self.blobs.lock().expect("lock").contains_key(digest))
        }
        fn put_blob(&self, blob: &Blob) -> Result {
            if *self.fail_writes.lock().expect("lock") {
                return Err(Error::invalid("the registry refused the write"));
            }
            self.writes
                .lock()
                .expect("lock")
                .push(format!("blob {}", blob.digest));
            self.blobs
                .lock()
                .expect("lock")
                .insert(blob.digest.clone(), blob.bytes.clone());
            Ok(())
        }
        fn manifest_digest(&self, reference: &str) -> Result<Option<String>> {
            Ok(self.manifests.lock().expect("lock").get(reference).cloned())
        }
        fn put_manifest(&self, reference: &str, document: &Document) -> Result {
            self.writes
                .lock()
                .expect("lock")
                .push(format!("manifest {reference}"));
            for (tag, digest) in self.concurrent.lock().expect("lock").drain(..) {
                self.manifests.lock().expect("lock").insert(tag, digest);
            }
            if self.drop_tag.lock().expect("lock").as_deref() != Some(reference) {
                self.manifests
                    .lock()
                    .expect("lock")
                    .insert(reference.to_owned(), document.digest.clone());
            }
            Ok(())
        }
    }

    fn images() -> Vec<Image> {
        ["amd64", "arm64"]
            .map(|arch| {
                read(&archive::tests::archive(
                    arch,
                    &[b"shared layer", arch.as_bytes()],
                    true,
                ))
                .expect("reads")
            })
            .to_vec()
    }

    fn version(text: &str) -> Version {
        Version::parse(text).expect("a version")
    }

    #[test]
    fn a_release_writes_blobs_then_manifests_then_the_index_then_its_tags() {
        let registry = Memory::default();
        let published = publish(&registry, &images(), &version("1.2.3"))
            .expect("publishes")
            .expect("tags");
        let writes = registry.writes.lock().expect("lock").clone();
        let first_manifest = writes
            .iter()
            .position(|w| w.starts_with("manifest"))
            .expect("a manifest");
        assert!(
            writes[..first_manifest]
                .iter()
                .all(|w| w.starts_with("blob ")),
            "{writes:?}"
        );
        assert_eq!(
            writes[..first_manifest].len(),
            5,
            "the shared layer is written once: {writes:?}"
        );
        let order: Vec<&str> = writes[first_manifest..].iter().map(|w| &w[9..]).collect();
        assert_eq!(
            &order[order.len() - 3..],
            ["1.2.3", "1.2", "latest"],
            "{writes:?}"
        );
        assert_eq!(
            published.tags,
            [
                ("1.2.3".to_owned(), Action::Pushed),
                ("1.2".to_owned(), Action::Pushed),
                ("latest".to_owned(), Action::Pushed)
            ]
        );
        let manifests = registry.manifests.lock().expect("lock");
        assert!(
            ["1.2.3", "1.2", "latest"]
                .iter()
                .all(|tag| manifests[*tag] == published.digest)
        );
    }

    #[test]
    fn a_rerun_writes_nothing_and_reports_every_tag_reused() {
        let registry = Memory::default();
        publish(&registry, &images(), &version("1.2.3")).expect("publishes");
        registry.writes.lock().expect("lock").clear();
        let again = publish(&registry, &images(), &version("1.2.3"))
            .expect("publishes")
            .expect("tags");
        assert!(registry.writes.lock().expect("lock").is_empty());
        assert!(
            again
                .tags
                .iter()
                .all(|(_, action)| *action == Action::Reused)
        );
    }

    #[test]
    fn a_rerun_after_a_failed_push_completes_only_what_is_missing() {
        let registry = Memory::default();
        publish(&registry, &images(), &version("1.2.3")).expect("publishes");
        registry.manifests.lock().expect("lock").remove("latest");
        registry.writes.lock().expect("lock").clear();
        let again = publish(&registry, &images(), &version("1.2.3"))
            .expect("publishes")
            .expect("tags");
        assert_eq!(*registry.writes.lock().expect("lock"), ["manifest latest"]);
        assert_eq!(again.tags[2], ("latest".to_owned(), Action::Pushed));
    }

    #[test]
    fn a_version_that_holds_another_index_is_never_replaced() {
        let registry = Memory::default();
        registry
            .manifests
            .lock()
            .expect("lock")
            .insert("1.2.3".to_owned(), "sha256:other".to_owned());
        let error =
            publish(&registry, &images(), &version("1.2.3")).expect_err("a replaced version");
        assert!(error.to_string().contains("never replaced"), "{error}");
        assert!(registry.writes.lock().expect("lock").is_empty());
    }

    #[test]
    fn an_older_release_leaves_the_newer_tags_alone() {
        let registry = Memory::default();
        publish(&registry, &images(), &version("1.3.0")).expect("publishes");
        let newer = registry.manifests.lock().expect("lock")["latest"].clone();
        let old = [read(&archive::tests::archive("amd64", &[b"old"], true)).expect("reads")];
        let published = publish(&registry, &old, &version("1.2.9"))
            .expect("publishes")
            .expect("tags");
        assert_eq!(
            published
                .tags
                .iter()
                .map(|(tag, _)| tag.as_str())
                .collect::<Vec<_>>(),
            ["1.2.9", "1.2"]
        );
        assert_eq!(registry.manifests.lock().expect("lock")["latest"], newer);
    }

    #[test]
    fn a_pre_release_writes_nothing() {
        let registry = Memory::default();
        assert_eq!(
            publish(&registry, &images(), &version("1.2.3-next.4")).expect("ok"),
            None
        );
        assert!(registry.writes.lock().expect("lock").is_empty());
    }

    #[test]
    fn a_tag_that_doesnt_hold_the_index_afterwards_fails_the_release() {
        let registry = Memory::default();
        *registry.drop_tag.lock().expect("lock") = Some("latest".to_owned());
        let error = publish(&registry, &images(), &version("1.2.3")).expect_err("a lost tag");
        assert!(error.to_string().contains("latest doesn't hold"), "{error}");
    }

    #[test]
    fn a_release_that_lands_during_the_uploads_keeps_its_tags() {
        let registry = Memory::default();
        registry
            .concurrent
            .lock()
            .expect("lock")
            .push(("1.3.0".to_owned(), "sha256:newer".to_owned()));
        let published = publish(&registry, &images(), &version("1.2.3"))
            .expect("publishes")
            .expect("tags");
        let tags: Vec<&str> = published.tags.iter().map(|(tag, _)| tag.as_str()).collect();
        assert_eq!(tags, ["1.2.3", "1.2"]);
        assert!(
            !registry
                .manifests
                .lock()
                .expect("lock")
                .contains_key("latest")
        );
    }

    #[test]
    fn a_version_tag_taken_during_the_uploads_is_not_replaced() {
        let registry = Memory::default();
        registry
            .concurrent
            .lock()
            .expect("lock")
            .push(("1.2.3".to_owned(), "sha256:other".to_owned()));
        let error = publish(&registry, &images(), &version("1.2.3")).expect_err("a taken tag");
        assert!(error.to_string().contains("never replaced"), "{error}");
        assert_eq!(
            registry.manifests.lock().expect("lock")["1.2.3"],
            "sha256:other"
        );
    }

    #[test]
    fn verify_reads_each_tag_and_writes_nothing() {
        let registry = Memory::default();
        let v = version("1.2.3");
        let error = verify(&registry, &images(), &v).expect_err("nothing published");
        assert!(
            error.to_string().contains("doesn't hold the index"),
            "{error}"
        );
        publish(&registry, &images(), &v).expect("publishes");
        registry.writes.lock().expect("lock").clear();
        verify(&registry, &images(), &v).expect("published");
        assert!(registry.writes.lock().expect("lock").is_empty());
        registry
            .manifests
            .lock()
            .expect("lock")
            .insert("latest".to_owned(), "sha256:x".to_owned());
        assert!(verify(&registry, &images(), &v).is_err());
        assert!(verify(&registry, &images(), &version("1.2.3-rc.1")).is_ok());
    }

    #[test]
    fn check_finds_a_version_that_holds_another_index_and_writes_nothing() {
        let registry = Memory::default();
        let v = version("1.2.3");
        check(&registry, &images(), &v).expect("an empty registry is fine");
        registry
            .manifests
            .lock()
            .expect("lock")
            .insert("1.2.3".to_owned(), "sha256:other".to_owned());
        let error = check(&registry, &images(), &v).expect_err("a conflict");
        assert!(error.to_string().contains("never replaced"), "{error}");
        assert!(registry.writes.lock().expect("lock").is_empty());
        check(&registry, &images(), &version("1.2.4-rc.1")).expect("a suffix takes no tags");
        // A version with a suffix doesn't read the registry, so an unreadable one doesn't matter.
        struct Unreachable;
        impl Registry for Unreachable {
            fn tags(&self) -> Result<Vec<String>> {
                Err(Error::invalid("unreachable"))
            }
            fn has_blob(&self, _: &str) -> Result<bool> {
                Err(Error::invalid("unreachable"))
            }
            fn put_blob(&self, _: &Blob) -> Result {
                Err(Error::invalid("unreachable"))
            }
            fn manifest_digest(&self, _: &str) -> Result<Option<String>> {
                Err(Error::invalid("unreachable"))
            }
            fn put_manifest(&self, _: &str, _: &Document) -> Result {
                Err(Error::invalid("unreachable"))
            }
        }
        check(&Unreachable, &images(), &version("1.2.4-next.3")).expect("no registry read");
        assert!(check(&Unreachable, &images(), &v).is_err());
    }
}
