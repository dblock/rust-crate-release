# Upgrading

## 0.9.0 to 0.9.1

[#114](https://github.com/dblock/rust-crate-release/pull/114) refuses a new [channel build](docs/cli.md#pre-release-channels) of a commit without the code of the last stable release, with `branch-updates = "none"`. A project that builds every commit can see such a run fail when a later commit was released while the run waited. Build a later commit instead. A second run of an existing build still works.

[#116](https://github.com/dblock/rust-crate-release/pull/116) stops a release when a [hook](docs/releases.md#custom-hooks) or a project command makes a commit. Remove the commit from the hook or the command. To add edits to the release commit, make them in a `prepare` hook. For the next development commit, use a `next` hook. rcr commits these edits itself.

A release with a [generated SBOM](docs/cli.md#sbom) can also stop in two new cases:

- [#113](https://github.com/dblock/rust-crate-release/pull/113): a URL in a file that the SBOM includes has a password that rcr cannot tell from a path. Remove the password from the file.
- [#118](https://github.com/dblock/rust-crate-release/pull/118): an image has an `os-release` file or a package database over 64 MiB, or more than 256 MiB of them together.

## 0.8.0 to 0.9.0

[#106](https://github.com/dblock/rust-crate-release/pull/106) stops a release, a dry run and `rcr prepare` when GitHub would change the name of a release asset. Before, such a release failed after the upload, when its tag and its GitHub Release existed. Names have ASCII letters, digits, dots, dashes, underscores, plus signs and at signs. A dot cannot be first or last, or follow another dot. Name the file `My.App.zip` or `my-app.zip` instead of `My App.zip`, for example.

[#107](https://github.com/dblock/rust-crate-release/pull/107) uses the [same rules](docs/cli.md#file-globs) for the globs of every setting. Check these settings:

- `assets`: `*`, `?` and `[!a]` no longer match a `/`. Use `**` for files in subdirectories. A symbolic link that matches stops the release, and was skipped before.
- `images`: every pattern must match a file. Before, one match in the table was enough. The rule also applies to prereleases and channel builds, although they publish no image. Remove the patterns of platforms that you do not build. The patterns no longer match the inventory and the SBOM of the release.
- All of them: a backslash, a `..` segment, an absolute path and a `**` that does not stand alone between slashes are errors. To select a file with glob characters in its name, such as `[id].zip`, write its name without backslashes. An entry that equals a name selects only that file.
- `{src/**,data/**}` is an error too, because its `**` does not stand alone between slashes. Write two entries.
- `assets`, `images`, `generated-files` and downloads: an empty alternative now matches the empty text, and was ignored before. `app{,-debug}.zip` also selects `app.zip`, so check that you want that file.

The glob of `CopySelection::Glob` in the Rust API has these rules too.

Before:

```toml
assets = ["target/*.zip", "dist/**.tar.gz"]
generated-files = ["{src/**,data/**}"]
```

After:

```toml
assets = ["target/**/*.zip", "dist/**/*.tar.gz"]
generated-files = ["src/**", "data/**"]
```

[#110](https://github.com/dblock/rust-crate-release/pull/110) adds `branch-updates` to `rcr.toml`. Nothing changes without that line, except in these cases:

- A new version must be higher than every release of the remote release branch, also those made after the commit that you release. Before, only the releases in the history of that commit counted. A rerun still finishes an earlier release whose tag exists, on the remote or in your checkout. Give a higher version, or release an older line from a [maintenance branch](docs/cli.md#patch-branches).
- A new stable release no longer becomes the latest release on GitHub when the current latest one has a higher version, for example `v1.5.0` from the default branch after `v2.0.0`.
- In the Rust API, `Configuration` and `ReleaseComponents` have the new field `branch_updates`, so struct literals add it. `BranchUpdates::Push` keeps the behavior of 0.8.0.
- `ReleaseRepository` has new methods with defaults that suit a repository without tag-only releases, so your own providers still compile.

[#111](https://github.com/dblock/rust-crate-release/pull/111) changes a second run of a [channel build](docs/cli.md#pre-release-channels) on the same commit. It finishes the existing build and keeps its version, also after its base version was released. Before, it failed. In the Rust API, `PrereleaseChannel::select` returns that build too, whatever the base version is.

A `ReleaseRepository` of your own numbers channel builds from releases, with `BranchUpdates::None`, only after you implement `highest_stable_release`. The default fails.

[#103](https://github.com/dblock/rust-crate-release/pull/103) can [release through a pull request](docs/cli.md#releases-through-pull-requests) with `branch-updates = "pull-request"`. Nothing changes without that line, except in these cases:

- GitHub release notes and semantic releases leave out release pull requests, which rcr knows by the title `Release X.Y.Z`.
- In the Rust API, `ReleaseComponents` has the new field `pull_requests`, so struct literals add it. `Phase` has the new value `PullRequest`, so an exhaustive `match` handles it.

## 0.7.0 to 0.8.0

[#96](https://github.com/dblock/rust-crate-release/pull/96) also generates the SBOM of a release of binary assets or container images with `sbom = { generate = "cyclonedx" }`, which was an error before. Nothing changes without that line.

[#97](https://github.com/dblock/rust-crate-release/pull/97) adds `include` to that table, for CycloneDX files of your own. In the Rust API, `GeneratedSbom` has the new field `include`, so struct literals add it.

[#95](https://github.com/dblock/rust-crate-release/pull/95) stops a release, a dry run and `rcr prepare` of a stable version when a login variable of a `[[containers]]` table is not set. Before, a registry that lets anyone read a public repository, such as Docker Hub, let them continue without a login. Set the variables, also for a dry run in a fork. `rcr verify` still needs no login for a public image.

[#101](https://github.com/dblock/rust-crate-release/pull/101) stops a release, a dry run and `rcr prepare` when a `[[version-references]]` or `[[release-references]]` entry sets a version in a file in `.github/workflows`. The token of a workflow cannot push that change. The rule also applies to `rcr set-version` and to a release from your own machine, where the push could work before. A `[[release-references]]` entry stops only stable versions, because others do not use it. Remove the entry, and update the version in the workflow with a pull request after the release.

Before:

```toml
[[release-references]]
file = ".github/workflows/install.yml"
pattern = 'widget@([0-9.]+)'

[[release-references]]
file = "README.md"
pattern = 'widget@([0-9.]+)'
```

After:

```toml
[[release-references]]
file = "README.md"
pattern = 'widget@([0-9.]+)'
```

## 0.6.0 to 0.7.0

[#84](https://github.com/dblock/rust-crate-release/pull/84) attests container images with `attestations: build-provenance`, which covered only files before. Workflows and `rcr.toml` need no change, except in these cases:

- If you set `runner` or `runner-command`, move the `rust-crate-release` version of your runner and the workflow's `uses` and `tool-ref` to 0.7.0 together. With `attestations` and different versions, a release stops with "the attestation step produced no attestation" and publishes nothing.
- `rcr verify --attestations build-provenance` checks the images of a stable version too. It fails for a release made before 0.7.0 that published images, because they were not attested. Check the files of such a release with `gh attestation verify`, as [Attest Build Provenance](docs/actions.md#attest-build-provenance) shows. For a private image, set the registry login that a release uses.
- `assets` can no longer select a file named `attestation-subjects.txt`.
- `Cli` has the hidden `test_container_registry` field, so struct literals add it. `Configuration` has the new `sbom` field, an `Option<SbomSource>`.

Before:

```rust,ignore
Cli { test_registry, test_host, /* ... */ }
```

After:

```rust,ignore
Cli { test_registry, test_container_registry: None, test_host, /* ... */ }
```

[#86](https://github.com/dblock/rust-crate-release/pull/86) adds the [`sbom`](docs/cli.md#sbom) key and the `sbom` attestation kind. Releases do not change for a project that uses neither, except that `prepare-command` and preparation hooks now get `SOURCE_DATE_EPOCH`. In the Rust API, `Attestation` has the new variant `Sbom`, so an exhaustive `match` needs an arm for it. The version rule for `runner` and `runner-command` above applies to `sbom` too. The JSON result of `rcr verify --attestations` lists the checked `kinds`.

[#88](https://github.com/dblock/rust-crate-release/pull/88) generates the SBOM of a crate with `sbom = { generate = "cyclonedx" }`. Nothing changes without that line.

## 0.5.0 to 0.6.0

[#76](https://github.com/dblock/rust-crate-release/pull/76) renames public names to the ones [the Releases as Code libraries share](https://github.com/dblock/releases-as-code/blob/master/design/names.md). Releases do the same things. The old names are gone, and rcr rejects the old `rcr.toml` keys as unknown fields.

| Before | After |
| --- | --- |
| `publication`, also in `[channels.<name>]` | `destinations` |
| `[[container]]` | `[[containers]]` |
| `success` | `success-command` |
| `failure` | `failure-command` |
| `Publication`, `publication_list` | `Destination`, `destination_list` |
| `ContainerConfig` | `ContainerTarget` |
| `ChannelConfig` | `Channel` |
| `Configuration::publication`, `ChannelConfig::publication` | `destinations` |
| `Configuration::container` | `containers` |
| `success` and `failure` of `Configuration` and `CommandCallbacks` | `success_command` and `failure_command` |
| `WorkflowObserver::success`, `WorkflowObserver::failure` | `on_success`, `on_failure` |
| `GitHubPullRequestNotes` | `GitHubReleaseNotes` |
| `testing::LocalRegistry` | `testing::SimulatedRegistry` |
| `testing::DirectoryReleaseHost` | `testing::SimulatedReleaseHost` |
| `testing::ReleaseFixture` | `testing::ReleaseTestProject` |
| `runner` input of the reusable workflow and the composite action | `runner-command` |

Before:

```toml
publication = ["github", "container"]
success = ["cargo", "run", "--locked", "--example", "notify", "--"]

[[container]]
registry = "ghcr.io"
repository = "owner/image"
images = ["*.tar.gz"]
```

After:

```toml
destinations = ["github", "container"]
success-command = ["cargo", "run", "--locked", "--example", "notify", "--"]

[[containers]]
registry = "ghcr.io"
repository = "owner/image"
images = ["*.tar.gz"]
```

Rename the keys in the same commit that moves your workflow's `uses` and `tool-ref` to 0.6.0, because 0.5.0 rejects the new keys. rcr no longer names a replacement for `github-release` or a `publication` string from 0.3.0. See [0.3.0 to 0.4.0](#030-to-040).

The `runner` key of `rcr.toml` and `RCR_RUNNER` keep their names.

These behaviors change too:

- A prerelease or a channel build no longer updates `release-references`.
- A new version must be higher than every release tagged on the branch's history. A channel build is compared with stable releases only.
- A release that fails before its release commit restores the files it edited, which stayed in the checkout before. New files and other changes stay and are listed.
- A custom `ReleaseRepository` must implement `check_newer_than_releases`.
- A rerun corrects a wrong prerelease or latest flag, also of a GitHub-only release, which stopped with a conflict before.
- Releases queue per repository, not per repository and branch. A composite-action workflow should use `group: rcr-${{ github.repository }}`.
- The release and diagnostics artifacts are kept for 30 days, not for the repository's default.

[#67](https://github.com/dblock/rust-crate-release/pull/67) adds `next-version = "minor"` and `"major"`. `NextVersion` has the new `Minor` and `Major` variants, so exhaustive matches add them, and it implements `PartialEq` and `Eq`.

[#68](https://github.com/dblock/rust-crate-release/pull/68) adds `rcr trust`. `Command` has the new `Trust` variant, so exhaustive matches add it, and `Cli` has the hidden `test_crates_api` field, so struct literals add `test_crates_api: None`.

[#72](https://github.com/dblock/rust-crate-release/pull/72) adds [floating tags](docs/cli.md#floating-tags), off by default. `Phase` has the new `FloatingTags` variant, so exhaustive matches add it. `ReleaseComponents`, `ReleaseHooks`, `ReleaseReceipt` and `Configuration` have a new `floating_tags` field, so exhaustive struct literals add it.

Before:

```rust,ignore
ReleaseReceipt { phase, verification, error, /* ... */ }
```

After:

```rust,ignore
ReleaseReceipt { phase, verification, error, floating_tags: Vec::new(), /* ... */ }
```

[#73](https://github.com/dblock/rust-crate-release/pull/73) adds [new crate setup](docs/cli.md#new-crate-setup). `Command` has the new `Reserve` and `Bootstrap` variants, and `Command::Trust` now has an optional `action` and the `args` of `rcr trust` without one, so exhaustive matches change.

Before:

```rust,ignore
Command::Trust { action } => trust(action),
```

After:

```rust,ignore
Command::Trust { action, args } => trust(action, args),
Command::Reserve(args) => reserve(args),
Command::Bootstrap(args) => bootstrap(args),
```

[#69](https://github.com/dblock/rust-crate-release/pull/69) limits `auth = "github-token"`, which is also the default, to the `ghcr.io` registry. rcr rejects any other `registry` with it, including `ghcr.io` with a port, so that no other registry receives the GitHub token. Releases to `ghcr.io`, and `[[containers]]` tables with `auth = "variables"`, don't change. SDK callers get no credentials from `ContainerTarget::credentials` for `github-token` with another registry.

Before:

```toml
[[container]]
registry = "example.azurecr.io"
repository = "image"
images = ["*.tar.gz"]
```

After:

```toml
[[containers]]
registry = "example.azurecr.io"
repository = "image"
images = ["*.tar.gz"]
auth = "variables"
username-variable = "ACR_USERNAME"
token-variable = "ACR_TOKEN"
```

Store that registry's login in secrets and set the two variables in the release job's `env`. See [Container Images](docs/cli.md#container-images).

## 0.3.0 to 0.4.0

[#62](https://github.com/dblock/rust-crate-release/pull/62) adds `keep` to channels. `ReleaseHost` has the new `prerelease_tags` and `remove_prerelease` methods. Their defaults fail, so custom hosts work as before and only need them for `keep`. `ChannelConfig` has a `keep` field; struct literals add `keep: None`.

[#60](https://github.com/dblock/rust-crate-release/pull/60) adds pre-release channels. Existing configurations and workflows keep their behavior. SDK callers see these changes:

- `ReleaseArgs::release_version` is an `Option<VersionRequest>`, an exact `Version` or a channel name. Wrap a version in `VersionRequest::Version`. `ReleaseArgs` also implements `Default`.
- `Command` has the new `Channel` and `SetVersion` variants, so exhaustive matches add them.
- `Configuration` has a `channels` map; struct literals add `channels: BTreeMap::new()`.
- `ReleaseComponents` has a `channel` field, `None` for releases.
- `CapturedInputs` has a `channel_version` field; struct literals add `channel_version: None`. Saved source inputs without it still load.
- `ReleaseRepository` has the `channel_builds`, `adopt`, and `push_tag` methods. Their defaults fail, so custom repositories work as before and only need them for channel builds.

[#59](https://github.com/dblock/rust-crate-release/pull/59) makes `publication` in `rcr.toml` a list of destinations and removes `github-release`. rcr stops with the replacement when it reads an old setting:

| 0.3.0 | 0.4.0 |
| --- | --- |
| `publication = "registry"`, or no setting | `publication = ["crates-io", "github"]`, or no setting |
| `publication = "github"` | `publication = ["github"]` |
| `github-release = false` | `publication = ["crates-io"]` |

SDK callers read `Configuration::publication` as a `Vec<Publication>`. `Publication::Registry` is now `Publication::CratesIo`, and `Publication` no longer implements `Default`. Callers use `github_only()` and `github_release()` instead of comparing it or reading the removed `github_release` field.

[#56](https://github.com/dblock/rust-crate-release/pull/56) removes the permissions block from the reusable workflow, so that its new `attestations` input can use `attestations: write` without breaking callers that leave it off. Its job now gets exactly the permissions your caller grants, instead of only `actions: read`, `contents: write`, and `id-token: write`. A caller that grants exactly those, as the README shows, needs no change. A caller that grants more, such as `write-all` or `packages: write`, now passes it all to the release job; grant only the documented permissions:

```yaml
permissions:
  actions: read
  contents: write
  id-token: write

jobs:
  release:
    uses: dblock/rust-crate-release/.github/workflows/release.yml@v0.4.0
    with:
      tool-ref: v0.4.0
```

Add `attestations: write` only when you set `attestations: build-provenance`.

SDK callers that build `cli::Command::Verify` add the new `attestations` field, a list of attestation kinds to check. Pass `Vec::new()` to check none, as before.

[#49](https://github.com/dblock/rust-crate-release/pull/49) adds `download` to `rcr.toml` for binary releases. Existing configurations keep their behavior. SDK callers that construct `BinaryPackage` must wrap the package command in `Some` and pass no downloads, and struct literals of `Configuration` must add `download: Vec::new()`.

Before:

```rust,ignore
BinaryPackage::new(root, manifest, package_command, check_command, assets)?
```

After:

```rust,ignore
BinaryPackage::new(root, manifest, Some(package_command), check_command, assets, Vec::new(), None)?
```

To download files instead of building them, pass validated `download::Download` entries and a `download::Fetch` implementation, such as `download::GitHubFetch`. `package_command` may then be `None`.

## 0.2.1 to 0.3.0

[#47](https://github.com/dblock/rust-crate-release/pull/47) adds `changelog-format = "github-release-notes"` for GitHub-generated PR notes. Existing configurations and workflow constructors retain their defaults. SDK callers constructing `CapturedInputs` or `ReleaseComponents` with struct literals must add `release_notes: None` to keep their previous behavior. Previously saved inputs omit this field and continue to deserialize.

To replace a handwritten changelog with hosted PR-based notes, change the configuration from:

```toml
changelog-format = "keep-a-changelog"
```

to:

```toml
changelog-format = "github-release-notes"
```

This format leaves any existing changelog file untouched. It makes preparation call GitHub's generate-notes API and require GitHub authentication. It does not change numeric version selection or require new Actions permissions beyond Contents write. Retain the saved source inputs for retries; their captured notes prevent regeneration after tags or PRs change.

## 0.1.2 to 0.2.0

[#39](https://github.com/dblock/rust-crate-release/pull/39) adds opt-in GitHub-only releases without a Cargo archive or registry publisher. Existing CLI configurations continue to publish exact Cargo archives to crates.io by default.

### Optional SDK Publisher

`ReleaseComponents.publisher` is now optional. Existing constructor calls to `ReleaseWorkflow::new` are unchanged; direct assignments need `Some`.

Before:

```rust,ignore
workflow.components.publisher = publisher;
```

After:

```rust,ignore
workflow.components.publisher = Some(publisher);
```

For source-only releases, select private-package metadata with `CargoPackage::for_github_release(git_root, manifest)`, construct `ReleaseWorkflow::github`, and configure a GitHub host. The workspace must be inside that Git root. Do not install a dummy registry publisher. `artifact()` returns `None`; callers must handle that absence. The CLI reports null `archive` and `checksum`, plus the real recovery `bundle` path.

Version-qualified workspace/member path references now advance with the selected package. Use simple full versions with optional `=`, `^`, or `~` prefixes; replace complex requirements explicitly before releasing.

### Custom Hosts and Verification

Custom `ReleaseHost` implementations supporting source-only publication must implement `publish_source` and read-only `verify_source`; their defaults fail closed. Existing archive-hosting implementations are unchanged. GitHub-only release verification returns `Verification::Hosted { commit }` rather than an archive checksum, so exhaustive matches must handle this additional variant.

GitHub-only mode forbids `publish-command`, archive overrides, and disabled hosting. It does not configure credentials, repository protections, or permission to release. Binary packaging and product asset uploads are outside this change.

### Optional Binary Assets

[#40](https://github.com/dblock/rust-crate-release/pull/40) adds optional `package-command`, `artifact-check-command`, and `assets` to GitHub-only releases. Without these settings, the source-only lifecycle is unchanged. Set all three together; the checker must consume retained bytes and the captured released identity, including on retries after development advances. See [Binary Release Configuration](docs/cli.md#github-only-binary-releases).

Custom asset package providers must opt in with `PackageProject::builds_assets`. Its default `false` preserves source-only SDK behavior when no registry publisher is present; registry publication still builds its Cargo archive. Custom binary hosts must implement `ReleaseHost::verify` for independent retained-asset verification; its default fails closed.
