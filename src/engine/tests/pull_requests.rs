//! Releases that push only their tag and reach the branch through one pull request.

use super::*;
use crate::execution::{ExecutionProvider, RunMetadata};
use crate::pull_request::{
    Proposal, PullRequest, PullRequestState, PullRequests, ReleasePullRequests,
};
use crate::semantic::SemanticHistory;
use std::path::PathBuf;

/// The pull requests of a GitHub repository whose Git remote is the one of the fixture.
struct Simulated {
    remote: PathBuf,
    opened: Mutex<Vec<(Proposal, PullRequest)>>,
    merge_commits: Mutex<Vec<String>>,
    refuse: AtomicBool,
    refuse_lookup: AtomicBool,
}

impl PullRequests for Simulated {
    fn find(&self, branch: &str, base: Option<&str>) -> Result<Vec<PullRequest>> {
        if self.refuse_lookup.load(Ordering::SeqCst) {
            return Err(Error::invalid("lookup is refused"));
        }
        Ok(self
            .opened
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter(|(proposal, _)| {
                proposal.branch == branch && base.is_none_or(|base| proposal.base == base)
            })
            .map(|(_, found)| found.clone())
            .collect())
    }

    fn merge_commits(&self, _: &str) -> Result<Vec<String>> {
        Ok(self.merge_commits.lock().unwrap().clone())
    }

    fn create(&self, proposal: &Proposal) -> Result<PullRequest> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(Error::invalid("creation is refused"));
        }
        assert_eq!(
            text(&self.remote, &["rev-parse", &proposal.branch]),
            proposal.commit
        );
        let mut opened = self.opened.lock().unwrap();
        let number = opened.len() as u64 + 1;
        let created = PullRequest {
            number,
            url: format!("https://github.com/owner/repository/pull/{number}"),
            state: PullRequestState::Open,
        };
        opened.push((proposal.clone(), created.clone()));
        Ok(created)
    }
}

#[derive(Clone, Copy, Debug)]
enum Merge {
    Commit,
    Squash,
    Rebase,
}

struct Repository {
    fixture: Fixture,
    provider: Arc<Simulated>,
}

fn text(root: &Path, args: &[&str]) -> String {
    command::text(command::run(root, "git", args).unwrap()).unwrap()
}

impl Repository {
    fn new() -> Result<Self> {
        let mut fixture = Fixture::new()?;
        let provider = Arc::new(Simulated {
            remote: fixture.project.remote().into(),
            opened: Mutex::default(),
            merge_commits: Mutex::default(),
            refuse: AtomicBool::new(false),
            refuse_lookup: AtomicBool::new(false),
        });
        fixture.git = Arc::new(Git::new(fixture.project.root(), "master", "origin")?);
        fixture.engine.components.repository = fixture.git.clone();
        // These tests are about Git, so they skip the checks of the crate.
        fixture.engine.components.validator = Arc::new(CommandValidator {
            commands: vec![vec!["git".into(), "--version".into()]],
        });
        fixture.engine = fixture.engine.pull_requests(ReleasePullRequests {
            provider: provider.clone(),
            base: "master".into(),
        });
        Ok(Self { fixture, provider })
    }

    fn root(&self) -> &Path {
        self.fixture.project.root()
    }

    fn git(&self, args: &[&str]) -> String {
        text(self.root(), args)
    }

    fn remote(&self, args: &[&str]) -> String {
        text(self.fixture.project.remote(), args)
    }

    fn release(&self) -> Result<Completed> {
        self.fixture.engine.release(ReleaseRequest::default())
    }

    fn release_version(&self, version: Version) -> Result<Completed> {
        self.fixture.engine.release(ReleaseRequest {
            version: Some(version),
            ..ReleaseRequest::default()
        })
    }

    /// Changes the setting to `none`, without a changelog that would need a dated section.
    fn tag_only(&mut self) {
        let components = &mut self.fixture.engine.components;
        components.branch_updates = BranchUpdates::None;
        components.next_version = Arc::new(NextVersion::Disabled);
        components.changelog = Arc::new(crate::changelog::NoChangelog);
    }

    fn refused(&self) -> String {
        self.release().unwrap_err().to_string()
    }

