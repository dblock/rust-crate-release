//! Prerelease channels: an automatic build such as `0.2.0-next.14` from each passing default-branch commit.

use crate::git::{BranchUpdates, ReleaseRepository, TagUpdates};
use crate::hosting::ReleaseNotes;
use crate::semantic::SemanticHistory;
use crate::{Error, Result};
use semver::{Prerelease, Version};
use std::sync::Arc;

/// The most commits that channel build notes list before summarizing the rest.
const NOTED_COMMITS: usize = 50;

/// Version words that a channel name must not take, so `version = "patch"` keeps one meaning.
pub const RESERVED: &[&str] = &["major", "minor", "patch", "latest", "stable"];

/// A validated channel name: lowercase letters, digits, and hyphens, starting with a letter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrereleaseChannel {
    name: String,
}

/// A channel build tag on the remote, the commit it points to, and the commit it was built from.
///
/// The commit of a build that changes files is a child of its source commit, which `parent` names. The tag of a
/// build that changes nothing is on the source commit itself, and `parent` is `None`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelBuild {
    pub tag: String,
    pub commit: String,
    pub parent: Option<String>,
}

/// The version a channel build of a source commit gets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelVersion {
    pub version: Version,
    pub number: u64,
    /// Whether a build of the same source commit already has this version, so a rerun reconciles it.
    pub existing: bool,
}

impl PrereleaseChannel {
    pub fn new(name: &str) -> Result<Self> {
        let mut characters = name.chars();
        if name.len() > 32
            || !characters
                .next()
                .is_some_and(|first| first.is_ascii_lowercase())
            || !characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(Error::invalid(format!(
                "prerelease channel {name:?} must be up to 32 lowercase letters, digits, and hyphens, starting with a letter"
            )));
        }
        Ok(Self { name: name.into() })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The tag prefix shared by every build of `base` on this channel, such as `v0.2.0-next.`.
    pub fn tag_prefix(&self, base: &Version) -> String {
        format!("v{base}-{}.", self.name)
    }

    /// The build number of a tag that is exactly `v<semver>-<channel>.<n>`, and its base version.
    ///
    /// Stable tags, manual prereleases such as `v1.2.0-rc.1`, other channels, and build metadata never match.
    pub fn parse_tag(&self, tag: &str) -> Option<(Version, u64)> {
        let version = Version::parse(tag.strip_prefix('v')?).ok()?;
        if tag != format!("v{version}") || !version.build.is_empty() {
            return None;
        }
        let number = version
            .pre
            .as_str()
            .strip_prefix(&self.name)?
            .strip_prefix('.')?;
        // SemVer forbids leading zeros in numeric identifiers, so the number has one spelling.
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let number = number.parse().ok()?;
        let mut base = version;
        base.pre = Prerelease::EMPTY;
        Some((base, number))
    }

    /// The builds among `tags` beyond the newest `keep` by version, newest first; other tags never count.
    ///
    /// The newest build of every base version always stays, so its tag keeps claiming the base's
    /// highest number and a build from another branch, such as a patch branch, survives.
    pub fn expired(&self, tags: &[String], keep: u64) -> Vec<String> {
        let mut builds: Vec<_> = tags
            .iter()
            .filter_map(|tag| self.parse_tag(tag).map(|build| (build, tag.clone())))
            .collect();
        builds.sort_by(|left, right| right.0.cmp(&left.0));
        builds.dedup_by(|left, right| left.1 == right.1);
        let mut bases = std::collections::BTreeSet::new();
        builds
            .into_iter()
            .enumerate()
            .filter(|(index, ((base, _), _))| {
                // Sorted newest first, so the first build of each base is its newest.
                let newest_of_base = bases.insert(base.clone());
                !newest_of_base && u64::try_from(*index).unwrap_or(u64::MAX) >= keep
            })
            .map(|(_, (_, tag))| tag)
            .collect()
    }

    pub fn version(&self, base: &Version, number: u64) -> Result<Version> {
        let mut version = base.clone();
        version.pre = Prerelease::new(&format!("{}.{number}", self.name))?;
        Ok(version)
    }

