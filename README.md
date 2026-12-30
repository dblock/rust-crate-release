<img src="assets/rust-crate-release.svg" alt="An open Cargo crate with an upward release arrow" width="160" height="160"> <!-- rumdl-disable-line MD033 MD041 -->
<!-- Logo-first layout and explicit image sizing are intentional. -->

# Rust Crate Release

[![Crates.io](https://img.shields.io/crates/v/rust-crate-release.svg)](https://crates.io/crates/rust-crate-release) [![Test](https://github.com/dblock/rust-crate-release/actions/workflows/test.yml/badge.svg)](https://github.com/dblock/rust-crate-release/actions/workflows/test.yml) [![Coverage](https://coveralls.io/repos/github/dblock/rust-crate-release/badge.svg?branch=master)](https://coveralls.io/github/dblock/rust-crate-release?branch=master) [![Lint](https://github.com/dblock/rust-crate-release/actions/workflows/lint.yml/badge.svg)](https://github.com/dblock/rust-crate-release/actions/workflows/lint.yml) [![Package](https://github.com/dblock/rust-crate-release/actions/workflows/package.yml/badge.svg)](https://github.com/dblock/rust-crate-release/actions/workflows/package.yml)

**Release your Rust crate from GitHub Actions without maintaining custom release scripts or storing a crates.io token.**

Implements [Releases as Code](https://code.dblock.org/2026/11/12/releases-as-code.html) for Rust crates. You start a GitHub Actions workflow, and it:

- tests your project,
- publishes the crate to crates.io,
- updates the changelog (optional),
- creates a Git tag and a GitHub Release,
- prepares the next development iteration.

See also [npm-package-release](https://github.com/dblock/npm-package-release), [ruby-gem-release](https://github.com/dblock/ruby-gem-release), [nuget-package-release](https://github.com/dblock/nuget-package-release), [swift-package-release](https://github.com/dblock/swift-package-release), and the [shared conventions and feature map](https://github.com/dblock/releases-as-code).

## Installation

Releasing from GitHub Actions needs only a Cargo project on GitHub, because the workflow installs `rcr`. To run `rcr` on your machine, install it with Rust 1.99.1 or later:

```sh
cargo install --locked rust-crate-release --version 0.9.1
```

## Usage

No `rcr.toml` or changelog is required. Set up the workflow and trusted publisher once, then run the workflow to release.

To release on GitHub without crates.io, also for a private package, set `destinations = ["github"]` in `rcr.toml` and skip step 2 and the crates.io publisher in step 3. See [GitHub-Only Releases](docs/cli.md#github-only-releases).

### 1. Add the Release Workflow

Add `.github/workflows/release.yml` to your Cargo project:

```yaml
name: Release

on:
  workflow_dispatch:

permissions:
  actions: read
  contents: write
  id-token: write

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.9.1
    with:
      tool-ref: v0.9.1
```

Commit this file and `Cargo.lock` to your default branch, even for a library.

### 2. First-Time Release

**Skip this step if your crate is already on crates.io.** crates.io trusts a publisher only for an existing crate, so reserve the name first. With `rcr` 0.6.0 or later, create a short-lived [API token](https://crates.io/settings/tokens/new) with the `publish-new`, `yank` and `trusted-publishing` scopes, save it in `~/.config/crates-io/token`, and run from your project root:

```sh
rcr bootstrap --dry-run
rcr bootstrap
```

**This publishes an empty `0.0.0` placeholder** under your crate's name, yanks it and does step 3's crates.io part. Revoke the token afterward. Your first workflow release publishes the version in `Cargo.toml`. See [First-Time Publication](docs/actions.md#publish-a-new-crate-once) for details, including publishing the first version with Cargo.

### 3. Enable Trusted Publishing

In your GitHub repository's **Settings > Environments**, create `release` and allow deployments from your default branch. Unless you ran `rcr bootstrap`, on crates.io open your crate's **Settings > Trusted Publishing**, click **Add**, select **GitHub**, and enter:

| Field | Value |
| --- | --- |
| Repository owner | Your GitHub user or organization, for example `acme`. |
| Repository name | Your project's repository, for example `widget`. |
| Workflow filename | `release.yml` |
| Environment name (optional) | `release` |

Click **Add** to save. Enter `release` even though crates.io labels the environment optional. No Cargo token secret or authentication action is needed.

The workflow pushes commits to your default branch and creates `vX.Y.Z` tags. **A rule requiring pull requests blocks these pushes**, even with `contents: write`, and a crate can be published before a blocked push fails. Check [branch rules](docs/actions.md#configure-github) before releasing, or, from 0.9.0, release [through a pull request](docs/cli.md#releases-through-pull-requests) or with [only a tag](docs/cli.md#tag-only-releases).

### 4. Update Changelog

**Skip this step if you do not keep a changelog.** The notes are then `Release X.Y.Z.`. Otherwise, add release notes to `CHANGELOG.md` before each release:

```markdown
# Changelog

## [Unreleased]

### Added

- Add widget serialization.
```

rcr detects Keep a Changelog or Intridea format, dates the notes and starts a new section. For other options, including GitHub's generated release notes, see [Changelogs](docs/changelogs.md).

### 5. Make a Release

Merge your changes and release notes to the default branch. Then choose **Actions > Release > Run workflow** on GitHub, or run:

```sh
gh workflow run release.yml --repo acme/widget --ref main
```

**This publishes the version in `Cargo.toml`.** With `0.1.1` there, rcr publishes `0.1.1`, pushes tag `v0.1.1`, creates a GitHub Release, then commits `0.1.2`. For a minor or major release, change the version and refresh `Cargo.lock` first.

If a release fails, [check what completed before retrying](docs/recovery.md), because the version may already be published.

## Configuration

`rcr.toml` is optional. For example, to publish to crates.io without a GitHub Release or a next development version:

```toml
destinations = ["crates-io"]
next-version = "disabled"
```

See [CLI and Configuration](docs/cli.md#configuration) for all settings, including [floating tags](docs/cli.md#floating-tags) such as `v1` and `v1.2`.

## Features

- [Trusted Publishing](docs/actions.md#configure-the-cratesio-publisher) publishes to crates.io without a stored token, and [`rcr bootstrap`](docs/cli.md#new-crate-setup) sets up a new crate.
- [Changelogs](docs/changelogs.md) in Keep a Changelog or Intridea format, or the notes that GitHub generates, become the notes of the release.
- [Dry Runs](docs/actions.md#dry-run-a-release) check a release without publishing it. From 0.10.0, a tag-only release or a channel build can [release the commit](docs/actions.md#release-an-earlier-commit) that a dry run checked.
- [Release Approval](docs/actions.md#require-approval-for-a-release) waits for a reviewer. From 0.10.0, it can hold releases but not dry runs.
- [Recovery](docs/recovery.md) continues a failed release without publishing twice.
- [Several Crates per Release](docs/cli.md#several-crates-per-release) share one version.
- [Version and Release References](docs/cli.md#version-and-release-references) keep the version in other files current, from 0.8.0 also with globs.
- [Markdown Section Editing](docs/changelogs.md#rust-api) changes one section of a file from Rust.
- [Next Development Version](docs/cli.md#next-version) is set after a release, or turned off.
- [Releases Through Tags and Pull Requests](docs/cli.md#releases-through-pull-requests) do not push to the release branch. From 0.9.0, a release can open a pull request with its version and changelog, or push [only its tag](docs/cli.md#tag-only-releases).
- [Floating Tags](docs/cli.md#floating-tags), such as `v1` and `v1.2`, follow the latest release.
- [Semantic Releases](docs/semantic.md) choose versions from commit messages.
- [Maintenance Branches](docs/cli.md#patch-branches) release patches of older versions.
- [Prerelease Versions](docs/cli.md#prerelease-versions), such as `1.0.0-rc.1`, are marked as prereleases.
- [Prerelease Channels](docs/cli.md#pre-release-channels) publish a build of every tested commit.
- [GitHub-Only Releases](docs/cli.md#github-only-releases) skip crates.io.
- [Release Assets](docs/cli.md#github-only-binary-releases), such as installers or archives, are attached to a GitHub-only release.
- [Files Built Elsewhere](docs/cli.md#download-files-built-elsewhere), in other jobs, in earlier releases or on the web, become part of a binary release.
- [Archive Checks](docs/cli.md#archive-contents) compare the files in the crate with Git before it is published.
- [Container Images](docs/cli.md#container-images) publish to registries with a release.
- [Build Provenance](docs/actions.md#attest-build-provenance) can sign crates, release files and container images.
- [SBOMs](docs/cli.md#sbom) list what is in a release. rcr uses yours or generates one for a crate, and from 0.8.0 also for container images and binary assets. It attaches the SBOM to the GitHub Release, and can [sign it](docs/actions.md#attest-an-sbom) for every published file and image.
- [Verification](docs/cli.md#verify-options) checks a published release, and can check its signatures and its SBOM.
- [Hooks](docs/releases.md#custom-hooks) and [Project Commands](docs/actions.md#customize-release-phases) run your code before or after release steps, or replace validation and the registry upload.
- [Testing a Release](docs/releases.md#test-a-consumer-release) runs a whole release against a temporary repository and a local registry.
- [Pinned Runners and Containers](docs/actions.md#run-on-a-pinned-runner-or-container) choose where the release job runs.
- [Custom Jobs](docs/actions.md#custom-jobs-with-the-composite-action) use the composite action in your own workflow.

## Documentation

- [GitHub Actions and Trusted Publishing](docs/actions.md): permissions, troubleshooting, and customization.
- [CLI and Configuration](docs/cli.md): local commands and every `rcr.toml` setting.
- [Release Workflows](docs/releases.md), [Typed Workflows](docs/workflows.md), and [Release Providers](docs/providers.md): hooks and the Rust API.
- [Changelog Editing](docs/changelogs.md) and [Semantic Release Analysis](docs/semantic.md): changelog formats and versioning.
- SBOMs: [configure or generate one](docs/cli.md#sbom), [sign it](docs/actions.md#attest-an-sbom), and [verify it](docs/cli.md#verify-options).
- [Cargo Packages and Registries](docs/cargo.md) and [GitHub Release Hosting](docs/hosting.md): what is published and where.
- [Diagnostics and Recovery](docs/recovery.md): checking and retrying a failed release.
- [Upgrading](UPGRADING.md): migration steps between versions.

## Contributing

See [Contributing](CONTRIBUTING.md), [Design](DESIGN.md), [Releasing](RELEASING.md), [Upgrading](UPGRADING.md), [Agent Instructions](AGENTS.md) and the [Changelog](CHANGELOG.md).

## License

Distributed under the [MIT License](https://github.com/dblock/rust-crate-release/blob/master/LICENSE).