    /// Adds a changelog entry, and pushes it to the branch.
    fn contribute(&self, entry: &str) -> Result<String> {
        self.update()?;
        let path = self.root().join("CHANGELOG.md");
        let changelog = fs::read_to_string(&path)?;
        let placeholder = "- Your contribution here.";
        fs::write(
            &path,
            changelog.replacen(placeholder, &format!("- {entry}\n{placeholder}"), 1),
        )?;
        push_change(self.root(), &format!("{entry}.txt"))
    }

    /// Checks out the tip of the remote branch.
    fn update(&self) -> Result {
        self.git(&["fetch", "--quiet", "origin", "master"]);
        self.git(&["reset", "--hard", "FETCH_HEAD"]);
        Ok(())
    }

    /// Starts at `commit`, without the tags of earlier runs, as a fresh checkout does.
    fn checkout(&self, commit: &str) {
        self.git(&["reset", "--hard", commit]);
        for tag in self.git(&["tag", "--list"]).lines() {
            self.git(&["tag", "--delete", tag]);
        }
    }

    fn set_state(&self, number: usize, state: PullRequestState) {
        self.provider.opened.lock().unwrap()[number - 1].1.state = state;
    }

    /// Merges the pull request with the commits that GitHub would make.
    fn merge(&self, number: usize, method: Merge) -> Result {
        let proposal = self.provider.opened.lock().unwrap()[number - 1].0.clone();
        self.update()?;
        self.git(&["fetch", "--quiet", "origin", &proposal.branch]);
        let title = format!("{} (#{number})", proposal.title);
        match method {
            Merge::Commit => {
                let title = format!(
                    "Merge pull request #{number} from owner/{}",
                    proposal.branch
                );
                self.git(&["merge", "--no-ff", "-m", &title, "FETCH_HEAD"]);
            }
            Merge::Squash => {
                self.git(&["merge", "--squash", "FETCH_HEAD"]);
                self.git(&["commit", "-m", &title]);
            }
            Merge::Rebase => {
                // GitHub always writes new commits, also when a fast-forward is possible.
                let base = self.git(&["merge-base", "HEAD", "FETCH_HEAD"]);
                let range = format!("{base}..FETCH_HEAD");
                self.git(&["-c", "user.name=GitHub", "cherry-pick", "--no-ff", &range]);
            }
        }
        self.git(&["push", "--quiet", "origin", "HEAD:master"]);
        self.set_state(number, PullRequestState::Merged);
        *self.provider.merge_commits.lock().unwrap() = vec![self.git(&["rev-parse", "HEAD"])];
        Ok(())
    }

    /// Releases from the branch `name`, which starts at the current commit.
    fn use_branch(&mut self, name: &str) -> Result {
        self.git(&["switch", "--quiet", "--create", name]);
        let path = self.root().join("CHANGELOG.md");
        let changelog = fs::read_to_string(&path)?;
        let placeholder = "- Your contribution here.";
        fs::write(
            &path,
            changelog.replacen(placeholder, &format!("- Fix.\n{placeholder}"), 1),
        )?;
        self.git(&["commit", "--all", "-m", "Fix"]);
        self.git(&["push", "--quiet", "origin", name]);
        self.fixture.git = Arc::new(Git::new(self.root(), name, "origin")?);
        let components = &mut self.fixture.engine.components;
        components.repository = self.fixture.git.clone();
        components.pull_requests = Some(ReleasePullRequests {
            provider: self.provider.clone(),
            base: name.into(),
        });
        Ok(())
    }

    fn opened(&self) -> usize {
        self.provider.opened.lock().unwrap().len()
    }
}