    /// The next build of `base` from `source`: one more than the highest build number on the remote,
    /// or the existing build of the same source commit, which a rerun reconciles instead of numbering again.
    /// The existing build keeps its version, whatever `base` is now.
    pub fn select(
        &self,
        base: &Version,
        builds: &[ChannelBuild],
        source: &str,
    ) -> Result<ChannelVersion> {
        match self.existing(builds, source, TagUpdates::Commit)? {
            Some(existing) => Ok(existing),
            None => self.number(base, builds),
        }
    }

    /// The highest build that was made from `source` with the same `updates`, if any.
    fn existing(
        &self,
        builds: &[ChannelBuild],
        source: &str,
        updates: TagUpdates,
    ) -> Result<Option<ChannelVersion>> {
        builds
            .iter()
            .filter(|build| match updates {
                TagUpdates::Commit => build.parent.as_deref() == Some(source),
                TagUpdates::None => build.commit == source,
            })
            .filter_map(|build| self.parse_tag(&build.tag))
            .max()
            .map(|(base, number)| {
                Ok(ChannelVersion {
                    version: self.version(&base, number)?,
                    number,
                    existing: true,
                })
            })
            .transpose()
    }

    /// A new build of `base`, one more than its highest number.
    fn number(&self, base: &Version, builds: &[ChannelBuild]) -> Result<ChannelVersion> {
        if !base.pre.is_empty() || !base.build.is_empty() {
            return Err(Error::invalid(format!(
                "a {} build needs a stable manifest version to build on, not {base}; set the version of the next release",
                self.name
            )));
        }
        let number = builds
            .iter()
            .filter_map(|build| self.parse_tag(&build.tag))
            .filter(|(version, _)| version == base)
            .map(|(_, number)| number)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| Error::invalid("channel build number overflows"))?;
        Ok(ChannelVersion {
            version: self.version(base, number)?,
            number,
            existing: false,
        })
    }

    /// The build of `source` that comes next on the remote of `repository`, when its manifest has `manifest`.
    ///
    /// `requested` is an exact version that an earlier job may have selected. A stable release made since then
    /// changes the next version with `BranchUpdates::None`, so the earlier selection still counts.
    pub(crate) fn next_build(
        &self,
        repository: &dyn ReleaseRepository,
        updates: (BranchUpdates, TagUpdates),
        manifest: &Version,
        source: &str,
        requested: Option<&Version>,
    ) -> Result<ChannelVersion> {
        let (updates, tag_updates) = updates;
        let builds = repository.builds(self)?;
        if let Some(existing) = self.existing(&builds, source, tag_updates)? {
            return Ok(existing);
        }
        let released = match updates {
            BranchUpdates::Push | BranchUpdates::PullRequest => None,
            BranchUpdates::None => repository.highest_stable_release(None)?,
        };
        let base = match &released {
            Some(released) if manifest <= released => next_patch(released)?,
            _ => manifest.clone(),
        };
        if updates == BranchUpdates::None
            && let Some(requested) = requested
            && let Some((earlier, _)) = self.parse_tag(&format!("v{requested}"))
            && earlier != base
            && was_next(repository, manifest, &earlier)?
        {
            let selected = self.number(&earlier, &builds)?;
            if selected.version == *requested {
                let released = repository.highest_stable_release(Some(&earlier))?;
                self.check_code(repository, released.as_ref(), source)?;
                return Ok(selected);
            }
        }
        let stable = format!("v{base}");
        if repository.remote_tag(&stable)?.is_some() {
            return Err(Error::invalid(format!(
                "{stable} is already released; set the manifest version to the next release before building on the {} channel",
                self.name
            )));
        }
        self.check_code(repository, released.as_ref(), source)?;
        self.number(&base, &builds)
    }

    /// Checks that `source` has the code of `released`, the highest stable release below its build. The release's
    /// commit is in the history of `source`, or the release was made from `source`.
    fn check_code(
        &self,
        repository: &dyn ReleaseRepository,
        released: Option<&Version>,
        source: &str,
    ) -> Result {
        let Some(released) = released else {
            return Ok(());
        };
        let Some(commit) = repository.remote_tag(&format!("v{released}"))? else {
            return Ok(());
        };
        if repository.contains(&repository.branch_commit(&commit)?, source)?
            || repository.release_source(&commit, released)? == source
        {
            return Ok(());
        }
        Err(Error::invalid(format!(
            "the commit {source} does not have the code of v{released}, so a build of it on the {} channel would replace the release with older code; build a newer commit of the branch",
            self.name
        )))
    }

    /// Checks that `version` is a build of `base` on this channel.
    pub fn check(&self, base: &Version, version: &Version) -> Result<u64> {
        match self.parse_tag(&format!("v{version}")) {
            Some((found, number)) if found == *base => Ok(number),
            _ => Err(Error::invalid(format!(
                "{version} is not a {} build of {base}, such as {}",
                self.name,
                self.version(base, 1)?
            ))),
        }
    }
}

