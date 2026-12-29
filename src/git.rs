use crate::channel::PrereleaseChannel;
use crate::command;
use crate::semantic::{SemanticCommit, SemanticHistory, SemanticHistoryData, SemanticTag};
use crate::{Error, Result};
use semver::Version;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct RepositoryState {
    pub head: String,
    pub tree: String,
    pub branch: String,
    pub remote_head: String,
    pub timestamp: i64,
    pub shallow: bool,
}

/// How a release updates its branch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BranchUpdates {
    /// Pushes the release commit, and the next development commit, to the branch.
    #[default]
    Push,
    /// Pushes only the release tag, and brings the release commit and the next development commit to the branch
    /// through a pull request.
    PullRequest,
    /// Pushes only the release tag. The branch never gets the release commit.
    None,
}

impl BranchUpdates {
    /// The value of the `Branch-Updates` trailer of a release commit that only its tag brings to the remote.
    /// A pushed release commit has no trailer.
    pub(crate) fn trailer(self) -> Option<&'static str> {
        match self {
            Self::Push => None,
            Self::PullRequest => Some("pull-request"),
            Self::None => Some("none"),
        }
    }
}

/// Whether the release tag has a commit with the changes of the release.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TagUpdates {
    /// The tag points to a release commit when the version, references or changelog change files.
    #[default]
    Commit,
    /// The tag points to the source commit, and the release changes no tracked file.
    None,
}

/// A tag that moves to each release: `major` is `vX`, and `minor` is `vX.Y`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FloatingTag {
    Major,
    Minor,
}

impl FloatingTag {
    pub fn name(self, version: &Version) -> String {
        match self {
            Self::Major => format!("v{}", version.major),
            Self::Minor => format!("v{}.{}", version.major, version.minor),
        }
    }
}

/// A remote tag: the object the reference holds, for leases, and the commit that object resolves to.
struct RemoteTag {
    object: String,
    commit: String,
}

/// The highest release version tagged at `commit` in the line of the floating tag `name`.
fn floating_version(
    tags: &BTreeMap<String, RemoteTag>,
    name: &str,
    commit: &str,
) -> Option<Version> {
    let line = format!("{name}.");
    tags.iter()
        .filter(|(tag, found)| found.commit == commit && format!("{tag}.").starts_with(&line))
        .filter_map(|(tag, _)| Version::parse(tag.strip_prefix('v')?).ok())
        .filter(|version| version.pre.is_empty() && version.build.is_empty())
        .max()
}

/// Whether the floating tag `name` may move to the release of `version`: not when a later release of
/// its line is tagged anywhere, and never away from a commit that carries no release of that line.
fn floating_movable(
    tags: &BTreeMap<String, RemoteTag>,
    name: &str,
    version: &Version,
) -> Result<bool> {
    let line = format!("{name}.");
    let later = tags
        .keys()
        .filter(|tag| format!("{tag}.").starts_with(&line))
        .filter_map(|tag| Version::parse(tag.strip_prefix('v')?).ok())
        .any(|found| found.pre.is_empty() && found.build.is_empty() && found > *version);
    if later {
        return Ok(false);
    }
    if let Some(current) = tags.get(name)
        && floating_version(tags, name, &current.commit).is_none()
    {
        return Err(Error::invalid(format!(
            "Floating tag {name} points at a commit without a {name} release tag; inspect it before moving it."
        )));
    }
    Ok(true)
}

pub trait ReleaseRepository: Send + Sync {
    fn root(&self) -> &Path;
    fn inspect(&self) -> Result<RepositoryState>;
    /// The commit that is checked out on the release branch.
    ///
    /// The default asks `inspect`, which also reads the remote.
    fn head(&self) -> Result<String> {
        Ok(self.inspect()?.head)
    }
    fn timestamp(&self, commit: &str) -> Result<i64>;
    fn contains(&self, ancestor: &str, descendant: &str) -> Result<bool>;
    fn assert_clean(&self) -> Result;
    fn stage_changes(&self) -> Result<String>;
    fn assert_prepared(&self, tree: &str) -> Result;
    fn commit(&self, tree: &str, message: &str) -> Result<String>;
    /// Commits the prepared `tree` on top of HEAD for a release that pushes only its tag, also when the branch
    /// already has a commit with the same tree. An unchanged tree makes no commit.
    ///
    /// The default is `commit`.
    fn commit_for_tag(&self, tree: &str, message: &str) -> Result<String> {
        self.commit(tree, message)
    }
    fn ensure_tag(&self, tag: &str, commit: &str) -> Result;
    /// Creates an annotated tag whose message is exactly `message`, or reuses any tag already at `commit`,
    /// lightweight or annotated, without changing its message.
    ///
    /// The default creates the same tag as `ensure_tag` and drops the message.
    fn ensure_tag_with_message(&self, tag: &str, commit: &str, message: &str) -> Result {
        let _ = message;
        self.ensure_tag(tag, commit)
    }
    /// The message of an annotated tag without its signature; `None` for a lightweight or missing tag.
    fn tag_message(&self, tag: &str) -> Result<Option<String>> {
        let _ = tag;
        Ok(None)
    }
    /// The commit that the release at `commit` was made from: `commit` itself, unless it is the
    /// release commit of `version`.
    ///
    /// The default returns `commit`.
    fn release_source(&self, commit: &str, version: &Version) -> Result<String> {
        let _ = version;
        Ok(commit.to_owned())
    }
    /// The commit that places `commit` in the history of the branch: the source commit of a release commit
    /// whose `Branch-Updates` trailer says that only its tag was pushed, and `commit` itself otherwise.
    ///
    /// The default returns `commit`.
    fn branch_commit(&self, commit: &str) -> Result<String> {
        Ok(commit.to_owned())
    }
    /// The tagged commit of the release of `version` that was made from `source` and belongs to the branch,
    /// if any. It fetches a tag that only the remote has.
    ///
    /// The default finds none.
    fn release_of(&self, version: &Version, source: &str) -> Result<Option<String>> {
        let _ = (version, source);
        Ok(None)
    }
    /// The highest stable release that was made from `source` and belongs to the branch, if any.
    ///
    /// The default finds none.
    fn latest_release_from(&self, source: &str) -> Result<Option<Version>> {
        let _ = source;
        Ok(None)
    }
    /// The release commit on the remote branch that was made from `source` and has its release tag, if any.
    /// It shows that a run from `source` is a rerun.
    ///
    /// The default finds none.
    fn released_from(&self, source: &str) -> Result<Option<String>> {
        let _ = source;
        Ok(None)
    }
    /// Moves a clean checkout forward to `commit`, which descends from HEAD.
    ///
    /// The default moves nothing and fails.
    fn fast_forward(&self, commit: &str) -> Result {
        let _ = commit;
        Err(Error::invalid(
            "this repository provider cannot move the checkout to a release commit",
        ))
    }
    /// The paths that differ from HEAD and the untracked paths, which a failed release restores.
    ///
    /// The default lists none, so that nothing is restored.
    fn edited_files(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// Puts the files of `paths` that HEAD has back as HEAD has them, and unstages the others, which stay.
    /// Returns the changes that remain in the checkout.
    ///
    /// The default restores nothing.
    fn restore_files(&self, paths: &[String]) -> Result<Vec<String>> {
        let _ = paths;
        Ok(Vec::new())
    }
    /// Fails when a release that belongs to the branch, up to its remote tip, is higher than `version`.
    /// `branch_commit` decides where a release that pushed only its tag belongs.
    ///
    /// `base` is the manifest version of a channel build. Such a build is compared with stable releases only,
    /// and its own base is left to the channel checks.
    fn check_newer_than_releases(&self, version: &Version, base: Option<&Version>) -> Result;
    fn local_tag(&self, tag: &str) -> Result<Option<String>>;
    fn remote_tag(&self, tag: &str) -> Result<Option<String>>;
    fn preserve_bundle(&self, path: &Path, tag: &str, commit: &str) -> Result;
    fn push_release(&self, commit: &str, tag: &str, expected_remote: &str) -> Result;
    fn push_development(&self, commit: &str, expected_remote: &str) -> Result;
    fn artifact_directory(&self) -> Result<PathBuf>;
    /// Checks, before anything is published, that the remote floating tags of `version` can move.
    /// The default supports no floating tags.
    fn check_floating_tags(&self, version: &Version, tags: &[FloatingTag]) -> Result {
        let _ = (version, tags);
        Err(unsupported_floating_tags())
    }
    /// Moves each floating tag of `version` forward to its release `commit`, and returns those now at `commit`.
    ///
    /// A tag at a later release of its line stays there. The default supports no floating tags.
    fn move_floating_tags(
        &self,
        version: &Version,
        commit: &str,
        tags: &[FloatingTag],
    ) -> Result<Vec<String>> {
        let _ = (version, commit, tags);
        Err(unsupported_floating_tags())
    }
    /// Checks that each of the remote floating tags points at `version` or at a later release of its line.
    fn verify_floating_tags(&self, version: &Version, names: &[String]) -> Result {
        let _ = (version, names);
        Err(unsupported_floating_tags())
    }
    /// Every remote tag starting with `prefix`, such as `v0.2.0-next.`, with its commit and that commit's parent.
    ///
    /// The default supports no prerelease channels.
    fn channel_builds(&self, prefix: &str) -> Result<Vec<crate::channel::ChannelBuild>> {
        let _ = prefix;
        Err(unsupported_channels())
    }
    /// Every build of `channel` on the remote, whatever version it is based on. Other tags may be among them.
    ///
    /// The default lists `channel_builds` of every version tag.
    fn builds(
        &self,
        channel: &crate::channel::PrereleaseChannel,
    ) -> Result<Vec<crate::channel::ChannelBuild>> {
        let _ = channel;
        self.channel_builds("v")
    }
    /// Gets the remote tag of an existing channel build into this checkout, where a rerun reads it.
    ///
    /// The default does nothing, for a provider whose `local_tag` already finds it.
    fn fetch_build(&self, tag: &str) -> Result {
        let _ = tag;
        Ok(())
    }
    /// The highest stable release on the remote, lower than `below` if given, that belongs to the branch up to
    /// its remote tip. `branch_commit` decides where a release that pushed only its tag belongs.
    ///
    /// The default supports no channel builds with `BranchUpdates::None`.
    fn highest_stable_release(&self, below: Option<&Version>) -> Result<Option<Version>> {
        let _ = below;
        Err(Error::invalid(
            "this repository provider cannot number channel builds from releases",
        ))
    }
    /// Moves the checked-out branch to an existing channel build `commit` of HEAD whose tree is `tree`,
    /// so a rerun reconciles the build commit instead of creating another.
    fn adopt(&self, commit: &str, tree: &str) -> Result {
        let _ = (commit, tree);
        Err(unsupported_channels())
    }
    /// Pushes only the release tag at `commit`, never a branch; an existing remote tag at another commit fails.
    /// The default supports neither prerelease channels nor releases that push only their tag.
    fn push_tag(&self, commit: &str, tag: &str) -> Result {
        let _ = (commit, tag);
        Err(Error::invalid(
            "this repository provider cannot push only a release tag",
        ))
    }
    /// The commit of the release `version` of this branch and the source commit that it was made from, if it
    /// exists. A tag that only this checkout has counts when the checkout is at that release or its source.
    /// It creates no tag in the checkout.
    ///
    /// The default does not support releases through pull requests, as for the methods below.
    fn released(&self, version: &Version) -> Result<Option<(String, String)>> {
        let _ = version;
        Err(unsupported_pull_requests())
    }
    /// The last release of the remote branch, when it was made with `branch-updates = "pull-request"` and its
    /// commit is not in the history.
    fn unmerged_release(&self) -> Result<Option<Version>> {
        Err(unsupported_pull_requests())
    }
    /// Whether the remote branch has `commit`. One that this checkout does not have after a fetch is not in it.
    ///
    /// The default finds none.
    fn branch_contains(&self, commit: &str) -> Result<bool> {
        let _ = commit;
        Ok(false)
    }
    /// The commit of the remote branch of a release pull request, which is fetched, if the branch exists.
    fn pull_request_branch(&self, branch: &str) -> Result<Option<String>> {
        let _ = branch;
        Err(unsupported_pull_requests())
    }
    /// Moves to `existing` if it has the prepared `tree`, the `message` and HEAD as its only parent.
    fn reuse_commit(&self, existing: &str, tree: &str, message: &str) -> Result<bool> {
        let _ = (existing, tree, message);
        Err(unsupported_pull_requests())
    }
    /// Pushes the branch of a release pull request, never by force. A branch at another commit is an error.
    fn push_pull_request_branch(&self, branch: &str, commit: &str) -> Result {
        let _ = (branch, commit);
        Err(unsupported_pull_requests())
    }
    /// Whether the file at `path` on the remote branch differs from the one of `commit`.
    fn changed_since(&self, commit: &str, path: &Path) -> Result<bool> {
        let _ = (commit, path);
        Err(unsupported_pull_requests())
    }
}

fn unsupported_floating_tags() -> Error {
    Error::invalid("this repository provider does not support floating tags")
}

fn unsupported_pull_requests() -> Error {
    Error::invalid("this repository provider does not support releases through pull requests")
}

fn unsupported_channels() -> Error {
    Error::invalid("this repository provider does not support prerelease channels")
}

/// The error for the tag of a channel build or a tag-only release that another run created first.
pub(crate) fn taken_tag(tag: &str) -> Error {
    Error::invalid(format!(
        "tag {tag} already exists for another build; another run created it meanwhile, so run releases one at a time with a concurrency group and try again"
    ))
}

/// The error for a release tag that already exists at a commit that is not this release.
pub(crate) fn taken_release_tag(tag: &str) -> Error {
    Error::invalid(format!(
        "{tag} is already released from another commit; release a higher version"
    ))
}

/// The error for a release tag that only this checkout has, at a commit that is not this release.
pub(crate) fn local_release_tag(tag: &str) -> Error {
    Error::invalid(format!(
        "tag {tag} is only in this checkout, at a commit that is not this release; check that this version is not published, then remove the tag with `git tag --delete {tag}`"
    ))
}

/// The version of a release tag such as `v1.2.0`, without build metadata.
fn release_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v')?)
        .ok()
        .filter(|version| version.build.is_empty())
}