#[test]
fn a_release_pushes_its_tag_and_opens_one_pull_request() -> Result {
    let repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    let released = repository.release()?;
    let commit = released.commit().unwrap();
    assert_eq!(repository.remote(&["rev-parse", "master"]), source);
    assert_eq!(repository.remote(&["rev-parse", "v0.1.0^{commit}"]), commit);
    assert_eq!(
        repository.remote(&["rev-parse", "release/v0.1.0~1"]),
        commit
    );
    assert_eq!(
        repository.remote(&["rev-parse", "release/v0.1.0~2"]),
        source
    );
    assert_eq!(
        repository.remote(&["log", "--format=%s", "master..release/v0.1.0"]),
        "Prepare 0.1.1 development\nRelease 0.1.0"
    );
    assert_eq!(
        repository.remote(&["show", "-s", "--format=%b", "v0.1.0^{commit}"]),
        format!("Release-Source: {source}\nBranch-Updates: pull-request")
    );
    // The checkout is back at the branch.
    assert_eq!(repository.git(&["rev-parse", "HEAD"]), source);
    repository.fixture.git.assert_clean()?;
    let (proposal, opened) = repository.provider.opened.lock().unwrap()[0].clone();
    assert_eq!(released.pull_request(), Some(&opened));
    assert_eq!(proposal.title, "Release 0.1.0");
    assert_eq!(proposal.base, "master");
    assert!(proposal.body.contains(commit), "{}", proposal.body);
    assert!(proposal.body.contains(&proposal.commit));
    assert!(!proposal.body.contains("[!WARNING]"));
    // One that appears before the release opens its own is left alone.
    let again = crate::pull_request::open(
        repository.fixture.git.as_ref(),
        repository.provider.as_ref(),
        &proposal,
    )?;
    assert_eq!(again, opened);

    // A rerun from the source changes nothing, in any state of the pull request.
    for state in [
        PullRequestState::Open,
        PullRequestState::Closed,
        PullRequestState::Merged,
    ] {
        repository.set_state(1, state);
        repository.checkout(&source);
        let again = repository.release()?;
        assert_eq!(again.commit(), Some(commit));
        assert_eq!(again.pull_request().unwrap().state, state);
        assert_eq!(repository.opened(), 1);
    }
    assert_eq!(repository.fixture.publisher.publication_count(), 1);
    assert_eq!(repository.fixture.host.publication_count(), 1);
    Ok(())
}

#[test]
fn every_merge_method_brings_the_release_to_the_branch() -> Result {
    for method in [Merge::Commit, Merge::Squash, Merge::Rebase] {
        let repository = Repository::new()?;
        let source = repository.git(&["rev-parse", "HEAD"]);
        let commit = repository.release()?.commit().unwrap().to_owned();
        // The branch moves on before the merge.
        repository.git(&["commit", "--allow-empty", "-m", "Meanwhile"]);
        repository.git(&["push", "--quiet", "origin", "HEAD:master"]);
        repository.merge(1, method)?;
        assert_eq!(
            repository
                .fixture
                .git
                .is_ancestor(&commit, &repository.git(&["rev-parse", "HEAD"]))?,
            matches!(method, Merge::Commit),
            "{method:?}"
        );

        // A rerun of the merged release still finishes it.
        repository.checkout(&source);
        let again = repository.release()?;
        assert_eq!(again.commit(), Some(commit.as_str()), "{method:?}");
        assert_eq!(repository.opened(), 1);

        // The next release continues from it, in a checkout without the tag.
        let next = repository.contribute("Next")?;
        repository.checkout(&next);
        let released = repository.release()?;
        assert_eq!(
            released.release().version(),
            &Version::new(0, 1, 1),
            "{method:?}"
        );
        assert_eq!(repository.opened(), 2);

        // A rerun of the first release still finds it, and opens nothing.
        repository.checkout(&source);
        let again = repository.release()?;
        assert_eq!(again.commit(), Some(commit.as_str()), "{method:?}");
        assert_eq!(repository.opened(), 2);
        assert_eq!(repository.fixture.publisher.publication_count(), 2);
    }
    Ok(())
}

#[test]
fn a_commit_of_a_hook_does_not_reach_the_pull_request() -> Result {
    let mut repository = Repository::new()?;
    let root = repository.root().to_path_buf();
    repository.fixture.engine.hooks.commit_next =
        LifecycleHooks::default().with(CommitHook { root, after: false });
    let error = repository.refused();
    assert!(
        error.contains("a hook or a command moved HEAD from"),
        "{error}"
    );
    assert_eq!(repository.remote(&["branch", "--list", "release/*"]), "");
    assert_eq!(repository.opened(), 0);
    Ok(())
}