fn next_patch(version: &Version) -> Result<Version> {
    let patch = version.patch.checked_add(1);
    let patch = patch.ok_or_else(|| Error::invalid("the next patch version overflows"))?;
    Ok(Version::new(version.major, version.minor, patch))
}

/// Whether builds could have been numbered from `base` before the latest stable releases of the branch.
fn was_next(
    repository: &dyn ReleaseRepository,
    manifest: &Version,
    base: &Version,
) -> Result<bool> {
    // Another branch may have released it.
    if repository.remote_tag(&format!("v{base}"))?.is_some()
        && repository
            .highest_stable_release(Some(&next_patch(base)?))?
            .as_ref()
            != Some(base)
    {
        return Ok(false);
    }
    if base == manifest {
        return Ok(true);
    }
    // The manifest version comes first while it is higher than the release before.
    match repository.highest_stable_release(Some(base))? {
        Some(before) if *manifest <= before => Ok(next_patch(&before)? == *base),
        _ => Ok(false),
    }
}

/// Channel build notes from Git alone: the commits since the highest stable tag, newest first.
pub struct CommitNotes {
    history: Arc<dyn SemanticHistory>,
}

impl CommitNotes {
    pub fn new(history: Arc<dyn SemanticHistory>) -> Self {
        Self { history }
    }
}