#[derive(Clone, Debug)]
pub struct Git {
    root: PathBuf,
    branch: String,
    remote: String,
    channels: Vec<PrereleaseChannel>,
}

impl Git {
    fn validate_remote(remote: &str) -> Result {
        if remote.is_empty()
            || remote.starts_with('-')
            || !remote
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        {
            return Err(Error::invalid("invalid Git remote name"));
        }
        Ok(())
    }

    pub(crate) fn default_branch(root: &Path, remote: &str) -> Result<String> {
        Self::validate_remote(remote)?;
        let output = command::text(command::run(
            root,
            "git",
            &["ls-remote", "--symref", remote, "HEAD"],
        )?)?;
        let branches: Vec<_> = output
            .lines()
            .filter_map(|line| {
                line.strip_prefix("ref: refs/heads/")?
                    .strip_suffix("\tHEAD")
            })
            .collect();
        let [branch] = branches.as_slice() else {
            return Err(Error::invalid(
                "cannot infer default branch from remote HEAD; set default-branch in rcr.toml",
            ));
        };
        command::run(root, "git", &["check-ref-format", "--branch", branch])?;
        Ok((*branch).into())
    }

    pub fn new(
        root: impl Into<PathBuf>,
        branch: impl Into<String>,
        remote: impl Into<String>,
    ) -> Result<Self> {
        let root = dunce::canonicalize(root.into())?;
        let branch = branch.into();
        let remote = remote.into();
        Self::validate_remote(&remote)?;
        command::run(&root, "git", &["check-ref-format", "--branch", &branch])?;
        let actual = command::text(command::run(
            &root,
            "git",
            &["rev-parse", "--show-toplevel"],
        )?)?;
        if dunce::canonicalize(Path::new(&actual))? != root {
            return Err(Error::invalid("release directory must be the Git root"));
        }
        Ok(Self {
            root,
            branch,
            remote,
            channels: Vec::new(),
        })
    }

    /// Declares the channels of the project. Their builds are not releases of the branch, so no release is compared
    /// with them.
    pub fn with_channels(mut self, channels: Vec<PrereleaseChannel>) -> Self {
        self.channels = channels;
        self
    }

    fn is_channel_build(&self, version: &Version) -> bool {
        let tag = format!("v{version}");
        self.channels
            .iter()
            .any(|channel| channel.parse_tag(&tag).is_some())
    }

    /// Fails when a higher version was released after the release `commit` on the branch at `head`.
    /// Repeating the older release would take its place as the latest one.
    fn check_no_later_release(&self, version: &Version, commit: &str, head: &str) -> Result {
        let later = self.release_commits(false, |found| {
            found.build.is_empty() && found > version && !self.is_channel_build(found)
        })?;
        for (found, later) in later {
            let placed = self.branch_commit(&later)?;
            if self.is_ancestor(commit, &placed)? && self.is_ancestor(&placed, head)? {
                return Err(Error::invalid(format!(
                    "v{found} was released after v{version} on this branch, so {version} cannot be released again; finish it by hand"
                )));
            }
        }
        Ok(())
    }

    /// Creates a lightweight tag, or an annotated one with an exact message; any tag already at `commit` is reused.
    fn create_tag(&self, tag: &str, commit: &str, message: Option<&str>) -> Result {
        Self::object_id(commit)?;
        self.check_tag(tag)?;
        match self.local_tag(tag)? {
            Some(existing) if existing != commit => Err(Error::invalid(
                "release tag already points to a different commit",
            )),
            Some(_) => Ok(()),
            None => {
                let Some(message) = message else {
                    self.git(&["tag", "--", tag, commit])?;
                    return Ok(());
                };
                // A file keeps long messages off the command line, and verbatim cleanup keeps every byte.
                let mut file = tempfile::NamedTempFile::new()?;
                file.write_all(message.as_bytes())?;
                file.flush()?;
                self.git(&[
                    "tag",
                    "--annotate",
                    "--cleanup=verbatim",
                    "--file",
                    file.path()
                        .to_str()
                        .ok_or_else(|| Error::invalid("temporary path must be UTF-8"))?,
                    "--",
                    tag,
                    commit,
                ])?;
                Ok(())
            }
        }
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        command::text(command::run(&self.root, "git", args)?)
    }

