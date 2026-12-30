# CLI and Configuration

## Commands

Releasing from GitHub Actions needs only [README Usage](../README.md#usage). This page is for local commands and `rcr.toml` settings.

Install rcr with Rust 1.99.1 or later:

```sh
cargo install --locked rust-crate-release --version 0.9.1
```

To install a reviewed checkout instead, run `cargo install --locked --path .`.

| Command | What It Does |
| --- | --- |
| `rcr release` | Releases: prepares, publishes, pushes and starts the next development version. |
| `rcr prepare` | Prepares locally without publishing or pushing. It still edits files, commits and creates a tag. It is **not** a dry run. |
| `rcr verify --name widget --release-version 0.1.1 --archive PATH` | Checks a published version against an archive. Changes nothing. |
| `rcr channel next` | Prints the version, tag and number of the next build on the `next` [channel](#pre-release-channels). Changes nothing but fetching tags. |
| `rcr set-version next` | Writes the next build's version into the manifest, `Cargo.lock` and [version references](#version-and-release-references), so a job can build files for it. |
| `rcr bootstrap`, `rcr reserve`, `rcr trust` | Set up a [new crate](#new-crate-setup). |
| `rcr --version` | Prints the version of rcr. |

`--release-version` selects your crate's version, or a [channel](#pre-release-channels) such as `next`. `channel` and `set-version` also accept a build version, such as `0.2.0-next.14`, and fail unless it is the next build or the existing build of the commit. With [`branch-updates = "none"`](#tag-only-releases), `set-version` also accepts the version to release, such as `1.2.0`.

Run commands from your project root, or set `--root PATH`. Paths are relative to that root unless absolute. `--config FILE` selects another configuration file, which must exist.

A successful command prints one JSON object to stdout. Progress and errors go to stderr. Exit codes are 0 for success, including a registry that does not show the version in time, 1 for an error and 2 for invalid command syntax. See [Verify Without Publishing](recovery.md#verify-without-publishing). JSON key order is not guaranteed.

### Verify Options

`rcr verify` needs `--name`, `--release-version` and `--archive`. It compares them with the registry and the downloaded bytes. It needs no Git repository or manifest, writes nothing and does not authenticate to publish. With `--attestations build-provenance`, it also checks the [build provenance attestation](actions.md#attest-build-provenance) of the archive, or of every binary asset and the inventory beside it, and fails on the first file without one. `--attestations sbom` checks the [SBOM attestation](actions.md#attest-an-sbom) instead, and `--attestations build-provenance,sbom` checks both. The check for `sbom` needs the [`sbom`](#sbom) key and the SBOM beside the archive, and covers the SBOM file too. For a crate, `build-provenance` alone does not check the SBOM file. The SBOM signed for each file and image must have the same contents as the one beside the archive. It checks the [container images](#container-images) of a stable version too. The version tag in each registry must hold the image of the archive's files, and that image needs an attestation. It reads `[[containers]]` from the current `rcr.toml` and asks each registry only for read access. It uses the login that a release uses, if it is set, and a public image needs none. Check an older release with the `rcr.toml` it was made with. If the image has another digest, try the rcr version that made the release, because rcr compresses plain layers itself. A release made before 0.7.0 fails if it published images, because they were not attested.

## New Crate Setup

These commands set up a crate that is not on crates.io yet. [First-Time Publication](actions.md#publish-a-new-crate-once) has the steps and the token.

```sh
rcr reserve [--name NAME] [--license SPDX] [--token-file PATH] [--dry-run]
rcr trust [--name NAME] [--repo OWNER/REPO] [--file release.yml] [--env release] [--token-file PATH] [--dry-run]
rcr bootstrap [--name NAME] [--license SPDX] [--repo OWNER/REPO] [--file release.yml] [--env release] [--token-file PATH] [--dry-run]
```

- `reserve` publishes a yanked `0.0.0` placeholder under the crate's name.
- `trust` adds the repository's `release.yml` workflow and `release` environment as a [crates.io publisher](actions.md#configure-the-cratesio-publisher), unless it is there already, then prints the publishers. `rcr trust add` only adds. `rcr trust list` only prints.
- `bootstrap` does both.

| Option | Default | Used By |
| --- | --- | --- |
| `--name` | The package of the manifest | All three |
| `--license` | The manifest's `license`, possibly inherited from the workspace | `reserve`, `bootstrap` |
| `--repo` | The `github-repository` setting, Actions, the manifest's `repository`, then the `origin` remote | `trust`, `bootstrap` |
| `--file` | `release.yml` | `trust`, `bootstrap` |
| `--env` | `release` | `trust`, `bootstrap` |
| `--token-file` | `CRATES_IO_TOKEN`, then `~/.config/crates-io/token` | All three |
| `--dry-run` | Off | All three |

The placeholder takes `repository` from the manifest, if set. `reserve` runs `cargo publish` and `cargo yank` in your terminal, so without `--token-file` your `cargo login` or `CARGO_REGISTRY_TOKEN` also works. `CRATES_IO_TOKEN` overrides `CARGO_REGISTRY_TOKEN`. `trust` and `bootstrap` call the crates.io API themselves, so they need a token that rcr can read. A new crate needs no lockfile, `rcr.toml` or commit for these commands.

`trust` and `bootstrap` also read the rules of your release branch on GitHub, with `GH_TOKEN`, `GITHUB_TOKEN` or your `gh` login. If [`branch-updates`](#configuration) does not fit them, they print whether `pull-request` helps, and offer `none`. With a token of an administrator, they also read classic branch protection. This is only advice: it never changes the setting or fails the command, and a dry run skips it. The command runs as you and not as the workflow, so it cannot tell whether the release token bypasses a rule. The first [dry run](actions.md#dry-run-a-release) of the workflow confirms it for rulesets, but not for classic branch protection.

The Rust API is the `setup` module: `Placeholder`, `Reserver` and `TrustedPublishers`.

## Local Publication

An advanced alternative to Actions.

1. Start with a clean, up-to-date checkout of the default branch with full history.
2. Commit the version and `Cargo.lock`, with release notes if you keep a handwritten changelog.
3. Configure your Git identity and push access, and check that branch and tag rules allow release pushes.
4. Supply a crates.io token as `CARGO_REGISTRY_TOKEN`. rcr does not read what `cargo login` saved. For a GitHub remote, also run `gh auth login`, or set `destinations = ["crates-io"]` to skip GitHub Releases.

```sh
rcr release
unset CARGO_REGISTRY_TOKEN
```

**This publishes and pushes a real release.** rcr runs formatting, tests, Clippy and archive checks first. Remove the token even if the command fails. Never put it in Git, a command or shell history. Check [what completed](recovery.md) before retrying.

### Inspect Before Publishing

To inspect the prepared release first, split the steps:

```sh
rcr prepare --save-inputs .git/rcr/source-inputs.json
# Inspect the archive, changelog, and local release commit and tag.
rcr release --inputs .git/rcr/source-inputs.json
```

The inputs file records the source commit, date, version, any explicit override, semantic decisions and generated notes, never credentials or progress. Keep it under Git metadata or outside the checkout. rcr rejects a file with other contents or a symbolic link, and `release` rechecks the source, tags and outputs against it. A conflicting `--release-version` fails. A failure before the release commit [restores the release files](recovery.md). Actions does this for you, and its files cannot be reused by a new run or attempt.

Artifacts and diagnostics are in Git's private metadata directory. `git rev-parse --git-path rcr` prints it, also in linked worktrees.

### Archive Override

`prepare` and `release` accept `--archive PATH`, or the `CRATE_ARCHIVE` variable. A nonempty `--archive` wins, and empty values count as unset. An invalid archive fails instead of being rebuilt. Otherwise a matching retained archive is reused. Next-development validation removes `CRATE_ARCHIVE`.

## Configuration

`rcr.toml` is optional. Create it at your project root only to change a default. Unknown settings, invalid values and incompatible choices are rejected. Commands are argument arrays, not shell scripts.

| Setting | Use It To |
| --- | --- |
| `destinations` | Choose the destinations: `crates-io`, `github` and `container`. The default is `["crates-io", "github"]`. `["github"]` makes a [GitHub-only release](#github-only-releases), and `["crates-io"]` skips the GitHub Release. |
| `manifest` | Release another package, such as `"crates/widget/Cargo.toml"`. It needs an explicit version. |
| `crates` | Release [several crates](#several-crates-per-release) together. |
| `next-version` | Choose the next development version: `patch` (default), `minor`, `major`, `disabled` or a higher exact version. With `branch-updates = "none"`, only `disabled`, its default. |
| `branch-updates` | `push` (default) pushes the release commit and the next development version to the branch. `pull-request` brings them there with a [pull request](#releases-through-pull-requests). `none` makes a [tag-only release](#tag-only-releases). |
| `tag-updates` | `commit` (default) commits the version, `Cargo.lock`, references, changelog and prepared files to the tag. `none` [tags the source commit as it is](#tag-the-source-commit). |
| `changelog` | Set the changelog path, inside the Git root and without symbolic links. |
| `changelog-format` | `automatic` (default), `keep-a-changelog`, `intridea`, `disabled` or [`github-release-notes`](changelogs.md#github-release-notes). |
| `placeholder`, `sections` | Customize the [changelog](changelogs.md) template. |
| `workflow` | `numeric` (default) or [`semantic`](semantic.md). |
| `[channels.<name>]` | Declare a [pre-release channel](#pre-release-channels). |
| `default-branch` | Override [default branch discovery](#repository-discovery). |
| `branches` | Release from these [branches](#patch-branches). |
| `remote` | Choose the Git remote, `origin` by default. |
| `github-repository` | Override GitHub repository discovery. |
| `floating-tags` | Move [floating tags](#floating-tags). |
| `[[version-references]]`, `[[release-references]]` | Update [versions in other files](#version-and-release-references). |
| `generated-files` | Allow generated files in the [crate archive](#archive-contents). |
| `assets`, `package-command`, `artifact-check-command` | Attach your own [binaries](#github-only-binary-releases) to a GitHub-only release. |
| `sbom` | Publish an [SBOM](#sbom) that rcr generates or your project builds. |
| `[[download]]` | [Download files](#download-files-built-elsewhere) built elsewhere. |
| `[[containers]]` | Publish [container images](#container-images). |
| `prepare-command`, `bump-command`, `publish-command`, `success-command`, `failure-command` | Run [project commands](actions.md#customize-release-phases). |
| `validation` | Replace the checks run before publication. |
| `runner` | Use a [project runner](#project-runners). |
| `timezone` | Set the time zone of the release date, `UTC` by default. |
| `artifact-directory` | Choose where artifacts are kept. A directory in the source tree must be Git-ignored. `--artifact-directory` overrides it. |
| `verification-attempts`, `verification-delay-seconds` | Retry while the registry does not show the version: 1 to 60 attempts, 0 to 60 seconds apart. |

The order of `destinations` does not matter. An empty list or a repeated destination fails.

### Default Settings

```toml
workflow = "numeric"
destinations = ["crates-io", "github"]
manifest = "Cargo.toml"
remote = "origin"
timezone = "UTC"
changelog = "CHANGELOG.md"
changelog-format = "automatic"
next-version = "patch"
branch-updates = "push"
tag-updates = "commit"
validation = [
  ["cargo", "fmt", "--all", "--", "--check"],
  ["cargo", "test", "--locked"],
  ["cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"],
]
verification-attempts = 6
verification-delay-seconds = 5
```

### Changelog Settings

No changelog is required. With `automatic`, rcr detects Keep a Changelog or Intridea in the `changelog` file. If the file is missing, it changes nothing and uses `Release X.Y.Z.` as notes. An empty, unknown or mixed-format file stops the release before any edit.

- `placeholder` and `sections` configure the Keep a Changelog template. Intridea accepts `placeholder`, `- Your contribution here.` by default, and no `sections`. With `automatic`, templates need an existing file.
- Semantic releases generate notes and do not start a next development version by default. There `automatic` means `generated`.
- `disabled` never reads the changelog file.
- Templates are rejected with `generated`, `github-release-notes` and `disabled`.

### Next Version

`next-version` accepts `patch`, `minor`, `major`, `disabled` or an exact higher version without build metadata. `minor` and `major` reset the lower parts, so after `1.2.4` or `1.2.0-rc.1` development starts at `1.3.0` or `2.0.0`. A numeric release cannot be lower than the manifest version.

A new version must also be higher than every release on the history of the remote release branch, including prereleases and releases made after the commit that you release, in the order of Semantic Versioning. A maintenance branch can therefore release an older line, and a [rerun of a release](recovery.md) whose tag exists is allowed. A tag that only your checkout has counts too, such as one that `rcr prepare` left. A channel build is compared with stable releases only, so after `v0.2.0-rc.1` a `next` build of `0.2.0` is allowed. This needs full Git history.

### Releases Through Pull Requests

From 0.9.0, a release can bring its commits to the branch with a pull request. Use this when the rules of the branch refuse a direct push, for example because they require pull requests:

```toml
branch-updates = "pull-request"
```

[Preflight](actions.md#release-prerequisites) and the [setup commands](#new-crate-setup) say when your rules need this, but rcr never changes the setting by itself. It does not help with rules that refuse the pull request too, such as signed commits. A [tag-only release](#tag-only-releases) does.

rcr makes the release commit and the tag as usual, but pushes only the tag, and publishes from the tagged commit. After verification, it opens one pull request, `Release X.Y.Z`, with the release commit and the next development version. Review and merge it like any other, with a merge commit, a squash or a rebase. [Actions needs permission to open it](actions.md#release-through-a-pull-request).

- The pull request comes from the branch `release/vX.Y.Z`. rcr never forces it, and no release runs from it. A branch named exactly `release` blocks it, because Git cannot have both.
- **The branch has the old version and changelog until you merge.** The next release from the branch stops until then, also when the pull request is missing or was closed. The error names the pull request, or says how to open it. If you closed it, reopen and merge it, or merge the release tag into the branch. A pull request that you merged into another branch also counts if this branch has its merge commit. This happens after you rename the default branch, or when you cut a maintenance branch after the merge.
- A new [channel build](#pre-release-channels) stops while the pull request is open. A rerun still finishes an existing build.
- The branch may move during the release. If its changelog changed after the released commit, rcr warns in the log and in the pull request, because a new entry can end up in the released section. Move the entry before you merge.
- If the pull request conflicts with later changes, resolve the conflict in it.
- If the pull request cannot be opened, the run fails after publication and says what to change. [Run the release again](recovery.md#finish-a-release-through-a-pull-request) to open it.
- Without a release commit and a next version, no pull request is opened.

The release commit has a `Branch-Updates: pull-request` trailer. A squash or rebase merge leaves that commit out of the history of the branch, so the trailer tells rcr that the release belongs there, also after you change the setting.

Cut a [maintenance branch](#patch-branches) from a release tag, or before the commit that the next line was released from. Otherwise it also counts that release as its own.

[Semantic releases](semantic.md) leave the commits of release pull requests out of the notes and the next version. [GitHub release notes](changelogs.md#github-release-notes) leave out the pull requests.

`rcr release` on your own machine opens the pull request with your GitHub login. `rcr prepare` pushes and opens nothing.

### Tag-Only Releases

From 0.9.0, a release can push only its tag. Use this when the rules of the branch refuse a direct push and you change the version and changelog in your own pull requests, or when Actions may not [open one](#releases-through-pull-requests):

```toml
branch-updates = "none"
```

Give the version for every release, with `rcr release --release-version 1.2.0` or the [`version` input](actions.md#add-the-release-workflow) in Actions. Without one, the release fails before it edits anything. A [semantic release](semantic.md) chooses its version from commits, and a [channel build](#pre-release-channels) needs none either.

- rcr releases the given version, whatever the manifest on the branch says. It must be higher than every release of the branch, also those made from later commits. A rerun can still finish an earlier release whose tag exists, on the remote or in your checkout.
- The version, [references](#version-and-release-references) and prepared files are committed on top of the source commit, and only the tag points to that commit. When nothing changes, the tag points to the source commit.
- The branch keeps its version and changelog, and there is no next development version. The version in the manifest can be a placeholder, such as `0.0.0`.
- A [channel build](#pre-release-channels) uses the version in the manifest when it is higher than the highest stable release of the branch. Otherwise it uses the next patch after that release. Before the first stable release, it uses the version in the manifest. A commit without the code of that release gets no new build, because the build would sort after the release. Build a newer commit. A build that already runs when the release is made still continues.
- The changelog needs a [dated section for the version](changelogs.md#tag-only-releases) first.
- The branch may move before or during the release. The source commit only has to be in its history. In Actions, the [`commit` input](actions.md#release-an-earlier-commit) selects an earlier one.
- Several versions can be released from one commit, such as `1.2.0-rc.1` and then `1.2.0`. In a local checkout, run `git reset --keep` with the source commit between them, because a release leaves the checkout at its own commit.
- A reference to a file in `.github/workflows` must have the released version already.

The release commit has a `Branch-Updates: none` trailer. It tells rcr which branch the release belongs to, also after you change the setting.

To build files in other jobs, run `rcr set-version` with the same version in each of them. It writes the version into the manifest, `Cargo.lock` and references, and commits nothing. It runs no `prepare-command` and no hooks of a project runner, so their changes are only in the release commit.

### Tag the Source Commit

From 0.9.0, a tag-only release can change no file, so its tag is on the commit of the branch that you release:

```toml
branch-updates = "none"
tag-updates = "none"
destinations = ["github"]
```

The manifest at the tag keeps its own version, for example `0.0.0`. Your build gets the released version from rcr, in `RCR_RELEASE_VERSION`:

```rust
const VERSION: &str = match option_env!("RCR_RELEASE_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};
```

- `package-command`, `artifact-check-command` and `validation` get the variable. `validation` also gets it without this setting. Jobs that build files themselves set it from the version that they [select first](actions.md#build-files-with-the-builds-version).
- File names, the [inventory](#github-only-binary-releases), the [SBOM](#sbom) and the GitHub Release have the released version.
- `cargo build` at the tag, without the variable, shows the version in the manifest.
- The release fails before it builds if a [reference](#version-and-release-references), the changelog, `prepare-command` or a hook changes a tracked file or adds one that Git does not ignore.
- It needs `branch-updates = "none"`. A semantic release also needs `changelog-format` set to `disabled` or `github-release-notes`.
- crates.io takes the version from the manifest, so a release to crates.io fails unless the manifest already has the released version. A [channel](#pre-release-channels) that lists `crates-io` is refused, and a GitHub-only channel works.
- `rcr set-version` fails, because there is nothing to write.

### Prerelease Versions

A numeric release can publish a prerelease, such as `1.2.0-rc.1`. Set it in the manifest or pass it as the version.

- Cargo does not select it for a requirement such as `1.2` unless the requirement names a prerelease.
- The GitHub Release is a prerelease and never the latest, even on the default branch.
- The changelog gets a heading such as `## [1.2.0-rc.1] - 2026-11-11`, and `[Unreleased]` or `Next` continues after it.
- [GitHub release notes](changelogs.md#github-release-notes) start from the highest stable tag, so `1.2.0-rc.2` and `1.2.0` also list the changes of `1.2.0-rc.1`.
- With `next-version = "patch"`, `1.2.0-rc.1` becomes `1.2.0-rc.2`, and `1.2.0-beta` becomes `1.2.0-beta.1`.
- [Release references](#version-and-release-references) stay at the last stable release.

To release the final version, set the manifest to `1.2.0`, refresh `Cargo.lock` and release, or pass `1.2.0` as the version. Semantic releases reject prereleases. Build metadata, such as `1.2.0+build.1`, is always rejected.

### Pre-Release Channels

A channel publishes a build of every tested commit, such as `0.2.0-next.14`, without a release. Declare it, then pass its name as the version, with `rcr release --release-version next` or `version: next` in Actions:

```toml
[channels.next]
```

A name has lowercase letters, digits and hyphens, starts with a letter, and is not a version word such as `patch`. A channel publishes GitHub prereleases. To publish each build to crates.io too, list both destinations. A channel with only `["crates-io"]` fails, and publishing to crates.io needs `crates-io` in the release `destinations` too.

```toml
[channels.next]
destinations = ["crates-io", "github"]
```

crates.io versions are permanent, and nothing removes them. Prefer a GitHub-only channel unless consumers need the crate from crates.io.

`keep = 10` keeps the newest 10 builds by version on GitHub. After each build, rcr deletes the older GitHub prereleases and tags of the channel. The newest build of each base version always stays, so numbers are never reused. Only prereleases tagged exactly as a build of this channel, such as `v0.2.0-next.3`, are deleted. A channel that publishes to crates.io cannot set `keep`. If deleting a release fails, run again to retry. If only deleting its tag fails, the error names the tag to delete by hand.

What a build does:

- Its version is the manifest version plus `-<channel>.<n>`, where `<n>` is one more than the highest such tag on the remote. The manifest version must be stable and not released yet. With [`branch-updates = "none"`](#tag-only-releases), it can be released or a placeholder, because the version can come from the last stable release.
- It commits the version change on top of the tested commit and pushes only the tag. With [`tag-updates = "none"`](#tag-the-source-commit), the tag is on the tested commit. No branch, changelog or next version changes.
- Its notes list the commits since the highest stable tag, or GitHub's notes with `github-release-notes`.
- A [binary release](#github-only-binary-releases) attaches its assets as usual. Otherwise no files are attached and no crate is published, unless the channel lists `crates-io`. Then rcr pushes the tag, publishes the crate and attaches it.
- Builds of a declared channel never stop a release with a lower version. Keep the channel in `rcr.toml` while its tags exist, because builds of a removed channel count as ordinary prereleases.
- The tested commit may be behind its branch. A branch other than the default must be in [`branches`](#patch-branches).
- Running again on a commit with a build finishes that build and keeps its version, even after a newer stable release or a change of `branch-updates`. After a change of `tag-updates`, the commit counts as one without a build. If another run takes the number first, the run fails and asks for a concurrency group. If the base version is released while a new build runs, the build stops before it pushes or publishes. With `branch-updates = "none"`, it continues with the version it has.

A version that names a build of a declared channel must be its next build, or the existing build of the commit. With `branch-updates = "none"`, a build version that an earlier job selected is still accepted after a newer stable release of the same branch, unless the commit does not have the code of a release that is lower than the build. When another branch has released the build's base version, raise the version in the manifest. Any other prerelease, such as `0.2.0-rc.1`, is a [prerelease release](#prerelease-versions). To run a channel on every successful test run, see [Channel Builds](actions.md#pre-release-channel-builds).

#### Using Pre-Release Builds

`/releases/latest` never points to a channel build. Find the newest `next` build:

```bash
gh release list --repo OWNER/REPO --exclude-drafts --limit 100 --json tagName,isPrerelease,createdAt --jq '[.[] | select(.isPrerelease and (.tagName | test("^v[0-9]+\\.[0-9]+\\.[0-9]+-next\\.[0-9]+$")))] | max_by(.createdAt) | .tagName'
```

Download its files, or check out its tag to get the exact source:

```bash
gh release download v0.2.0-next.14 --repo OWNER/REPO --dir downloads
git checkout v0.2.0-next.14
```

For a build on crates.io, depend on it exactly, because Cargo never selects a prerelease for a requirement such as `0.2`:

```toml
[dependencies]
widget = "=0.2.0-next.14"
```

### Several Crates per Release

List the other workspace members by package name, beside the `manifest` package:

```toml
manifest = "widget/Cargo.toml"
crates = ["widget-core", "widget-macros"]
```

The crates share one version, one `vX.Y.Z` tag and one GitHub Release, named after the `manifest` package. Each must be a publishable workspace member with its own literal `version`, equal to the `manifest` package's.

- Version edits update every crate, the path requirements on them and `Cargo.lock`.
- One `cargo package` call packages all of them before any is published. Every archive passes the same [checks](#archive-contents). `generated-files` applies to the `manifest` package only.
- rcr publishes in dependency order, dev-dependencies included, and waits for each crate to be listed before its dependents. Cyclic dependencies cannot be released together.
- Every crate needs its own [trusted publisher](actions.md#configure-the-cratesio-publisher).
- Run a stopped release again to continue. A crate already published with the same bytes is reused. Different bytes stop the release.
- The GitHub Release attaches only the `manifest` archive. Every crate is verified, and [attested](actions.md#attest-build-provenance) if you ask. To check one later, run `rcr verify` with its name and archive.

`crates` needs the numeric workflow and crates.io publication. It does not work with `destinations = ["github"]`, `publish-command` or an archive override. A crate that depends on another crate of the release skips the isolated consumer check, because that dependency is not in a registry yet.

### Repository Discovery

The default branch is never assumed to be the current one. `default-branch` overrides discovery. Actions uses `RCR_DEFAULT_BRANCH` from the caller, then `repository.default_branch` of `GITHUB_EVENT_PATH`. Otherwise rcr asks the remote for its HEAD, and if that fails, set `default-branch`.

The GitHub repository comes from `GITHUB_REPOSITORY` in github.com Actions, otherwise from the remote URL (HTTPS, SSH or Git). Other remotes get no GitHub Release. `github-repository` overrides discovery, and `destinations = ["crates-io"]` disables GitHub Releases even with it set. rcr authenticates with `GH_TOKEN`, `GITHUB_TOKEN` or `gh`. It never configures crates.io publishers or repository protections during a release.

### Patch Branches

To release a patch from a maintenance branch, list the exact branch names:

```toml
branches = ["main", "1-2-stable"]
```

The list replaces the default, so include the default branch. Commit the setting on every branch you release from, since rcr reads `rcr.toml` from the checkout. The release runs from the checked-out branch, which must be listed and match the remote. The commit, tag and next version go to that branch only, or its [pull request](#releases-through-pull-requests) does.

A GitHub Release from a branch other than the default is not marked latest. If that branch is your newest line, mark it on GitHub yourself. A rerun of that release removes the mark, so set it again afterward. Semantic releases do not accept `branches`, because commit history could select a version of a newer line. In Actions, [dispatch the workflow from the branch](actions.md#release-a-patch-from-a-maintenance-branch).

### Floating Tags

Floating tags let users follow a release line, such as `owner/action@v1`. They are off by default.

```toml
floating-tags = ["major", "minor"]
```

`major` is `vX` and `minor` is `vX.Y`. After the release tag and GitHub Release exist, rcr moves them to the release commit. It works with any `destinations` list and with semantic releases.

- Prereleases and channel builds move no floating tag.
- A tag never moves backward. A patch of an older line, such as `1.0.1` after `1.1.0`, moves `v1.0` and leaves `v1`.
- A floating tag on a commit without a release tag of its line stops the release before anything is published. Delete or move it yourself. Check tags made by hand before you turn this on.
- A tag that changed during the release fails the push. Run the release again.
- Removing `minor` leaves the `vX.Y` tags where they are.

The output lists the moved tags in `floating_tags`. Run `git fetch --tags --force` to update a local clone. Tag rules must [allow moving them](actions.md#release-prerequisites).

### Version and Release References

A reference is a file and a regular expression with exactly one capture group. rcr writes the version into the group of every match:

```toml
[[version-references]]
file = "src/version.rs"
pattern = 'pub const VERSION: &str = "([^"]+)";'

[[release-references]]
file = "README.md"
pattern = 'widget = "([^"]+)"'
```

- `version-references` follow the package version: the release version, then the next development version.
- `release-references` are set to stable releases only. A prerelease or a channel build leaves them alone.

A pattern that matches nothing stops the release. Files are relative paths without `.` or `..`, and tracked by Git. `^` and `$` match at line ends, also with CRLF. The group must take part in every match and should capture the whole version, so that running again changes nothing. A match in a file in `.github/workflows` stops the release, also in a dry run, because the token of a workflow cannot push a change to it. A [tag-only release](#tag-only-releases) accepts a match that has the released version already. Edits happen before `prepare-command` and `bump-command` and are committed with that step.

When the same version is in many files, `file` can be a [glob](#file-globs):

```toml
[[version-references]]
file = "**/package.json"
pattern = '^  "version": "([^"]+)"'
```

- Only files that Git tracks match, so `target/` and `node_modules/` stay out. A file that a hook deletes does not match, and neither does one that it adds or renames, so the hook must set the version in that file.
- Every matching file with a match of the pattern gets the version. The others are skipped, such as a `package.json` without a version, or a file that is not UTF-8 text.
- A glob without a match of the pattern in any file stops the release.
- `**/*.md` also matches your changelog and upgrade guides, which name old versions. Choose a glob and a pattern that leave them alone.

Because files are skipped, a glob cannot prove that every file is covered. The output of a release or a [dry run](actions.md#dry-run-a-release) names the files that were set and the ones that were skipped. Use one entry per file when each of them must have the version.

### File Globs

These settings accept globs, with the same rules: `file` of a reference, `generated-files`, `assets`, `images`, and `artifact` and `asset` of a download.

- `*` and `?` match inside one part of a path, and stop at `/`. `**` matches any number of directories, and must stand alone between slashes.
- `[abc]`, `[a-z]` and `[!a]` match one character, and `{a,b}` matches either text.
- Matching is case-sensitive. Wildcards also match hidden files, but nothing in `.git`.
- Paths are relative and use `/`. An absolute path, a `..` segment, a backslash and a malformed glob are errors.
- An entry that equals an existing name is only that name, such as `[id].md`.
- A glob that matches nothing stops the release. So does a symbolic link that matches. Links to directories are not followed.

### Archive Contents

Every file in the crate archive must match Git at the release commit, byte for byte, except `Cargo.toml`, `Cargo.lock` and `.cargo_vcs_info.json`, which Cargo writes. A failure names each file.

If a build generates files that the crate ships, list them. Each entry is a [glob](#file-globs) relative to the package root. Entries cover only untracked files, and each must match a file in the archive:

```toml
generated-files = ["src/bindings.rs", "data/**"]
```

See [Cargo Packages](cargo.md#archive-contents) for details.

### GitHub-Only Releases

Release a version without crates.io:

```toml
destinations = ["github"]
manifest = "crates/widget/Cargo.toml"
```

The manifest selects one package, even a `publish = false` member of a virtual workspace. A package without a version counts as `0.0.0`, and rcr adds the version when it releases. The whole workspace must be inside the Git checkout, with `Cargo.lock` committed. Versions are not inherited from the workspace, and only this package is released. Path requirements on it may be full versions with an optional `=`, `^` or `~`. Other requirements stop the release before any edit.

No archive is built or uploaded unless you [add assets](#github-only-binary-releases). GitHub's source archives are unaffected. A GitHub Release is required, so set `github-repository` if it cannot be discovered. The output has a null `archive` and `checksum`, a `bundle` path, and a final `{"status":"hosted","commit":"..."}`.

Only GitHub authentication is needed. Workflow callers can drop `id-token: write` unless they set `attestations`. `publish-command` and archive overrides, including an inherited `CRATE_ARCHIVE`, are rejected.

On failure, check the remote commits, tags and GitHub Releases, then retry with the same `--inputs`. Matching data is reused. A wrong prerelease or latest flag of the GitHub Release is corrected, and its notes are kept, even when a person edited them. Other conflicting metadata of a GitHub-only release is never changed.

### GitHub-Only Binary Releases

Add your own packaging, checking and assets:

```toml
destinations = ["github"]
manifest = "crates/widget/Cargo.toml"
package-command = ["cargo", "xtask", "package"]
artifact-check-command = ["cargo", "xtask", "artifact-check", "--package-dir", "{artifact-directory}"]
assets = ["target/package/installer.tar.gz", "target/package/SHA256SUMS"]
validation = [["cargo", "test", "--locked", "--workspace"]]
```

The commands are yours, and run from the repository root. Packaging runs after the release commit, with `SOURCE_DATE_EPOCH` set. Every preparation, build and package command gets it, set to the committer time of the source commit, also in a rerun. Each of the `assets` is a [glob](#file-globs) for files on disk, such as `target/**/*.zip`, and must match at least one. Two files with the same name fail. The files are kept unchanged with an inventory `<name>-<version>.assets.json` of the version, commit, names, sizes and SHA-256 digests, which is attached too.

GitHub changes some asset names during the upload, such as `My App.zip` to `My.App.zip`. rcr refuses them before it publishes anything. Use ASCII letters, digits, `.`, `-`, `_`, `+` and `@`, without a dot at the start or end or two in a row.

The check command must test the retained files, not rebuild them or use the originals:

| Argument | Variable | Value |
| --- | --- | --- |
| `{artifact-directory}` | `RCR_ASSET_DIRECTORY` | The retained files |
| `{release-version}` | `RCR_RELEASE_VERSION` | The released version, not the next one |
| `{release-commit}` | `RCR_RELEASE_COMMIT` | The released commit |

It runs before tagging and again when assets are reused. Commands must not change sources, and a changed checked file is detected. `--archive` is not supported.

Published assets are never replaced, and uploads are never retried automatically. After an uncertain upload, check GitHub before you retry. To check a release later, keep the inventory beside its assets and run, with `destinations = ["github"]` and `github-repository` set:

```sh
rcr verify --name widget --release-version 0.1.0 --archive PATH/widget-0.1.0.assets.json
```

### SBOM

Publish a software bill of materials (SBOM) of the release. One line is enough:

```toml
sbom = { generate = "cyclonedx" }
```

rcr then lists the crate and its dependencies with [`cargo-cyclonedx`](https://github.com/CycloneDX/cyclonedx-rust-cargo), which is built in, and attaches `sbom.cdx.json` to the GitHub Release. You install nothing, and your checkout does not change.

- The versions come from `Cargo.lock`, which must be up to date. The list covers all platforms and the default features, and it has the build dependencies but not the ones used only by tests. With version 1 of Cargo's [resolver](https://doc.rust-lang.org/cargo/reference/resolver.html#resolver-versions), the default before edition 2021, optional dependencies that tests enable are listed too.
- People who install the crate may get other versions, because Cargo does not use your lockfile for them unless they pass `--locked`.
- [Crates released together](#several-crates-per-release) share one SBOM, which starts from the crate of `manifest`.
- The same commit gives the same SBOM. Its time is the time of the commit that the release starts from. With container images, this needs image files that are the same too, because the SBOM has their digests.
- A crate of your workspace that is never published to crates.io, with `publish = false` or only other registries in `publish`, has a name and version but no package URL. Its package URL would mean the crate with that name on crates.io, which can be another one. Set `publish = false` in crates that you do not publish, so that a scanner does not mix them up.
- User names, passwords and queries in the Git and registry URLs of dependencies are left out, because they can have a password or token. A branch, tag or revision stays. The links that a crate has in its own `Cargo.toml`, such as `homepage`, do not change.
- For [container images](#container-images), it also lists each image and the packages of its operating system. See [Images in a Generated SBOM](#images-in-a-generated-sbom).
- For [binary assets](#github-only-binary-releases), it lists the crate of `manifest` and its dependencies with the default features. If the files hold more than that crate, [include files of your own](#include-your-own-files). If you build with other features, publish an SBOM that your project builds.

To publish an SBOM that your project builds, set its path instead. For a crate, build it in `prepare-command`, at a Git-ignored path. For a binary release, build it in `package-command`, or [download](#download-files-built-elsewhere) one that an earlier job built.

```toml
sbom = "target/release.spdx.json"
```

The path is relative to the project root. The file is SPDX 2 JSON, or CycloneDX JSON with a `serialNumber`, of at most 16 MiB. A missing, larger or invalid file stops the release before anything is published, also in a dry run. A channel build that publishes no files needs no SBOM and attaches none.

A release has one SBOM, which describes everything it publishes. If your project builds it and you publish [container images](#container-images), include the packages of their operating system. rcr cannot tell when they are missing.

The SBOM is attached to the GitHub Release under its file name, so `destinations` must list `github`, with `crates-io` or `assets`. For a binary release it is listed in the inventory. If an `assets` pattern selects it too, it is attached once.

An attached SBOM is never replaced, so a rerun that builds other bytes fails. If your project builds it, make the build reproducible: use a fixed serial number or document namespace, and the time in `SOURCE_DATE_EPOCH` instead of the current time. With `--archive`, rcr takes the SBOM from the directory of that archive.

To sign it for each published file and image, see [Attest an SBOM](actions.md#attest-an-sbom).

#### Images in a Generated SBOM

rcr reads the packages from the image files, without Docker or a network connection.

| Image | Listed |
| --- | --- |
| Alpine, Wolfi, Debian, Ubuntu, distroless, and others with apk or dpkg | The image in each repository, its operating system and every installed package. |
| `FROM scratch` | The image in each repository. |
| Fedora, Red Hat and other systems without apk or dpkg | The release stops, because rcr cannot read their packages. Publish an SBOM that your project builds. |

Each `os-release` file and package database can have up to 64 MiB, and rcr reads up to 256 MiB of them at a time. A file over either limit stops the release, unless a later layer replaces or removes it.

rcr does not find programs, libraries or npm packages that a `Dockerfile` copies or downloads into the image. An image without an `os-release` file and a package database, such as `busybox`, counts as `FROM scratch`. If your images hold such files, [include a list of them](#include-your-own-files).

#### Include Your Own Files

rcr does not find everything that a release can hold, such as the npm packages of a web application, or a C library that is linked into a program. List them in CycloneDX files, and rcr adds them to the SBOM that it generates:

```toml
sbom = { generate = "cyclonedx", include = ["target/portal.cdx.json", "linked.cdx.json"] }
```

A tool can write such a file, for example npm, here for the application in `portal/`:

```toml
prepare-command = ["sh", "-c", "mkdir -p target && cd portal && npm sbom --sbom-format cyclonedx --omit dev --package-lock-only > ../target/portal.cdx.json"]
```

The `package.json` needs a `version`, such as `0.0.0`. Without one, npm fails with `EINVALIDPURLTYPE`.

You can also write one yourself and commit it:

```json
{
  "bomFormat": "CycloneDX",
  "specVersion": "1.6",
  "components": [{ "type": "library", "name": "musl", "version": "1.2.5" }]
}
```

- The paths are relative to the project root, and no two files can have the same name. Build the files where you would build an SBOM: in `prepare-command` for a crate, or in `package-command` for a binary release.
- Each file is CycloneDX JSON of a version from 1.4 to 1.6, of at most 16 MiB. Many tools write another version unless you ask for 1.6, for example with `syft scan dir:. -o cyclonedx-json@1.6` or `cdxgen --spec-version 1.6`. A missing or invalid file stops the release before anything is published, also in a dry run.
- rcr takes the components and their dependencies, with the component that the file describes. It leaves out the annotations and the other metadata, such as the serial number, time and tools, so a tool that changes them with each run still gives the same SBOM. npm names the application after its directory, so keep that name the same.
- It also leaves out the `evidence` and `signature` of a component, and user names and passwords in URLs. Everything else is published, so check the file for tokens in URL queries and for paths of your machine. A URL such as `https://user:pa/ss@host`, where a password cannot be told from a path, stops the release. Remove or correct the URL in the file. rcr cannot notice a password that looks like a port or a host, as in `https://user:12/ss@host` or `https://token/x@host`, and publishes it. The same goes for a URL with escaped slashes, such as `https:\/\/user:pass@host`, in the text of a field, and for a token with an unencoded `&name=` in a package URL.
- A package that npm marks as private, because its `package.json` has `"private": true`, keeps its name and version but not its package URL. That URL would mean the package with the same name on npmjs.com, which can be another one. With `--package-lock-only`, npm does not mark a private package that you install from a tarball. A file that lists the same name and version both as a private and as a public package is an error. Rename the private one.
- Each `bom-ref` gets the name of its file in front, such as `portal.cdx.json#ms@2.1.3`, so files cannot conflict. A component that rcr also finds itself is then listed twice.
- A file with anything else, such as `services`, `vulnerabilities`, `compositions` or cryptographic assets, is an error, because rcr would have to leave it out.

### Container Images

A GitHub release can publish container images. Add `container` to `destinations`, select the image files with `assets`, and describe each repository:

```toml
destinations = ["github", "container"]
package-command = ["cargo", "xtask", "package"]
assets = ["target/package/*"]

[[containers]]
registry = "ghcr.io"
repository = "owner/widget"
images = ["*-linux-amd64.tar.gz", "*-linux-arm64.tar.gz"]

[[containers]]
registry = "widget.azurecr.io"
repository = "widget"
images = ["*-linux-amd64.tar.gz", "*-linux-arm64.tar.gz"]
auth = "variables"
username-variable = "ACR_USERNAME"
token-variable = "ACR_TOKEN"
```

Each `images` pattern is a [glob](#file-globs) for the names of the release assets, without the inventory and the SBOM. Every pattern must match, so list one for each platform, as above, to stop a release that lacks one. Each file is one platform, written by `docker save` or `podman save --format docker-archive`. A repository gets one image index of its files. Two files for one platform fail.

| `auth` | Login |
| --- | --- |
| `github-token` (default) | `GITHUB_ACTOR` with `GH_TOKEN` or `GITHUB_TOKEN`. Only for `ghcr.io`, in any letter case and without a port, so no other registry gets the token. |
| `variables` | The user name and password or token in the variables named by `username-variable` and `token-variable`. |

A stable version is tagged `X.Y.Z`, `X.Y` and `latest`. `X.Y` and `latest` never move to an older version. Prereleases and channel builds publish no image, so they need no login. A version tag with another image is never replaced.

Images are published after the GitHub Release and read back. Repositories are independent: a failure does not stop the others, and running again writes only what is missing. A dry run and `rcr prepare` need the login too, and stop if one of its variables is not set. They read the images and each repository's tags, but cannot prove that a token may push. The first real release tests that, and the package's visibility on the registry.

### Download Files Built Elsewhere

A binary release can include files built by other jobs, from earlier releases or from the web. rcr downloads them after the release commit, before `package-command`:

```toml
destinations = ["github"]
artifact-check-command = ["cargo", "xtask", "artifact-check", "--package-dir", "{artifact-directory}"]
assets = ["target/release-assets/*"]

# Every artifact of this workflow run whose name matches, each ZIP extracted.
[[download]]
artifact = "binary-*"
into = "target/release-assets"

# Every asset of this repository's published release v1.2.0 whose name matches.
[[download]]
release = "v1.2.0"
asset = "widget-1.2.0-*.tar.gz"
into = "target/previous"

# One file, which must have this SHA-256.
[[download]]
url = "https://example.com/tools/signer-2.1.tar.gz"
sha256 = "<64 hexadecimal digits>"
into = "target/tools"
```

With `download`, `package-command` is optional. Without it, `assets` selects the downloaded files.

| Setting | Downloads |
| --- | --- |
| `artifact` | Artifacts of the current Actions run matching a name or [glob](#file-globs). Each ZIP is extracted. rcr's `rcr-release-*` and `rcr-diagnostics-*` never match. At least one must match, none expired, and no two with the same name. Needs `actions: read`. |
| `release` and `asset` | Assets of a published release of this repository matching a name or [glob](#file-globs). At least one must match. |
| `url`, `sha256`, `name` | One HTTPS file with that SHA-256, saved as `name`, by default the last path segment. |

Each `into` must be a repository-relative, Git-ignored directory, such as under `target/`, that is empty or missing. Two downloads of one path fail, and so does a ZIP entry that is not a regular file or leaves its directory. Artifact downloads use `GITHUB_TOKEN`. Release downloads use `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth`. Both check GitHub's size and digest when available. No credential reaches a signed storage URL or a `url` download, and redirects must stay on HTTPS.

Earlier jobs build the dispatched commit, or the [`commit` input](actions.md#release-an-earlier-commit), before the release commit. So release the version already in your manifest, and do not let their files depend on what rcr edits, such as the changelog. rcr checks the files but cannot prove which source built them. A retry in the same attempt downloads nothing again. A new attempt downloads again, and you must remove files left by a failed download from that checkout. See [Release Files Built by Other Jobs](actions.md#release-files-built-by-other-jobs).

## Project Runners

Use a runner only for custom Rust hooks or providers. Call `cli::main_with(|workflow| { /* register hooks */ Ok(()) })` from your binary's `main`, or `cli::run_with(cli, &configure)` from a library, never `cli::run`, which would dispatch to itself. Select it in `rcr.toml`, through `RCR_RUNNER` as JSON argv, or through the Action's `runner-command` input. The variable wins over `rcr.toml`.

```toml
runner = ["cargo", "run", "--locked", "--quiet", "--example", "release", "--"]
```

Arguments are passed without a shell. The runner prints one JSON result and sends progress to stderr. The configuration closure also runs during Actions preparation and publication. See [Custom Hooks](releases.md#edit-a-file-in-a-hook), and get the root from `workflow.components.package.root()`. A runner is trusted code with release authority. Do not remove artifact checks or weaken validators.
