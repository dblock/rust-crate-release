//! Pull requests that bring a published release to its base branch.

use crate::git::ReleaseRepository;
use crate::{Error, Result};
use semver::Version;
use std::sync::Arc;

/// The branch of the pull request that brings the release `version` to its base branch.
pub fn release_branch(version: &Version) -> String {
    format!("release/v{version}")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PullRequestState {
    Open,
    Merged,
    Closed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub state: PullRequestState,
}

/// What a release asks its base branch to merge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Proposal {
    pub branch: String,
    pub base: String,
    pub commit: String,
    pub title: String,
    pub body: String,
}

/// The pull requests of one repository.
pub trait PullRequests: Send + Sync {
    /// The pull requests from `branch` of this same repository, in any state, newest first.
    /// With `base`, only those into that branch.
    fn find(&self, branch: &str, base: Option<&str>) -> Result<Vec<PullRequest>>;
    /// The commits that merged the pull requests from `branch` of this same repository into any base: the merge
    /// commit, the commit of a squash, or the last one of a rebase.
    ///
    /// The default names none, so only a pull request into the branch of the next release counts as merged there.
    fn merge_commits(&self, branch: &str) -> Result<Vec<String>> {
        let _ = branch;
        Ok(Vec::new())
    }
    /// Opens the pull request, whose branch is already pushed.
    fn create(&self, proposal: &Proposal) -> Result<PullRequest>;
}

/// Brings releases to the branch `base` through pull requests, instead of pushing to it.
#[derive(Clone)]
pub struct ReleasePullRequests {
    pub provider: Arc<dyn PullRequests>,
    pub base: String,
}

impl ReleasePullRequests {
    /// The newest pull request of the release `version`.
    pub(crate) fn of(&self, version: &Version) -> Result<Option<PullRequest>> {
        Ok(self
            .provider
            .find(&release_branch(version), None)?
            .into_iter()
            .next())
    }

    /// Requires the pull request of the last release of the branch to be merged before a new release.
    ///
    /// Until then the branch does not have the changelog and version of that release, so its entries
    /// would be released again.
    pub(crate) fn check_merged(&self, repository: &dyn ReleaseRepository) -> Result {
        let Some(last) = repository.unmerged_release()? else {
            return Ok(());
        };
        let branch = release_branch(&last);
        let found = self.provider.find(&branch, Some(&self.base))?;
        if found
            .iter()
            .any(|found| found.state == PullRequestState::Merged)
        {
            return Ok(());
        }
        // The branch can have another name since then, or be cut from the one that the pull request went to.
        for merge in self.provider.merge_commits(&branch)? {
            if repository.branch_contains(&merge)? {
                return Ok(());
            }
        }
        let open = found
            .iter()
            .find(|found| found.state == PullRequestState::Open);
        // Releasing again leaves one into another branch alone, so that would not help.
        if found.is_empty()
            && let Some(elsewhere) = self.of(&last)?
        {
            let base = &self.base;
            return Err(Error::invalid(format!(
                "the pull request of the last release {last} does not go to {base}: {}; {}merge the tag v{last} into {base}, before the next release",
                elsewhere.url,
                if elsewhere.state == PullRequestState::Open {
                    format!("change its base to {base} and merge it, or ")
                } else {
                    String::new()
                }
            )));
        }
        Err(Error::invalid(match (open, found.first()) {
            (Some(open), _) => format!(
                "the pull request of the last release {last} is still open: {}; merge it before the next release",
                open.url
            ),
            (None, Some(closed)) => format!(
                "the pull request of the last release {last} was closed without merging: {}; reopen and merge it, or merge the tag v{last} into {}, before the next release",
                closed.url, self.base
            ),
            (None, None) => format!(
                "the last release {last} has no pull request from {branch} into {}; release {last} again to open it, and merge it before the next release",
                self.base
            ),
        }))
    }

    /// Stops a channel build while the pull request of the last release is open, since the branch
    /// still has the version of that release.
    pub(crate) fn check_channel(&self, repository: &dyn ReleaseRepository) -> Result {
        let Some(last) = repository.unmerged_release()? else {
            return Ok(());
        };
        let found = self
            .provider
            .find(&release_branch(&last), Some(&self.base))?;
        match found
            .iter()
            .find(|found| found.state == PullRequestState::Open)
        {
            Some(open) => Err(Error::invalid(format!(
                "the pull request of the last release {last} is still open: {}; merge it before the next prerelease channel build",
                open.url
            ))),
            None => Ok(()),
        }
    }
}

/// Opens the pull request of a release, or returns the one that exists in any state.
///
/// One that a maintainer pointed at another branch counts too. Pushes the branch only if it is missing,
/// and never by force.
pub fn open(
    repository: &dyn ReleaseRepository,
    provider: &dyn PullRequests,
    proposal: &Proposal,
) -> Result<PullRequest> {
    if let Some(existing) = provider.find(&proposal.branch, None)?.into_iter().next() {
        return Ok(existing);
    }
    repository.push_pull_request_branch(&proposal.branch, &proposal.commit)?;
    provider.create(proposal)
}

/// The failure to open the pull request of a release that is already published.
pub(crate) fn not_opened(title: &str, error: &Error) -> Error {
    Error::invalid(format!(
        "{title} is published, but its pull request could not be opened: {error}\nRun the release of this version again to open it."
    ))
}