    /// The output of a command that prints commit messages, which can have any encoding.
    fn messages(&self, args: &[&str]) -> Result<String> {
        let args = [&["-c", "i18n.logOutputEncoding=UTF-8"], args].concat();
        let output = command::run(&self.root, "git", &args)?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_owned())
    }

    fn object_id(value: &str) -> Result {
        if !matches!(value.len(), 40 | 64) || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::invalid("expected a complete Git object ID"));
        }
        Ok(())
    }

    fn remote_tags(&self) -> Result<BTreeMap<String, RemoteTag>> {
        let mut tags = BTreeMap::<String, RemoteTag>::new();
        for line in self.git(&["ls-remote", "--tags", &self.remote])?.lines() {
            let (object, reference) = line
                .split_once('\t')
                .ok_or_else(|| Error::invalid("malformed remote tag"))?;
            Self::object_id(object)?;
            let name = reference
                .strip_prefix("refs/tags/")
                .ok_or_else(|| Error::invalid("unexpected remote tag reference"))?;
            // Git lists an annotated tag first, then the commit it peels to.
            if let Some(name) = name.strip_suffix("^{}") {
                tags.get_mut(name)
                    .ok_or_else(|| Error::invalid("unexpected remote tag reference"))?
                    .commit = object.into();
            } else {
                tags.insert(
                    name.into(),
                    RemoteTag {
                        object: object.into(),
                        commit: object.into(),
                    },
                );
            }
        }
        Ok(tags)
    }

    /// The highest of `releases`, lowest first, that belongs to the branch up to its remote tip, and with `local`
    /// also up to HEAD.
    fn highest_on_branch(
        &self,
        releases: Vec<(Version, String)>,
        local: bool,
    ) -> Result<Option<Version>> {
        if releases.is_empty() {
            return Ok(None);
        }
        // The source may be an older commit, so everything released on the branch since counts too, which the
        // checkout may not have yet.
        let head = self.git(&["rev-parse", "HEAD"])?;
        let remote = self.remote_head()?;
        if !self.has_commit(&remote) {
            self.git(&["fetch", "--no-tags", &self.remote, &remote])?;
        }
        for (version, commit) in releases.into_iter().rev() {
            let placed = self.branch_commit(&commit)?;
            if self.is_ancestor(&placed, &remote)? || (local && self.is_ancestor(&placed, &head)?) {
                return Ok(Some(version));
            }
        }
        Ok(None)
    }

    /// The remote tags that `wanted` accepts, with their commits and the source commits of the release commits
    /// among them. It fetches missing commits and changes no local tag.
    fn tagged_builds(
        &self,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<Vec<crate::channel::ChannelBuild>> {
        let mut tags = self.remote_tags()?;
        tags.retain(|tag, _| wanted(tag));
        // A tag that is not on a commit still takes its number.
        let commits = self.fetch_commits(tags.values())?;
        let mut parents = BTreeMap::new();
        if !commits.is_empty() {
            let input: String = commits.iter().map(|commit| format!("{commit}\n")).collect();
            let args = [
                "-c",
                "i18n.logOutputEncoding=UTF-8",
                "rev-list",
                "--no-walk",
                "--stdin",
                "--format=%H%x00%P%x00%s",
            ];
            let output = command::run_with_input(&self.root, "git", &args, &input)?;
            // A subject can have any encoding.
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                // `rev-list` also prints a line that only names the commit.
                if let [commit, parent, subject] = line.split('\0').collect::<Vec<_>>()[..]
                    && !parent.is_empty()
                    && !parent.contains(' ')
                {
                    parents.insert(commit.to_owned(), (parent.to_owned(), subject.to_owned()));
                }
            }
        }
        Ok(tags
            .into_iter()
            .map(|(tag, remote)| crate::channel::ChannelBuild {
                // A tag on any other commit is on the source itself, whose parent is the source of another build.
                parent: parents
                    .get(&remote.commit)
                    .filter(|(_, subject)| {
                        subject.strip_prefix("Release ") == tag.strip_prefix('v')
                    })
                    .map(|(parent, _)| parent.clone()),
                tag,
                commit: remote.commit,
            })
            .collect())
    }

    /// The commits that `tags` point to, after fetching those that this checkout lacks. It leaves out a tag that
    /// is not on a commit.
    fn fetch_commits<'a>(
        &self,
        tags: impl Iterator<Item = &'a RemoteTag> + Clone,
    ) -> Result<BTreeSet<String>> {
        let present = |tags: &[&RemoteTag]| -> Result<Vec<Option<String>>> {
            self.commits(tags.iter().map(|tag| tag.commit.as_str()))
        };
        let tags: Vec<_> = tags.collect();
        let mut found = present(&tags)?;
        let missing: Vec<_> = tags
            .iter()
            .zip(&found)
            .filter(|(_, commit)| commit.is_none())
            .map(|(tag, _)| tag.object.as_str())
            .collect();
        if !missing.is_empty() {
            self.fetch_objects(&missing)?;
            found = present(&tags)?;
        }
        Ok(found.into_iter().flatten().collect())
    }

    /// The commit that each of `names` leads to, in the same order, or `None` when this checkout has none for it.
    fn commits<'a>(&self, names: impl Iterator<Item = &'a str>) -> Result<Vec<Option<String>>> {
        let input: String = names.map(|name| format!("{name}^{{commit}}\n")).collect();
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let args = ["cat-file", "--batch-check=%(objectname) %(objecttype)"];
        let output = command::run_with_input(&self.root, "git", &args, &input)?;
        let commits: Vec<_> = command::text(output)?
            .lines()
            .map(|line| line.strip_suffix(" commit").map(str::to_owned))
            .collect();
        if commits.len() != input.lines().count() {
            return Err(Error::invalid("unexpected output of git cat-file"));
        }
        Ok(commits)
    }

    /// Whether this checkout has the object of `commit`.
    fn has_commit(&self, commit: &str) -> bool {
        self.git(&["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .is_ok()
    }

    /// The commit of the remote branch, which this checkout then has.
    fn fetched_remote_head(&self) -> Result<String> {
        let head = self.remote_head()?;
        if !self.has_commit(&head) {
            self.fetch_objects(&[&head])?;
        }
        Ok(head)
    }

    /// Fetches remote tags into this checkout. A plain fetch leaves out the tag of a release that pushed only
    /// its tag, because no branch has its commit.
    fn fetch_tags<'a>(&self, tags: impl Iterator<Item = &'a str>) -> Result {
        let specs: Vec<_> = tags
            .map(|tag| format!("refs/tags/{tag}:refs/tags/{tag}"))
            .collect();
        // In batches, since a command line has a length limit on Windows.
        for batch in specs.chunks(50) {
            let mut args = vec!["fetch", "--no-tags", "--quiet", self.remote.as_str()];
            args.extend(batch.iter().map(String::as_str));
            self.git(&args)?;
        }
        Ok(())
    }

    /// Fetches objects without creating tags for them.
    fn fetch_objects(&self, objects: &[&str]) -> Result {
        // In batches, since a command line has a length limit on Windows.
        for batch in objects.chunks(50) {
            let mut args = vec!["fetch", "--no-tags", "--quiet", self.remote.as_str()];
            args.extend(batch);
            self.git(&args)?;
        }
        Ok(())
    }

    /// The releases that `select` accepts with their commits, lowest first, from the tags of the remote and, with
    /// `local`, those that only this checkout has. It fetches missing commits, creates no tag, and leaves out a
    /// tag that is not on a commit.
    fn release_commits(
        &self,
        local: bool,
        select: impl Fn(&Version) -> bool,
    ) -> Result<Vec<(Version, String)>> {
        let select = |tag: &str| release_version(tag).filter(&select);
        let mut releases = Vec::new();
        if local {
            let tags = self.git(&["tag", "--list", "v*"])?;
            let tags: Vec<_> = tags
                .lines()
                .filter_map(|tag| Some((select(tag)?, format!("refs/tags/{tag}"))))
                .collect();
            let commits = self.commits(tags.iter().map(|(_, tag)| tag.as_str()))?;
            releases.extend(
                tags.into_iter()
                    .zip(commits)
                    .filter_map(|((version, _), commit)| Some((version, commit?))),
            );
        }
        let remote: Vec<_> = self
            .remote_tags()?
            .into_iter()
            .filter_map(|(tag, remote)| Some((select(&tag)?, remote)))
            .filter(|(version, remote)| {
                !releases
                    .iter()
                    .any(|(known, commit)| known == version && *commit == remote.commit)
            })
            .collect();
        if releases.is_empty() && remote.is_empty() {
            return Ok(releases);
        }
        if self.git(&["rev-parse", "--is-shallow-repository"])? != "false" {
            return Err(Error::invalid(
                "release requires full Git history; with actions/checkout, set fetch-depth: 0",
            ));
        }
        let commits = self.fetch_commits(remote.iter().map(|(_, remote)| remote))?;
        releases.extend(
            remote
                .into_iter()
                .filter(|(_, remote)| commits.contains(&remote.commit))
                .map(|(version, remote)| (version, remote.commit)),
        );
        releases.sort();
        Ok(releases)
    }

    /// How the release at `commit` updates its branch and the source commit that it was made from, when only its
    /// tag was pushed. The commit says so itself, so this holds after the setting changes.
    fn tag_only_release(&self, commit: &str) -> Result<Option<(BranchUpdates, String)>> {
        Self::object_id(commit)?;
        let output = self.messages(&[
            "show",
            "-s",
            "--format=%s%x00%(trailers:key=Branch-Updates,valueonly)",
            commit,
        ])?;
        let Some((subject, trailer)) = output.split_once('\0') else {
            return Ok(None);
        };
        let updates = [BranchUpdates::PullRequest, BranchUpdates::None]
            .into_iter()
            .find(|updates| updates.trailer() == Some(trailer.trim()));
        let version = subject
            .strip_prefix("Release ")
            .and_then(|version| Version::parse(version).ok());
        let (Some(updates), Some(version)) = (updates, version) else {
            return Ok(None);
        };
        Ok(Some((updates, self.release_source(commit, &version)?)))
    }

    /// Whether the release of `version` at `commit` was made from `source` and belongs to the branch.
    fn made_from(&self, commit: &str, version: &Version, source: &str) -> Result<bool> {
        Ok(self.branch_commit(commit)? == source
            || (self.release_source(commit, version)? == source
                && self.remote_contains(commit, &self.remote_head()?)?))
    }

    /// `release_of` without a change to the tags of this checkout.
    pub(crate) fn find_release(&self, version: &Version, source: &str) -> Result<Option<String>> {
        Self::object_id(source)?;
        let tag = format!("v{version}");
        let commit = match self.local_tag(&tag)? {
            Some(commit) => commit,
            None => {
                let Some(commit) = self.remote_tag(&tag)? else {
                    return Ok(None);
                };
                if !self.has_commit(&commit) {
                    self.fetch_objects(&[&commit])?;
                }
                commit
            }
        };
        Ok(self.made_from(&commit, version, source)?.then_some(commit))
    }

    fn check_tag(&self, tag: &str) -> Result {
        command::run(
            &self.root,
            "git",
            &["check-ref-format", &format!("refs/tags/{tag}")],
        )?;
        Ok(())
    }

    fn remote_ref(&self, reference: &str) -> Result<Option<String>> {
        let output = self.git(&["ls-remote", "--refs", &self.remote, reference])?;
        if output.is_empty() {
            return Ok(None);
        }
        let mut lines = output.lines();
        let line = lines.next().unwrap();
        if lines.next().is_some() {
            return Err(Error::invalid("ambiguous remote reference"));
        }
        let (sha, found) = line
            .split_once('\t')
            .ok_or_else(|| Error::invalid("malformed remote reference"))?;
        Self::object_id(sha)?;
        if found != reference {
            return Err(Error::invalid("remote returned an unexpected reference"));
        }
        Ok(Some(sha.into()))
    }

    /// Fails when the checkout at `root` has changes after setup, naming the `.gitignore` lines for untracked output.
    ///
    /// Git folds an untracked directory into one entry, so each one becomes a single anchored ignore line.
    pub fn check_clean_checkout(root: &Path) -> Result<String> {
        let output = command::run(
            root,
            "git",
            &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
        )?;
        let status = String::from_utf8_lossy(&output.stdout);
        let mut fields = status.split('\0').filter(|field| !field.is_empty());
        let mut ignores = Vec::new();
        let mut tracked = Vec::new();
        while let Some(field) = fields.next() {
            let (Some(code), Some(path)) = (field.get(..2), field.get(3..)) else {
                return Err(Error::invalid("unexpected Git status entry"));
            };
            if code == "??" {
                ignores.push(ignore_line(path));
            } else if code.contains(['R', 'C']) {
                let source = fields.next().unwrap_or_default();
                tracked.push(format!("{code} {source} -> {path}"));
            } else {
                tracked.push(format!("{code} {path}"));
            }
        }
        if ignores.is_empty() && tracked.is_empty() {
            return Ok("Verified the checkout is clean after setup".into());
        }
        let mut message = String::from(
            "the checkout has changes after setup, and a release requires a clean checkout",
        );
        if !ignores.is_empty() {
            message.push_str(".\nAdd these lines to .gitignore, or remove the files in setup:");
            for line in &ignores {
                message.push_str(&format!("\n  {line}"));
            }
        }
        if !tracked.is_empty() {
            message.push_str(".\nThese tracked files changed; .gitignore cannot hide them, so restore them in setup or commit the change:");
            for line in &tracked {
                message.push_str(&format!("\n  {line}"));
            }
        }
        Err(Error::invalid(message))
    }

    /// Asks the remote to accept the current commit on the release branch without sending objects or changing refs.
    ///
    /// GitHub authorizes the push connection itself, so a read-only token fails here.
    pub fn check_push(&self) -> Result<String> {
        let mut output = self.dry_run_push("HEAD")?;
        if !output.status.success() && Self::rejection(&output).is_some() {
            // A rerun has nothing to push from HEAD, so pushing the branch's own head checks access.
            let head = self.git(&["rev-parse", "HEAD"])?;
            if self.released_from(&head)?.is_some() {
                output = self.dry_run_push(&self.remote_head()?)?;
            }
        }
        if output.status.success() {
            return Ok(format!("Verified push access to {}", self.branch));
        }
        if let Some(rejected) = Self::rejection(&output) {
            return Err(Error::invalid(format!(
                "the remote rejects the release commit on {}; the branch may have moved since dispatch, and no pushed release tag shows that this is a rerun: {rejected}",
                self.branch,
            )));
        }
        Err(Error::invalid(format!(
            "the release cannot push to {}; grant contents: write:\n{}",
            self.branch,
            String::from_utf8_lossy(&output.stderr).trim_end()
        )))
    }

    fn dry_run_push(&self, source: &str) -> Result<std::process::Output> {
        Ok(std::process::Command::new("git")
            .current_dir(&self.root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["push", "--dry-run", "--porcelain", &self.remote])
            .arg(format!("{source}:refs/heads/{}", self.branch))
            .output()?)
    }

    /// The porcelain line of a ref that the push rejects.
    fn rejection(output: &std::process::Output) -> Option<String> {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find(|line| line.starts_with('!'))
            .map(|line| line.trim_start_matches('!').trim().to_owned())
    }

    /// Asks the remote to accept the branch of a pull request without sending objects or changing refs.
    pub(crate) fn check_pull_request_push(&self, branch: &str) -> Result<String> {
        // Git cannot have both `release` and `release/v1.2.3`.
        for (index, _) in branch.match_indices('/') {
            let parent = &branch[..index];
            if self.remote_ref(&format!("refs/heads/{parent}"))?.is_some() {
                return Err(Error::invalid(format!(
                    "the branch {parent} leaves no room for the branch {branch} of the release pull request; rename or delete it"
                )));
            }
        }
        let source = self.pull_request_branch(branch)?;
        let spec = format!(
            "{}:refs/heads/{branch}",
            source.as_deref().unwrap_or("HEAD")
        );
        self.git(&["push", "--dry-run", "--porcelain", &self.remote, &spec])
            .map_err(|error| push_refused(branch, &error))?;
        Ok(format!("Verified push access to {branch}"))
    }

    /// Asks the remote to accept the new release `tag` of a channel build or a tag-only release at HEAD, without
    /// sending objects or changing refs.
    pub fn check_tag_push(&self, tag: &str) -> Result<String> {
        self.check_tag(tag)?;
        let output = std::process::Command::new("git")
            .current_dir(&self.root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["push", "--dry-run", "--porcelain", &self.remote])
            .arg(format!("HEAD:refs/tags/{tag}"))
            .output()?;
        if output.status.success() {
            return Ok(format!("Verified push access to tag {tag}"));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        if stdout.lines().any(|line| line.starts_with('!')) {
            return Err(taken_tag(tag));
        }
        Err(Error::invalid(format!(
            "the release cannot push tag {tag}; grant contents: write:\n{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        )))
    }

    /// Deletes a channel build's tag from the remote and from this checkout.
    pub fn delete_tag(&self, tag: &str) -> Result {
        self.check_tag(tag)?;
        if self.remote_tag(tag)?.is_some() {
            self.git(&["push", &self.remote, &format!(":refs/tags/{tag}")])?;
        }
        if self.local_tag(tag)?.is_some() {
            self.git(&["tag", "--delete", tag])?;
        }
        if self.remote_tag(tag)?.is_some() {
            return Err(Error::invalid(format!("tag {tag} could not be deleted")));
        }
        Ok(())
    }

    pub fn remote_head(&self) -> Result<String> {
        self.remote_ref(&format!("refs/heads/{}", self.branch))?
            .ok_or_else(|| Error::invalid("configured remote branch does not exist"))
    }

    pub fn timestamp(&self, commit: &str) -> Result<i64> {
        Self::object_id(commit)?;
        self.git(&["show", "-s", "--format=%ct", commit])?
            .parse()
            .map_err(|_| Error::invalid("invalid Git source timestamp"))
    }

    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        Self::object_id(ancestor)?;
        Self::object_id(descendant)?;
        let output = std::process::Command::new("git")
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .current_dir(&self.root)
            .output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Error::invalid("could not establish Git ancestry")),
        }
    }

    fn remote_contains(&self, commit: &str, remote_head: &str) -> Result<bool> {
        if commit == remote_head {
            return Ok(true);
        }
        Self::object_id(remote_head)?;
        self.git(&["fetch", "--no-tags", &self.remote, remote_head])?;
        self.is_ancestor(commit, remote_head)
    }

    fn changed_paths(&self) -> Result<Vec<String>> {
        let mut paths = BTreeSet::new();
        for args in [
            // Both paths of a rename.
            vec!["diff", "--name-only", "--no-renames", "-z", "HEAD", "--"],
            vec!["ls-files", "--others", "--exclude-standard", "-z"],
        ] {
            let output = command::run(&self.root, "git", &args)?;
            let source = String::from_utf8(output.stdout)
                .map_err(|_| Error::invalid("release paths must be UTF-8"))?;
            paths.extend(
                source
                    .split('\0')
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned),
            );
        }
        Ok(paths.into_iter().collect())
    }
}