#[test]
fn a_release_continues_after_the_default_branch_is_renamed() -> Result {
    for method in [Merge::Commit, Merge::Squash, Merge::Rebase] {
        let mut repository = Repository::new()?;
        repository.release()?;
        repository.merge(1, method)?;
        repository.use_branch("main")?;
        repository.remote(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repository.git(&["push", "--quiet", "origin", "--delete", "master"]);
        let released = repository.release()?;
        assert_eq!(
            released.release().version(),
            &Version::new(0, 1, 1),
            "{method:?}"
        );
        assert_eq!(
            repository.provider.opened.lock().unwrap()[1].0.base,
            "main",
            "{method:?}"
        );
    }
    Ok(())
}

#[test]
fn a_maintenance_branch_needs_the_merge_of_the_last_release() -> Result {
    for method in [Merge::Squash, Merge::Rebase] {
        let mut repository = Repository::new()?;
        let source = repository.git(&["rev-parse", "HEAD"]);
        repository.release()?;
        repository.merge(1, method)?;
        let merged = repository.git(&["rev-parse", "HEAD"]);

        // One cut before the merge does not have the changelog of the release.
        repository.checkout(&source);
        repository.use_branch("before")?;
        let refused = || {
            repository
                .release_version(Version::new(0, 2, 0))
                .unwrap_err()
                .to_string()
        };
        let expected = "does not go to before: https://github.com/owner/repository/pull/1; merge the tag v0.1.0 into before";
        assert!(refused().contains(expected), "{method:?}: {}", refused());
        // Nor does one whose merge commit is unknown to this checkout, malformed, or not named by the host.
        for unknown in [vec!["a".repeat(40)], vec!["HEAD".into()], Vec::new()] {
            *repository.provider.merge_commits.lock().unwrap() = unknown;
            assert!(refused().contains(expected), "{method:?}: {}", refused());
        }
        *repository.provider.merge_commits.lock().unwrap() = vec![merged.clone()];

        repository.checkout(&merged);
        repository.use_branch("after")?;
        let released = repository.release()?;
        assert_eq!(
            released.release().version(),
            &Version::new(0, 1, 1),
            "{method:?}"
        );
        assert_eq!(repository.opened(), 2);
    }
    Ok(())
}

#[test]
fn a_refused_lookup_after_publication_says_how_to_finish() -> Result {
    let repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    repository
        .provider
        .refuse_lookup
        .store(true, Ordering::SeqCst);
    let error = repository.refused();
    assert!(
        error.contains("Release 0.1.0 is published, but its pull request could not be opened: lookup is refused\nRun the release of this version again"),
        "{error}"
    );
    repository
        .provider
        .refuse_lookup
        .store(false, Ordering::SeqCst);
    repository.checkout(&source);
    assert_eq!(repository.release()?.pull_request().unwrap().number, 1);
    Ok(())
}

#[test]
fn the_next_release_waits_for_the_pull_request_of_the_last_one() -> Result {
    let repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    repository.release()?;
    // The branch still has the version 0.1.0, so a run that names no version finds it taken and names the reason.
    let next = repository.contribute("Next")?;
    repository.checkout(&next);
    let error = repository.refused();
    assert!(
        error.contains("the pull request of the last release 0.1.0 is still open: https://github.com/owner/repository/pull/1"),
        "{error}"
    );
    let refused = || {
        repository.checkout(&next);
        repository
            .release_version(Version::new(0, 2, 0))
            .unwrap_err()
            .to_string()
    };
    let error = refused();
    assert!(
        error.contains("the pull request of the last release 0.1.0 is still open: https://github.com/owner/repository/pull/1"),
        "{error}"
    );
    repository.set_state(1, PullRequestState::Closed);
    let error = refused();
    assert!(error.contains("was closed without merging"), "{error}");
    let removed = repository.provider.opened.lock().unwrap().pop().unwrap();
    let error = refused();
    assert!(error.contains("release 0.1.0 again to open it"), "{error}");
    // One into another branch does not bring the release to this one.
    let (mut proposal, mut found) = removed;
    proposal.base = "other".into();
    found.state = PullRequestState::Merged;
    repository
        .provider
        .opened
        .lock()
        .unwrap()
        .push((proposal, found));
    let error = refused();
    assert!(
        error.contains("does not go to master: https://github.com/owner/repository/pull/1; merge the tag v0.1.0 into master"),
        "{error}"
    );
    // A rerun leaves a pull request that now goes to another branch alone.
    repository.provider.opened.lock().unwrap()[0].1.state = PullRequestState::Open;
    let error = refused();
    assert!(
        error.contains("change its base to master and merge it, or merge the tag"),
        "{error}"
    );
    repository.checkout(&source);
    assert_eq!(repository.release()?.pull_request().unwrap().number, 1);
    assert_eq!(repository.opened(), 1);
    assert_eq!(repository.remote(&["tag", "--list"]), "v0.1.0");

    // Without a pull request, the tagged commit in the history is enough.
    repository.update()?;
    repository.git(&["fetch", "--quiet", "origin", "tag", "v0.1.0"]);
    repository.git(&["merge", "-X", "theirs", "-m", "Merge the tag", "v0.1.0"]);
    let path = repository.root().join("CHANGELOG.md");
    let changelog = fs::read_to_string(&path)?;
    fs::write(
        &path,
        changelog.replacen(
            "## 0.1.0",
            "## 0.2.0 (Next)\n\n- Next.\n- Your contribution here.\n\n## 0.1.0",
            1,
        ),
    )?;
    repository.git(&["commit", "--all", "-m", "Next"]);
    repository.git(&["push", "--quiet", "origin", "HEAD:master"]);
    let released = repository.release_version(Version::new(0, 2, 0))?;
    assert_eq!(released.release().version(), &Version::new(0, 2, 0));
    Ok(())
}

#[test]
fn releases_belong_to_the_branch_after_the_setting_changes() -> Result {
    for method in [Merge::Commit, Merge::Squash, Merge::Rebase] {
        let mut repository = Repository::new()?;
        let source = repository.git(&["rev-parse", "HEAD"]);
        let first = repository.release()?.commit().unwrap().to_owned();
        repository.merge(1, method)?;

        // With `push`, the next release starts after the one of the pull request, and a rerun of that one finds it.
        repository.fixture.engine.components.branch_updates = BranchUpdates::Push;
        let next = repository.contribute("Pushed")?;
        repository.checkout(&next);
        let pushed = repository.release()?;
        assert_eq!(pushed.release().version(), &Version::new(0, 1, 1));
        assert!(pushed.pull_request().is_none(), "{method:?}");
        assert_eq!(repository.opened(), 1);

        // With `none`, a version below the releases of both other modes is refused.
        repository.tag_only();
        repository.update()?;
        let error = repository
            .release_version(Version::new(0, 0, 9))
            .unwrap_err()
            .to_string();
        assert!(error.contains("0.1.1"), "{method:?}: {error}");
        repository.checkout(&source);
        let again = repository.release_version(Version::new(0, 1, 0))?;
        assert_eq!(again.commit(), Some(first.as_str()), "{method:?}");
        assert_eq!(repository.opened(), 1);
        assert_eq!(repository.fixture.publisher.publication_count(), 2);
    }
    Ok(())
}

#[test]
fn a_tag_only_release_does_not_hold_back_a_release_through_a_pull_request() -> Result {
    let mut repository = Repository::new()?;
    let next = repository.fixture.engine.components.next_version.clone();
    repository.tag_only();
    repository.release_version(Version::new(0, 1, 0))?;
    repository.contribute("Next")?;
    // Nothing waits for a merge, because that release never opens a pull request.
    repository.fixture.engine.components.branch_updates = BranchUpdates::PullRequest;
    repository.fixture.engine.components.next_version = next;
    let released = repository.release_version(Version::new(0, 2, 0))?;
    assert_eq!(released.pull_request().unwrap().number, 1);
    Ok(())
}

#[test]
fn a_rerun_opens_a_pull_request_that_failed() -> Result {
    let repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    repository.provider.refuse.store(true, Ordering::SeqCst);
    let error = repository.refused();
    assert!(
        error.contains("Release 0.1.0 is published, but its pull request could not be opened: creation is refused"),
        "{error}"
    );
    assert_eq!(repository.git(&["rev-parse", "HEAD"]), source);
    let branch = repository.remote(&["rev-parse", "release/v0.1.0"]);

    // The branch of the first attempt has the next commit with another time, and it is used again.
    repository.provider.refuse.store(false, Ordering::SeqCst);
    repository.checkout(&source);
    assert!(repository.release()?.pull_request().is_some());
    assert_eq!(repository.remote(&["rev-parse", "release/v0.1.0"]), branch);
    assert_eq!(repository.fixture.publisher.publication_count(), 1);

    // A missing branch is pushed again.
    repository.provider.opened.lock().unwrap().clear();
    repository.remote(&["branch", "-D", "release/v0.1.0"]);
    repository.checkout(&source);
    repository.release()?;
    assert_eq!(repository.opened(), 1);

    // A branch with anything else stays as it is.
    repository.provider.opened.lock().unwrap().clear();
    repository.git(&["fetch", "--quiet", "origin", "release/v0.1.0"]);
    repository.git(&["checkout", "--quiet", "--detach", "FETCH_HEAD"]);
    repository.git(&["commit", "--allow-empty", "-m", "By hand"]);
    repository.git(&["push", "--quiet", "origin", "HEAD:release/v0.1.0"]);
    let changed = repository.git(&["rev-parse", "HEAD"]);
    repository.git(&["checkout", "--quiet", "master"]);
    repository.checkout(&source);
    let error = repository.refused();
    assert!(
        error.contains("the branch release/v0.1.0 has commits that this release did not make"),
        "{error}"
    );
    assert_eq!(repository.remote(&["rev-parse", "release/v0.1.0"]), changed);
    assert_eq!(repository.opened(), 0);
    Ok(())
}

#[test]
fn the_branch_of_a_pull_request_must_be_free_before_a_new_release() -> Result {
    let repository = Repository::new()?;
    repository.git(&[
        "push",
        "--quiet",
        "origin",
        "HEAD:refs/heads/release/v0.1.0",
    ]);
    let error = repository.refused();
    assert!(
        error.contains("the branch release/v0.1.0 exists, but 0.1.0 is not released"),
        "{error}"
    );
    assert_eq!(repository.remote(&["tag", "--list"]), "");
    assert_eq!(repository.fixture.publisher.publication_count(), 0);
    Ok(())
}

#[test]
fn a_release_continues_when_the_branch_moves_and_warns_about_its_changelog() -> Result {
    let repository = Repository::new()?;
    let prepared = repository
        .fixture
        .engine
        .prepare(ReleaseRequest::default())?;
    repository.contribute("Late")?;
    repository.git(&["reset", "--hard", prepared.commit().unwrap()]);
    let released = repository
        .fixture
        .engine
        .release(Fixture::request(&prepared))?;
    assert_eq!(released.commit(), prepared.commit());
    // The checkout does not stay at a commit that the branch lacks.
    assert_eq!(
        repository.git(&["rev-parse", "HEAD"]),
        released.release().source_commit()
    );
    let body = repository.provider.opened.lock().unwrap()[0].0.body.clone();
    assert!(
        body.contains("> `CHANGELOG.md` changed on `master` after the source commit"),
        "{body}"
    );

    // A history without the source stops a release that is not published.
    let repository = Repository::new()?;
    let prepared = repository
        .fixture
        .engine
        .prepare(ReleaseRequest::default())?;
    repository.git(&["checkout", "--quiet", "--orphan", "other"]);
    repository.git(&["commit", "--quiet", "-m", "Rewritten"]);
    repository.git(&["push", "--quiet", "--force", "origin", "HEAD:master"]);
    repository.git(&["checkout", "--quiet", "master"]);
    repository.git(&["reset", "--hard", prepared.commit().unwrap()]);
    assert!(
        repository
            .fixture
            .engine
            .release(Fixture::request(&prepared))
            .is_err()
    );
    assert_eq!(repository.fixture.publisher.publication_count(), 0);
    Ok(())
}

#[test]
fn a_rerun_finishes_a_release_whose_tag_was_not_pushed() -> Result {
    let repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    let prepared = repository
        .fixture
        .engine
        .prepare(ReleaseRequest::default())?;
    let commit = prepared.commit().unwrap().to_owned();
    assert_eq!(repository.remote(&["tag", "--list"]), "");
    // The branch moves on, and the same checkout runs again.
    let release = repository.git(&["rev-parse", "HEAD"]);
    repository.contribute("Late")?;
    repository.git(&["reset", "--hard", &release]);
    assert_eq!(release, commit);
    let released = repository.release()?;
    assert_eq!(released.commit(), Some(commit.as_str()));
    assert_eq!(released.release().source_commit(), source);

    // A new run of an older commit is no rerun.
    let mut repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    repository.contribute("Late")?;
    repository.checkout(&source);
    let error = repository.refused();
    assert!(error.contains("must match its remote"), "{error}");

    // A later attempt of the same run is one, although nothing was pushed.
    repository.fixture.engine.components.execution = Arc::new(SecondAttempt);
    let released = repository.release()?;
    assert_eq!(released.release().source_commit(), source);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_rerun_finishes_a_published_release_whose_tag_push_was_refused() -> Result {
    use std::os::unix::fs::PermissionsExt;
    let repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    let hooks = repository
        .fixture
        .project
        .temporary_directory()
        .join("reject-push");
    fs::create_dir(&hooks)?;
    let hook = hooks.join("pre-receive");
    fs::write(&hook, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    repository.remote(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    repository.refused();
    assert_eq!(repository.fixture.publisher.publication_count(), 1);
    assert_eq!(repository.fixture.host.publication_count(), 0);
    assert_eq!(repository.remote(&["tag", "--list"]), "");
    assert_eq!(repository.opened(), 0);
    let commit = repository.git(&["rev-parse", "v0.1.0^{commit}"]);

    fs::write(&hook, "#!/bin/sh\nexit 0\n")?;
    let released = repository.release()?;
    assert_eq!(released.commit(), Some(commit.as_str()));
    assert_eq!(repository.remote(&["rev-parse", "v0.1.0^{commit}"]), commit);
    assert_eq!(repository.remote(&["rev-parse", "master"]), source);
    assert_eq!(repository.fixture.publisher.publication_count(), 1);
    assert_eq!(repository.fixture.host.publication_count(), 1);
    assert_eq!(repository.opened(), 1);
    Ok(())
}

#[test]
fn a_failed_release_returns_to_the_branch() -> Result {
    let mut repository = Repository::new()?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    repository.fixture.engine.components.verifier = Arc::new(FailingVerifier);
    assert!(repository.refused().contains("not visible"));
    assert_eq!(repository.git(&["rev-parse", "HEAD"]), source);
    repository.fixture.git.assert_clean()?;
    // Verification comes before the pull request.
    assert_eq!(repository.opened(), 0);
    repository.fixture.engine.components.verifier =
        Arc::new(RegistryVerifier::new(3, Duration::ZERO)?);
    repository.release()?;
    assert_eq!(repository.opened(), 1);
    Ok(())
}

#[test]
fn preparation_pushes_and_opens_nothing() -> Result {
    let repository = Repository::new()?;
    let refs = repository.remote(&["for-each-ref"]);
    repository
        .fixture
        .engine
        .prepare(ReleaseRequest::default())?;
    assert_eq!(repository.remote(&["for-each-ref"]), refs);
    assert_eq!(repository.opened(), 0);
    Ok(())
}

#[test]
fn a_success_callback_sees_the_pull_request() -> Result {
    struct Success(Arc<Simulated>, AtomicUsize);
    impl WorkflowObserver for Success {
        fn on_success(&self, _: &ExecutionContext) -> Result {
            assert_eq!(self.0.opened.lock().unwrap().len(), 1);
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    let mut repository = Repository::new()?;
    let success = Arc::new(Success(repository.provider.clone(), AtomicUsize::new(0)));
    repository.fixture.engine.observers.push(success.clone());
    repository.release()?;
    assert_eq!(success.1.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn a_channel_build_waits_only_for_an_open_pull_request_and_belongs_to_no_branch() -> Result {
    let mut repository = Repository::new()?;
    repository.release()?;
    let mut channel = ReleaseWorkflow::github(
        repository.fixture.git.clone(),
        repository.fixture.package.clone(),
        repository.fixture.store.clone(),
    )
    .prerelease_channel(crate::channel::PrereleaseChannel::new("next")?);
    channel.components.host = Some(repository.fixture.host.clone());
    channel = channel.pull_requests(
        repository
            .fixture
            .engine
            .components
            .pull_requests
            .take()
            .unwrap(),
    );
    channel.components.validator = Arc::new(CommandValidator {
        commands: vec![vec!["git".into(), "--version".into()]],
    });
    let error = channel
        .release(ReleaseRequest::default())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("merge it before the next prerelease channel build"),
        "{error}"
    );
    repository.merge(1, Merge::Squash)?;
    let source = repository.git(&["rev-parse", "HEAD"]);
    let build = channel.release(ReleaseRequest::default())?;
    assert!(build.pull_request().is_none());
    assert_eq!(repository.opened(), 1);
    let commit = build.commit().unwrap();
    assert!(
        !repository
            .remote(&["show", "-s", "--format=%b", commit])
            .contains("Branch-Updates")
    );
    // The build is newer than 0.1.0, and is not the last release of the branch.
    assert_eq!(
        repository.fixture.git.unmerged_release()?,
        Some(Version::new(0, 1, 0))
    );
    // An existing build is finished while a pull request is open.
    repository.set_state(1, PullRequestState::Open);
    repository.checkout(&source);
    let again = channel.release(ReleaseRequest::default())?;
    assert_eq!(again.commit(), build.commit());
    assert_eq!(again.release().version(), build.release().version());
    Ok(())
}

#[test]
fn a_semantic_release_counts_from_the_source_and_leaves_release_commits_out() -> Result {
    for method in [Merge::Commit, Merge::Squash, Merge::Rebase] {
        let mut repository = Repository::new()?;
        let history = Arc::new(GitHistory::new(repository.fixture.git.as_ref().clone()));
        repository.fixture.engine = repository.fixture.engine.semantic(history.clone());
        repository.git(&["commit", "--allow-empty", "-m", "feat: first"]);
        repository.git(&["push", "--quiet", "origin", "HEAD:master"]);
        let source = repository.git(&["rev-parse", "HEAD"]);
        let first = repository.release()?;
        let version = first.release().version().clone();
        assert!(repository.opened() == 1, "{method:?}");

        // A rerun computes nothing new.
        repository.checkout(&source);
        assert_eq!(repository.release()?.release().version(), &version);

        repository.merge(1, method)?;
        let head = repository.git(&["rev-parse", "HEAD"]);
        let found = history.read(&head)?;
        assert_eq!(found.last_release.unwrap().version, version, "{method:?}");
        assert!(found.commits.is_empty(), "{method:?}: {:?}", found.commits);
        repository.git(&["commit", "--allow-empty", "-m", "fix: second"]);
        repository.git(&["push", "--quiet", "origin", "HEAD:master"]);
        let head = repository.git(&["rev-parse", "HEAD"]);
        repository.checkout(&head);
        let next = repository.release()?;
        let second = Version::new(version.major, version.minor, version.patch + 1);
        assert_eq!(next.release().version(), &second, "{method:?}");

        // A rerun counts from the first release, as the run did, and not from the one it repeats.
        repository.checkout(&head);
        assert_eq!(
            repository.release()?.release().version(),
            &second,
            "{method:?}"
        );
        for (source, last) in [(&head, Some(&version)), (&source, None)] {
            let found = history.read(source)?;
            assert_eq!(
                found.last_release.map(|last| last.version).as_ref(),
                last,
                "{method:?}"
            );
            let newest = &found.commits.last().unwrap().message;
            assert!(
                newest
                    == if last.is_some() {
                        "fix: second"
                    } else {
                        "feat: first"
                    },
                "{method:?}: {newest}"
            );
        }
    }
    Ok(())
}

struct FailingVerifier;

impl ReleaseVerifier for FailingVerifier {
    fn verify(&self, _: &Release, _: &Artifact, _: &dyn PackagePublisher) -> Result<Verification> {
        Err(Error::invalid("not visible"))
    }
}

struct SecondAttempt;

impl ExecutionProvider for SecondAttempt {
    fn metadata(&self) -> RunMetadata {
        RunMetadata {
            attempt: Some("2".into()),
            ..RunMetadata::default()
        }
    }

    fn summary(&self, _: &str) -> Result {
        Ok(())
    }
}
