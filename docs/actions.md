# GitHub Actions and Trusted Publishing

The composite action supplies its GitHub token during preparation as well as publication, in every configuration, so preparation commands and hooks can also read it. [GitHub release notes](changelogs.md#github-release-notes) use it to call the generate-notes API. No additional repository permission is required.

For installers or archives distributed only through GitHub Releases, configure [GitHub-Only Binary Releases](cli.md#github-only-binary-releases). The same Actions entry points preserve and independently verify every retained file before pushing release refs or publishing assets. No crates.io setup, stored token, or OIDC exchange is used. Both entry points can run with only `actions: read` and `contents: write`, since binary releases never request an identity token, unless you set [`attestations`](#attest-build-provenance). Manual default-branch dispatch, the `release` environment, and non-canceling serialization still apply.

Follow [README Usage](../README.md#usage) for setup. This guide adds permissions, troubleshooting, and customization details. Examples use crate `widget`, repository `acme/widget`, and branch `main`; replace these with yours.

## Prepare Your Project

Commit your intended `Cargo.toml` version, `Cargo.lock`, and caller workflow to the default branch. Run `cargo generate-lockfile` if the lockfile is missing, including for a library. No local rcr installation or `rcr.toml` is required.

For a workspace member, set `manifest = "path/to/member/Cargo.toml"` in an optional `rcr.toml`. Each release handles one package with its own explicit version, and optionally [other workspace members with the same version](cli.md#several-crates-per-release); workspace-inherited versions are not supported.

No changelog is required. If you keep one, add meaningful unreleased notes before releasing; empty notes are rejected. See the [README example](../README.md#4-update-changelog) or [Changelog Editing](changelogs.md) for automatic detection, supported formats, and disabling file updates.

The workflow runs formatting checks, tests, and Clippy before publishing. Use [`setup-command`](#customize-release-phases) for project dependencies and tools; use the [composite action](#custom-jobs-with-the-composite-action) only when you need a custom job layout.

## GitHub-Only Releases

Set `publication = ["github"]` in `rcr.toml` to skip Cargo packaging and all registry publication/authentication. The same reusable workflow and `config` input run validation, version/changelog updates, Git tag and GitHub Release creation, then optional next development. Private workspace members are supported with an explicit `manifest`; without asset configuration, no product packaging or uploads occur. See the [complete configuration and recovery contract](cli.md#github-only-releases).

Skip the crates.io bootstrap and trusted-publisher setup below. GitHub permissions, release environment, manual default-branch dispatch, full-history checkout, and serialized execution remain required. Durable upload contains the recovery bundle and run-bound source inputs instead of a `.crate`; the engine downloads and verifies those bytes before pushing. GitHub-only mode never performs an OIDC exchange, so callers can omit `id-token: write` unless they set `attestations`.

## Publish a New Crate Once

**Skip this section if your crate is already published.** [crates.io requires an API token for the first publication](https://crates.io/docs/trusted-publishing), and accepts a trusted publisher only for an existing crate. The supplied Actions workflow supports trusted publishing only; do not add a Cargo-token secret to it.

### Reserve the Name

`rcr bootstrap`, from 0.6.0, reserves the name and [trusts the release workflow](#configure-the-cratesio-publisher) from your terminal:

1. Sign in to crates.io with GitHub and verify your email under [Account Settings](https://crates.io/settings/profile).
2. Create a short-lived token under [API Tokens](https://crates.io/settings/tokens/new) with the `publish-new`, `yank` and `trusted-publishing` scopes, restricted to your crate name. Save it in `~/.config/crates-io/token`, or set `CRATES_IO_TOKEN`, or pass `--token-file`.
3. Set `license` in `Cargo.toml`, then run `rcr bootstrap --dry-run` to see the placeholder, the Cargo commands and the publisher.
4. Run `rcr bootstrap`, then revoke the token.

The placeholder is an empty library, version `0.0.0`, that `cargo publish` uploads and `cargo yank` then yanks. A yanked version stays on crates.io and keeps the name yours, and new projects don't select it. rcr refuses a crate whose `publish` setting excludes crates.io or a name that crates.io already has, and checks the publisher before it publishes anything. If trusting fails afterward, the name stays reserved; fix the cause and run `rcr trust`. If yanking fails, or `cargo publish` fails after the upload, rcr says so and you can run the printed `cargo yank` command. Don't press Ctrl-C while Cargo waits for the index, even though Cargo offers it: that stops rcr before it yanks. If you did, run `cargo yank --version 0.0.0 <name>` and `rcr trust`. Don't create a Git tag or GitHub Release for the placeholder, and reserve only names that you are about to use: [crates.io policies](https://crates.io/policies) do not allow name squatting.

Keep your intended first version, such as `0.1.0`, in `Cargo.toml`; the release workflow publishes it. `rcr reserve` does only the first half, with a `publish-new` and `yank` token or your `cargo login`.

### Publish the First Version with Cargo

To publish your real first version by hand instead:

1. Sign in to crates.io with GitHub and verify your email under [Account Settings](https://crates.io/settings/profile), as described in Cargo's [first-publication prerequisites](https://doc.rust-lang.org/cargo/reference/publishing.html#before-your-first-publish).
2. Create a short-lived token under [API Tokens](https://crates.io/settings/tokens). Grant `publish-new` for creating the crate and restrict the crate-name pattern to your intended name. Do not share the token or commit it to Git.
3. Review the intended version and publishing metadata in `Cargo.toml`, and commit it with `Cargo.lock` and the source you intend to publish. From the project root, log in interactively and check the package:

   ```sh
   cargo login
   cargo publish --locked --dry-run
   ```

   Paste the token only at Cargo's prompt. Cargo saves it through its configured credential provider; never put the token in a command, shell history, Git, or GitHub secrets.
4. Inspect the dry-run result and generated archive, then publish with Cargo's saved credentials:

   ```sh
   cargo publish --locked
   ```

5. Run `cargo logout` even after failure when credentials are no longer needed, and revoke the token under crates.io **API Tokens**. Confirm whether the version reached crates.io before retrying a failed upload.
6. Prepare the next version: after publishing `0.1.0`, change `Cargo.toml` to `0.1.1`, run `cargo check` to refresh `Cargo.lock`, add unreleased notes if changelog updates are enabled, and commit. Cargo does not do these steps or create Git tags for you. You can optionally tag the original published commit as `v0.1.0`.
7. Configure trusted publishing below. Subsequent releases use the workflow, not a local token.

## Configure GitHub

In your repository's **Settings > Environments**, create `release`. Restrict deployments to your default branch, such as `main`; add required reviewers if desired. The supplied workflow selects this environment for you.

The workflow pushes a release commit and `vX.Y.Z` tag, then a development commit. With [`floating-tags`](cli.md#floating-tags), it also moves `vX` or `vX.Y` tags with a leased force push. It does not open version-update PRs. Check that your repository allows these pushes, including updates and force pushes of the floating tags: `contents: write` does not bypass branch or tag rules.

**If your default branch requires pull requests, the release push will be blocked.** With no bypass actors, that requirement must be removed to use this direct-push workflow. This also allows direct pushes by other writers, not only rcr, so review the tradeoff before adopting it. Keep force-push and deletion protections. Status-check, signing, restricted-push, and tag rules must also allow the generated commits and tags.

Review these settings before publishing: a crate upload can succeed before a blocked Git push fails. rcr does not change repository protections for you.

Ensure organization policies allow this reusable workflow and its actions. No repository Cargo-token secret, personal access token, or `secrets: inherit` setting is needed for the standard setup.

## Configure the crates.io Publisher

On crates.io, open your crate's **Settings**, for example `https://crates.io/crates/widget/settings`. Under **Trusted Publishing**, click **Add**, choose **GitHub**, and fill in:

| Field | Example Value | Meaning |
| --- | --- | --- |
| Repository owner | `acme` | Your GitHub user or organization. |
| Repository name | `widget` | Your consumer repository, not `rust-crate-release`. |
| Workflow filename | `release.yml` | Your caller file's basename, not its full path. |
| Environment name (optional) | `release` | The GitHub environment configured above; enter it to restrict the publisher to that environment. |

Click **Add** to save, then check the listed repository, workflow, and environment. You must be a crate owner with a verified email and linked GitHub account. Use `release` for the environment even though the form labels it optional.

`rcr trust` does the same from a terminal, with the crate from the manifest and the repository from the `github-repository` setting, Actions, the manifest's `repository`, or the `origin` remote. It adds `release.yml` and `release` unless the crate trusts them already, then prints the crate's publishers; `--name`, `--repo`, `--file` and `--env` override each value. `rcr trust add` only adds, `rcr trust list` only prints, and `--dry-run` contacts nothing. They need a crates.io token with only the `trusted-publishing` scope, from `--token-file`, the `CRATES_IO_TOKEN` variable, or `~/.config/crates-io/token`. Create one at <https://crates.io/settings/tokens/new>, and revoke it when you are done. rcr never prints it, and the crate must exist, so [reserve its name](#reserve-the-name) first.

Use **your** repository and `release.yml`, not `dblock/rust-crate-release`. The crate name can differ from the repository name. Each crate needs its own publisher configuration; adding a repository URL to `Cargo.toml` does not register one.

rcr handles authentication automatically using GitHub's identity service (OIDC). It obtains a short-lived crates.io token and revokes it after the upload attempt. Do not add a separate authentication action or pass a Cargo token to the workflow.

## Add the Release Workflow

The [README workflow](../README.md#1-add-the-release-workflow) is enough for normal use. To also accept a manually entered version, use this variant at `.github/workflows/release.yml`:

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
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.5.0
    with:
      tool-ref: v0.5.0
      version: ${{ inputs.version }}
```

Both refs select the tool's release, not your crate's version. Keep `uses` and `tool-ref` pinned to the same reviewed tag or commit. The optional `version` input selects your crate's release version, or a [pre-release channel](#pre-release-channel-builds) such as `next`; when empty, numeric releases use the manifest version. An optional `config` input selects another configuration file relative to your project root.

The reusable workflow supplies a GitHub-hosted runner, `ubuntu-latest` unless you [select another](#run-on-a-pinned-runner-or-container), full-history consumer checkout, sibling tooling checkout, bot commit identity, the `release` environment, and non-canceling repository/ref concurrency. It runs only for manual dispatch from a branch, or for a [channel build](#pre-release-channel-builds) after a successful CI run. rcr then stops the run unless that branch is the actual default branch or is listed in [`branches`](cli.md#patch-branches). It exposes `version` and JSON `verification` outputs.

| Permission | Purpose |
| --- | --- |
| `actions: read` | Independently download and verify the durable recovery artifact before publication. |
| `contents: write` | Push release/development commits and tags, and create GitHub Releases when enabled. |
| `id-token: write` | Request the OIDC identity accepted by the crates.io publisher. |

The reusable workflow declares no permissions of its own: its job gets exactly the permissions your caller grants, so declare them in your caller as above, and grant no more. Add `attestations: write` when you set [`attestations`](#attest-build-provenance).

Merge the caller workflow and any optional configuration onto the default branch. Do not use a tag-push trigger: rcr creates the release tag after crate publication.

## Run and Verify a Release

Commit any intended manifest-version change and add meaningful notes if handwritten changelog updates are enabled. Ensure the default branch is clean, up to date, and has no competing release. Then select **Actions > Release > Run workflow**, choose the default branch, and leave `version` empty unless deliberately overriding the manifest version.

The equivalent GitHub CLI command is:

```sh
gh workflow run release.yml --repo acme/widget --ref main
```

To explicitly select a higher version with the optional input above, use `-f version=0.2.0`, or a [prerelease](cli.md#prerelease-versions) such as `-f version=0.2.0-rc.1`. **Running the workflow publishes a real release**, not a dry run.

rcr publishes the version in `Cargo.toml`, not a version incremented beforehand. With `0.1.1` in the manifest, it publishes `0.1.1`, creates tag `v0.1.1` and a GitHub Release, then commits and pushes `0.1.2` for development. Check these results in the run summary, on crates.io, and in your repository. For a minor or major release, commit the intended manifest version and updated lockfile before dispatching.

If the run fails, [check for partial success](recovery.md) before trying again. A published crate cannot be overwritten.

### Download and Verify Release Files

The workflow saves the checked archive before publishing and verifies that the uploaded recovery files match. You do not need to manage these files during a normal release.

Recovery files appear as `rcr-release-<run-id>-<attempt>` and final diagnostics as `rcr-diagnostics-<run-id>-<attempt>`. To download the immutable pre-publication snapshot outside your checkout and verify a release independently, replace the example IDs/version:

```sh
gh run download RUN_ID --repo acme/widget \
  --name rcr-release-RUN_ID-RUN_ATTEMPT --dir ../widget-release-artifacts
rcr verify --name widget --release-version 0.1.1 \
  --archive ../widget-release-artifacts/widget-0.1.1.crate
```

Add `--attestations build-provenance` to also check each released file's [build provenance attestation](#attest-build-provenance) with the GitHub CLI.

Registry visibility can lag upload acceptance. A `not_visible` verification result is a successful but unverified release outcome; it does not prevent hosting/development or authorize republishing. Run the read-only verification command later. Authentication, transport, metadata, or checksum errors remain failures. See [Diagnostics and Recovery](recovery.md) before retrying partial success; do not blindly dispatch again after a failed push or hosting step.

## Release a Patch From a Maintenance Branch

List the exact branches a release may run from in `rcr.toml`, as described in [Patch Branches](cli.md#patch-branches). Commit that setting and the caller workflow on the maintenance branch, because both are read from the dispatched branch.

In **Settings > Environments > release**, add the maintenance branch to the allowed deployment branches. Its branch rules must allow the release pushes, like the default branch.

Then dispatch the workflow from that branch:

```sh
gh workflow run release.yml --repo acme/widget --ref 1-2-stable
```

The release commit, tag, and next development version are pushed to the maintenance branch. The default branch is not touched, and the GitHub Release is not marked as the latest release.

## Pre-Release Channel Builds

A [pre-release channel](cli.md#pre-release-channels) publishes a build of every commit that passes CI. Call the reusable workflow from a `workflow_run` trigger with `version` set to the channel name:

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
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.5.0
    with:
      tool-ref: v0.5.0
      version: next
```

The workflow checks out the commit that CI tested, `github.event.workflow_run.head_sha`, not the branch head. The reusable workflow runs only when the triggering run succeeded, ran for a push, and came from this repository, so it never checks out a fork's commit. rcr then checks the event again before it changes anything, including that the push was to the default branch or a [listed](cli.md#patch-branches) one, and it refuses `workflow_run` for anything but a channel build. A job that uses the composite action instead must put the same conditions in its own `if` before it checks out `head_sha`. `workflow_run` workflows run from the default branch, so the caller must be there.

The concurrency group runs one build at a time, and `cancel-in-progress: false` lets each finish. Two builds at once would compete for the same number; the second fails without publishing and asks for a concurrency group. A newer build replaces a build that is still waiting, so a busy branch may skip commits. Builds run in the `release` environment like releases do. If it requires reviewers, every build waits for one.

A channel build pushes only a tag, so it needs `contents: write` but no branch push access. The same permission lets [`keep`](cli.md#pre-release-channels) delete older builds' prereleases and tags. A GitHub-only channel needs no `id-token: write` unless `attestations` is set. A channel that also publishes to crates.io needs `id-token: write` and the [crates.io trusted publisher](#configure-the-cratesio-publisher), like a release, and preflight checks it. Attestations name the workflow's commit, `GITHUB_SHA`, which for `workflow_run` is the default branch head rather than the tested commit.

### Build Files with the Build's Version

When other jobs build the release files, they need the build's version before the release job runs. Get it with `rcr channel next`, set it with `rcr set-version`, and pass it to the release job as `version`. Build and upload the files in jobs of the channel workflow itself, as below. A `download` artifact entry reads only the artifacts of the release workflow's own run, never those of the CI run that triggered it, and the CI run's files would carry the manifest version rather than the build's.:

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
      - name: Install rcr
        run: cargo install --locked rust-crate-release --version 0.5.0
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
      - name: Install rcr
        run: cargo install --locked rust-crate-release --version 0.5.0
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
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.5.0
    with:
      tool-ref: v0.5.0
      version: ${{ needs.version.outputs.version }}
```

`rcr channel next` reads the channel's tags from the remote, so the version job keeps the checkout's credentials. `rcr set-version` fails unless its version is still the next build, and so does the release job. A build published meanwhile stops the run before it publishes files built with a stale version. The release job [downloads](cli.md#download-files-built-elsewhere) the artifacts like a release does; its exact version is the channel's build, so it builds on the channel without `version: next`.

## Troubleshooting

| Symptom | What to Do |
| --- | --- |
| Workflow is skipped | Dispatch it manually from a branch, not from a tag or another event. |
| Guard step fails | Run it on your default branch, or a branch listed in [`branches`](cli.md#patch-branches), using a GitHub-hosted runner. |
| Authentication fails | Check that the crate exists and its saved publisher matches your repository, `release.yml`, and `release` environment. Confirm `id-token: write`. |
| Stored-token guard fails | Remove `CARGO_REGISTRY_TOKEN` and any separate authentication action from the job. |
| Artifact verification fails | Check `actions: read` and the upload step. Do not bypass verification. |
| Git push fails after publication | Check crates.io and remote tags before retrying; review [branch rules](#configure-github). |
| Formatting, tests, or packaging fail | Read the failing command's output. Check the lockfile and any required tools or system libraries. |
| Run appears stuck | Check the active step. Dependency compilation and repeated source/archive/development validation can take several minutes; child-command output may appear only when it finishes. Do not dispatch a competing release. |
| Verification says `not_visible` | Wait, then [verify the released archive](recovery.md#verify-without-publishing); do not upload again. |

The sections below are advanced reference. They are not additional setup steps.

## Custom Jobs with the Composite Action

Use `dblock/rust-crate-release@v0.5.0` for custom job layouts beyond the reusable workflow's `setup-command` hook. A composite cannot impose job-level environment, permissions, concurrency, or checkout policy. Supply them explicitly. The `if` condition below limits the job to the default branch; relax it when you release from other listed [`branches`](cli.md#patch-branches):

```yaml
name: Release

on:
  workflow_dispatch:

permissions:
  actions: read
  contents: write
  id-token: write

concurrency:
  group: rcr-${{ github.repository }}-${{ github.ref }}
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
        uses: dblock/rust-crate-release@v0.5.0
```

Insert your additional setup before the final step. The action accepts `root` (default `.`), `config`, `version`, and [`attestations`](#attest-build-provenance); outputs are `name`, `version`, `archive`, `checksum`, and JSON `verification`. Keep the selected Cargo package inside its Git root and do not leave untracked tooling inside the checkout.

The action installs the selected Rust toolchain with rustfmt and Clippy, restores Cargo dependency caches for the tool and project, and builds rcr from the reviewed source. Cached builds never replace release artifacts or publication verification. Your project must support the selected toolchain. Packaging checks run offline, so custom validators must first fetch dependencies and install required tools; normal Cargo test/Clippy runs populate the dependency cache.

## Preservation and Failure Boundaries

The Rust preparation command saves immutable source inputs under Git metadata and completes validation, optional packaging, and bundle creation without publication. A separate standard upload action preserves the exact engine-selected recovery files: source bundle/inputs and, when configured, the Cargo archive or binary inventory/assets. Final diagnostics are retained separately. This action receives artifact-service credentials that GitHub does not expose to composite shell steps; rcr does not reimplement that private upload protocol.

Before registry mutation, Rust reads the immutable artifact through GitHub's public [artifact REST API](https://docs.github.com/en/rest/actions/artifacts). It checks ID/name/run/attempt/expiry, stored size and optional SHA-256 digest, ZIP entries, and exact retained crate/bundle/source-input bytes. Missing, non-regular, or mismatching required files block publication. ZIP downloads are bounded to 1 GiB and individual diagnostics to 2 MiB. A supplied artifact ID or successful step alone is not proof of preservation.

Names are immutable within a run/attempt; conflicts fail rather than overwrite recovery evidence. A new attempt captures fresh bound inputs instead of restoring an older attempt's state. Deliberate same-attempt retries reverify the snapshot and reconcile actual outputs. Downloaded diagnostics are never interpreted as skip instructions. Repository tokens never follow signed download redirects, and raw tokens, signed URLs, and service bodies are not echoed.

## Customize Release Phases

The reusable workflow accepts `toolchain` (default `1.99.1`, which is the minimum), `git-user-name`, and `git-user-email`. These select the project/tool runtime and the identity of release commits and tags without editing the shared workflow. It also accepts `runs-on`, `container`, and `system-setup-command`, described below. A composite-action caller configures its own Git identity.

Both entry points accept an optional `setup-command` as JSON argv. For a project-owned Rust setup task, add this beside `tool-ref` in the reusable-workflow caller:

```yaml
setup-command: '["cargo", "xtask", "setup"]'
```

The command runs once in the project root after Rust/tool installation and the caller guard, before preparation or validation. Use it to install your dependencies and tools; other consumers do not inherit them. A failure blocks preparation and publication and selects the failure callback. Setup must leave the source tree clean: rcr checks the checkout right after it runs. Untracked output fails with the `.gitignore` lines to add, such as `/vendor/`, one per untracked file or folder. Changed tracked files fail with their paths, since `.gitignore` cannot hide them. Empty input skips setup; shell syntax requires an explicit shell program in argv.

### Run on a Pinned Runner or Container

By default the release job runs on `ubuntu-latest`. To release on the same environment as your CI, pin the runner label with `runs-on` and run the job in a container image with `container`. The label must name one GitHub-hosted runner, such as `ubuntu-24.04` or a larger runner: rcr refuses to release on a self-hosted runner. Pin the image by digest. An empty `container` runs the job on the runner itself.

A minimal image may lack the tools the release needs before your `setup-command` runs. Checkout needs Git 2.18 or later, the Cargo cache needs `tar` and `gzip`, the toolchain step needs Bash and `curl`, and building rcr needs a C compiler and linker. Install them with `system-setup-command`, JSON argv that runs first in the job, as the container's user, before any checkout. It can't call a file from your repository, which isn't checked out yet. It gets no action inputs, such as the repository token, and no `ACTIONS_*` runner credentials for the cache, artifacts, or OIDC. For example, on Azure Linux:

```yaml
runs-on: ubuntu-24.04
container: mcr.microsoft.com/azurelinux/core:4-2026120601@sha256:a240a9f782f535099cbf4d60d0e5876914c225d17d5953928cd0b32e826644d5
system-setup-command: '["tdnf", "install", "-y", "ca-certificates", "gcc", "git", "glibc-devel", "gzip", "tar"]'
setup-command: '["bash", "ci/prepare.sh"]'
```

The image must use glibc, because GitHub runs JavaScript actions such as checkout and the artifact upload with its own Node.js inside the container. When an image defines no `PATH`, the job keeps the search path the container starts with. Steps run as the image's user, usually root, so `setup-command` can install more system packages, and validation runs as that user too.

### Release Files Built by Other Jobs

A [GitHub-only binary release](cli.md#github-only-binary-releases) can include binaries that only another operating system builds. Build each in a job that the release job `needs`, upload it with `actions/upload-artifact`, and list the artifacts in `rcr.toml` with [`download`](cli.md#download-files-built-elsewhere). The workflow needs no other change, and the release job's existing `actions: read` permission is enough:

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
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.5.0
    with:
      tool-ref: v0.5.0
```

The project's `rcr.toml` downloads both artifacts and builds the Linux binary in the release job:

```toml
publication = ["github"]
package-command = ["bash", "-c", "cargo build --locked --release && cp target/release/widget target/release-assets/widget-x86_64-unknown-linux-gnu"]
artifact-check-command = ["cargo", "xtask", "artifact-check", "--package-dir", "{artifact-directory}"]
assets = ["target/release-assets/*"]

[[download]]
artifact = "binary-*"
into = "target/release-assets"
```

Give the files of different artifacts different names, since two files at the same path fail the release. A release fails when two artifacts of the run share a name, so upload with `overwrite: true`: re-running all jobs then replaces each artifact instead of adding another, and re-running only the failed release job downloads the earlier jobs' artifacts again. Artifacts don't keep executable permissions, so a `package-command` that repackages downloaded binaries sets them again. A composite-action job works the same way, since rcr downloads the files itself during preparation.

### Release Prerequisites

Every run, including a dry run, checks the release prerequisites after setup and before preparation. The check changes nothing, so missing permissions fail before any edit, push, or publication. It checks:

- **Clean checkout:** the checkout must have no changes after setup and tool installation. Untracked files fail with the `.gitignore` lines to add, as after [`setup-command`](#customize-release-phases), so a dry run catches setup output that `.gitignore` is missing.
- **Trusted publishing:** rcr exchanges the job's OIDC token at crates.io exactly as publication does, then revokes the short-lived token unused. Success means the job has `id-token: write` and a crates.io trusted publisher matches the repository, workflow, and environment. GitHub-only publication and a `publish-command` skip this check, since neither uses crates.io trusted publishing.
- **Push access:** `git push --dry-run` of the checked-out commit to the release branch fails without `contents: write`, or when the branch moved since dispatch. It sends nothing.
- **Repository rules:** rcr reads the [rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets) for the release branch and the `vX.Y.Z` tag. Branch rules that require pull requests, status checks, signed commits, deployments, or a merge queue, or that restrict updates, fail the check. So do tag rules that restrict creation or require signatures. With [`floating-tags`](cli.md#floating-tags), a stable version also checks the floating tags, where rules that restrict updates or block force pushes fail too. Rules the token is exempt from or can always bypass are fine. Other rule types, such as commit message, author email, file path, or linear history rules, are not checked.

The check reads the rules of the repository that dispatched the run. A dry run reports a rejected crates.io exchange as a warning instead of failing, so it still works in a fork or on a scratch branch without a matching trusted publisher. The tag is `v` and the `version` input, or the manifest version of a numeric release. A semantic release without a `version` input decides its version later, so it skips tag rules. The release branch is the default branch, or the listed [`branches`](cli.md#patch-branches) entry the run was dispatched from. The check cannot confirm that the trusted publisher belongs to this crate, or that crates.io will accept the archive. Classic branch protection needs admin access to read, so a protected branch only adds a warning to the job log.

### Dry Run a Release

Both entry points accept `dry-run`, which must be `true` or `false`. Set it to `true` to stop after preparation and preservation. Unlike `cargo publish --dry-run`, a dry run is not read-only: the job runs setup, the [prerequisite checks](#release-prerequisites), validation, release preparation, and the artifact upload. It then skips the step that verifies the upload, pushes, tags, and publishes, and runs no terminal callbacks. Preparation commits and tags only in the job's checkout, which the runner discards. A dry run still needs manual dispatch from a branch rcr allows, and still uses the `release` environment, which GitHub creates when a repository has none. The environment's protection rules still apply, so its required reviewers approve the dry run, and its deployment branches must include the dry run's branch. Do a dry run in a fork or on a scratch branch listed in [`branches`](cli.md#patch-branches) to check a new runner, container, or setup before a real release. The `version` and `verification` outputs are empty.

Both entry points accept direct JSON argv inputs: `validate-command` replaces the configured validation argv, `test-command` appends an additional source/development validation command, `prepare-command` edits files after release metadata preparation, and `bump-command` edits files after optional next-development metadata preparation. Edit commands finish before trusted staging and real validation. Their environment provides `RCR_RELEASE_VERSION` and, for development, `RCR_NEXT_VERSION`. Omitted/empty inputs retain existing behavior. `prepare-command`, `publish-command`, and `bump-command` also accept TOML argv configuration; `RCR_*_COMMAND` environment selections take precedence. Shell syntax requires an explicit shell program in argv.

`publish-command` replaces only registry upload, after immutable artifact preservation and release-ref checks. It receives the exact retained `CRATE_ARCHIVE` and release version. On success, rcr independently requires that version's registry checksum and downloaded bytes to match before Git push; a matching existing version skips the command. No successful exit or callback flag alone proves publication. The command owns its authentication and must make the version visible before returning; otherwise reconcile later with the original inputs rather than automatically retrying an ambiguous upload. The default SDK publisher remains recommended for crates.io OIDC.

These commands cannot replace the mandatory archive consumer check, source/commit identity checks, independent remote artifact verification, or final verification. Use a typed project runner for more elaborate provider composition.

### Attest Build Provenance

Both entry points accept `attestations`, a list of attestation kinds separated by spaces or commas. It is empty by default, which creates no attestations, and the only kind is `build-provenance`; any other value fails before the release starts. Set it to `build-provenance` to create a GitHub [build provenance attestation](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds) for every file the release publishes: the `.crate` archive, or the binary assets and their `.assets.json` inventory. The pinned `actions/attest-build-provenance` step runs after preparation and the artifact upload, and before the step that verifies the upload and publishes. A failed attestation therefore publishes nothing. The release step also stops before publication when `attestations` asks for `build-provenance` and the attestation step produced no attestation. A source-only GitHub release publishes no files, so it attests nothing. A dry run skips attestation, because an attestation is a lasting record of files that a dry run never publishes. Attestations need a public repository, or a private or internal one on GitHub Enterprise Cloud.

The job needs two more permissions:

| Permission | Purpose |
| --- | --- |
| `attestations: write` | Store the attestation in the repository. |
| `id-token: write` | Sign the attestation with the job's OIDC identity. A crates.io release already needs it. |

The release step records the attestation kinds, ID, and URL in `attestation.json` in the `rcr-diagnostics-<run-id>-<attempt>` artifact before it publishes. After a successful release it adds each published file's name and SHA-256, and returns the same record under `attestation` in its JSON result. rcr does not read the attestation back to compare its subjects. To check the attestations later, add `--attestations build-provenance` to [`rcr verify`](#download-and-verify-release-files). It runs `gh attestation verify FILE --repo OWNER/REPO` for every released file beside the archive, so the GitHub CLI must be installed and signed in. The repository is `github-repository`, the Actions repository, or the GitHub remote.

GitHub checks a reusable workflow's permissions against its caller before any job starts, even for a job that an input skips. A reusable workflow that asked for `attestations: write` would therefore fail for every caller that doesn't grant it. So the reusable workflow declares no permissions, and its job uses what the caller grants. For example:

```yaml
permissions:
  actions: read
  attestations: write
  contents: write
  id-token: write

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.5.0
    with:
      tool-ref: v0.5.0
      attestations: build-provenance
```

### Publish Container Images

To publish [container images](cli.md#container-images) to `ghcr.io`, the job needs `packages: write` as well, so declare it in your caller:

```yaml
permissions:
  actions: read
  contents: write
  packages: write
```

The first push creates the package. In the package's settings on GitHub, link it to the repository and set its visibility. A registry other than `ghcr.io` needs a secret for its login, which you set in the job's `env`, not in one step, because the preparation and the preflight read the registry too. The variables are the ones that `username-variable` and `token-variable` name in `rcr.toml`.

## Terminal Callbacks

The composite and reusable workflows accept `success-command` and `failure-command` as JSON argv, for example `["cargo","run","--locked","--example","notify","--"]`. Alternatively configure `success = ["program", "argument"]` and `failure = ["program", "argument"]` in `rcr.toml`. Commands execute directly in the project root without implicit shell evaluation. The terminal `always()` step covers preparation, external preservation, publication, and diagnostic-upload failures without reporting success twice. Ordinary local `rcr release` uses the same configured callbacks; preparation alone does not run them.

Callbacks receive `RCR_STATUS` and `RCR_EXECUTION_CONTEXT`, a JSON execution snapshot. It contains allowlisted run/ref/SHA/job/workflow/event fields and actual external step `outcome`/`conclusion` values, including continued failures, skipped steps, and cancellation. Step outputs and arbitrary environment variables are never included. External step IDs are a map projection, not a chronological history; the engine's own ordered `history` remains separate. These observations cannot authorize skipping release verification.

If Rust setup or tool installation fails, an explicit `failure-command` input still runs through a Bash/jq argv adapter, with the same filtered context. A container must provide `jq` for this adapter. Configuration-only callbacks require the installed tool; checkout failure or cancellation can also prevent a project program from being available. Keep notification commands independent of the failing setup where necessary. A failing failure callback cannot change an already-failed release into success or replace its original engine error. A success callback failure makes the operation fail.

Library `WorkflowObserver::success` runs once after a whole composed workflow succeeds; `failure` remains best-effort and preserves the original error. This is separate from per-step `after`.

## Validation Limits

Rust tests cover real source/installed commands, isolated Git remotes, simulated publication, and a loopback artifact service. They do not establish live OIDC, GitHub storage behavior, live build provenance attestations, or your repository's permission/protection configuration. A successful real release is the end-to-end confirmation of that setup.