fn push_refused(branch: &str, error: &Error) -> Error {
    Error::invalid(format!(
        "the release cannot push the branch {branch}; grant contents: write: {error}"
    ))
}

/// Whether a commit `subject` is of a release pull request, as merged, squashed or rebased by GitHub.
fn is_release_commit(subject: &str) -> bool {
    let version = |text: &str| Version::parse(text).is_ok();
    if let Some(branch) = subject.strip_prefix("Merge pull request #") {
        return branch
            .rsplit_once("/release/v")
            .is_some_and(|(_, number)| version(number));
    }
    let subject = match subject.rsplit_once(" (#") {
        Some((title, number))
            if number.strip_suffix(')').is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            }) =>
        {
            title
        }
        _ => subject,
    };
    subject.strip_prefix("Release ").is_some_and(version)
        || subject
            .strip_prefix("Prepare ")
            .and_then(|rest| rest.strip_suffix(" development"))
            .is_some_and(version)
}

/// An anchored `.gitignore` line that matches exactly one untracked path, escaping pattern characters.
fn ignore_line(path: &str) -> String {
    let mut line = String::from("/");
    for character in path.chars() {
        if matches!(character, '*' | '?' | '[' | '\\') {
            line.push('\\');
        }
        line.push(character);
    }
    if line.ends_with(' ') {
        line.insert(line.len() - 1, '\\');
    }
    line
}

#[derive(Clone, Debug)]
pub struct GitHistory {
    repository: Git,
    tag_only: bool,
}

impl GitHistory {
    pub fn new(repository: Git) -> Self {
        Self {
            repository,
            tag_only: false,
        }
    }

    /// For releases that push only their tag: every release made from the commit that is read is left out,
    /// also one whose tag is directly on that commit.
    pub fn tag_only(self) -> Self {
        Self {
            tag_only: true,
            ..self
        }
    }
}

impl SemanticHistory for GitHistory {
    fn read(&self, source_sha: &str) -> Result<SemanticHistoryData> {
        Git::object_id(source_sha)?;
        if self
            .repository
            .git(&["rev-parse", "--is-shallow-repository"])?
            != "false"
        {
            return Err(Error::invalid("semantic releases require full Git history"));
        }
        let stable = |tag: &str| {
            release_version(tag)
                .filter(|version| version.pre.is_empty() && tag == format!("v{version}"))
        };
        let repository = &self.repository;
        let local = repository.git(&["tag", "--list", "v*"])?;
        let local: BTreeSet<_> = local.lines().map(str::to_owned).collect();
        let remote = repository.remote_tags()?;
        let missing = |tag: &&str| stable(tag).is_some() && !local.contains(*tag);
        repository.fetch_tags(remote.keys().map(String::as_str).filter(missing))?;
        let mut tags: Vec<_> = local
            .iter()
            .chain(remote.keys())
            .filter_map(|tag| Some((stable(tag)?, tag)))
            .collect();
        tags.sort();
        tags.dedup();
        let references: Vec<_> = tags
            .iter()
            .map(|(_, tag)| format!("refs/tags/{tag}"))
            .collect();
        let commits = repository.commits(references.iter().map(String::as_str))?;
        let mut last_release: Option<SemanticTag> = None;
        for ((version, tag), commit) in tags.into_iter().zip(commits).rev() {
            let Some(commit) = commit else {
                continue;
            };
            // A release that pushed only its tag has its source commit in this history. One made from
            // `source_sha` itself is what a rerun repeats, so it is not an earlier release.
            let placed = repository.branch_commit(&commit)?;
            let repeated = if self.tag_only {
                repository.release_source(&commit, &version)? == source_sha
            } else {
                placed != commit && placed == source_sha
            };
            if !repeated && repository.is_ancestor(&placed, source_sha)? {
                last_release = Some(SemanticTag {
                    tag: tag.clone(),
                    version,
                    commit,
                });
                break;
            }
        }
        let range = last_release
            .as_ref()
            .map(|last| format!("{}..{source_sha}", last.commit))
            .unwrap_or_else(|| source_sha.into());
        let output = self
            .repository
            .git(&["log", "--reverse", "--format=%H%x00%B%x00", &range])?;
        let mut fields = output.split('\0');
        let mut commits = Vec::new();
        while let Some(sha) = fields.next().map(str::trim).filter(|v| !v.is_empty()) {
            Git::object_id(sha)?;
            let message = fields
                .next()
                .ok_or_else(|| Error::invalid("malformed Git history"))?;
            if is_release_commit(message.lines().next().unwrap_or_default()) {
                continue;
            }
            commits.push(SemanticCommit {
                sha: sha.into(),
                message: message.trim_end().into(),
            });
        }
        Ok(SemanticHistoryData {
            last_release,
            commits,
        })
    }
}

impl ReleaseRepository for Git {
    fn root(&self) -> &Path {
        &self.root
    }

    fn head(&self) -> Result<String> {
        if self.git(&["symbolic-ref", "--short", "HEAD"])? != self.branch {
            return Err(Error::invalid(
                "release requires the configured default branch",
            ));
        }
        let head = self.git(&["rev-parse", "HEAD"])?;
        Self::object_id(&head)?;
        Ok(head)
    }

    fn inspect(&self) -> Result<RepositoryState> {
        let head = ReleaseRepository::head(self)?;
        Ok(RepositoryState {
            tree: self.git(&["rev-parse", "HEAD^{tree}"])?,
            remote_head: self.remote_head()?,
            timestamp: self.timestamp(&head)?,
            shallow: self.git(&["rev-parse", "--is-shallow-repository"])? == "true",
            head,
            branch: self.branch.clone(),
        })
    }

    fn timestamp(&self, commit: &str) -> Result<i64> {
        Git::timestamp(self, commit)
    }

    fn release_source(&self, commit: &str, version: &Version) -> Result<String> {
        Self::object_id(commit)?;
        let output = self.messages(&[
            "show",
            "-s",
            "--format=%P%x00%s%x00%(trailers:key=Release-Source,valueonly)",
            commit,
        ])?;
        let fields: Vec<_> = output.split('\0').map(str::trim).collect();
        Ok(match fields[..] {
            [parent, subject, source]
                if source == parent && subject == format!("Release {version}") =>
            {
                source.to_owned()
            }
            _ => commit.to_owned(),
        })
    }

    fn branch_commit(&self, commit: &str) -> Result<String> {
        Ok(self
            .tag_only_release(commit)?
            .map_or_else(|| commit.to_owned(), |(_, source)| source))
    }

    fn release_of(&self, version: &Version, source: &str) -> Result<Option<String>> {
        let found = self.find_release(version, source)?;
        let tag = format!("v{version}");
        if found.is_some() && self.local_tag(&tag)?.is_none() {
            self.fetch_tags(std::iter::once(tag.as_str()))?;
        }
        Ok(found)
    }

    fn latest_release_from(&self, source: &str) -> Result<Option<Version>> {
        Self::object_id(source)?;
        let releases = self.release_commits(true, |version| version.pre.is_empty())?;
        // The tag of a release is on its source commit or on the only child that the release made.
        let commits: BTreeSet<_> = releases.iter().map(|(_, commit)| commit.as_str()).collect();
        let mut candidates = BTreeSet::new();
        // In batches, since a command line has a length limit on Windows.
        for batch in commits.into_iter().collect::<Vec<_>>().chunks(50) {
            let mut args = vec!["rev-list", "--no-walk", "--parents"];
            args.extend(batch);
            for line in self.git(&args)?.lines() {
                let ids: Vec<_> = line.split_whitespace().collect();
                if ids[0] == source || ids[1..] == [source] {
                    candidates.insert(ids[0].to_owned());
                }
            }
        }
        for (version, commit) in releases.into_iter().rev() {
            if candidates.contains(&commit)
                && self.release_source(&commit, &version)? == source
                && self.made_from(&commit, &version, source)?
            {
                return Ok(Some(version));
            }
        }
        Ok(None)
    }

    fn released_from(&self, source: &str) -> Result<Option<String>> {
        Self::object_id(source)?;
        let head = self.remote_head()?;
        if !self.remote_contains(source, &head)? {
            return Ok(None);
        }
        let children = self.git(&["rev-list", "--parents", &format!("{source}..{head}")])?;
        for line in children.lines() {
            let mut commits = line.split_whitespace();
            let Some(commit) = commits.next() else {
                continue;
            };
            if commits.collect::<Vec<_>>() != [source] {
                continue;
            }
            let subject = self.messages(&["show", "-s", "--format=%s", commit])?;
            let Some(version) = subject
                .strip_prefix("Release ")
                .and_then(|version| Version::parse(version).ok())
            else {
                continue;
            };
            if self.release_source(commit, &version)? == source
                && self.remote_tag(&format!("v{version}"))?.as_deref() == Some(commit)
            {
                self.check_no_later_release(&version, commit, &head)?;
                // The release goes on with the local tag, which this checkout may not have fetched.
                let tag = format!("v{version}");
                if self.local_tag(&tag)?.is_none() {
                    self.fetch_tags(std::iter::once(tag.as_str()))?;
                }
                return Ok(Some(commit.into()));
            }
        }
        Ok(None)
    }

