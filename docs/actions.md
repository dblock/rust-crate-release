# GitHub Actions and Trusted Publishing

Set up with [README Usage](../README.md#usage) first. This page covers permissions, troubleshooting and customization. Examples use crate `widget`, repository `acme/widget` and branch `main`.

## Prepare Your Project

Commit `Cargo.toml` with the version to release, `Cargo.lock` and the caller workflow to the default branch. Run `cargo generate-lockfile` if there is no lockfile, also for a library. No local rcr or `rcr.toml` is needed.

For a workspace member, set `manifest = "path/to/member/Cargo.toml"` in `rcr.toml`. It needs its own explicit version. To release other members with it, see [Several Crates per Release](cli.md#several-crates-per-release).

A changelog is optional. If you keep one, add release notes before releasing, because empty notes are rejected. See [Changelog Editing](changelogs.md).

The workflow runs formatting, tests and Clippy before publishing. Use [`setup-command`](#customize-release-phases) to install what your project needs.

## GitHub-Only Releases

To skip crates.io, set `destinations = ["github"]`, as in [GitHub-Only Releases](cli.md#github-only-releases), and skip the crates.io setup below. Everything else here applies, and you can omit `id-token: write` unless you set [`attestations`](#attest-build-provenance).

## Publish a New Crate Once

**Skip this section if your crate is already published.** crates.io needs an API token for the first publication, and accepts a [trusted publisher](https://crates.io/docs/trusted-publishing) only for an existing crate. The workflow supports trusted publishing only, so do not add a Cargo token secret to it.

### Reserve the Name

`rcr bootstrap`, from 0.6.0, reserves the name and [trusts the release workflow](#configure-the-cratesio-publisher):

1. Sign in to crates.io with GitHub and verify your email under [Account Settings](https://crates.io/settings/profile).
2. Create a short-lived [API token](https://crates.io/settings/tokens/new) with the `publish-new`, `yank` and `trusted-publishing` scopes, restricted to your crate name. Save it in `~/.config/crates-io/token`, set `CRATES_IO_TOKEN` or pass `--token-file`.
3. Set `license` in `Cargo.toml`, then run `rcr bootstrap --dry-run` to see the placeholder, the Cargo commands and the publisher.
4. Run `rcr bootstrap`, then revoke the token.

It publishes an empty library, version `0.0.0`, and yanks it. A yanked version stays on crates.io and keeps the name yours, and new projects do not select it. Keep your intended first version, such as `0.1.0`, in `Cargo.toml`. The release workflow publishes it. Do not create a Git tag or GitHub Release for the placeholder, and reserve only names you are about to use, since [crates.io policies](https://crates.io/policies) forbid squatting.

rcr refuses a crate whose `publish` setting excludes crates.io, and a name that exists. `rcr reserve` only publishes the placeholder, with a `publish-new` and `yank` token or your `cargo login`.

If something fails:

- Trusting fails: the name stays reserved. Fix the cause and run `rcr trust`.
- Yanking fails, or `cargo publish` fails after the upload: run the printed `cargo yank` command.
- Do not press Ctrl-C while Cargo waits for the index, although Cargo offers it, because rcr then never yanks. If you did, run `cargo yank --version 0.0.0 <name>` and `rcr trust`.

### Publish the First Version with Cargo

To publish your first real version by hand instead:

1. Verify your crates.io email, as in Cargo's [first-publication prerequisites](https://doc.rust-lang.org/cargo/reference/publishing.html#before-your-first-publish).
2. Create a short-lived [API token](https://crates.io/settings/tokens) with `publish-new`, restricted to your crate name.
3. Commit the version, `Cargo.lock` and source. Run `cargo login`, paste the token only at Cargo's prompt, then run `cargo publish --locked --dry-run`.
4. Inspect the result and archive, then run `cargo publish --locked`.
5. Run `cargo logout`, even after a failure, and revoke the token. Before retrying a failed upload, check whether the version reached crates.io.
6. Set the next version, such as `0.1.1` after `0.1.0`, run `cargo check` to refresh `Cargo.lock`, add release notes and commit. Cargo creates no tag, so tag the published commit `v0.1.0` yourself if you want it.
7. [Configure trusted publishing](#configure-the-cratesio-publisher).

Never put the token in a command, shell history, Git or GitHub secrets.

## Configure GitHub

In **Settings > Environments**, create `release` and allow deployments from your default branch. Add required reviewers if you like.

The workflow pushes a release commit and `vX.Y.Z` tag, then a development commit, with no pull request. With [`floating-tags`](cli.md#floating-tags), it also force-pushes `vX` or `vX.Y`. Your branch and tag rules must allow these, because `contents: write` does not bypass them.

**A default branch that requires pull requests blocks the release push.** Without a bypass for the workflow, there are two ways to keep the requirement. [Release through a pull request](#release-through-a-pull-request), or use a [tag-only release](cli.md#tag-only-releases), which leaves the branch alone. You can also remove the requirement, which lets other writers push directly too. Keep force-push and deletion protections. Status check, signing, push restriction and tag rules must also allow the release commits and tags. Check this before releasing: a crate can be published before a blocked push fails. rcr never changes repository protections.

To require approval for some runs only, such as releases but not dry runs, [use another environment](#require-approval-for-a-release) for them.

Organization policies must allow the workflow and its actions. No Cargo token secret, personal access token or `secrets: inherit` is needed.

### Release Through a Pull Request

With [`branch-updates = "pull-request"`](cli.md#releases-through-pull-requests) in `rcr.toml`, the workflow pushes only the tag, and opens a pull request for the version and changelog:

1. Grant `pull-requests: write` in your release workflow, beside the other permissions.
2. In **Settings > Actions > General**, turn on **Allow GitHub Actions to create and approve pull requests**. An organization can forbid it.
3. Run the workflow as usual, then review and merge the pull request `Release X.Y.Z`.

Your rules must still allow the workflow to create the tag and `release/` branches. When a rule requires status checks on `release/` branches, turn on **Do not require status checks on creation** in it.

**GitHub holds the CI of this pull request**, because the job's token opens it, until someone approves its runs.

If your organization does not let Actions create pull requests, use a [tag-only release](cli.md#tag-only-releases), which needs neither the permission nor the setting.

### Require Approval for a Release

Required reviewers on `release` hold every run, including dry runs and [channel builds](#pre-release-channel-builds). From 0.10.0, the `environment` input chooses the environment. In this caller workflow, every run waits except a dry run:

```yaml
on:
  workflow_dispatch:
    inputs:
      dry-run:
        description: Rehearse without publishing
        required: false
        default: false
        type: boolean

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.10.0
    with:
      tool-ref: v0.10.0
      dry-run: ${{ inputs.dry-run }}
      environment: ${{ inputs.dry-run && 'release' || 'versioned-release' }}
```

**Create the environment before you name it.** GitHub creates a missing environment without any protection, and rcr does not check it, so a release would run without approval. On the Free, Pro and Team plans, GitHub offers required reviewers only for public repositories.

1. In **Settings > Environments**, which needs admin access, create `versioned-release`.
2. Add the required reviewers, and turn on **Prevent self-review**.
3. Turn off **Allow administrators to bypass configured protection rules**.
4. Allow deployments from your release branches only.
5. Leave `release` without required reviewers.
6. If you publish to crates.io, add a [trusted publisher](#configure-the-cratesio-publisher) with the environment `versioned-release`, for example with `rcr trust --env versioned-release`.
7. Remove the publisher for `release` on crates.io, unless channel builds need it. While it exists, a run in `release` can publish without approval. Without it, a dry run in `release` warns about the crates.io exchange.

Check the settings, and check them again before a release if others can change them:

```sh
gh api repos/acme/widget/environments/versioned-release \
  --jq '{can_admins_bypass, deployment_branch_policy, protection_rules}'
```

`can_admins_bypass` must be `false`, and `protection_rules` must have a `required_reviewers` rule with your reviewers and `prevent_self_review` set to `true`.

The job waits before its first step, so nothing is built or checked before the approval. Do a [dry run](#dry-run-a-release) first. It does not check the publisher for `versioned-release`.

While a release waits:

- Do not merge to its branch. A release that pushes to the branch stops after the approval if the branch has moved, and you must dispatch it again.
- Other releases and dry runs of the repository wait too, but not channel builds from `workflow_run`.

GitHub compares accounts, not people. The approval also guards only this job. Someone with write access can still push a tag, or run an edited workflow that names another environment. Only crates.io checks the environment, through its publisher.

## Configure the crates.io Publisher

On crates.io, open your crate's **Settings > Trusted Publishing**, click **Add**, choose **GitHub** and fill in:

| Field | Example | Meaning |
| --- | --- | --- |
| Repository owner | `acme` | Your GitHub user or organization. |
| Repository name | `widget` | **Your** repository, not `rust-crate-release`. The crate name may differ. |
| Workflow filename | `release.yml` | Your caller file's name, without its path. |
| Environment name (optional) | `release` | Enter it even though the form calls it optional. |

You must own the crate and have a verified email and linked GitHub account. Each crate needs its own publisher. A repository URL in `Cargo.toml` does not register one.

`rcr trust` does the same from a terminal, see [New Crate Setup](cli.md#new-crate-setup) for its options. It needs a token with only the `trusted-publishing` scope, which you revoke afterward. rcr never prints it. The crate must exist, so [reserve the name](#reserve-the-name) first.

During a release, rcr exchanges the job's OIDC identity for a short-lived crates.io token and revokes it after the upload. Do not add an authentication action or pass a Cargo token.

## Add the Release Workflow

The [README workflow](../README.md#1-add-the-release-workflow) is enough for normal use. To also enter a version by hand:

```yaml
name: Release

on:
  workflow_dispatch:
    inputs:
      version:
        description: Optional explicit version
        required: false
        default: ''
        type: string

permissions:
  actions: read
  contents: write
  id-token: write

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.9.1
    with:
      tool-ref: v0.9.1
      version: ${{ inputs.version }}
```

`uses` and `tool-ref` select the version of rcr, not of your crate. Pin both to the same reviewed tag or commit. Do not trigger on a tag push, because rcr creates the tag after publishing.

| Input | Default | Meaning |
| --- | --- | --- |
| `tool-ref` | Required | The rcr tag or commit, the same as in `uses`. |
| `version` | Empty | A version, or a [channel](#pre-release-channel-builds). Empty uses the manifest. A [tag-only release](cli.md#tag-only-releases) needs one, unless it is semantic. |
| `commit` | Empty | An [earlier commit](#release-an-earlier-commit) of the branch to release, from 0.10.0. Empty releases the head of the branch. |
| `dry-run` | `false` | [Rehearse](#dry-run-a-release) without publishing. |
| `environment` | `release` | The [GitHub environment](#require-approval-for-a-release) of the job, from 0.10.0. Empty is `release` too. |
| `config` | `rcr.toml` | Another configuration file, relative to the project root. |
| `attestations` | Empty | [`build-provenance`](#attest-build-provenance), [`sbom`](#attest-an-sbom) or both, separated by spaces or commas. |
| `toolchain` | `1.99.1` | Rust version, at least 1.99.1. |
| `git-user-name`, `git-user-email` | GitHub Actions bot | Identity of release commits and tags. |
| `runs-on`, `container`, `system-setup-command` | `ubuntu-latest`, empty, empty | [Runner or container](#run-on-a-pinned-runner-or-container). |
| `setup-command`, `validate-command`, `test-command`, `prepare-command`, `publish-command`, `bump-command`, `success-command`, `failure-command` | Empty | [Project commands](#customize-release-phases). |
| `runner-command` | Empty | A [project runner](cli.md#project-runners). |

The outputs are `version`, `verification`, a JSON value, and `pull-request`, the URL of the release pull request if there is one.

The job runs on a GitHub-hosted runner, in the `release` environment unless you [choose another](#require-approval-for-a-release), with full history, a separate checkout of rcr and one run at a time per repository, without cancellation. GitHub keeps one pending run per concurrency group, so a third dispatch replaces the waiting one. Channel builds from `workflow_run` queue apart. It runs only for a manual dispatch from the default branch or a [listed branch](cli.md#patch-branches), or for a [channel build](#pre-release-channel-builds).

| Permission | Purpose |
| --- | --- |
| `actions: read` | Download and verify the uploaded recovery files before publishing. |
| `contents: write` | Push commits and tags, and create GitHub Releases. |
| `id-token: write` | Publish to crates.io with OIDC, and sign [attestations](#attest-build-provenance). |
| `attestations: write` | Only with [`attestations`](#attest-build-provenance). |
| `packages: write` | Only for [images on `ghcr.io`](#publish-container-images). |
| `pull-requests: write` | Only to [release through a pull request](#release-through-a-pull-request). |

The reusable workflow declares no permissions, so its job gets exactly what your caller grants. Grant no more than you need. The composite action supplies the GitHub token during preparation as well as publication, **so preparation commands and hooks can read it**.

## Run and Verify a Release

Merge your changes and notes to the default branch, then choose **Actions > Release > Run workflow**, or run:

```sh
gh workflow run release.yml --repo acme/widget --ref main
```

**This publishes a real release.** With the `version` input above, add `-f version=0.2.0`, or a [prerelease](cli.md#prerelease-versions) such as `-f version=0.2.0-rc.1`.

With `0.1.1` in the manifest, rcr publishes `0.1.1`, pushes `v0.1.1`, creates a GitHub Release, then commits `0.1.2`. For a minor or major release, set the version and refresh `Cargo.lock` first. Check the run summary, crates.io and your repository. If the run fails, [check what completed](recovery.md) before you retry. A published crate cannot be overwritten.

### Download and Verify Release Files

Each run uploads `rcr-release-<run-id>-<attempt>`, the files saved before publishing, and `rcr-diagnostics-<run-id>-<attempt>`, and keeps both for 30 days. To verify a release yourself:

```sh
gh run download RUN_ID --repo acme/widget \
  --name rcr-release-RUN_ID-RUN_ATTEMPT --dir ../widget-release-artifacts
rcr verify --name widget --release-version 0.1.1 \
  --archive ../widget-release-artifacts/widget-0.1.1.crate
```

Add `--attestations build-provenance` to check [attestations](#attest-build-provenance) too.

A `not_visible` result means that crates.io accepted the upload but does not show the version yet. The release still succeeds. Verify again later and do not publish again. Authentication, transport, metadata and checksum errors fail.

## Release an Earlier Commit

From 0.10.0, the `commit` input releases an earlier commit of the branch, such as the one of your last [dry run](#dry-run-a-release), after the branch moved. Pass it from your caller:

```yaml
on:
  workflow_dispatch:
    inputs:
      version:
        description: Version to release
        required: true
        type: string
      commit:
        description: Full SHA of an earlier commit to release; empty releases the newest
        default: ''
        type: string

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.10.0
    with:
      tool-ref: v0.10.0
      version: ${{ inputs.version }}
      commit: ${{ inputs.commit }}
```

- Give the full 40-character SHA of a commit in the history of the branch that you dispatch. The release stops before it runs anything in your project when the commit is not in that history. A `failure-command` does not run then either.
- The release needs [`branch-updates`](cli.md#configuration) set to `none`, or a [channel](cli.md#pre-release-channels) as its version. Any other release brings commits to its branch, so it starts at the head of the branch.
- The workflow files come from the head of the branch, and `rcr.toml` and the project come from the commit.
- Jobs that [build the release files](#release-files-built-by-other-jobs) must check out the same commit.
- Jobs and steps that you add before the release run before this check. Check there that the commit is in the branch before you run its code. Do it at the root of the checkout, because in a subdirectory the files of the commit could pose as the repository.
- `GITHUB_SHA` is still the head of the branch, and so is the commit that [attestations](#attest-build-provenance) name. The tag is on the given commit, or on the release commit that rcr adds on top of it.
- A `workflow_run` build already releases the tested commit, and refuses `commit`.

## Release a Patch From a Maintenance Branch

1. [List the branches](cli.md#patch-branches) in `rcr.toml`, and commit it and the caller workflow on the maintenance branch.
2. In **Settings > Environments**, open the environment of the release job, by default `release`, allow deployments from that branch, and check that its rules allow release pushes.
3. Dispatch from the branch:

```sh
gh workflow run release.yml --repo acme/widget --ref 1-2-stable
```

The commit, tag and next version go to that branch, and the GitHub Release is not marked latest.

## Pre-Release Channel Builds

To publish a [channel](cli.md#pre-release-channels) build of every commit that passes CI, call the workflow from `workflow_run`:

```yaml
name: Next

on:
  workflow_run:
    workflows: [Test]
    types: [completed]
    branches: [main]

concurrency:
  group: next-${{ github.repository }}
  cancel-in-progress: false

permissions:
  actions: read
  contents: write

jobs:
  next:
    if: github.event.workflow_run.conclusion == 'success' && github.event.workflow_run.event == 'push'
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.9.1
    with:
      tool-ref: v0.9.1
      version: next
```

- The workflow builds the commit that CI tested, `github.event.workflow_run.head_sha`. It runs only after a successful push in this repository, never a fork. rcr also requires the push to be to the default or a [listed](cli.md#patch-branches) branch, and refuses `workflow_run` for anything but a channel build.
- A composite-action job must set the same `if` conditions before it checks out `head_sha`.
- The caller must be on the default branch.
- The concurrency group runs one build at a time. A newer build replaces a waiting one, so a busy branch may skip commits. Without it, two builds compete for a number and the second fails without publishing.
- Builds use the `release` environment. If it requires reviewers, every build waits. To require approval for releases only, [run them in another environment](#require-approval-for-a-release).
- A build pushes only a tag, so it needs `contents: write` but no branch push access. A GitHub-only channel needs `id-token: write` only with `attestations`. A channel that publishes to crates.io needs it and a [trusted publisher](#configure-the-cratesio-publisher).
- Attestations name `GITHUB_SHA`, which for `workflow_run` is the default branch head, not the tested commit.

### Build Files with the Build's Version

When other jobs build the release files, get the version with `rcr channel next`, set it with `rcr set-version` and pass it to the release job. Build the files in this workflow, because a `download` artifact entry reads only artifacts of its own run:

```yaml
jobs:
  version:
    if: github.event.workflow_run.conclusion == 'success' && github.event.workflow_run.event == 'push'
    runs-on: ubuntu-latest
    permissions:
      contents: read
    outputs:
      version: ${{ steps.channel.outputs.version }}
    steps:
      - name: Check Out Tested Commit
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          ref: ${{ github.event.workflow_run.head_sha }}
          fetch-depth: 0 # Finds the releases of the branch.
      - name: Install rcr
        run: cargo install --locked rust-crate-release --version 0.9.1
      - name: Select Build Version
        id: channel
        run: echo "version=$(rcr channel next | jq -r .version)" >> "$GITHUB_OUTPUT"

  build:
    needs: version
    runs-on: macos-latest
    permissions:
      contents: read
    steps:
      - name: Check Out Tested Commit
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          ref: ${{ github.event.workflow_run.head_sha }}
          fetch-depth: 0 # Finds the releases of the branch.
      - name: Install rcr
        run: cargo install --locked rust-crate-release --version 0.9.1
      - name: Set Build Version
        env:
          VERSION: ${{ needs.version.outputs.version }}
        run: rcr set-version "$VERSION"
      - name: Build Binary
        run: |
          cargo build --locked --release
          mkdir dist
          cp target/release/widget dist/widget-aarch64-apple-darwin
      - name: Upload Binary
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: binary-aarch64-apple-darwin
          path: dist/*
          if-no-files-found: error

  next:
    needs: [version, build]
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.9.1
    with:
      tool-ref: v0.9.1
      version: ${{ needs.version.outputs.version }}
```

Keep the checkout credentials in the version job, since `rcr channel next` reads tags from the remote. If another build is published meanwhile, `set-version` or the release job fails before publishing stale files. The release job [downloads](cli.md#download-files-built-elsewhere) the artifacts.

With [`branch-updates = "none"`](cli.md#tag-only-releases), the version can come from the last stable release. rcr reads which releases belong to the branch, so the checkouts of the `version` and `build` jobs need `fetch-depth: 0`. Pass the build version to the other jobs, as above, and not `next`. A stable release of the same branch between two jobs changes the version that `next` selects, and an older exact build version stays accepted.

With [`tag-updates = "none"`](cli.md#tag-the-source-commit), leave out `rcr set-version`. Give the version to the build instead:

```yaml
      - name: Build Binary
        env:
          RCR_RELEASE_VERSION: ${{ needs.version.outputs.version }}
        run: cargo build --locked --release
```

## Troubleshooting

| Symptom | What to Do |
| --- | --- |
| Workflow is skipped | Dispatch it manually from a branch. |
| Guard step fails | Use the default branch or a [listed one](cli.md#patch-branches), on a GitHub-hosted runner. |
| Authentication fails | Check that the crate exists, its publisher matches your repository, `release.yml` and `release`, and the job has `id-token: write`. |
| Stored-token guard fails | Remove `CARGO_REGISTRY_TOKEN` and authentication actions from the job. |
| Artifact verification fails | Check `actions: read` and the upload step. Do not bypass verification. |
| Git push fails after publication | Check crates.io and remote tags before retrying, and your [branch rules](#configure-github). A release [through a pull request](#release-through-a-pull-request) or with [only a tag](cli.md#tag-only-releases) needs no push to the branch. |
| Release pull request cannot be opened | The version is published. Fix the [permission or setting](#release-through-a-pull-request) that the error names, then [run it again](recovery.md#finish-a-release-through-a-pull-request). |
| Last release has an open pull request | Merge it, then release again. |
| Formatting, tests or packaging fail | Read the command's output. Check the lockfile and required tools and libraries. |
| Run looks stuck | Builds and validation can take minutes, and command output may appear only at the end. Do not start a second release. |
| `not_visible` | Wait, then [verify](recovery.md#verify-without-publishing). Do not upload again. |

## Custom Jobs with the Composite Action

For other job layouts, use `dblock/rust-crate-release@v0.9.1` and supply the environment, permissions, concurrency and checkout yourself. The `if` limits the job to the default branch, so relax it for other [`branches`](cli.md#patch-branches):

```yaml
name: Release

on:
  workflow_dispatch:

permissions:
  actions: read
  contents: write
  id-token: write

concurrency:
  group: rcr-${{ github.repository }}
  cancel-in-progress: false

jobs:
  release:
    name: Release Crate
    if: github.ref == format('refs/heads/{0}', github.event.repository.default_branch)
    runs-on: ubuntu-latest
    environment: release
    steps:
      - name: Check Out Source
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          fetch-depth: 0
      - name: Configure Release Identity
        run: |
          git config user.name "github-actions[bot]"
          git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
      - name: Release Crate
        uses: dblock/rust-crate-release@v0.9.1
```

Add setup before the last step. The action has no `tool-ref`, `runs-on`, `container`, `system-setup-command` or `git-user-*` inputs, and adds `root` (default `.`). To [release an earlier commit](#release-an-earlier-commit), pass the same SHA as `ref` to the checkout and as `commit` to the action. Its outputs are `name`, `version`, `archive`, `checksum`, `verification` and `pull-request`. Keep the package inside its Git root, with no untracked tooling in the checkout.

The action installs the Rust toolchain with rustfmt and Clippy, caches Cargo dependencies and builds rcr from source. Your project must build with that toolchain. Packaging checks run offline, so custom validators must fetch dependencies and tools first.

## Preservation and Failure Boundaries

Before publishing, the job uploads the Git bundle, source inputs and the crate or binary assets, then rcr downloads them through GitHub's [artifact API](https://docs.github.com/en/rest/actions/artifacts) and checks them byte for byte. A missing or different file blocks publication. GitHub can take a moment to find a new artifact, so rcr tries up to six times, five seconds apart, while the API answers not found. ZIP downloads are limited to 1 GiB and diagnostics to 2 MiB each. A new attempt starts fresh. rcr never reads diagnostics back to skip a step.

## Customize Release Phases

Commands are JSON argv, run in the project root without a shell. For example:

```yaml
setup-command: '["cargo", "xtask", "setup"]'
```

| Input | Effect | Also in `rcr.toml` |
| --- | --- | --- |
| `setup-command` | Installs dependencies once, before preparation and validation. A failure blocks the release. | No |
| `validate-command` | Replaces the validation commands. Gets `RCR_RELEASE_VERSION`, except when it validates the next development version. | `validation` |
| `test-command` | Adds a validation command. | No |
| `prepare-command` | Edits files after release metadata is set. Gets `RCR_RELEASE_VERSION` and `SOURCE_DATE_EPOCH`. | Yes |
| `bump-command` | Edits files after the next version is set. Also gets `RCR_NEXT_VERSION`. | Yes |
| `publish-command` | Replaces only the registry upload. | Yes |

`RCR_*_COMMAND` variables override `rcr.toml`. Empty inputs change nothing.

`setup-command` must leave the checkout clean. Untracked output fails with the `.gitignore` lines to add, such as `/vendor/`, and changed tracked files fail with their paths.

`publish-command` gets the retained `CRATE_ARCHIVE` and version, owns its authentication, and must make the version visible before it returns. rcr then requires the registry checksum and bytes to match before it pushes. A version that already matches skips the command. After an uncertain upload, run again with the same inputs rather than retrying the upload. The built-in publisher is recommended for crates.io.

No command replaces the archive check, identity checks, artifact verification or final verification. For more, use a [project runner](cli.md#project-runners).

### Run on a Pinned Runner or Container

`runs-on` selects one GitHub-hosted runner, such as `ubuntu-24.04` or a larger one, and `container` runs the job in an image, which you should pin by digest. rcr refuses self-hosted runners.

The image must use glibc, for GitHub's own actions. It needs Git 2.18 or later, `tar`, `gzip`, Bash, `curl`, a C compiler and a linker. Install what is missing with `system-setup-command`, which runs first, as the container's user, before checkout, so it cannot call a repository file. It gets no action inputs, repository token or `ACTIONS_*` credentials. For example:

```yaml
runs-on: ubuntu-24.04
container: mcr.microsoft.com/azurelinux/core:4-2026120601@sha256:a240a9f782f535099cbf4d60d0e5876914c225d17d5953928cd0b32e826644d5
system-setup-command: '["tdnf", "install", "-y", "ca-certificates", "gcc", "git", "glibc-devel", "gzip", "tar"]'
setup-command: '["bash", "ci/prepare.sh"]'
```

An image without `PATH` keeps the container's search path. Steps run as the image's user, usually root.

### Release Files Built by Other Jobs

A [binary release](cli.md#github-only-binary-releases) can include binaries from other operating systems. Build each in a job that the release job `needs`, upload it, and list the artifacts with [`download`](cli.md#download-files-built-elsewhere):

```yaml
name: Release

on:
  workflow_dispatch:

permissions:
  actions: read
  contents: write
  id-token: write

jobs:
  binaries:
    name: Build Binary
    runs-on: ${{ matrix.entry.os }}
    permissions:
      contents: read
    strategy:
      matrix:
        entry:
          - { os: windows-latest, target: x86_64-pc-windows-msvc, suffix: .exe }
          - { os: macos-latest, target: aarch64-apple-darwin, suffix: '' }
    steps:
      - name: Check Out Source
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false
      - name: Build Binary
        shell: bash
        env:
          TARGET: ${{ matrix.entry.target }}
          SUFFIX: ${{ matrix.entry.suffix }}
        run: |
          rustup target add "$TARGET"
          cargo build --locked --release --target "$TARGET"
          mkdir dist
          cp "target/$TARGET/release/widget$SUFFIX" "dist/widget-$TARGET$SUFFIX"
      - name: Upload Binary
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: binary-${{ matrix.entry.target }}
          path: dist/*
          if-no-files-found: error
          overwrite: true
  release:
    needs: binaries
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.9.1
    with:
      tool-ref: v0.9.1
```

`rcr.toml` downloads both artifacts and builds the Linux binary:

```toml
destinations = ["github"]
package-command = ["bash", "-c", "cargo build --locked --release && cp target/release/widget target/release-assets/widget-x86_64-unknown-linux-gnu"]
artifact-check-command = ["cargo", "xtask", "artifact-check", "--package-dir", "{artifact-directory}"]
assets = ["target/release-assets/*"]

[[download]]
artifact = "binary-*"
into = "target/release-assets"
```

- Give files from different artifacts different names.
- Upload with `overwrite: true`, because two artifacts with the same name fail the release. Re-running all jobs replaces each artifact, and re-running only the release job downloads them again.
- Artifacts lose executable permissions, so set them again if you repackage.
- A composite-action job works the same way.

### Release Prerequisites

Every run, also a dry run, checks these after setup and before preparation, without changing anything:

- **Clean checkout:** untracked setup output fails with the `.gitignore` lines to add.
- **Trusted publishing:** rcr exchanges the job's OIDC token at crates.io, then revokes it unused. GitHub-only releases and `publish-command` skip this.
- **Push access:** `git push --dry-run` to the release branch fails without `contents: write`, or if the branch moved since dispatch.
- **Repository rules:** rcr reads the [rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets) of the release branch and `vX.Y.Z` tag. Branch rules that require pull requests, status checks, signed commits, deployments or a merge queue, or restrict updates, fail. So do tag rules that restrict creation or require signatures. With [`floating-tags`](cli.md#floating-tags), rules that restrict updates or force pushes on those tags fail too. Rules the token can bypass pass, but a bypass for pull requests only does not count. The error says whether a release [through a pull request](#release-through-a-pull-request) satisfies the branch rules, and also offers a [tag-only release](cli.md#tag-only-releases). Other rules, such as commit message, author email, file path and linear history, are not checked.
- **Tag-only releases:** with [`branch-updates = "none"`](cli.md#tag-only-releases), rcr checks that a version is given and that the changelog has its dated section, and checks push access and rules for the tag instead of the branch. It also checks that the source commit is in the history of the remote branch, and that a new version is higher than every release of the branch.
- **Releases through pull requests:** with [`branch-updates = "pull-request"`](cli.md#releases-through-pull-requests), rcr checks the source commit, the version and the tag in the same way, and push access and rules for the `release/` branch. It stops when the pull request of the last release is not merged, or when the token cannot read pull requests. The token usually cannot read whether Actions may create pull requests. rcr then warns, so check the setting yourself.

The check reads the rules of the repository that dispatched the run. Classic branch protection needs admin access to read, so it only adds a warning. A dry run cannot confirm that the token may push, and a refused push fails after publication. If the protection requires pull requests or status checks, [release through a pull request](#release-through-a-pull-request) or with [only a tag](cli.md#tag-only-releases). The check cannot confirm that the publisher belongs to this crate or that crates.io will accept the archive. A semantic release without a `version` input skips tag rules.

### Dry Run a Release

Set `dry-run: true` to stop before publication. It runs setup, the [prerequisite checks](#release-prerequisites), validation, preparation and the upload, then stops: it does not verify the upload, push, publish, attest or run callbacks. Its commits and tags are discarded with the runner, and the `version` and `verification` outputs are empty.

A dry run needs the same manual dispatch. It runs in the `release` environment, with its reviewers and allowed branches, unless you [choose another](#require-approval-for-a-release). A rejected crates.io exchange is only a warning, so you can rehearse in a fork or on a scratch branch listed in [`branches`](cli.md#patch-branches), for example to try a new container.

### Attest Build Provenance

`attestations: build-provenance` creates a GitHub [build provenance attestation](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds) for every published file: the `.crate`, or the binary assets and their `.assets.json`. It also covers each [container image](cli.md#container-images) that a stable version publishes, by the digest the image has in the registry. The provenance names `GITHUB_SHA`, which is not the released commit when you [release an earlier one](#release-an-earlier-commit). The other kind is [`sbom`](#attest-an-sbom). Any other value fails before the release starts. A failed or missing attestation publishes nothing and pushes no image. A source-only release has no files to attest, and a dry run does not attest. Attestations need a public repository, or a private or internal one on GitHub Enterprise Cloud.

Add the permissions in your caller:

```yaml
permissions:
  actions: read
  attestations: write
  contents: write
  id-token: write

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.9.1
    with:
      tool-ref: v0.9.1
      attestations: build-provenance
```

The kinds, ID and URL are saved in `attestation.json` in the diagnostics artifact before publishing. A successful release adds the name and SHA-256 of each file and image and returns them under `attestation` in its JSON result. rcr does not read the attestation back. To check later, run [`rcr verify`](cli.md#verify-options) with `--attestations build-provenance`, which runs `gh attestation verify` for each file and image and needs a signed-in GitHub CLI. It accepts an attestation of a release that ran in your repository, signed by one of your workflows or by rcr's reusable workflow.

Anyone can check a downloaded file. The reusable workflow signs as itself, so name it:

```sh
gh attestation verify FILE --repo OWNER/REPO --signer-workflow dblock/rust-crate-release/.github/workflows/release.yml
```

For a container image, use `oci://REGISTRY/REPOSITORY:TAG` in place of `FILE`. For a private image, `gh` needs a registry login, such as `docker login`. The attestation is stored on GitHub, not in the registry.

Leave out `--signer-workflow` if your own workflow runs the composite action, because then that workflow signs. If a shared workflow in another repository runs the action, that one signs. Name it with `--signer-workflow` instead, because `rcr verify` does not accept it.

### Attest an SBOM

`attestations: sbom` signs the [SBOM](cli.md#sbom) of the release for every published file and container image, so that anyone can check which SBOM belongs to a file. It needs rcr 0.7.0 or later, and 0.8.0 to generate the SBOM of container images or binary assets. Set the `sbom` key in `rcr.toml` first, such as `sbom = { generate = "cyclonedx" }`. Without it, the release stops before it changes anything. The permissions are the same as for build provenance, and the kinds are independent, so name both to get both:

```yaml
    with:
      attestations: build-provenance sbom
```

If either attestation fails, nothing is published. A channel build that publishes no files signs no SBOM.

To check later, run `rcr verify` with `--attestations build-provenance,sbom`, which also checks that the signed SBOM is the one of the release. Or check one file with `gh`, which does not compare them. By default `gh` looks for provenance, so name the type of the SBOM, which is `https://spdx.dev/Document/v2.3` for SPDX 2.3 and `https://cyclonedx.org/bom` for CycloneDX:

```sh
gh attestation verify FILE --repo OWNER/REPO --predicate-type https://spdx.dev/Document/v2.3 \
  --signer-workflow dblock/rust-crate-release/.github/workflows/release.yml
```

### Publish Container Images

For [container images](cli.md#container-images) on `ghcr.io`, add `packages: write`:

```yaml
permissions:
  actions: read
  contents: write
  packages: write
```

The first push creates the package. Link it to the repository and set its visibility in the package settings. For another registry, set the login variables named in `rcr.toml` in the job's `env`, not one step, because preparation needs them too. A release or dry run of a stable version stops before it publishes anything if one of them is not set.

To attest the images before they are pushed, set [`attestations`](#attest-build-provenance).

## Terminal Callbacks

Set `success-command` and `failure-command` as inputs in JSON argv, such as `["cargo","run","--locked","--example","notify","--"]`, or as keys in `rcr.toml`. Local `rcr release` runs them too. Preparation alone and dry runs do not. The workflow's last step reports failures from any step once.

Callbacks get `RCR_STATUS` and `RCR_EXECUTION_CONTEXT`, a JSON snapshot of the run, ref, SHA, job, workflow, event and each external step's `outcome` and `conclusion`. Step outputs and other environment variables are not included. Do not use it to skip verification.

If Rust or rcr installation fails, only a `failure-command` input still runs, and a container needs `jq` for it. With the [`commit` input](#release-an-earlier-commit), no callback runs before the commit is checked, or when it is not in the history of the branch. A failing failure callback does not replace the original error. A failing success callback fails the run.

## Validation Limits

rcr's tests use real commands, isolated Git remotes and simulated services. They cannot check live OIDC, GitHub storage, attestations or your repository's permissions and rules. Your first real release confirms them.
