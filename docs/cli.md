# CLI and Configuration

## Commands

For automated releases, start with [README Usage](../README.md#usage); Actions installs rcr for you. This guide is for optional settings and local commands.

To use rcr locally, install it with Rust 1.99.1 or later:

```sh
cargo install --locked rust-crate-release --version 0.5.0
```

| Command | What It Does |
| --- | --- |
| `rcr release` | Prepares, publishes, pushes, and prepares the next development version in one invocation. |
| `rcr prepare` | Prepares locally without publishing or pushing. It still edits files, commits, and creates a tag: it is **not** a read-only dry run. |
| `rcr verify --name widget --release-version 0.1.1 --archive PATH` | Checks a published version against an archive without changing anything. |
| `rcr channel next` | Prints the next build of the `next` [pre-release channel](#pre-release-channels) without changing anything. |
| `rcr set-version next` | Writes the next build's version into the manifest, `Cargo.lock`, and version references, so a job can build files for it. |
| `rcr bootstrap` | Reserves a new crate name and trusts the release workflow. See [New Crate Setup](#new-crate-setup). |
| `rcr reserve` | Reserves a new crate name with a yanked `0.0.0` placeholder. |
| `rcr trust` | Trusts the repository's `release.yml` workflow and `release` environment as a [crates.io publisher](actions.md#configure-the-cratesio-publisher) of the crate, unless it is trusted already, then prints the crate's publishers. `rcr trust add` only adds and `rcr trust list` only prints. |
| `rcr --version` | Prints the installed tool version. |

Use `--release-version` to select your crate's version, not the tool version, or a [pre-release channel](#pre-release-channels) such as `next`. For a new crate, see [New Crate Setup](#new-crate-setup).

Run commands from your project root, or set `--root PATH`. Paths are relative to that root unless absolute. `--config FILE` selects a different configuration file; a missing explicitly selected file is an error. Without it, a missing `rcr.toml` is fine.

For scripts, successful commands print one JSON object to stdout; progress and errors go to stderr. Exit codes are 0 for success (including a bounded registry visibility timeout), 1 for an operational error, and 2 for invalid command syntax. See [Recovery](recovery.md#verify-without-publishing) for interpreting verification results.

## New Crate Setup

These commands set up a crate that is not on crates.io yet, as `npr bootstrap`, `reserve` and `trust` do for npm packages. Follow [First-Time Publication](actions.md#publish-a-new-crate-once) for the steps and the token.

```sh
rcr reserve [--name NAME] [--license SPDX] [--token-file PATH] [--dry-run]
rcr trust [--name NAME] [--repo OWNER/REPO] [--file release.yml] [--env release] [--token-file PATH] [--dry-run]
rcr bootstrap [--name NAME] [--license SPDX] [--repo OWNER/REPO] [--file release.yml] [--env release] [--token-file PATH] [--dry-run]
```

| Option | Default | Used By |
| --- | --- | --- |
| `--name` | The package of the manifest | All three |
| `--license` | The `license` of the manifest, which may be inherited from the workspace | `reserve`, `bootstrap` |
| `--repo` | The `github-repository` setting, Actions, the `repository` of the manifest, then the `origin` remote | `trust`, `bootstrap` |
| `--file` | `release.yml` | `trust`, `bootstrap` |
| `--env` | `release` | `trust`, `bootstrap` |
| `--token-file` | `CRATES_IO_TOKEN`, then `~/.config/crates-io/token` | All three |
| `--dry-run` | Off | All three |

The placeholder takes `repository` from the manifest, if any. `reserve` runs `cargo publish` and `cargo yank` attached to your terminal. Without `--token-file`, a `CARGO_REGISTRY_TOKEN` variable that is not overridden by `CRATES_IO_TOKEN`, or your `cargo login`, works too. `trust` and `bootstrap` call the crates.io API themselves, so they need a token that rcr can read. A new crate needs no lockfile, `rcr.toml` or commit for these commands.

The Rust API is the `setup` module: `Placeholder`, `Reserver` and `TrustedPublishers`.

## Local Publication

This is an advanced alternative to Actions. Start with a clean, up-to-date default-branch checkout and full Git history. Commit the intended version and `Cargo.lock`, and add meaningful notes if you keep a supported handwritten changelog. Configure Git identity and push authentication, and check that branch/tag rules permit release pushes.

Supply a crates.io token privately as `CARGO_REGISTRY_TOKEN`. Unlike Cargo, rcr does not read credentials saved by `cargo login`: it uploads the archive it checked rather than calling `cargo publish`. For a GitHub remote, also authenticate with `gh auth login` or set `publication = ["crates-io"]` to skip GitHub Releases.

```sh
rcr release
unset CARGO_REGISTRY_TOKEN
```

**This publishes and pushes a real release.** rcr runs formatting, tests, Clippy, and archive checks before publishing, then pushes the release and next-development changes. Remove the token even if the command fails. Never put it in Git, a command, or shell history. Check [partial-success recovery](recovery.md) before retrying.

### Inspect Before Publishing

Only split the commands if you want to inspect the prepared release first:

```sh
rcr prepare --save-inputs .git/rcr/source-inputs.json
# Inspect the archive, changelog, and local release commit/tag before continuing.
rcr release --inputs .git/rcr/source-inputs.json
```

The file carries the original source/version between these commands; it is not needed for plain `rcr release`. Artifacts and diagnostics are under Git's private metadata directory. Run `git rev-parse --git-path rcr` to find it, including in linked worktrees.

## Configuration

Create `rcr.toml` at your project root only if you want to change a default. For example, `next-version = "disabled"` stops rcr from advancing the manifest after publication.

No changelog is required. Numeric releases automatically detect a supported handwritten format in the configured changelog file; if it is absent, they skip file updates and use `Release X.Y.Z.` as notes. Unknown or mixed formats stop before source edits with guidance to select a format or disable updates.

| Setting | Use It To |
| --- | --- |
| `publication = ["crates-io", "github"]` | The default: publish the crate to crates.io and create a GitHub Release. |
| `publication = ["github"]` | Create a GitHub-only source release without building or publishing a Cargo archive. |
| `publication = ["crates-io"]` | Skip GitHub Release creation; still publish to crates.io and push the Git tag. |
| `next-version = "minor"` | Start the next development version at the next minor version, `1.3.0` after `1.2.4`. `"major"` starts it at the next major version, `2.0.0`. |
| `next-version = "disabled"` | Leave the manifest at the released version. Select the next version yourself before releasing again. |
| `changelog-format = "automatic"` | Detect Keep a Changelog or Intridea, or skip a missing file; this is the numeric default. |
| `changelog-format = "keep-a-changelog"` | Require a specific handwritten format; `"intridea"` is also supported. |
| `changelog-format = "disabled"` | Leave any changelog file untouched, without detecting or validating its format. |
| `changelog-format = "github-release-notes"` | Capture GitHub's PR-based generated notes during preparation instead of using a changelog file; requires GitHub authentication. See [GitHub Release Notes](changelogs.md#github-release-notes). |
| `workflow = "semantic"` | Choose versions and notes from [commit messages](semantic.md). |
| `manifest = "crates/widget/Cargo.toml"` | Select a workspace member with an explicit version. |
| `[channels.next]` | Declare the `next` [pre-release channel](#pre-release-channels), which publishes a GitHub prerelease of every tested commit. Add `publication = ["crates-io", "github"]` to also publish each build to crates.io, and `keep = 10` to keep only the newest builds on GitHub. |
| `crates = ["widget-core"]` | Release other workspace members with the `manifest` package, under one version and tag. See [Several Crates per Release](#several-crates-per-release). |
| `default-branch = "main"` | Override automatic default-branch discovery. |
| `branches = ["main", "1-2-stable"]` | Release from these exact branches instead of only the default branch. See [Patch Branches](#patch-branches). |
| `github-repository = "acme/widget"` | Override automatic GitHub repository discovery. |
| `[[version-references]]` | Keep a version in another file, such as a constant, at the release version and then the next development version. See [Version and Release References](#version-and-release-references). |
| `[[release-references]]` | Point a snippet, such as an installation line in a README, at the latest release. See [Version and Release References](#version-and-release-references). |
| `generated-files = ["src/bindings.rs"]` | Allow crate archive files that a build generates or downloads instead of committing them. See [Archive Contents](#archive-contents). |
| `[[download]]` | Download files that other jobs, releases, or pinned URLs provide into a binary release. See [Download Files Built Elsewhere](#download-files-built-elsewhere). |

The order of `publication` doesn't matter; an empty list or a repeated destination fails. Unknown settings, invalid values, and incompatible changelog/workflow choices are rejected. Validation commands are argument arrays, not shell scripts; use an explicit shell command if you need shell syntax.

### Default Settings

You do not need to copy these into a file. Set only the values you want to change:

```toml
workflow = "numeric"
publication = ["crates-io", "github"]
manifest = "Cargo.toml"
remote = "origin"
timezone = "UTC"
changelog = "CHANGELOG.md"
changelog-format = "automatic"
next-version = "patch"
validation = [
  ["cargo", "fmt", "--all", "--", "--check"],
  ["cargo", "test", "--locked"],
  ["cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"],
]
verification-attempts = 6
verification-delay-seconds = 5
```

These are numeric defaults; branch and repository discovery need no TOML entries. `manifest` explicitly selects one package, including a workspace member. Changelog paths must stay inside the Git root without symbolic-link traversal. `artifact-directory` optionally selects storage; the global `--artifact-directory` flag overrides it. Otherwise Git's `rcr` metadata directory is used, including for linked worktrees. A configured source-tree artifact directory must already be ignored.

Numeric changelog updates default to `automatic`. Set `keep-a-changelog` or `intridea` to require one format explicitly. Automatic detection uses the configured `changelog` path and rejects empty, unknown, or mixed-format files. Optional `placeholder` and `sections` configure Keep a Changelog templates, including when detected automatically; Intridea accepts a placeholder, defaults to `- Your contribution here.`, and does not accept sections. Templates require an existing file in automatic mode. Semantic mode uses `workflow = "semantic"`, defaults to generated notes and disabled next development, and treats `automatic` as `generated`. Either mode accepts `changelog-format = "disabled"` to avoid all changelog file access while retaining numeric fallback or captured semantic release notes. Numeric mode also accepts `changelog-format = "github-release-notes"`, which captures GitHub's generated notes and never touches the changelog file. Generated, GitHub release notes, and disabled changelogs reject handwritten template settings.

`next-version` accepts `patch`, `minor`, `major`, `disabled`, or an exact increasing SemVer without build metadata. `minor` and `major` reset the lower parts, so a release of `1.2.4` or of the prerelease `1.2.0-rc.1` starts development at `1.3.0` or `2.0.0`. Numeric releases cannot decrease the original manifest version. A release version may be a [prerelease](#prerelease-versions), but never has build metadata. Verification bounds are 1–60 attempts and 0–60 seconds between absence-only retries.

### Prerelease Versions

A numeric release can publish a SemVer prerelease, such as `1.2.0-rc.1`. Set it as the manifest version, or pass it as the explicit version. rcr releases it like any other version, with these differences:

- crates.io accepts it, and Cargo does not select it for a requirement such as `1.2` unless the requirement names a prerelease.
- The tag is `v1.2.0-rc.1`. The GitHub Release is marked as a prerelease and never as the latest release, even on the default branch.
- The changelog gets a release heading for the prerelease, such as `## [1.2.0-rc.1] - 2026-11-11`, and the `[Unreleased]` or `Next` section continues after it.
- [GitHub release notes](changelogs.md#github-release-notes) start from the highest stable tag, so the notes of `1.2.0-rc.2` and of the final `1.2.0` also list the changes of `1.2.0-rc.1`.
- With `next-version = "patch"`, the next development version is the next prerelease: `1.2.0-rc.1` becomes `1.2.0-rc.2`, and a prerelease that doesn't end in a number gains one, so `1.2.0-beta` becomes `1.2.0-beta.1`. With `minor` or `major`, it is the next minor or major version instead.

To release the final version, set the manifest version to `1.2.0`, refresh `Cargo.lock`, and release as usual; or pass `1.2.0` as the explicit version. Semantic workflows release only stable versions and reject a prerelease manifest version or override. Build metadata, such as `1.2.0+build.1`, is rejected in every workflow.

### Pre-Release Channels

A channel publishes a build of every tested commit, such as `0.2.0-next.14`, without a release. Declare it in `rcr.toml`:

```toml
[channels.next]
```

Then pass the channel name as the version: `rcr release --release-version next`, or `version: next` in Actions. An empty declaration publishes GitHub prereleases only. The name has lowercase letters, digits, and hyphens, starts with a letter, and can't be a version word such as `patch`. To also publish each build to crates.io, list both destinations:

```toml
[channels.next]
publication = ["crates-io", "github"]
```

A channel always publishes GitHub prereleases, so `publication = ["crates-io"]` alone fails, and crates.io needs `crates-io` in the release `publication` too. crates.io versions are permanent: publishing every commit adds a version per commit, and nothing removes them. Prefer GitHub-only channels unless consumers need the crate from crates.io.

To keep only the newest builds on GitHub, set `keep`:

```toml
[channels.next]
keep = 10
```

After each build, rcr deletes the GitHub prereleases and tags of the channel's older builds beyond the newest 10 by version. The newest build of each base version always stays, so a build from a patch branch survives builds of a higher version, and a base never reuses a number. rcr deletes only prereleases whose tag is exactly a build of this channel, such as `v0.2.0-next.3`; releases, drafts, other channels, and other tags stay. Without `keep`, every build stays. A channel that publishes to crates.io can't set `keep`, because its permanent versions point at their build tags. If a release deletion fails after the build is published, the run fails and says so, and running it again retries. If only the tag deletion fails, the error names the tag to delete by hand, since the release is gone and a rerun no longer finds it.

A channel build differs from a release:

- Its version is the manifest version, the next release, with `-<channel>.<n>`: `0.2.0-next.14` for manifest version `0.2.0`. `<n>` is one more than the highest `v0.2.0-next.N` tag on the remote, starting at 1. Gaps don't matter. Stable tags, other channels, and prereleases such as `v0.2.0-rc.1` don't count. The manifest version must be stable and not released yet.
- rcr commits the version change on top of the tested commit and pushes only its tag, `v0.2.0-next.14`. No branch gets the commit, the changelog is untouched, and there is no next development version.
- The GitHub Release is a prerelease and never the latest release. A [binary release](#github-only-binary-releases) attaches its assets as usual, with `download` and `artifact-check-command`. A crates.io project's build attaches no files and publishes no crate, unless its channel lists `crates-io`; then rcr publishes the build's crate to crates.io and attaches it to the GitHub Release, like a release. Such a build pushes its tag before it publishes the crate, so a crates.io version always has its tag, and a rerun after a failed upload publishes the same version.
- Notes list the commits since the highest stable tag, or with `changelog-format = "github-release-notes"`, GitHub's notes since that tag. The tag keeps them.
- The tested commit may be behind the branch. A run on a non-default branch needs it in [`branches`](#patch-branches).
- A run on a commit that already has a build reconciles that build instead of numbering another, so a rerun after a failure finishes the same build. If another run pushes the same tag first, the run fails and asks for a concurrency group. If the base version is released while a build runs, the build stops before it pushes or publishes anything.

An exact version that names a build of a declared channel, such as `0.2.0-next.14`, is that channel's build and must be its next build. Any other prerelease, such as `0.2.0-rc.1`, is a [prerelease release](#prerelease-versions).

`rcr channel next` prints the next build's version, tag, and number without changing anything except fetching the channel's tags. `rcr set-version next` writes it into the manifest, `Cargo.lock`, and version references, for a job that builds release files with the build's version. Both accept a build version, such as `0.2.0-next.14`, and fail unless it is still the next build.

#### Using Pre-Release Builds

GitHub's latest release skips prereleases, so `/releases/latest` never points to a channel build. To find the newest build of the `next` channel, list the releases and keep the channel's tags:

```bash
gh release list --repo OWNER/REPO --exclude-drafts --limit 100 --json tagName,isPrerelease,createdAt --jq '[.[] | select(.isPrerelease and (.tagName | test("^v[0-9]+\\.[0-9]+\\.[0-9]+-next\\.[0-9]+$")))] | max_by(.createdAt) | .tagName'
```

The releases page, `https://github.com/OWNER/REPO/releases`, lists the builds too, marked Pre-release. Download a build's files with its tag:

```bash
gh release download v0.2.0-next.14 --repo OWNER/REPO --dir downloads
```

Each build is a tag of a commit that only changes versions on top of the tested commit, so `git checkout v0.2.0-next.14` gets its exact source.

When the channel publishes to crates.io, depend on an exact build. Cargo never selects a prerelease for a requirement such as `0.2`, so name it:

```toml
[dependencies]
widget = "=0.2.0-next.14"
```

### Several Crates per Release

To release workspace members together with one shared version, list them by package name in `crates`, beside the `manifest` package:

```toml
manifest = "widget/Cargo.toml"
crates = ["widget-core", "widget-macros"]
```

The `manifest` package names the release, its `vX.Y.Z` tag, and its GitHub Release; there is one of each for all the crates. Every listed crate must be a publishable workspace member with its own literal `version` equal to the `manifest` package's version. rcr then releases them together:

- Version edits set the release version, and later the next development version, in every crate, in the path dependency requirements on them, and in `Cargo.lock`.
- One `cargo package` invocation packages every crate, so Cargo compiles each one against the others before any of them is published. Each archive goes through the same identity, commit, and [content](#archive-contents) checks. `generated-files` applies to the `manifest` package only.
- rcr publishes the crates in dependency order, dev-dependencies included, and waits until the registry lists each one before publishing the crates that depend on it, because crates.io rejects a crate whose dependency it doesn't know yet. A crate that doesn't appear in time stops the release; run it again to continue. Crates that depend on each other in a cycle can't be released together.
- Each upload exchanges its own short-lived crates.io token and runs the authentication hooks, so every crate needs its own [trusted publisher](actions.md#configure-the-cratesio-publisher). A crate that the registry already has is reused without one.
- A retry reuses every crate that the registry already has with the same bytes and publishes the rest. A crate whose published bytes differ stops the release. When a retry finds the `manifest` archive but not another crate's archive, it packages again and keeps the archives whose bytes match.
- In GitHub Actions, the upload preserves every archive and rcr verifies them all before publication. With [`attestations: build-provenance`](actions.md#attest-build-provenance), every archive is attested.
- The final verification checks every crate.

`crates` needs the numeric workflow and crates.io publication. It doesn't work with `publication = ["github"]`, `publish-command`, or an archive override. A crate that depends on another crate of the release skips the isolated consumer check, because that dependency is not in any registry yet; Cargo's packaging has already compiled it against the others. The GitHub Release attaches only the `manifest` package's archive. To verify a crate later, run `rcr verify` with its name and archive.

### Repository Discovery

`default-branch` overrides discovery. In GitHub Actions, discovery uses `RCR_DEFAULT_BRANCH` supplied from the caller's repository metadata, then `repository.default_branch` in `GITHUB_EVENT_PATH`; otherwise it queries the configured remote's advertised HEAD. If it cannot find one, set `default-branch` explicitly. rcr never assumes the current branch is the default.

### Patch Branches

By default a release runs only from the default branch. To release a patch from a maintenance branch, list the exact branch names:

```toml
branches = ["main", "1-2-stable"]
```

Names are exact, not patterns. The list replaces the default, so include the default branch to keep releasing from it. rcr reads `rcr.toml` from the checkout, so commit the setting on every branch you release from.

rcr releases the checked-out branch when it is listed. Any other branch is refused before files are edited. The checkout must match that branch on the remote. The release commit, tag, and next development version are pushed to that branch. The default branch is not touched.

A GitHub Release created from a listed branch other than the default is not marked as the latest release, so a patch to an older line never replaces it. Releases from the default branch are unchanged. If the maintenance branch is your newest line, mark the release as latest on GitHub afterward.

`workflow = "semantic"` rejects `branches`. Semantic versions come from commit history, and a maintenance branch could select a version that belongs to a newer line.

In GitHub Actions, dispatch the release workflow from the maintenance branch, for example `gh workflow run release.yml --ref 1-2-stable`. See [Release a Patch From a Maintenance Branch](actions.md#release-a-patch-from-a-maintenance-branch).

GitHub hosting uses `GITHUB_REPOSITORY` inside github.com Actions, otherwise the configured remote URL. HTTPS, SSH (`git@github.com:owner/name.git` and `ssh://`), and Git URLs are supported. Non-GitHub remotes skip hosting. `github-repository` overrides discovery; `publication = ["crates-io"]` disables hosting even with an explicit repository. GitHub authentication uses `GH_TOKEN`, `GITHUB_TOKEN`, or local `gh` credentials. Discovery does not configure the crates.io publisher or change repository protections.

### Floating Tags

Floating tags let users refer to the latest release of a line, such as `owner/action@v1`. They are off by default:

```toml
floating-tags = ["major", "minor"]
```

`major` is the `vX` tag and `minor` is the `vX.Y` tag. List one or both, such as `["major"]`. After the release tag and the GitHub Release exist, rcr moves the listed tags to the release commit, before it prepares the next development version. They work with every `publication` and with semantic releases, and they are the only tags rcr ever moves. `vX.Y.Z` tags never change.

- A prerelease, including a channel build, moves no floating tag.
- A tag never moves backwards. When a later release of a line is tagged, its floating tag stays as it is, even if it is missing or behind. A patch release of an older line, such as `1.0.1` after `1.1.0`, moves `v1.0` and leaves `v1` alone.
- A floating tag that points at a commit without a release tag of its line stops the release before anything is published. Inspect the tag, then delete or move it yourself. Check any tags that you made by hand before you turn the option on.
- rcr moves the tags in one atomic push that expects the values it read, so a tag that changed meanwhile fails the push. Run the release again to retry.
- Removing `minor` from the list leaves the `vX.Y` tags where they are.

The release output lists the tags now at the release commit in `floating_tags`. rcr moves them on the remote only, so run `git fetch --tags --force` to update them in a local clone. Tag rules must let the release create and move these tags, see [Release Prerequisites](actions.md#release-prerequisites).

### Version and Release References

A reference is a file and a regular expression with exactly one capture group. rcr replaces the capture group with the version in every match, and a pattern that matches nothing stops the release, so a renamed file or a reworded line cannot go unnoticed:

```toml
[[version-references]]
file = "src/version.rs"
pattern = 'pub const VERSION: &str = "([^"]+)";'

[[release-references]]
file = "README.md"
pattern = 'widget = "([^"]+)"'
```

- `version-references` hold the version of the package itself. They are set to the release version in the release commit, and to the next development version in the commit that starts it.
- `release-references` point at the latest release. They are set to the release version only.

Paths are relative to the project root, without `.` or `..` parts, and must name regular files that Git tracks, so the release commit includes them. `^` and `$` match at line starts and ends, also with CRLF line endings. The capture group must take part in every match and should capture the whole version, so that running the release again changes nothing. Single-quoted TOML strings keep backslashes as they are. The edits happen before `prepare-command` and `bump-command`, and the changed files are committed with the release or next-development commit.

### Archive Contents

Before publication, rcr checks that every file in the crate archive matches Git at the release commit, byte for byte. Cargo writes `Cargo.toml`, `Cargo.lock`, and `.cargo_vcs_info.json` itself, so they are not compared. A release fails when the archive holds a file that Git doesn't track or whose bytes differ, and the error names each file.

If a build generates or downloads files that the crate ships, list them with `generated-files`. Each entry is a glob relative to the package root, where `*` stops at `/` and `**` crosses it. Entries cover only files that Git doesn't track, and each must match a file in the archive:

```toml
generated-files = ["src/bindings.rs", "data/**"]
```

Cargo marks an archive with such files as dirty. rcr accepts it only when `generated-files` is set, because the check proves that every other file matches Git. See [Archive Contents](cargo.md#archive-contents) for details.

### GitHub-Only Releases

Select this mode to release source/version metadata without crates.io:

```toml
publication = ["github"]
manifest = "crates/widget/Cargo.toml"
```

The manifest selects one package with an explicit version, including a `publish = false` member of a virtual workspace. The entire workspace must be inside the Git checkout. Commit the workspace `Cargo.lock`. Version edits keep the selected package, lockfile, and version-qualified workspace/member path references synchronized. Simple full versions with optional `=`, `^`, or `~` prefixes are supported; complex requirements fail before manifest/lock edits. Workspace-inherited versions and coordinated multi-package releases remain unsupported.

Use the existing `rcr prepare` and `rcr release` commands, or the supplied reusable workflow with its existing `config` input. Validation, version/changelog preparation, Git commits/tags, GitHub Release creation, and optional next development retain their existing settings and safety checks. Hosting is required; set `github-repository = "acme/widget"` if it cannot be discovered. No Cargo archive is built, checked, authenticated, uploaded, or verified against a registry. Without asset configuration, no product asset is uploaded; GitHub's automatic source archives are unaffected.

The engine retains a real Git recovery bundle and explicit source inputs. Actions independently verifies the uploaded bundle/input bytes and run/attempt before pushing. The JSON result has null `archive`/`checksum` and an explicit `bundle` path. Final verification reads GitHub metadata and the remote tag against the captured release commit, not the advanced manifest or HEAD, and reports `{"status":"hosted","commit":"..."}`.

Authenticate GitHub and Git push access only. No Cargo token or OIDC exchange is used. Callers of the reusable workflow and custom composite-action jobs can omit `id-token: write` for GitHub-only releases, unless they set `attestations`. Manual/default-branch, hosted-runner, release-environment, and serialized-execution requirements are unchanged.

Publish commands and nonempty archive overrides (including inherited `CRATE_ARCHIVE`) are rejected. Without asset configuration, standalone `verify --archive` remains registry-only. On partial failure, inspect remote commits/tags and GitHub Releases before retrying with the original `--inputs`. Matching metadata is reusable; conflicting release metadata is never patched or overwritten. A Git push or hosted release may succeed before later failure.

### GitHub-Only Binary Releases

Optionally add project-owned packaging, checking, and asset selection to a GitHub-only release:

```toml
publication = ["github"]
manifest = "crates/widget/Cargo.toml"
package-command = ["cargo", "xtask", "package"]
artifact-check-command = ["cargo", "xtask", "artifact-check", "--package-dir", "{artifact-directory}"]
assets = ["target/package/installer.tar.gz", "target/package/SHA256SUMS"]
validation = [["cargo", "test", "--locked", "--workspace"]]
```

These are trusted project commands, not built-in packaging conventions: the example assumes your `xtask artifact-check` accepts `--package-dir`. Both commands run from the repository root. Packaging runs only after the prepared release commit. Each repository-relative glob must match at least one regular file; symbolic links, duplicate basenames, and recovery-file collisions are rejected. Files are copied unchanged into private retained storage, alongside a `<name>-<version>.assets.json` inventory binding the product/version, prepared source commit, filenames, sizes, and SHA-256 digests. The inventory is itself a release asset; archives and installer formats remain entirely project-owned.

The checker must exercise those retained files, not rebuild them or silently use the original output directory. `{artifact-directory}` in command arguments expands to retained storage; `RCR_ASSET_DIRECTORY` also supplies that absolute path. `{release-version}` and `{release-commit}` supply the captured artifact identity, also available as `RCR_RELEASE_VERSION` and `RCR_RELEASE_COMMIT`. Checkers must use this released identity rather than the advanced development manifest when comparing versions. Packaging receives captured `SOURCE_DATE_EPOCH`. Verification runs before tagging and again when reusing retained assets, and detects any checked-file mutation. Commands must not leave source changes. Binary `--archive` overrides are unsupported; retries use retained inventories and explicit captured source inputs.

Use the existing `prepare`, `release`, and Actions entry points. GitHub publication requires the same independently downloaded, run/attempt-bound durable recovery artifact, now including every selected asset and its inventory. No registry authentication hooks run. The engine atomically pushes the release commit/tag, publishes only missing matching GitHub assets, independently verifies them, then prepares the optional next development version. An existing asset or hosted source/notes conflict stops rather than replacing published content; after an ambiguous upload, explicitly retry only after reconciliation. No automatic upload retries occur.

One product is versioned, not the whole workspace. Its explicit manifest version and local Cargo.lock identity/dependency references are updated together with version-qualified path references to that product in workspace member manifests, target-specific dependency tables, and `[workspace.dependencies]`. Simple full-version requirements with optional `=`, `^`, or `~` are supported; complex requirements and inherited package versions fail closed.

For read-only historical checks, use `rcr verify --name widget --release-version 0.1.0 --archive PATH/widget-0.1.0.assets.json` with `publication = ["github"]` and `github-repository` configured. Keep the inventory beside its assets. This checks released GitHub bytes and source identity without discovering the current manifest or advancing HEAD.

### Container Images

A GitHub release can also publish container images to one or more registries. Add `container` to `publication`, select the image files with `assets`, and describe each repository in a `[[container]]` table:

```toml
publication = ["github", "container"]
package-command = ["cargo", "xtask", "package"]
assets = ["target/package/*"]

[[container]]
registry = "ghcr.io"
repository = "owner/widget"
images = ["*-linux-amd64.tar.gz", "*-linux-arm64.tar.gz"]

[[container]]
registry = "widget.azurecr.io"
repository = "widget"
images = ["*-linux-amd64.tar.gz", "*-linux-arm64.tar.gz"]
auth = "variables"
username-variable = "ACR_USERNAME"
token-variable = "ACR_TOKEN"
```

Each `images` pattern is a glob for the name of a retained asset, so the registry gets the files that your `package-command` built and your `artifact-check-command` checked. Each file is one platform's image, as `docker save` or `podman save --format docker-archive` writes it. A repository gets one index of all its files, so a pull picks the image for the machine. Two files for one platform are an error, and so is a table that matches no file.

`auth` is `github-token`, the default, or `variables`. `github-token` logs in as `GITHUB_ACTOR` with `GH_TOKEN` or `GITHUB_TOKEN`, which is what `ghcr.io` accepts for the repository's own packages. It is valid only when `registry` is `ghcr.io`, in any letter case and without a port, so that no other registry receives the GitHub token. Any other registry must use `variables`, and rcr rejects the configuration before it runs anything otherwise. `variables` reads the user name and the password or token from the environment variables that `username-variable` and `token-variable` name. When the variables aren't set, rcr tries the registry without credentials, which a push refuses.

The images are published after the GitHub Release. Publishing reads every tag back before it returns, and a GitHub-only release reads the images again when it verifies. A stable version takes three tags in each repository: the version, `major.minor`, and `latest`. `major.minor` and `latest` stay where they are when the repository already holds a higher version, so releasing a patch to an older line doesn't move them. A version with a suffix, such as `1.2.0-rc.1`, and a [channel](#pre-release-channels) build take no tags, so they publish no image and their preparation doesn't read the registry. A tag that holds a published version is never replaced.

The repositories are independent. If one fails, rcr still tries the others and then fails the release step with the name of each that failed. Run the release again to complete them: rcr writes only what a repository lacks. A dry run, and `rcr prepare`, read the images and each repository's tags without writing, so they find an unreadable image, a table that matches no file, an unreachable registry, or a version tag that already holds a different index. It can't prove that a token may push. The first release is the end-to-end test of that, and of the package's visibility on the registry.

### Download Files Built Elsewhere

A binary release can include files that rcr doesn't build: binaries that other jobs built on Windows or macOS runners, assets of an earlier release, or a pinned file from the web. List them in `download`, and rcr downloads them right before `package-command`, after the release commit. Each entry names one source and an `into` directory:

```toml
publication = ["github"]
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

With `download`, `package-command` is optional: without one, `assets` selects the downloaded files as they are. With one, it runs after the downloads, so it can repackage them or add files it builds. `artifact-check-command` still checks every retained file.

| Setting | Downloads |
| --- | --- |
| `artifact` | Every artifact of the current GitHub Actions run whose name matches, a name or a glob, in which `*`, `?`, `[`, and `{` are glob characters. Each ZIP is extracted into `into`. rcr's own `rcr-release-*` and `rcr-diagnostics-*` artifacts never match. The run must have at least one match, none expired, and no two with the same name. |
| `release` and `asset` | Every uploaded asset of this repository's published release with that tag whose name matches `asset`, a name or a glob. There must be at least one match. |
| `url`, `sha256`, and `name` | One HTTPS file, saved as `name`, which defaults to the URL's last path segment. The download fails unless its SHA-256 equals `sha256`. |

Before downloading anything, rcr checks that every `into` is a repository-relative directory that Git ignores, such as one under `target/`, and that it is empty or doesn't exist yet. Files land under it unchanged. Two downloads that produce the same path fail rather than replace each other, and a ZIP entry that isn't a regular file or that leaves its directory is rejected. Artifact downloads use `GITHUB_TOKEN`. Release downloads use `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth`. Both check GitHub's size and SHA-256 digest when GitHub provides one. Neither the token nor any other credential reaches a signed storage location or a `url` download, and redirects must stay on HTTPS.

Artifact downloads work only inside GitHub Actions and need the `actions: read` permission that the release job already has. The earlier jobs build the dispatched commit, before rcr's release commit, so release the version already in your manifest, and don't let their files depend on what rcr edits, such as the changelog. rcr retains and checks the downloaded files like any other asset, but can't prove which source an earlier job built them from. A retry in the same attempt reuses the retained assets and downloads nothing again; a new attempt downloads again, and a failed download leaves files that you remove before retrying in the same checkout. See [Release Files Built by Other Jobs](actions.md#release-files-built-by-other-jobs) for a workflow.

## Project Runners

Use a project runner only when you need custom Rust hooks or providers. A binary can call `cli::main_with(|workflow| { /* register hooks/providers */ Ok(()) })` from `main`; library callers can use `cli::run_with(cli, &configure)`. This keeps stock parsing, configuration, JSON output, and Actions artifact verification.

Select it in `rcr.toml`:

```toml
runner = ["cargo", "run", "--locked", "--quiet", "--example", "release", "--"]
```

Alternatively, supply JSON argv through `RCR_RUNNER` or the Action's `runner` input; environment selection takes precedence. The CLI forwards arguments directly without a shell. The runner must print one JSON result and send progress to stderr. Call `main_with` or `run_with`, not ordinary `cli::run`, to avoid recursive dispatch. The configuration closure also runs during Actions preparation/publication.

Use the [custom hook implementations](releases.md#edit-a-file-in-a-hook) inside the configuration closure, obtaining the root from `workflow.components.package.root()`. Runners are trusted source code with release authority; do not remove artifact checks or weaken validators.

## Advanced Command Reference

To install a reviewed checkout instead of a published crate, use `cargo install --locked --path .`.

`prepare` and `release` accept `--release-version`, optional `--archive`, `--inputs`, and `--save-inputs`. An explicit nonempty archive wins over nonempty `CRATE_ARCHIVE`; empty values behave as unset. An invalid archive fails instead of silently rebuilding. Otherwise a matching retained archive is reused before building. Next-development validation removes inherited `CRATE_ARCHIVE`.

`verify` requires `--name`, `--release-version`, and `--archive`. It compares that explicit identity and archive with registry metadata and downloaded bytes. It needs no Git repository or current manifest, writes no receipts, and does not authenticate for publication. Release-only flags are rejected. With `--attestations build-provenance`, it also runs `gh attestation verify FILE --repo OWNER/REPO` for the archive or for every binary asset and inventory beside it, and fails on the first file without a valid [build provenance attestation](actions.md#attest-build-provenance).

JSON key order is not guaranteed. Workflow phases and validation commands run in their configured order; repeated commands are not deduplicated.

## Captured Source Inputs

These are only needed when deliberately splitting preparation and publication; Actions manages them for you.

`--save-inputs` writes the original source/version to a private JSON file before preparation edits. It contains source identity/date, any explicit override, semantic decisions, and optional generated release notes, never credentials or workflow progress. Keep it under Git metadata or outside the checkout. Identical existing data is reusable; conflicting contents or symbolic-link destinations are rejected.

Pass the same file with `--inputs` for publication. rcr rechecks source ancestry, timestamp, identity, tags, and actual outputs; it does not restore progress from a receipt or reanalyze semantic commits against a newly created tag. A conflicting version override fails. Failed validation leaves edits for inspection and deliberate repair.

In Actions, inputs are bound to repository/workflow/run/attempt. A new run or attempt cannot automatically resume an old file. The hidden `--github-artifact-id` selects a stored upload whose metadata and bytes must match before publication; an ID or successful upload step alone is not proof.

The composite action calls `rcr actions guard`, `setup`, `preflight`, `prepare`, and `release` internally. They require manual hosted execution on the default branch or a branch listed in `branches`, use Git's rcr directory, and write outputs to `GITHUB_OUTPUT`. They honor `RCR_CONFIG`; preflight and preparation also read `RCR_VERSION`, preflight reads `RCR_PUBLISH_COMMAND`, and release reads `RCR_ARTIFACT_ID` and the saved inputs. Use the supplied Actions integration rather than assembling these internal commands yourself.

## Isolated Tests

The hidden `--test-registry DIRECTORY` option explicitly selects the filesystem publication adapter for shared source/installed executable fixtures. It never discovers production credentials or sends registry requests, is never automatically selected, and is not a production registry configuration option. It suppresses production GitHub hosting and configured production publish commands; only an explicitly supplied `RCR_PUBLISH_COMMAND` can select an isolated command override in this mode. `--test-host DIRECTORY` additionally selects filesystem hosting; GitHub-only fixtures need this host without any test registry. Read-only verification requires that test registry directory to exist. `--test-artifact-api URL` requires either the test registry or GitHub-only mode with the test host and accepts only a bare literal loopback origin with a fixed dummy token; it never uses production credentials. Real upload-protocol tests independently prove byte-for-byte HTTP publication at a loopback boundary.

PR-note fixtures also supply `--test-github-api URL`, which uses the hosting client's literal-loopback and fixed-token policy. Simulated publication with GitHub release notes requires this explicit endpoint and a configured `github-repository`; it never falls back to the real GitHub API.