impl ReleaseNotes for CommitNotes {
    fn generate(&self, source_commit: &str, _: &Version) -> Result<String> {
        let history = self.history.read(source_commit)?;
        let since = history
            .last_release
            .map_or_else(|| "the first commit".to_owned(), |tag| tag.tag);
        if history.commits.is_empty() {
            return Ok(format!("No changes since {since}."));
        }
        let mut lines: Vec<_> = history
            .commits
            .iter()
            .rev()
            .take(NOTED_COMMITS)
            .map(|commit| {
                let subject = commit.message.lines().next().unwrap_or_default().trim();
                format!(
                    "- {} ({})",
                    crate::semantic::escape_markdown(subject),
                    &commit.sha[..7]
                )
            })
            .collect();
        if history.commits.len() > NOTED_COMMITS {
            lines.push(format!(
                "- And {} earlier commits.",
                history.commits.len() - NOTED_COMMITS
            ));
        }
        Ok(format!("Changes since {since}:\n\n{}", lines.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(value: &str) -> Version {
        Version::parse(value).unwrap()
    }

    fn build(tag: &str, parent: &str) -> ChannelBuild {
        ChannelBuild {
            tag: tag.into(),
            commit: "c".repeat(40),
            parent: Some(parent.into()),
        }
    }

    #[test]
    fn a_build_tagged_on_its_source_belongs_to_that_commit() -> Result {
        let next = PrereleaseChannel::new("next")?;
        let source = "c".repeat(40);
        let mut tagged = build("v0.2.0-next.1", "");
        tagged.parent = None;
        let found = |source: &str, updates| -> Result<Option<u64>> {
            let found = next.existing(std::slice::from_ref(&tagged), source, updates)?;
            Ok(found.map(|build| build.number))
        };
        assert_eq!(found(&source, TagUpdates::None)?, Some(1));
        assert_eq!(found(&"d".repeat(40), TagUpdates::None)?, None);
        // A build that commits its version is never on the source itself.
        assert_eq!(found(&source, TagUpdates::Commit)?, None);
        Ok(())
    }

    #[test]
    fn expired_builds_are_the_channel_builds_beyond_the_newest_kept() {
        let next = PrereleaseChannel::new("next").unwrap();
        let tags: Vec<String> = [
            "v0.2.0-next.10",
            "v0.1.0-next.7",
            "v0.2.0-next.2",
            "v0.2.0-next.9",
            "v0.2.0-nightly.1",
            "v0.2.0-rc.1",
            "v0.1.0",
            "v0.2.0-next.01",
            "x-v0.2.0-next.3",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        // v0.1.0-next.7 is the newest build of its base, so it stays whatever keep says.
        assert_eq!(next.expired(&tags, 2), ["v0.2.0-next.2"]);
        assert_eq!(next.expired(&tags, 1), ["v0.2.0-next.9", "v0.2.0-next.2"]);
        assert!(next.expired(&tags, 3).is_empty());
        // A patch-branch build of a lower base survives the builds of a higher one.
        let patch: Vec<String> = ["v2.0.0-next.3", "v2.0.0-next.2", "v1.2.1-next.1"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(next.expired(&patch, 1), ["v2.0.0-next.2"]);
        assert!(next.expired(&tags, u64::MAX).is_empty());
    }

    #[test]
    fn channel_names_are_lowercase_identifiers_starting_with_a_letter() {
        for name in ["next", "nightly", "next-gen", "beta2", "a"] {
            assert_eq!(PrereleaseChannel::new(name).unwrap().name(), name);
        }
        for name in [
            "",
            "Next",
            "1next",
            "-next",
            "next.1",
            "next_1",
            "next/1",
            "nëxt",
            "next 1",
            &"a".repeat(33),
        ] {
            let error = PrereleaseChannel::new(name).unwrap_err().to_string();
            assert!(
                error.contains("lowercase letters, digits, and hyphens"),
                "{error}"
            );
        }
    }

    #[test]
    fn only_exact_channel_build_tags_parse() {
        let next = PrereleaseChannel::new("next").unwrap();
        assert_eq!(next.parse_tag("v0.2.0-next.14"), Some((v("0.2.0"), 14)));
        assert_eq!(next.parse_tag("v1.0.0-next.0"), Some((v("1.0.0"), 0)));
        for tag in [
            "v0.2.0",
            "0.2.0-next.1",
            "v0.2.0-rc.1",
            "v0.2.0-next",
            "v0.2.0-next.",
            "v0.2.0-next.a",
            "v0.2.0-next.1.2",
            "v0.2.0-next.1+build",
            "v0.2.0-next-gen.1",
            "v0.2.0-nextgen.1",
            "v0.2.0-next.01",
            "v0.2.0-next.-1",
            "v00.2.0-next.1",
            "release-0.2.0-next.1",
        ] {
            assert_eq!(next.parse_tag(tag), None, "{tag}");
        }
        assert_eq!(
            PrereleaseChannel::new("next-gen")
                .unwrap()
                .parse_tag("v0.2.0-next-gen.3"),
            Some((v("0.2.0"), 3))
        );
        assert_eq!(next.tag_prefix(&v("0.2.0")), "v0.2.0-next.");
    }

    #[test]
    fn the_next_build_number_follows_the_highest_build_of_the_same_base() {
        let next = PrereleaseChannel::new("next").unwrap();
        let source = "a".repeat(40);
        let other = "b".repeat(40);
        let select = |builds: &[ChannelBuild]| next.select(&v("0.2.0"), builds, &source).unwrap();
        // No builds yet.
        assert_eq!(
            select(&[]),
            ChannelVersion {
                version: v("0.2.0-next.1"),
                number: 1,
                existing: false
            }
        );
        // Gaps from retention or failed runs don't matter; only the highest number does.
        let gaps = [
            build("v0.2.0-next.3", &other),
            build("v0.2.0-next.1", &other),
        ];
        assert_eq!(select(&gaps).version, v("0.2.0-next.4"));
        // Stable tags, manual prereleases, other channels, and other bases are ignored.
        let unrelated = [
            build("v0.1.0", &other),
            build("v0.2.0-rc.7", &other),
            build("v0.2.0-nightly.9", &other),
            build("v0.1.0-next.40", &other),
            build("v0.3.0-next.2", &other),
            build("v0.2.0-next.2", &other),
        ];
        assert_eq!(select(&unrelated).version, v("0.2.0-next.3"));
        // A build of the same source is reused, so a rerun reconciles instead of numbering again.
        let rerun = [
            build("v0.2.0-next.5", &source),
            build("v0.2.0-next.4", &other),
        ];
        assert_eq!(
            select(&rerun),
            ChannelVersion {
                version: v("0.2.0-next.5"),
                number: 5,
                existing: true
            }
        );
        // A build of the same source keeps its version after the base changes, and the highest one wins.
        let released = [
            build("v0.1.0-next.5", &source),
            build("v0.1.0-next.12", &source),
            build("v0.2.0-next.2", &other),
        ];
        assert_eq!(select(&released).version, v("0.1.0-next.12"));
        assert!(select(&released).existing);
        let overflow = [build(&format!("v0.2.0-next.{}", u64::MAX), &other)];
        assert!(next.select(&v("0.2.0"), &overflow, &source).is_err());
    }

    #[test]
    fn channel_builds_need_a_stable_base_and_matching_versions() {
        let next = PrereleaseChannel::new("next").unwrap();
        let error = next
            .select(&v("0.2.0-rc.1"), &[], &"a".repeat(40))
            .unwrap_err()
            .to_string();
        assert!(error.contains("needs a stable manifest version"), "{error}");
        assert_eq!(next.check(&v("0.2.0"), &v("0.2.0-next.7")).unwrap(), 7);
        for version in ["0.2.0", "0.2.0-rc.1", "0.3.0-next.1", "0.2.0-nightly.1"] {
            let error = next
                .check(&v("0.2.0"), &v(version))
                .unwrap_err()
                .to_string();
            assert!(error.contains("such as 0.2.0-next.1"), "{error}");
        }
    }

    struct History(crate::semantic::SemanticHistoryData);

    impl SemanticHistory for History {
        fn read(&self, _: &str) -> Result<crate::semantic::SemanticHistoryData> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn commit_notes_list_commits_since_the_last_stable_tag_newest_first() {
        use crate::semantic::{SemanticCommit, SemanticHistoryData, SemanticTag};
        let commit = |index: usize, message: &str| SemanticCommit {
            sha: format!("{index:07}").repeat(6)[..40].to_owned(),
            message: message.into(),
        };
        let notes = |last_release: Option<SemanticTag>, commits: Vec<SemanticCommit>| {
            CommitNotes::new(Arc::new(History(SemanticHistoryData {
                last_release,
                commits,
            })))
            .generate(&"a".repeat(40), &v("0.2.0-next.1"))
            .unwrap()
        };
        let tag = SemanticTag {
            tag: "v0.1.0".into(),
            version: v("0.1.0"),
            commit: "f".repeat(40),
        };
        assert_eq!(
            notes(
                Some(tag.clone()),
                vec![
                    commit(1, "Add the *first* widget\n\nWith a body."),
                    commit(2, "Fix [links]"),
                ]
            ),
            "Changes since v0.1.0:\n\n- Fix \\[links\\] (0000002)\n- Add the \\*first\\* widget (0000001)"
        );
        assert_eq!(notes(Some(tag), Vec::new()), "No changes since v0.1.0.");
        let many = notes(None, (0..60).map(|index| commit(index, "Change")).collect());
        assert!(many.starts_with("Changes since the first commit:\n\n- Change (0000059)\n"));
        assert!(many.ends_with("- Change (0000010)\n- And 10 earlier commits."));
    }
}