    fn fast_forward(&self, commit: &str) -> Result {
        Self::object_id(commit)?;
        self.git(&["reset", "--quiet", "--keep", commit])?;
        Ok(())
    }

    fn edited_files(&self) -> Result<Vec<String>> {
        self.changed_paths()
    }

    fn restore_files(&self, paths: &[String]) -> Result<Vec<String>> {
        // In batches, since a command line has a length limit on Windows.
        for batch in paths.chunks(50) {
            let run = |before: &[&str]| {
                let mut args = vec!["--literal-pathspecs"];
                args.extend_from_slice(before);
                args.push("--");
                args.extend(batch.iter().map(String::as_str));
                self.git(&args)
            };
            run(&["reset", "--quiet", "HEAD"])?;
            let tracked = run(&["ls-tree", "-r", "-z", "--name-only", "HEAD"])?;
            let tracked: Vec<_> = tracked
                .split('\0')
                .filter(|path| !path.is_empty())
                .collect();
            if !tracked.is_empty() {
                let mut args = vec!["--literal-pathspecs", "checkout", "--quiet", "HEAD", "--"];
                args.extend(tracked);
                self.git(&args)?;
            }
        }
        let output = command::run(
            &self.root,
            "git",
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn check_newer_than_releases(&self, version: &Version, base: Option<&Version>) -> Result {
        let channel = base.is_some();
        let higher = self.release_commits(true, |found| {
            found > version
                && Some(found) != base
                && (!channel || found.pre.is_empty())
                && !self.is_channel_build(found)
        })?;
        // The source of a channel build is on the remote branch already.
        match self.highest_on_branch(higher, !channel)? {
            Some(found) => Err(Error::invalid(format!(
                "version {version} is not higher than v{found}, which is already released on this branch"
            ))),
            None => Ok(()),
        }
    }

    fn highest_stable_release(&self, below: Option<&Version>) -> Result<Option<Version>> {
        let releases = self.release_commits(false, |found| {
            found.pre.is_empty() && below.is_none_or(|below| found < below)
        })?;
        self.highest_on_branch(releases, false)
    }

    fn contains(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        match self.is_ancestor(ancestor, descendant) {
            Ok(result) => Ok(result),
            Err(_) => self.remote_contains(ancestor, descendant),
        }
    }

    fn assert_clean(&self) -> Result {
        if !self
            .git(&["status", "--porcelain=v1", "--untracked-files=all"])?
            .is_empty()
        {
            return Err(Error::invalid("release requires a clean checkout"));
        }
        Ok(())
    }

    fn stage_changes(&self) -> Result<String> {
        if !self.git(&["ls-files", "--unmerged"])?.is_empty() {
            return Err(Error::invalid("cannot stage an unresolved merge"));
        }
        let paths = self.changed_paths()?;
        if !paths.is_empty() {
            let mut args = vec!["--literal-pathspecs", "add", "--all", "--"];
            args.extend(paths.iter().map(String::as_str));
            self.git(&args)?;
        }
        self.git(&["write-tree"])
    }

    fn assert_prepared(&self, tree: &str) -> Result {
        Self::object_id(tree)?;
        if self.git(&["write-tree"])? != tree
            || !self.git(&["diff", "--name-only", "--"])?.is_empty()
            || !self
                .git(&["ls-files", "--others", "--exclude-standard"])?
                .is_empty()
        {
            return Err(Error::invalid(
                "validation changed tracked, untracked, or staged release files",
            ));
        }
        Ok(())
    }

    fn commit(&self, tree: &str, message: &str) -> Result<String> {
        self.assert_prepared(tree)?;
        if self.git(&["rev-parse", "HEAD^{tree}"])? != tree {
            let head = self.git(&["rev-parse", "HEAD"])?;
            let remote = self.remote_head()?;
            // The branch already has this commit when a rerun prepares it again, at its tip or below.
            let pushed = if !self.remote_contains(&head, &remote)? {
                None
            } else if self.git(&["rev-parse", &format!("{remote}^{{tree}}")])? == tree {
                Some(remote)
            } else {
                let range = format!("{head}..{remote}");
                self.git(&["log", "--format=%H %T %P", &range])?
                    .lines()
                    .find_map(|line| {
                        let (commit, rest) = line.split_once(' ')?;
                        (rest == format!("{tree} {head}")).then(|| commit.to_owned())
                    })
            };
            if let Some(pushed) = pushed {
                self.git(&["update-ref", "HEAD", &pushed, &head])?;
            }
        }
        self.commit_for_tag(tree, message)
    }

    fn commit_for_tag(&self, tree: &str, message: &str) -> Result<String> {
        self.assert_prepared(tree)?;
        if self.git(&["rev-parse", "HEAD^{tree}"])? != tree {
            self.git(&["commit", "-m", message])?;
        }
        if self.git(&["rev-parse", "HEAD^{tree}"])? != tree {
            return Err(Error::invalid(
                "release commit does not contain the prepared tree",
            ));
        }
        self.assert_clean()?;
        self.git(&["rev-parse", "HEAD"])
    }

    fn ensure_tag(&self, tag: &str, commit: &str) -> Result {
        self.create_tag(tag, commit, None)
    }

    fn ensure_tag_with_message(&self, tag: &str, commit: &str, message: &str) -> Result {
        self.create_tag(tag, commit, Some(message))
    }

    fn tag_message(&self, tag: &str) -> Result<Option<String>> {
        self.check_tag(tag)?;
        if self.local_tag(tag)?.is_none() {
            return Ok(None);
        }
        let reference = format!("refs/tags/{tag}");
        if self.git(&["cat-file", "-t", &reference])? != "tag" {
            return Ok(None);
        }
        let object = command::run(&self.root, "git", &["cat-file", "tag", &reference])?.stdout;
        let object = String::from_utf8(object)
            .map_err(|_| Error::invalid("release tag message must be UTF-8"))?;
        // Headers end at the first empty line; like Git, the last signature block starts the signature.
        let message = object.split_once("\n\n").map_or("", |(_, message)| message);
        let signature = [
            "-----BEGIN PGP SIGNATURE-----",
            "-----BEGIN PGP MESSAGE-----",
            "-----BEGIN SSH SIGNATURE-----",
            "-----BEGIN SIGNED MESSAGE-----",
        ]
        .iter()
        .filter_map(|marker| {
            message
                .match_indices(marker)
                .map(|(index, _)| index)
                .filter(|index| *index == 0 || message.as_bytes()[index - 1] == b'\n')
                .last()
        })
        .max();
        Ok(Some(
            signature
                .map_or(message, |index| &message[..index])
                .to_owned(),
        ))
    }

    fn local_tag(&self, tag: &str) -> Result<Option<String>> {
        self.check_tag(tag)?;
        if self.git(&["tag", "--list", "--", tag])?.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.git(&[
            "rev-parse",
            "--verify",
            &format!("refs/tags/{tag}^{{commit}}"),
        ])?))
    }

    fn remote_tag(&self, tag: &str) -> Result<Option<String>> {
        self.check_tag(tag)?;
        let reference = format!("refs/tags/{tag}");
        let output = self.git(&[
            "ls-remote",
            &self.remote,
            &reference,
            &format!("{reference}^{{}}"),
        ])?;
        let mut direct = None;
        let mut peeled = None;
        for line in output.lines() {
            let (sha, found) = line
                .split_once('\t')
                .ok_or_else(|| Error::invalid("malformed remote tag"))?;
            Self::object_id(sha)?;
            if found == reference {
                if direct.replace(sha.to_owned()).is_some() {
                    return Err(Error::invalid("duplicate remote tag"));
                }
            } else if found == format!("{reference}^{{}}") {
                if peeled.replace(sha.to_owned()).is_some() {
                    return Err(Error::invalid("duplicate peeled remote tag"));
                }
            } else {
                return Err(Error::invalid("unexpected remote tag reference"));
            }
        }
        Ok(peeled.or(direct))
    }

