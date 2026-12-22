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

Releasing from GitHub Actions needs a Cargo project on GitHub and nothing installed locally; the workflow installs `rcr` for you. To run `rcr` on your machine, install it with Rust 1.99.1 or later:

```sh
cargo install --locked rust-crate-release --version 0.5.0
```

## Usage

No `rcr.toml` or changelog is required. Set up the workflow and trusted publisher once; after that, run the workflow when you are ready to release.

For a GitHub Release without crates.io publication, set `publication = ["github"]` in `rcr.toml` and skip the first-publication and trusted-publisher steps below. Private packages are supported; no crate is built, and product assets are optional. See [GitHub-Only Releases](docs/cli.md#github-only-releases) and [SDK Migration](UPGRADING.md).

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
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.5.0
    with:
      tool-ref: v0.5.0
```

Commit this file and `Cargo.lock` to your default branch, even for a library. The workflow installs rcr and Rust for you.

### 2. First-Time Release

**Skip this step if your crate is already on crates.io.** crates.io accepts a trusted publisher only for an existing crate, so reserve the name first. With `rcr` 0.6.0 or later, create a short-lived [API token](https://crates.io/settings/tokens/new) with the `publish-new`, `yank` and `trusted-publishing` scopes, save it in `~/.config/crates-io/token`, and run from your project root:

```sh
rcr bootstrap --dry-run
rcr bootstrap
```

**This publishes an empty `0.0.0` placeholder** under your crate's name, yanks it, and does step 3's crates.io part. Your first workflow release then publishes the version in `Cargo.toml`, such as `0.1.0`. Revoke the token afterward. See [First-Time Publication](docs/actions.md#publish-a-new-crate-once) for details, and for publishing the first version with Cargo instead.

### 3. Enable Trusted Publishing

In your GitHub repository's **Settings > Environments**, create `release` and allow deployments from your default branch. Unless you ran `rcr bootstrap`, on crates.io, open your crate's **Settings > Trusted Publishing**, click **Add**, select **GitHub**, and enter:

| Field | Value |
| --- | --- |
| Repository owner | Your GitHub user or organization, for example `acme`. |
| Repository name | Your project's repository, for example `widget`. |
| Workflow filename | `release.yml` |
| Environment name (optional) | `release` |

Click **Add** to save. Enter `release` even though crates.io labels the environment optional. No Cargo-token secret or extra authentication action is needed.

The workflow must be allowed to push commits to your default branch and create `vX.Y.Z` tags. **A rule requiring pull requests blocks these pushes**, even with `contents: write`. Review [branch-protection requirements](docs/actions.md#configure-github) before releasing; publication can succeed before a blocked push fails.

### 4. Update Changelog

**Skip this step if you do not keep a changelog.** By default, rcr detects Keep a Changelog or Intridea format in `CHANGELOG.md`. If the file is absent, it skips file updates and uses `Release X.Y.Z.` as numeric release notes. No configuration is needed.

Add meaningful release notes to the `[Unreleased]` section of `CHANGELOG.md` before each release:

```markdown
# Changelog

## [Unreleased]

### Added

- Add widget serialization.
```

rcr detects this Keep a Changelog format, gives the notes a version and date, then creates a fresh `[Unreleased]` section for your next changes. Unknown or mixed formats stop with configuration guidance before release edits. To generate GitHub's PR-based release notes without a changelog file, set `changelog-format = "github-release-notes"` in `rcr.toml`. This option requires GitHub authentication during preparation. Other formats and generated notes are covered in [Changelogs](docs/changelogs.md).

### 5. Make a Release

Merge your changes onto the default branch, including release notes if changelog updates are enabled. On GitHub, select **Actions > Release > Run workflow**, choose the default branch, and click **Run workflow**.

Alternatively, dispatch with the GitHub CLI, replacing the repository and branch with yours:

```sh
gh workflow run release.yml --repo acme/widget --ref main
```

**This publishes the version in `Cargo.toml`.** For example, with `0.1.1` in the manifest, rcr publishes `0.1.1`, pushes tag `v0.1.1`, creates a GitHub Release, then commits and pushes `0.1.2` for development. To make a minor or major release instead, change the manifest version and refresh `Cargo.lock` before running the workflow.

Check the run's summary and your crate on crates.io. If a release fails, [check what completed before retrying](docs/recovery.md); a failed workflow may already have published the version.

## Configuration

`rcr.toml` is optional. rcr discovers your default branch and GitHub repository automatically.

Create `rcr.toml` only to override defaults. For example, to publish to crates.io without a GitHub Release, and skip next-development preparation:

```toml
publication = ["crates-io"]
next-version = "disabled"
```

See [CLI and Configuration](docs/cli.md#configuration) for all settings, including [floating tags](docs/cli.md#floating-tags) such as `v1` and `v1.2`.

## Extending the Workflow

For custom before/after release behavior, including editing files, see [Custom Hooks](docs/releases.md#custom-hooks). Use [CLI and Configuration](docs/cli.md) for local commands and overrides, or [Semantic Releases](docs/semantic.md) to choose versions from commit messages. To release patches from a maintenance branch, see [Patch Branches](docs/cli.md#patch-branches).

For private Cargo products distributed as installers or archives rather than registry crates, see [GitHub-Only Binary Releases](docs/cli.md#github-only-binary-releases). To publish container images to one or more registries with a release, see [Container Images](docs/cli.md#container-images).

## Documentation

- [GitHub Actions and Trusted Publishing](docs/actions.md): permissions, troubleshooting, and customization.
- [CLI and Configuration](docs/cli.md): local commands and every `rcr.toml` setting.
- [Release Workflows](docs/releases.md), [Typed Workflows](docs/workflows.md), and [Release Providers](docs/providers.md): hooks and the Rust API.
- [Changelog Editing](docs/changelogs.md) and [Semantic Release Analysis](docs/semantic.md): changelog formats and versioning.
- [Cargo Packages and Registries](docs/cargo.md) and [GitHub Release Hosting](docs/hosting.md): what is published and where.
- [Diagnostics and Recovery](docs/recovery.md): checking and retrying a failed release.
- [Upgrading](UPGRADING.md): migration steps between versions, including from the SDK.

## Contributing

See [Contributing](CONTRIBUTING.md), [Design](DESIGN.md), [Releasing](RELEASING.md), [Upgrading](UPGRADING.md), [Agent Instructions](AGENTS.md), and the [Changelog](CHANGELOG.md).

## License

Distributed under the [MIT License](https://github.com/dblock/rust-crate-release/blob/master/LICENSE).