    fn preserve_bundle(&self, path: &Path, tag: &str, commit: &str) -> Result {
        self.check_tag(tag)?;
        Self::object_id(commit)?;
        let reference = format!("refs/tags/{tag}");
        if self.local_tag(tag)?.as_deref() != Some(commit) {
            return Err(Error::invalid(
                "bundle requires the matching local release tag",
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| Error::invalid("bundle needs a parent"))?;
        fs::create_dir_all(parent)?;
        if path.exists() {
            self.git(&[
                "bundle",
                "verify",
                path.to_str()
                    .ok_or_else(|| Error::invalid("bundle path must be UTF-8"))?,
            ])?;
            let output = self.git(&[
                "bundle",
                "list-heads",
                path.to_str()
                    .ok_or_else(|| Error::invalid("bundle path must be UTF-8"))?,
                &reference,
            ])?;
            // An annotated tag lists its tag object, which peels to the checked commit.
            let object = self.git(&["rev-parse", "--verify", &reference])?;
            if output
                .lines()
                .any(|line| line == format!("{object} {reference}"))
            {
                return Ok(());
            }
            return Err(Error::invalid(
                "retained recovery bundle conflicts with release",
            ));
        }
        let temporary = tempfile::NamedTempFile::new_in(parent)?;
        self.git(&[
            "bundle",
            "create",
            temporary
                .path()
                .to_str()
                .ok_or_else(|| Error::invalid("bundle path must be UTF-8"))?,
            &reference,
        ])?;
        temporary.persist_noclobber(path).map_err(|e| e.error)?;
        Ok(())
    }

    fn push_release(&self, commit: &str, tag: &str, expected_remote: &str) -> Result {
        Self::object_id(commit)?;
        Self::object_id(expected_remote)?;
        if self.local_tag(tag)?.as_deref() != Some(commit) {
            return Err(Error::invalid(
                "release push requires the matching local tag",
            ));
        }
        let existing_tag = self.remote_tag(tag)?;
        if existing_tag.as_deref().is_some_and(|sha| sha != commit) {
            return Err(Error::invalid("remote release tag conflicts with release"));
        }
        let remote = self.remote_head()?;
        let advance_branch = remote == expected_remote;
        if !advance_branch && !self.remote_contains(commit, &remote)? {
            return Err(Error::invalid("remote branch changed concurrently"));
        }
        let branch_spec = format!("{commit}:refs/heads/{}", self.branch);
        let tag_spec = format!("refs/tags/{tag}:refs/tags/{tag}");
        let mut args = vec!["push", "--atomic", &self.remote];
        if advance_branch {
            args.push(&branch_spec);
        }
        if existing_tag.is_none() {
            args.push(&tag_spec);
        }
        if args.len() > 3 {
            self.git(&args)?;
        }
        if self.remote_tag(tag)?.as_deref() != Some(commit)
            || !self.remote_contains(commit, &self.remote_head()?)?
        {
            return Err(Error::invalid("remote release refs could not be verified"));
        }
        Ok(())
    }

    fn push_development(&self, commit: &str, expected_remote: &str) -> Result {
        Self::object_id(commit)?;
        Self::object_id(expected_remote)?;
        let remote = self.remote_head()?;
        if remote == expected_remote {
            self.git(&[
                "push",
                &self.remote,
                &format!("{commit}:refs/heads/{}", self.branch),
            ])?;
        } else if !self.remote_contains(commit, &remote)? {
            return Err(Error::invalid(
                "remote branch changed before development push",
            ));
        }
        if !self.remote_contains(commit, &self.remote_head()?)? {
            return Err(Error::invalid("next development ref could not be verified"));
        }
        Ok(())
    }

    fn channel_builds(&self, prefix: &str) -> Result<Vec<crate::channel::ChannelBuild>> {
        self.tagged_builds(|tag| tag.starts_with(prefix))
    }

    fn builds(
        &self,
        channel: &crate::channel::PrereleaseChannel,
    ) -> Result<Vec<crate::channel::ChannelBuild>> {
        self.tagged_builds(|tag| channel.parse_tag(tag).is_some())
    }

    fn fetch_build(&self, tag: &str) -> Result {
        self.check_tag(tag)?;
        if self.git(&["tag", "--list", "--", tag])?.is_empty() {
            return self.fetch_tags(std::iter::once(tag));
        }
        let reference = format!("refs/tags/{tag}");
        let local = self.commits(std::iter::once(reference.as_str()))?.remove(0);
        if local.is_none() || local != self.remote_tag(tag)? {
            return Err(Error::invalid(format!(
                "tag {tag} in this checkout is not at the build that the remote has; remove it with `git tag --delete {tag}` and run again"
            )));
        }
        Ok(())
    }

    fn adopt(&self, commit: &str, tree: &str) -> Result {
        Self::object_id(commit)?;
        self.assert_prepared(tree)?;
        let head = self.git(&["rev-parse", "HEAD"])?;
        let parents = self.git(&["rev-list", "--no-walk", "--parents", commit])?;
        if parents.split_whitespace().skip(1).collect::<Vec<_>>() != [head.as_str()]
            || self.git(&["rev-parse", &format!("{commit}^{{tree}}")])? != tree
        {
            return Err(Error::invalid(
                "the existing channel build commit is not this source with the prepared changes",
            ));
        }
        self.git(&["update-ref", "HEAD", commit, &head])?;
        self.assert_clean()
    }

    fn push_tag(&self, commit: &str, tag: &str) -> Result {
        Self::object_id(commit)?;
        if self.local_tag(tag)?.as_deref() != Some(commit) {
            return Err(Error::invalid(
                "release push requires the matching local tag",
            ));
        }
        match self.remote_tag(tag)? {
            Some(remote) if remote == commit => return Ok(()),
            Some(_) => return Err(taken_tag(tag)),
            None => {}
        }
        let spec = format!("refs/tags/{tag}:refs/tags/{tag}");
        if let Err(error) = self.git(&["push", &self.remote, &spec]) {
            // A tag that another run pushed after the check above rejects this push.
            return Err(match self.remote_tag(tag)? {
                Some(remote) if remote != commit => taken_tag(tag),
                _ => error,
            });
        }
        if self.remote_tag(tag)?.as_deref() != Some(commit) {
            return Err(Error::invalid("remote release tag could not be verified"));
        }
        Ok(())
    }

    fn released(&self, version: &Version) -> Result<Option<(String, String)>> {
        let tag = format!("v{version}");
        let head = self.remote_head()?;
        let remote = self.remote_tag(&tag)?;
        let pushed = remote.is_some();
        let Some(commit) = remote.or(self.local_tag(&tag)?) else {
            return Ok(None);
        };
        if !self.has_commit(&commit) {
            self.fetch_objects(&[&commit])?;
        }
        let placed = self.branch_commit(&commit)?;
        let source = self.release_source(&commit, version)?;
        if !pushed {
            // A run stopped between its tag and its push. An unrelated checkout does not take its tag over.
            let checkout = self.git(&["rev-parse", "HEAD"])?;
            let repeated = placed != commit
                && (checkout == commit || checkout == source)
                && self.remote_contains(&source, &head)?;
            return Ok(repeated.then_some((commit, source)));
        }
        if !self.remote_contains(&placed, &head)? {
            return Err(Error::invalid(format!(
                "{tag} is already released, but not from the branch {}",
                self.branch
            )));
        }
        Ok(Some((commit, source)))
    }

    fn unmerged_release(&self) -> Result<Option<Version>> {
        let head = self.fetched_remote_head()?;
        // A tag that only this checkout has is no release yet.
        for (found, commit) in self.release_commits(false, |_| true)?.into_iter().rev() {
            if self.is_ancestor(&commit, &head)? {
                return Ok(None);
            }
            // A channel build says nothing about its branch, so it is no release of the branch.
            if let Some((updates, source)) = self.tag_only_release(&commit)?
                && self.is_ancestor(&source, &head)?
            {
                return Ok((updates == BranchUpdates::PullRequest).then_some(found));
            }
        }
        Ok(None)
    }

    fn branch_contains(&self, commit: &str) -> Result<bool> {
        let head = self.fetched_remote_head()?;
        Ok(Self::object_id(commit).is_ok()
            && self.has_commit(commit)
            && self.is_ancestor(commit, &head)?)
    }

    fn pull_request_branch(&self, branch: &str) -> Result<Option<String>> {
        let reference = format!("refs/heads/{branch}");
        self.git(&["check-ref-format", &reference])?;
        let commit = self.remote_ref(&reference)?;
        if let Some(commit) = &commit {
            self.git(&["fetch", "--no-tags", "--quiet", &self.remote, commit])?;
        }
        Ok(commit)
    }

    fn reuse_commit(&self, existing: &str, tree: &str, message: &str) -> Result<bool> {
        Self::object_id(existing)?;
        self.assert_prepared(tree)?;
        let head = self.git(&["rev-parse", "HEAD"])?;
        let found = self.git(&["show", "-s", "--format=%T %P%n%B", existing])?;
        if found.trim_end() != format!("{tree} {head}\n{message}") {
            return Ok(false);
        }
        self.adopt(existing, tree)?;
        Ok(true)
    }

    fn push_pull_request_branch(&self, branch: &str, commit: &str) -> Result {
        Self::object_id(commit)?;
        if branch == self.branch {
            return Err(Error::invalid(
                "a release pull request needs a branch of its own",
            ));
        }
        let reference = format!("refs/heads/{branch}");
        self.git(&["check-ref-format", &reference])?;
        if let Some(existing) = self.remote_ref(&reference)? {
            return if existing == commit {
                Ok(())
            } else {
                Err(Error::invalid(format!(
                    "the branch {branch} has commits that this release did not make; delete it, and run the release again to open its pull request"
                )))
            };
        }
        // Without force, a branch that appeared meanwhile only moves forward, and only from this release.
        let lease = format!("--force-with-lease={reference}:");
        let spec = format!("{commit}:{reference}");
        let pushed = self.git(&["push", &lease, &self.remote, &spec]);
        if self.remote_ref(&reference)?.as_deref() != Some(commit) {
            return Err(match pushed {
                Err(error) => push_refused(branch, &error),
                Ok(_) => Error::invalid(format!(
                    "the branch {branch} changed while it was pushed; run the release again"
                )),
            });
        }
        Ok(())
    }

    fn changed_since(&self, commit: &str, path: &Path) -> Result<bool> {
        Self::object_id(commit)?;
        let head = self.remote_head()?;
        self.git(&["fetch", "--no-tags", "--quiet", &self.remote, &head])?;
        let path = path
            .to_str()
            .ok_or_else(|| Error::invalid("release paths must be UTF-8"))?;
        Ok(!self
            .git(&[
                "--literal-pathspecs",
                "diff",
                "--name-only",
                commit,
                &head,
                "--",
                path,
            ])?
            .is_empty())
    }

    fn check_floating_tags(&self, version: &Version, floating: &[FloatingTag]) -> Result {
        let tags = self.remote_tags()?;
        for name in floating.iter().map(|kind| kind.name(version)) {
            floating_movable(&tags, &name, version)?;
        }
        Ok(())
    }

    fn move_floating_tags(
        &self,
        version: &Version,
        commit: &str,
        floating: &[FloatingTag],
    ) -> Result<Vec<String>> {
        Self::object_id(commit)?;
        let release = format!("v{version}");
        let tags = self.remote_tags()?;
        if tags.get(&release).map(|tag| tag.commit.as_str()) != Some(commit) {
            return Err(Error::invalid(format!(
                "floating tags need the pushed release tag {release} at the release commit"
            )));
        }
        let mut names = Vec::new();
        let mut leases = Vec::new();
        let mut specs = Vec::new();
        for name in floating.iter().map(|kind| kind.name(version)) {
            if !floating_movable(&tags, &name, version)? {
                continue;
            }
            let current = tags.get(&name);
            if current.map(|current| current.commit.as_str()) != Some(commit) {
                // An empty expected value requires that the tag still does not exist.
                let expected = current.map_or("", |current| current.object.as_str());
                leases.push(format!("--force-with-lease=refs/tags/{name}:{expected}"));
                specs.push(format!("{commit}:refs/tags/{name}"));
            }
            names.push(name);
        }
        if !specs.is_empty() {
            let mut args = vec!["push", "--atomic"];
            args.extend(leases.iter().map(String::as_str));
            args.push(&self.remote);
            args.extend(specs.iter().map(String::as_str));
            self.git(&args)?;
        }
        let pushed = self.remote_tags()?;
        for name in &names {
            if pushed.get(name).map(|tag| tag.commit.as_str()) != Some(commit) {
                return Err(Error::invalid(format!(
                    "remote floating tag {name} could not be verified"
                )));
            }
        }
        Ok(names)
    }

    fn verify_floating_tags(&self, version: &Version, names: &[String]) -> Result {
        let tags = self.remote_tags()?;
        for name in names {
            let pointed = tags
                .get(name)
                .and_then(|tag| floating_version(&tags, name, &tag.commit));
            if pointed.is_none_or(|pointed| pointed < *version) {
                return Err(Error::invalid(format!(
                    "remote floating tag {name} does not point at v{version} or a later release of its line"
                )));
            }
        }
        Ok(())
    }

    fn artifact_directory(&self) -> Result<PathBuf> {
        let path = PathBuf::from(self.git(&["rev-parse", "--git-path", "rcr"])?);
        Ok(if path.is_absolute() {
            path
        } else {
            self.root.join(path)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::GitProject;

    fn repository(project: &GitProject) -> Result<Git> {
        Git::new(project.root(), "master", "origin")
    }

    fn edit_commit(git: &Git, name: &str, body: &str, message: &str) -> Result<String> {
        fs::write(git.root().join(name), body)?;
        let tree = git.stage_changes()?;
        git.commit(&tree, message)
    }

    #[test]
    fn annotated_tags_keep_messages_exactly_without_signatures() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let head = git.remote_head()?;
        let message = "Release 1.2.3.\n\n# Heading\r\n\n- Unicode \u{2713}\n\n";
        git.ensure_tag_with_message("v1.2.3", &head, message)?;
        assert_eq!(git.tag_message("v1.2.3")?.as_deref(), Some(message));
        assert_eq!(git.local_tag("v1.2.3")?.as_deref(), Some(head.as_str()));
        git.ensure_tag_with_message("v1.2.3", &head, "A different message.")?;
        assert_eq!(git.tag_message("v1.2.3")?.as_deref(), Some(message));
        let other = edit_commit(&git, "README.md", "Changed\n", "Change")?;
        assert!(
            git.ensure_tag_with_message("v1.2.3", &other, message)
                .is_err()
        );
        git.ensure_tag("v1.2.4", &head)?;
        assert_eq!(git.tag_message("v1.2.4")?, None);
        assert_eq!(git.tag_message("v9.9.9")?, None);
        let signed = format!(
            "object {head}\ntype commit\ntag v1.2.5\ntagger Release Fixture <fixture@example.invalid> 0 +0000\n\nRelease 1.2.5.\n\n-----BEGIN PGP SIGNATURE-----\n\nnot verified\n-----END PGP SIGNATURE-----\n"
        );
        let mut mktag = std::process::Command::new("git")
            .current_dir(project.root())
            .arg("mktag")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        mktag.stdin.take().unwrap().write_all(signed.as_bytes())?;
        let output = mktag.wait_with_output()?;
        assert!(output.status.success());
        let object = String::from_utf8(output.stdout).unwrap();
        command::run(
            project.root(),
            "git",
            &["update-ref", "refs/tags/v1.2.5", object.trim()],
        )?;
        assert_eq!(
            git.tag_message("v1.2.5")?.as_deref(),
            Some("Release 1.2.5.\n\n")
        );
        Ok(())
    }

    #[test]
    fn clean_checkout_check_names_ignore_lines_and_tracked_changes() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n"), ("Cargo.lock", "lock\n")])?;
        let root = project.root();
        assert_eq!(
            Git::check_clean_checkout(root)?,
            "Verified the checkout is clean after setup"
        );
        fs::create_dir_all(root.join("vendor/tools/bin"))?;
        fs::write(root.join("vendor/tools/bin/tool"), "binary")?;
        fs::write(root.join("vendor/tools/README"), "readme")?;
        fs::write(root.join("setup log.txt"), "log")?;
        fs::create_dir_all(root.join("target/debug"))?;
        fs::write(root.join("target/debug/ignored"), "ignored")?;
        let error = Git::check_clean_checkout(root).unwrap_err().to_string();
        assert_eq!(
            error,
            "the checkout has changes after setup, and a release requires a clean checkout.\nAdd these lines to .gitignore, or remove the files in setup:\n  /setup log.txt\n  /vendor/"
        );
        fs::remove_dir_all(root.join("vendor"))?;
        fs::remove_file(root.join("setup log.txt"))?;
        fs::write(root.join("Cargo.lock"), "changed\n")?;
        command::run(root, "git", &["mv", "README.md", "README.txt"])?;
        let error = Git::check_clean_checkout(root).unwrap_err().to_string();
        assert!(
            error.ends_with(".\nThese tracked files changed; .gitignore cannot hide them, so restore them in setup or commit the change:\n   M Cargo.lock\n  R  README.md -> README.txt"),
            "{error}"
        );
        command::run(root, "git", &["reset", "--quiet", "--hard"])?;
        fs::rename(root.join("README.md"), root.join("NOTES.md"))?;
        command::run(root, "git", &["add", "--intent-to-add", "NOTES.md"])?;
        let error = Git::check_clean_checkout(root).unwrap_err().to_string();
        assert!(error.ends_with("\n   R README.md -> NOTES.md"), "{error}");
        assert_eq!(ignore_line("z*[x]?\\y "), "/z\\*\\[x]\\?\\\\y\\ ");
        assert_eq!(ignore_line("#x"), "/#x");
        Ok(())
    }

    #[test]
    fn commit_messages_can_have_any_encoding() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let source = git.remote_head()?;
        // This repository prints messages in Latin-1 unless a command asks for another encoding.
        git.git(&["config", "i18n.commitEncoding", "ISO-8859-1"])?;
        let latin = edit_commit(&git, "README.md", "Changed\n", "\u{e9}")?;
        // Git converts a message that it commits, so this commit is written as an object.
        let tree = git.git(&["rev-parse", "HEAD^{tree}"])?;
        let mut object = format!(
            "tree {tree}\nparent {source}\nauthor A <a@example.invalid> 0 +0000\ncommitter A <a@example.invalid> 0 +0000\n\n"
        )
        .into_bytes();
        object.extend([0xe9, b'\n']);
        let file = project.temporary_directory().join("commit");
        fs::write(&file, object)?;
        let raw = git.git(&["hash-object", "-t", "commit", "-w", file.to_str().unwrap()])?;
        for (commit, tag) in [(&latin, "v0.1.0-next.1"), (&raw, "v0.1.0-next.2")] {
            assert_eq!(&git.branch_commit(commit)?, commit);
            assert_eq!(&git.release_source(commit, &Version::new(0, 1, 0))?, commit);
            git.git(&["push", "origin", &format!("{commit}:refs/tags/{tag}")])?;
        }
        let builds = git.tagged_builds(|_| true)?;
        assert_eq!(builds.len(), 2);
        assert!(builds.iter().all(|build| build.parent.is_none()));
        Ok(())
    }

    #[test]
    fn push_check_sends_nothing_and_reports_an_unwritable_remote() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let before = git.remote_head()?;
        edit_commit(&git, "README.md", "Changed\n", "Change")?;
        assert_eq!(git.check_push()?, "Verified push access to master");
        assert_eq!(git.remote_head()?, before);
        let clone = project.temporary_directory().join("moved");
        command::run(
            project.root(),
            "git",
            &[
                "clone",
                "--quiet",
                project.remote().to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        )?;
        let moved = Git::new(&clone, "master", "origin")?;
        command::run(
            &clone,
            "git",
            &["config", "user.email", "moved@example.invalid"],
        )?;
        command::run(&clone, "git", &["config", "user.name", "Moved"])?;
        edit_commit(&moved, "MOVED.md", "Moved\n", "Move ahead")?;
        command::run(&clone, "git", &["push", "--quiet", "origin", "master"])?;
        let error = git.check_push().unwrap_err().to_string();
        assert!(
            error.contains("rejects the release commit on master; the branch may have moved"),
            "{error}"
        );
        let missing = project.temporary_directory().join("missing.git");
        command::run(
            project.root(),
            "git",
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                missing.to_str().unwrap(),
            ],
        )?;
        let error = git.check_push().unwrap_err().to_string();
        assert!(
            error.contains("cannot push to master; grant contents: write"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn pull_request_branches_are_checked_and_pushed_without_force() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let before = git.remote_head()?;
        let commit = edit_commit(&git, "README.md", "Changed\n", "Change")?;
        let branch = "release/v1.2.0";
        assert_eq!(
            git.check_pull_request_push(branch)?,
            "Verified push access to release/v1.2.0"
        );
        assert_eq!(git.pull_request_branch(branch)?, None);
        assert_eq!(
            git.check_tag_push("v1.2.0")?,
            "Verified push access to tag v1.2.0"
        );
        assert!(git.push_pull_request_branch("master", &commit).is_err());
        git.push_pull_request_branch(branch, &commit)?;
        git.push_pull_request_branch(branch, &commit)?;
        git.check_pull_request_push(branch)?;
        assert_eq!(git.pull_request_branch(branch)?, Some(commit));
        assert_eq!(git.remote_head()?, before);
        // Not even a fast-forward changes a branch that is there.
        let later = edit_commit(&git, "README.md", "Later\n", "Later")?;
        let error = git
            .push_pull_request_branch(branch, &later)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("has commits that this release did not make"),
            "{error}"
        );

        command::run(project.remote(), "git", &["branch", "-D", branch])?;
        command::run(project.remote(), "git", &["branch", "release", &before])?;
        let error = git.check_pull_request_push(branch).unwrap_err().to_string();
        assert!(
            error.contains("the branch release leaves no room for the branch release/v1.2.0"),
            "{error}"
        );
        command::run(project.remote(), "git", &["branch", "-D", "release"])?;
        let missing = project.temporary_directory().join("missing.git");
        command::run(
            project.root(),
            "git",
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                missing.to_str().unwrap(),
            ],
        )?;
        for error in [
            git.check_pull_request_push(branch).map(|_| ()),
            git.push_pull_request_branch(branch, &later),
        ] {
            let error = error.unwrap_err().to_string();
            assert!(
                error.contains("cannot push the branch release/v1.2.0; grant contents: write"),
                "{error}"
            );
        }
        Ok(())
    }

    #[test]
    fn release_commits_are_recognized_by_their_subjects() {
        for subject in [
            "Release 1.2.0",
            "Release 1.2.0 (#12)",
            "Release 1.2.0-rc.1",
            "Prepare 1.2.1 development",
            "Merge pull request #12 from owner/release/v1.2.0",
        ] {
            assert!(is_release_commit(subject), "{subject}");
        }
        for subject in [
            "Release 1.2",
            "Release notes (#12)",
            "feat: release 1.2.0",
            "Prepare development",
            "Merge pull request #12 from owner/release/notes",
            "Merge branch 'release/v1.2.0'",
        ] {
            assert!(!is_release_commit(subject), "{subject}");
        }
    }

    #[test]
    fn floating_tags_move_forward_and_never_backwards() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let both = [FloatingTag::Major, FloatingTag::Minor];
        let release = |version: &str| -> Result<String> {
            edit_commit(&git, "README.md", version, version)?;
            let head = git.inspect()?.head;
            git.ensure_tag(&format!("v{version}"), &head)?;
            let remote = git.remote_head()?;
            git.push_release(&head, &format!("v{version}"), &remote)?;
            Ok(head)
        };
        let remote = |tag: &str| git.remote_tag(tag);
        let version = |text: &str| Version::parse(text).unwrap();

        let first = release("1.0.0")?;
        for _ in 0..2 {
            assert_eq!(
                git.move_floating_tags(&version("1.0.0"), &first, &both)?,
                ["v1", "v1.0"]
            );
        }
        let second = release("1.1.0")?;
        assert_eq!(
            git.move_floating_tags(&version("1.1.0"), &second, &both)?,
            ["v1", "v1.1"]
        );
        assert_eq!(remote("v1")?, Some(second.clone()));
        assert_eq!(remote("v1.0")?, Some(first.clone()));
        git.verify_floating_tags(&version("1.0.0"), &["v1".into(), "v1.0".into()])?;

        // A patch of the older line moves only its own minor tag.
        let patch = release("1.0.1")?;
        assert_eq!(
            git.move_floating_tags(&version("1.0.1"), &patch, &both)?,
            ["v1.0"]
        );
        assert_eq!(remote("v1")?, Some(second.clone()));
        assert_eq!(remote("v1.0")?, Some(patch.clone()));
        // Recovering an older release leaves the later one alone.
        assert!(
            git.move_floating_tags(&version("1.0.0"), &first, &both)?
                .is_empty()
        );
        assert_eq!(remote("v1.0")?, Some(patch.clone()));
        assert!(
            git.verify_floating_tags(&version("1.1.0"), &["v1.0".into()])
                .is_err()
        );
        // A later release keeps its line even when the floating tag is missing or stale.
        command::run(project.root(), "git", &["push", "origin", ":refs/tags/v1"])?;
        assert_eq!(
            git.move_floating_tags(&version("1.0.1"), &patch, &both)?,
            ["v1.0"]
        );
        assert_eq!(remote("v1")?, None);
        let stale = format!("{first}:refs/tags/v1");
        command::run(project.root(), "git", &["push", "origin", &stale])?;
        assert_eq!(
            git.move_floating_tags(&version("1.0.1"), &patch, &both)?,
            ["v1.0"]
        );
        assert_eq!(remote("v1")?, Some(first.clone()));

        let error = git
            .move_floating_tags(&version("2.0.0"), &patch, &both)
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "floating tags need the pushed release tag v2.0.0 at the release commit"
        );

        // An annotated floating tag moves too, leased on its tag object.
        command::run(
            project.root(),
            "git",
            &[
                "tag",
                "--force",
                "--annotate",
                "--message",
                "v2",
                "v2",
                &patch,
            ],
        )?;
        command::run(project.root(), "git", &["push", "origin", "refs/tags/v2"])?;
        let major = release("2.0.0")?;
        let error = git
            .move_floating_tags(&version("2.0.0"), &major, &both)
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "Floating tag v2 points at a commit without a v2 release tag; inspect it before moving it."
        );
        assert_eq!(remote("v2.0")?, None);
        command::run(
            project.root(),
            "git",
            &["push", "origin", &format!("{patch}:refs/tags/v2.0.0-old")],
        )?;
        command::run(project.root(), "git", &["push", "origin", ":refs/tags/v2"])?;
        command::run(
            project.root(),
            "git",
            &[
                "tag",
                "--force",
                "--annotate",
                "--message",
                "v2",
                "v2",
                &major,
            ],
        )?;
        command::run(project.root(), "git", &["push", "origin", "refs/tags/v2"])?;
        let next = release("2.0.1")?;
        assert_eq!(
            git.move_floating_tags(&version("2.0.1"), &next, &[FloatingTag::Major])?,
            ["v2"]
        );
        assert_eq!(remote("v2")?, Some(next));
        Ok(())
    }

    #[test]
    fn default_branch_uses_remote_head_instead_of_the_checked_out_branch() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        command::run(project.root(), "git", &["branch", "-m", "main"])?;
        command::run(project.root(), "git", &["push", "origin", "main"])?;
        command::run(
            project.root(),
            "git",
            &[
                "--git-dir",
                project.remote().to_str().unwrap(),
                "symbolic-ref",
                "HEAD",
                "refs/heads/main",
            ],
        )?;
        command::run(project.root(), "git", &["switch", "-c", "topic"])?;
        assert_eq!(Git::default_branch(project.root(), "origin")?, "main");
        assert!(
            Git::new(project.root(), "main", "origin")?
                .inspect()
                .is_err()
        );
        assert!(Git::default_branch(project.root(), "--upload-pack=bad").is_err());
        command::run(
            project.root(),
            "git",
            &[
                "--git-dir",
                project.remote().to_str().unwrap(),
                "symbolic-ref",
                "HEAD",
                "refs/heads/missing",
            ],
        )?;
        let error = Git::default_branch(project.root(), "origin").unwrap_err();
        assert!(error.to_string().contains("set default-branch in rcr.toml"));
        Ok(())
    }

    #[test]
    fn trusted_staging_is_literal_and_validation_cannot_change_the_tree() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        git.assert_clean()?;
        fs::write(git.root().join("literal[1].md"), "Unicode crab\n")?;
        fs::write(git.root().join("literal1.md"), "Other\n")?;
        let tree = git.stage_changes()?;
        git.assert_prepared(&tree)?;
        fs::write(git.root().join("README.md"), "Unexpected\n")?;
        assert!(git.assert_prepared(&tree).is_err());
        assert!(git.assert_clean().is_err());
        assert!(git.commit(&tree, "Must Fail").is_err());
        assert_eq!(
            fs::read_to_string(git.root().join("README.md"))?,
            "Unexpected\n"
        );
        Ok(())
    }

    #[test]
    fn release_refs_bundle_and_next_push_reconcile_without_rewinding() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let source = git.inspect()?;
        let release = edit_commit(&git, "README.md", "Released\n", "Release 0.1.0")?;
        git.ensure_tag("v0.1.0", &release)?;
        git.ensure_tag("v0.1.0", &release)?;
        assert!(git.ensure_tag("v0.1.0", &source.head).is_err());
        let bundle = git.artifact_directory()?.join("release.bundle");
        git.preserve_bundle(&bundle, "v0.1.0", &release)?;
        let original_bundle = fs::read(&bundle)?;
        git.preserve_bundle(&bundle, "v0.1.0", &release)?;
        assert_eq!(fs::read(bundle)?, original_bundle);
        git.push_release(&release, "v0.1.0", &source.remote_head)?;
        git.push_release(&release, "v0.1.0", &source.remote_head)?;
        assert_eq!(git.remote_tag("v0.1.0")?.as_deref(), Some(release.as_str()));
        let next = edit_commit(&git, "README.md", "Development\n", "Prepare 0.1.1")?;
        git.push_development(&next, &release)?;
        git.push_development(&next, &release)?;
        git.push_release(&release, "v0.1.0", &source.remote_head)?;
        assert_eq!(git.remote_head()?, next);
        assert_eq!(git.commit(&git.inspect()?.tree, "No Duplicate")?, next);
        Ok(())
    }

    #[test]
    fn matching_remote_preparation_is_reused_by_fast_forward_without_rewriting_source() -> Result {
        let project = GitProject::new(&[("README.md", "Release\n")])?;
        let git = repository(&project)?;
        let release = git.inspect()?.head;
        fs::write(git.root().join("README.md"), "Development\n")?;
        let tree = git.stage_changes()?;
        let remote = git.git(&[
            "commit-tree",
            &tree,
            "-p",
            &release,
            "-m",
            "Other Runner Prepared Development",
        ])?;
        git.git(&["push", "origin", &format!("{remote}:refs/heads/master")])?;
        assert_eq!(git.commit(&tree, "Do Not Duplicate")?, remote);
        assert_eq!(git.inspect()?.head, remote);
        assert_eq!(
            fs::read_to_string(git.root().join("README.md"))?,
            "Development\n"
        );
        git.assert_clean()?;
        Ok(())
    }

    #[test]
    fn remote_descendants_are_preserved_and_conflicting_refs_or_inputs_fail_closed() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let initial = git.inspect()?;
        let release = edit_commit(&git, "README.md", "Release\n", "Release")?;
        git.ensure_tag("v0.1.0", &release)?;
        let other = edit_commit(&git, "README.md", "Other\n", "Other")?;
        command::run(
            project.root(),
            "git",
            &["push", "origin", &format!("{other}:refs/heads/master")],
        )?;
        assert!(
            git.push_release(&release, "v0.1.0", &"f".repeat(40))
                .is_ok()
        );
        command::run(project.root(), "git", &["tag", "v2.0.0", &initial.head])?;
        command::run(
            project.root(),
            "git",
            &["push", "origin", "refs/tags/v2.0.0"],
        )?;
        assert!(git.push_release(&release, "v2.0.0", &initial.head).is_err());
        assert!(Git::new(project.root(), "master", "--upload-pack=bad").is_err());
        assert!(git.ensure_tag("bad tag", &release).is_err());
        assert!(git.is_ancestor("HEAD", &other).is_err());
        assert!(Git::new(project.root().join(".git"), "master", "origin").is_err());
        command::run(project.root(), "git", &["switch", "-c", "feature"])?;
        assert!(git.inspect().is_err());
        Ok(())
    }

    #[test]
    fn concurrent_remote_history_is_not_overwritten_or_partially_tagged() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let source = git.inspect()?;
        let release = edit_commit(&git, "README.md", "Released\n", "Release")?;
        git.ensure_tag("v0.1.0", &release)?;
        let other = git.git(&[
            "commit-tree",
            &source.tree,
            "-p",
            &source.head,
            "-m",
            "Concurrent Change",
        ])?;
        git.git(&["push", "origin", &format!("{other}:refs/heads/master")])?;
        assert!(git.push_release(&release, "v0.1.0", &source.head).is_err());
        assert!(git.push_development(&release, &source.head).is_err());
        assert_eq!(git.remote_head()?, other);
        assert_eq!(git.remote_tag("v0.1.0")?, None);
        assert_eq!(git.inspect()?.head, release);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn failed_atomic_push_preserves_local_release_and_leaves_remote_refs_unchanged() -> Result {
        use std::os::unix::fs::PermissionsExt;
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let source = git.inspect()?;
        let release = edit_commit(&git, "README.md", "Release\n", "Release")?;
        git.ensure_tag("v0.1.0", &release)?;
        let hooks = project.temporary_directory().join("reject-hooks");
        fs::create_dir(&hooks)?;
        fs::write(hooks.join("pre-receive"), "#!/bin/sh\nexit 1\n")?;
        fs::set_permissions(hooks.join("pre-receive"), fs::Permissions::from_mode(0o755))?;
        command::run(
            project.remote(),
            "git",
            &[
                "--git-dir",
                project.remote().to_str().unwrap(),
                "config",
                "core.hooksPath",
                hooks.to_str().unwrap(),
            ],
        )?;
        assert!(git.push_release(&release, "v0.1.0", &source.head).is_err());
        assert_eq!(git.remote_head()?, source.head);
        assert_eq!(git.remote_tag("v0.1.0")?, None);
        assert_eq!(git.local_tag("v0.1.0")?.as_deref(), Some(release.as_str()));
        assert_eq!(git.inspect()?.head, release);
        Ok(())
    }

    #[test]
    fn history_uses_highest_reachable_numeric_tag_and_preserves_commit_bodies() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let git = repository(&project)?;
        let first = git.inspect()?.head;
        git.ensure_tag("v0.9.0", &first)?;
        let second = edit_commit(&git, "README.md", "Second\n", "feat: second\n\nDetails.")?;
        git.ensure_tag("v0.10.0", &second)?;
        git.ensure_tag("v99.0.0-beta.1", &second)?;
        let source = edit_commit(
            &git,
            "README.md",
            "Third\n",
            "fix: third\n\nBody with Unicode: crab.",
        )?;
        let history = GitHistory::new(git).read(&source)?;
        assert_eq!(
            history.last_release.unwrap().version,
            Version::new(0, 10, 0)
        );
        assert_eq!(history.commits.len(), 1);
        assert_eq!(history.commits[0].sha, source);
        assert!(history.commits[0].message.contains("\n\nBody"));
        Ok(())
    }

    #[test]
    fn shallow_semantic_history_fails_before_analysis() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let clone = project.temporary_directory().join("shallow");
        let url = reqwest::Url::from_file_path(project.remote())
            .unwrap()
            .to_string();
        command::run(
            project.temporary_directory(),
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
        let git = Git::new(&clone, "master", "origin")?;
        let source = git.inspect()?.head;
        assert!(GitHistory::new(git).read(&source).is_err());
        Ok(())
    }

    #[test]
    fn a_build_has_a_parent_only_on_a_release_commit() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let root = project.root();
        let git = Git::new(root, "master", "origin")?;
        let first = git.remote_head()?;
        for message in ["Second", "Third"] {
            command::run(root, "git", &["commit", "--allow-empty", "-m", message])?;
        }
        let build = [
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            &first,
            "-m",
            "Release 0.2.0-next.1",
        ];
        let build = command::text(command::run(root, "git", &build)?)?;
        let second = git.git(&["rev-parse", "HEAD~1"])?;
        for (commit, reference) in [
            ("HEAD", "refs/heads/master"),
            (&build, "refs/tags/v0.2.0-next.1"),
            (&second, "refs/tags/v0.2.0-next.2"),
        ] {
            command::run(
                root,
                "git",
                &["push", "origin", &format!("{commit}:{reference}")],
            )?;
        }
        let builds: Vec<_> = git
            .channel_builds("v0.2.0-next.")?
            .into_iter()
            .map(|build| (build.commit, build.parent))
            .collect();
        assert_eq!(builds, [(build, Some(first)), (second, None)]);
        Ok(())
    }

    #[test]
    fn channel_versions_from_releases_need_full_history_only_when_there_are_releases() -> Result {
        let project = GitProject::new(&[("README.md", "Initial\n")])?;
        let url = reqwest::Url::from_file_path(project.remote())
            .unwrap()
            .to_string();
        let clone = project.temporary_directory().join("shallow");
        let path = clone.to_str().unwrap();
        command::run(
            project.temporary_directory(),
            "git",
            &["clone", "--depth", "1", "--branch", "master", &url, path],
        )?;
        let git = Git::new(&clone, "master", "origin")?;
        assert_eq!(git.highest_stable_release(None)?, None);
        command::run(
            project.root(),
            "git",
            &["push", "origin", "HEAD:refs/tags/v0.1.0"],
        )?;
        let error = git.highest_stable_release(None).unwrap_err().to_string();
        assert!(error.contains("fetch-depth: 0"), "{error}");
        let git = Git::new(project.root(), "master", "origin")?;
        let release = Version::new(0, 1, 0);
        assert_eq!(git.highest_stable_release(None)?, Some(release.clone()));
        assert_eq!(git.highest_stable_release(Some(&release))?, None);
        Ok(())
    }
}
