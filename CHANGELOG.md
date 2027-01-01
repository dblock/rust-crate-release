# Changelog

This changelog follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- [#121](https://github.com/dblock/rust-crate-release/pull/121): Choose the GitHub environment of the release job with the `environment` input, for example to [require approval](docs/actions.md#require-approval-for-a-release) for releases but not for dry runs - [@dblock](https://github.com/dblock).

### Changed

- [#125](https://github.com/dblock/rust-crate-release/pull/125): Lock the actions of the reusable workflow and this repository's workflows to commits in a lockfile, `.github/workflows/actions.lock`. The composite action now runs `dtolnay/rust-toolchain` at its `v1` tag, because the commit it named was no longer on any branch or tag - [@dblock](https://github.com/dblock).

### Fixed

- [#120](https://github.com/dblock/rust-crate-release/pull/120): Keep the [notes of a GitHub Release](docs/hosting.md#what-it-writes) that exists when a release runs again. A rerun of a crate release overwrote edited notes, and a rerun of a GitHub-only release stopped - [@dblock](https://github.com/dblock).

## [0.9.1] - 2026-12-29

### Fixed

- [#113](https://github.com/dblock/rust-crate-release/pull/113): Remove a password with an encoded character, such as `%2F`, from the URLs of [files that a generated SBOM includes](docs/cli.md#include-your-own-files). The release published the password, or a part of it. When a password cannot be told from a path, the release now stops - [@dblock](https://github.com/dblock).
- [#114](https://github.com/dblock/rust-crate-release/pull/114): Refuse a new [channel build](docs/cli.md#pre-release-channels) of a commit without the code of the last release, with `branch-updates = "none"`. The build had a higher version than the release. See [UPGRADING](UPGRADING.md#090-to-091) - [@dblock](https://github.com/dblock).
- [#116](https://github.com/dblock/rust-crate-release/pull/116): Stop a release when a [hook](docs/releases.md#custom-hooks) or a project command makes a commit. The tag or the branch could get that commit. See [UPGRADING](UPGRADING.md#090-to-091) - [@dblock](https://github.com/dblock).
- [#117](https://github.com/dblock/rust-crate-release/pull/117): With `branch-updates = "pull-request"`, release after you rename the default branch, or from a maintenance branch that has the squashed or rebased pull request of the last release. The release stopped, because that pull request went to a branch with another name - [@dblock](https://github.com/dblock).
- [#118](https://github.com/dblock/rust-crate-release/pull/118): Limit the `os-release` files and package databases that a [generated SBOM](docs/cli.md#images-in-a-generated-sbom) reads from an image to 64 MiB each and 256 MiB together. Only the size of a layer was limited, to 2 GiB - [@dblock](https://github.com/dblock).

## [0.9.0] - 2026-12-29

### Added

- [#110](https://github.com/dblock/rust-crate-release/pull/110): Release without pushing to the branch with `branch-updates = "none"`, which pushes only the tag of a version that you give - [@dblock](https://github.com/dblock).
- [#111](https://github.com/dblock/rust-crate-release/pull/111): With `branch-updates = "none"`, take the version of a channel build from the last stable release when the manifest has no higher one, so the manifest can hold a placeholder such as `0.0.0`, or no version in a GitHub-only release - [@dblock](https://github.com/dblock).
- [#103](https://github.com/dblock/rust-crate-release/pull/103): Release through a pull request with `branch-updates = "pull-request"`, for a branch that does not allow direct pushes. The release pushes only its tag, and opens a pull request with the release commit and the next development version - [@dblock](https://github.com/dblock).
- [#104](https://github.com/dblock/rust-crate-release/pull/104): Recommend `branch-updates = "pull-request"` or `"none"` when the rules of the release branch refuse a direct push. Preflight does so in its error, and `rcr trust` and `rcr bootstrap` do so at setup - [@dblock](https://github.com/dblock).
- [#112](https://github.com/dblock/rust-crate-release/pull/112): Tag the source commit itself with `tag-updates = "none"`. The release changes no file, and your build gets the released version as `RCR_RELEASE_VERSION` - [@dblock](https://github.com/dblock).
- [#112](https://github.com/dblock/rust-crate-release/pull/112): Give `RCR_RELEASE_VERSION` to the validation commands too, except when they validate the next development version - [@dblock](https://github.com/dblock).

### Changed

- [#107](https://github.com/dblock/rust-crate-release/pull/107): Use the [same rules](docs/cli.md#file-globs) for the globs of every setting. In `assets`, `*` no longer matches files in subdirectories. See [UPGRADING](UPGRADING.md#080-to-090) - [@dblock](https://github.com/dblock).

### Fixed

- [#106](https://github.com/dblock/rust-crate-release/pull/106): Stop a release before it publishes anything when GitHub would change the name of an asset, such as `My App.zip`. The release failed only after the upload, when the tag and the GitHub Release existed - [@dblock](https://github.com/dblock).
- [#107](https://github.com/dblock/rust-crate-release/pull/107): Stop a release before it publishes anything when one of the `images` patterns of a container matches no file. The release published an image without that platform - [@dblock](https://github.com/dblock).
- [#107](https://github.com/dblock/rust-crate-release/pull/107): Do not select the inventory or the SBOM of a release with an `images` pattern - [@dblock](https://github.com/dblock).
- [#110](https://github.com/dblock/rust-crate-release/pull/110): Keep the latest flag on a higher version when an older release is finished after it - [@dblock](https://github.com/dblock).
- [#111](https://github.com/dblock/rust-crate-release/pull/111): Finish an existing channel build when it runs again after a newer stable release - [@dblock](https://github.com/dblock).

## [0.8.0] - 2026-12-25

### Added

- [#96](https://github.com/dblock/rust-crate-release/pull/96): Generate the SBOM of a release of container images or binary assets with `sbom = { generate = "cyclonedx" }`, with the operating system packages of images that use apk or dpkg - [@dblock](https://github.com/dblock).
- [#97](https://github.com/dblock/rust-crate-release/pull/97): Add your own CycloneDX files to a generated SBOM with `include`, for what rcr does not find itself, such as npm packages - [@dblock](https://github.com/dblock).
- [#99](https://github.com/dblock/rust-crate-release/pull/99), [#102](https://github.com/dblock/rust-crate-release/pull/102): Accept a glob, such as `**/package.json`, as the `file` of `[[version-references]]` and `[[release-references]]` - [@dblock](https://github.com/dblock).

### Changed

- [#100](https://github.com/dblock/rust-crate-release/pull/100): List the features in the README, with a link to the section that explains each - [@dblock](https://github.com/dblock).

### Fixed

- [#95](https://github.com/dblock/rust-crate-release/pull/95): Stop a release before it publishes anything when a login variable of a container registry is not set. When a registry lets anyone read the repository, the release failed only at the image push, after the tag and the GitHub Release were published - [@dblock](https://github.com/dblock).
- [#101](https://github.com/dblock/rust-crate-release/pull/101): Stop a release before it publishes anything when a reference sets a version in a file in `.github/workflows`. GitHub refuses the push of such a change, which came after the publication - [@dblock](https://github.com/dblock).

## [0.7.0] - 2026-12-25

### Added

- [#84](https://github.com/dblock/rust-crate-release/pull/84): Attest container images with `attestations: build-provenance`, by the digest they have in the registry and before they are pushed, and check them with `rcr verify --attestations build-provenance`, which needs no registry login for a public image - [@dblock](https://github.com/dblock).
- [#86](https://github.com/dblock/rust-crate-release/pull/86): Publish the SBOM that your project builds with `sbom` in `rcr.toml`, sign it for every published file and container image with `attestations: sbom`, and check it with `rcr verify --attestations sbom` - [@dblock](https://github.com/dblock).
- [#88](https://github.com/dblock/rust-crate-release/pull/88): Generate the SBOM of a crate with `sbom = { generate = "cyclonedx" }` in `rcr.toml`, without the credentials in the URLs of its dependencies - [@dblock](https://github.com/dblock).
- [#87](https://github.com/dblock/rust-crate-release/pull/87): Publish an SBOM with each release of rcr itself, and sign its crate with build provenance and the SBOM - [@dblock](https://github.com/dblock).
- [#90](https://github.com/dblock/rust-crate-release/pull/90): Check with `rcr verify --attestations sbom` that the SBOM signed for each file and container image is the one of the release - [@dblock](https://github.com/dblock).

### Fixed

- [#83](https://github.com/dblock/rust-crate-release/pull/83): Accept attestations signed by the reusable workflow in `rcr verify --attestations build-provenance`. It accepted only those signed by a workflow in your own repository - [@dblock](https://github.com/dblock).
- [#94](https://github.com/dblock/rust-crate-release/pull/94): Run rcr's own tests without the variables of the release that runs them, so that rcr can release itself with a signed SBOM - [@dblock](https://github.com/dblock).

## [0.6.0] - 2026-12-22

### Added

- [#67](https://github.com/dblock/rust-crate-release/pull/67): Start the next development version at the next minor or major version with `next-version = "minor"` or `"major"` in `rcr.toml` - [@dblock](https://github.com/dblock).
- [#68](https://github.com/dblock/rust-crate-release/pull/68): Add `rcr trust add` and `rcr trust list`, which add or list the crates.io trusted publishers of a crate from a terminal, in place of the web form - [@dblock](https://github.com/dblock).
- [#72](https://github.com/dblock/rust-crate-release/pull/72): Move floating tags, such as `v1` and `v1.2`, to each stable release with `floating-tags = ["major", "minor"]` in `rcr.toml`. A tag never moves backwards - [@dblock](https://github.com/dblock).
- [#73](https://github.com/dblock/rust-crate-release/pull/73): Add `rcr reserve` to claim a new crate name with a yanked `0.0.0` placeholder, `rcr bootstrap` to reserve it and trust the release workflow, and `rcr trust` to add and list publishers in one step, matching `npr`. The options of `rcr trust add` are now `--repo`, `--file` and `--env` - [@dblock](https://github.com/dblock).

### Changed

- [#69](https://github.com/dblock/rust-crate-release/pull/69): **Breaking:** Allow `auth = "github-token"`, the default of a `[[containers]]` table, only for the `ghcr.io` registry, so that no other registry receives the GitHub token. Set `auth = "variables"` for any other registry, as [Upgrading](UPGRADING.md#050-to-060) shows - [@dblock](https://github.com/dblock).
- [#71](https://github.com/dblock/rust-crate-release/pull/71): Give the README the same layout as the other Releases as Code libraries and link to them, and point agents to the conventions they share - [@dblock](https://github.com/dblock).
- [#75](https://github.com/dblock/rust-crate-release/pull/75): Simplify the documentation around user tasks and link the common Releases as Code design instead of repeating it - [@dblock](https://github.com/dblock).
- [#76](https://github.com/dblock/rust-crate-release/pull/76): **Breaking:** Rename public names to the ones the Releases as Code libraries share, such as `destinations`, `[[containers]]`, `success-command` and `failure-command` in `rcr.toml`. The old names are gone. [Upgrading](UPGRADING.md#050-to-060) lists them all - [@dblock](https://github.com/dblock).
- [#77](https://github.com/dblock/rust-crate-release/pull/77): **Breaking:** Rename the `runner` input to `runner-command`. Queue releases per repository and keep release artifacts for 30 days - [@dblock](https://github.com/dblock).
- [#80](https://github.com/dblock/rust-crate-release/pull/80): Shorten CI by running the tests with cargo-nextest, splitting the CLI fixtures into shards and dividing the Windows tests between jobs - [@dblock](https://github.com/dblock).

### Fixed

- [#77](https://github.com/dblock/rust-crate-release/pull/77): **Breaking:** Leave release references alone for prereleases, and refuse a version that is not higher than the branch's releases. Correct wrong release flags on a rerun, and give every build and package command the source commit's time as `SOURCE_DATE_EPOCH` - [@dblock](https://github.com/dblock).
- [#79](https://github.com/dblock/rust-crate-release/pull/79): Restore the edited files when a release fails before its release commit, and compare channel builds with stable releases only - [@dblock](https://github.com/dblock).
- [#81](https://github.com/dblock/rust-crate-release/pull/81): Allow a rerun from the source commit after its release commit and tag are pushed, which failed as a lack of push access - [@dblock](https://github.com/dblock).
- [#82](https://github.com/dblock/rust-crate-release/pull/82): Retry the upload check while GitHub does not find the new artifact yet, up to six times, five seconds apart. It failed the release on the first 404 - [@dblock](https://github.com/dblock).

## [0.5.0] - 2026-12-21

### Added

- [#64](https://github.com/dblock/rust-crate-release/pull/64): Add the `container` library module. It reads a `docker save` image file and pushes it to a repository of any registry that speaks the OCI distribution protocol, as one index for all platforms. Tags never move backwards and a published version tag is never replaced - [@dblock](https://github.com/dblock).
- [#65](https://github.com/dblock/rust-crate-release/pull/65): Publish container images to one or more registries with `publication = ["github", "container"]` and `[[container]]` tables in `rcr.toml`. The images follow the GitHub Release, each registry is independent, and a dry run reads the images and each registry's tags - [@dblock](https://github.com/dblock).

## [0.4.0] - 2026-12-19

### Added

- [#49](https://github.com/dblock/rust-crate-release/pull/49): Download files into a binary release with `download` in `rcr.toml`: artifacts that other jobs of the run uploaded, assets of this repository's releases, and SHA-256-pinned HTTPS files. A binary release with downloads no longer needs a `package-command` - [@dblock](https://github.com/dblock).
- [#50](https://github.com/dblock/rust-crate-release/pull/50): Check release prerequisites in every Actions run, including dry runs, before any edit: exchange and revoke a crates.io trusted publishing token, `git push --dry-run` to the release branch, and read the rulesets that would reject the release branch or tag - [@dblock](https://github.com/dblock).
- [#51](https://github.com/dblock/rust-crate-release/pull/51): Check that every file in the crate archive matches Git at the release commit before publication, and allow files that a build generates or downloads with `generated-files` in `rcr.toml` - [@dblock](https://github.com/dblock).
- [#52](https://github.com/dblock/rust-crate-release/pull/52): Check that the checkout is clean after `setup-command` and in the release prerequisites, and name the `.gitignore` lines to add for untracked setup output - [@dblock](https://github.com/dblock).
- [#53](https://github.com/dblock/rust-crate-release/pull/53): Keep generated release notes in the annotated release tag, so a run on an existing tag reuses them instead of calling GitHub again - [@dblock](https://github.com/dblock).
- [#54](https://github.com/dblock/rust-crate-release/pull/54): Keep versions in other files in step with `version-references` and `release-references` in `rcr.toml`: regular expressions with one capture group, updated on release and failing when nothing matches - [@dblock](https://github.com/dblock).
- [#56](https://github.com/dblock/rust-crate-release/pull/56): Attest the build provenance of every published file before publication with `attestations: build-provenance` in the reusable workflow and the composite action, record the attestation in diagnostics, and check attestations with `rcr verify --attestations build-provenance` - [@dblock](https://github.com/dblock).
- [#57](https://github.com/dblock/rust-crate-release/pull/57): Release SemVer prerelease versions such as `1.2.0-rc.1` with the numeric workflow, as a GitHub prerelease that is never the latest, with their own changelog heading and the next prerelease as the next development version - [@dblock](https://github.com/dblock).
- [#58](https://github.com/dblock/rust-crate-release/pull/58): Release other workspace members listed in `crates` together with the `manifest` package: one shared version, one tag and GitHub Release, packaging in one Cargo invocation, publication in dependency order with each crate visible before its dependents, and per-crate reconciliation on retry - [@dblock](https://github.com/dblock).
- [#60](https://github.com/dblock/rust-crate-release/pull/60): Publish a GitHub prerelease of every tested commit on a pre-release channel declared with `[channels.next]` and selected with `version: next`, such as `0.2.0-next.14`, from a `workflow_run` trigger. Only the build's tag is pushed. `rcr channel` and `rcr set-version` give other jobs the build's version - [@dblock](https://github.com/dblock).
- [#61](https://github.com/dblock/rust-crate-release/pull/61): Publish pre-release channel builds to crates.io as well with `publication = ["crates-io", "github"]` in `[channels.<name>]`. The build pushes its tag before it publishes the crate - [@dblock](https://github.com/dblock).
- [#62](https://github.com/dblock/rust-crate-release/pull/62): Keep only the newest builds of a pre-release channel with `keep` in `[channels.<name>]`, deleting the older builds' GitHub prereleases and tags after each build - [@dblock](https://github.com/dblock).

### Changed

- [#56](https://github.com/dblock/rust-crate-release/pull/56): The reusable workflow no longer declares a permissions block, so its job uses exactly the permissions the caller grants. Callers must declare `actions: read`, `contents: write`, and `id-token: write`, plus `attestations: write` with `attestations: build-provenance`. SDK callers add `attestations` to `Command::Verify`; see [UPGRADING](UPGRADING.md) - [@dblock](https://github.com/dblock).
- [#59](https://github.com/dblock/rust-crate-release/pull/59): `publication` in `rcr.toml` is a list of destinations, `["crates-io", "github"]` by default. `["github"]` replaces `publication = "github"`, and `["crates-io"]` replaces `github-release = false`. The old values fail with the new spelling; see [UPGRADING](UPGRADING.md) - [@dblock](https://github.com/dblock).

## [0.3.0] - 2026-12-18

### Added

- [#47](https://github.com/dblock/rust-crate-release/pull/47): Add `changelog-format = "github-release-notes"` to generate and retain GitHub's PR-based release notes for numeric releases, without a checked-in changelog - [@dblock](https://github.com/dblock).
- [#48](https://github.com/dblock/rust-crate-release/pull/48): Run the reusable workflow's release job on a selected runner and container image with `runs-on` and `container`, install system packages before checkout with `system-setup-command`, and stop before pushing or publishing with `dry-run` - [@dblock](https://github.com/dblock).

## [0.2.1] - 2026-12-16

### Changed

- [#46](https://github.com/dblock/rust-crate-release/pull/46): Pin every GitHub Action in the reusable workflow, the composite action, the project workflows, and the documented caller to a full commit SHA, with the version in a comment - [@dblock](https://github.com/dblock).

## [0.2.0] - 2026-12-16

### Added

- [#39](https://github.com/dblock/rust-crate-release/pull/39): Add GitHub-only source releases with private Cargo workspace support, version/changelog/tag/next-development updates, independently verified GitHub metadata, and no crate build or registry publication - [@dblock](https://github.com/dblock).
- [#40](https://github.com/dblock/rust-crate-release/pull/40): Optionally release source-bound binary assets to GitHub, retain and check exact project-packaged files before publication, and reconcile partial uploads without overwriting assets - [@dblock](https://github.com/dblock).
- [#43](https://github.com/dblock/rust-crate-release/pull/43): Release a first version from a Keep a Changelog file whose `[Unreleased]` definition links the branch history, such as `.../commits/main`, by replacing it with the new comparison and a link to the release page - [@dblock](https://github.com/dblock).
- [#45](https://github.com/dblock/rust-crate-release/pull/45): Release patches from maintenance branches listed in `branches`, push the release to that branch only, and do not mark its GitHub Release as latest - [@dblock](https://github.com/dblock).

### Changed

- [#36](https://github.com/dblock/rust-crate-release/pull/36): Centralize simulator endpoint validation, reuse single-read archive verification across hosting and local publication adapters, and add repeatable test-suite timings and function benchmarks without changing public APIs - [@dblock](https://github.com/dblock).
- [#38](https://github.com/dblock/rust-crate-release/pull/38): Run isolated CLI fixture scenarios with four workers, retain every validation and failure assertion, reuse fixture Git handles, and report package phase and scenario timings - [@dblock](https://github.com/dblock).

### Fixed

- [#37](https://github.com/dblock/rust-crate-release/pull/37): Make Criterion an opt-in benchmark dependency, check benchmark features during lint validation, exercise package-metadata fixture dependencies, and fail contributor builds on compiler or Cargo lint warnings - [@dblock](https://github.com/dblock).
- [#39](https://github.com/dblock/rust-crate-release/pull/39): Rebuild the tool package during extracted-archive validation instead of reusing an older installed executable when archive timestamps repeat, retain compiled dependency caches, and replace yanked `serde` and `pin-project-lite` lockfile entries so fresh offline fixtures and extracted consumers resolve supported patches - [@dblock](https://github.com/dblock).
- [#42](https://github.com/dblock/rust-crate-release/pull/42): Leave a path dependency on the released package unchanged when it has no version requirement, where setting the release version failed with `dependency version must be a string` - [@dblock](https://github.com/dblock).

## [0.1.2] - 2026-11-12

### Added

- [#35](https://github.com/dblock/rust-crate-release/pull/35): Expose workspace test coverage through a README badge and document coverage artifacts and Coveralls repository claiming - [@dblock](https://github.com/dblock).

### Changed

- [#29](https://github.com/dblock/rust-crate-release/pull/29): Reduce release compilation overhead with verified prebuilt validation tools, Cargo dependency caching, and shared extracted-archive build dependencies while retaining every validation phase - [@dblock](https://github.com/dblock).
- [#30](https://github.com/dblock/rust-crate-release/pull/30): Cancel superseded validation runs, apply matrix toolchains throughout test jobs with explicit fixture validation components, and simplify setup and contributor guidance - [@dblock](https://github.com/dblock).
- [#31](https://github.com/dblock/rust-crate-release/pull/31): Use Keep a Changelog for this repository's release notes and maintenance release configuration - [@dblock](https://github.com/dblock).

### Fixed

- [#32](https://github.com/dblock/rust-crate-release/pull/32): Permit the retained Unreleased comparison during release lint and avoid executing a recently written version-probe test fixture on Linux - [@dblock](https://github.com/dblock).

## [0.1.1] - 2026-11-12

### Fixed

- [#27](https://github.com/dblock/rust-crate-release/pull/27): Install rustfmt and Clippy for release validation and retain source inputs in recovery artifacts instead of executing them after notification - [@dblock](https://github.com/dblock).
- [#28](https://github.com/dblock/rust-crate-release/pull/28): Install self-release validation tools through an optional Actions setup command and report failed internal steps to failure callbacks - [@dblock](https://github.com/dblock).

## [0.1.0] - 2026-11-12

### Added

- [#2](https://github.com/dblock/rust-crate-release/pull/2): Add typed workflows, lifecycle hooks, execution providers, source-preserving changelogs, and semantic release analysis - [@dblock](https://github.com/dblock).
- [#4](https://github.com/dblock/rust-crate-release/pull/4): Add cross-platform exact-artifact Cargo/crates.io providers, guarded Git/hosting operations, durable diagnostics, semantic history discovery, and isolated consumer testing helpers - [@dblock](https://github.com/dblock).
- [#5](https://github.com/dblock/rust-crate-release/pull/5): Compose typed numeric/semantic release workflows with durable pre-publication artifacts, independent reconciliation, real validation, and explicit-version verification - [@dblock](https://github.com/dblock).
- [#6](https://github.com/dblock/rust-crate-release/pull/6): Add the rcr CLI, trusted configuration, explicit source-input transport, read-only verification, and shared source/installed executable release fixtures - [@dblock](https://github.com/dblock).
- [#7](https://github.com/dblock/rust-crate-release/pull/7): Add reusable/composite GitHub Actions, awaited durable archive preservation before publication, hidden diagnostics, and machine-output-safe credential masking - [@dblock](https://github.com/dblock).
- [#8](https://github.com/dblock/rust-crate-release/pull/8): Add an original open-crate release logo, editable and raster assets, and rendering/packaging guidance - [@dblock](https://github.com/dblock).
- [#9](https://github.com/dblock/rust-crate-release/pull/9): Configure repository release preparation for its Intridea changelog and full workspace, distribution, and artifact-support validation - [@dblock](https://github.com/dblock).
- [#10](https://github.com/dblock/rust-crate-release/pull/10): Add Rust Actions commands and independent remote recovery-artifact verification before publication - [@dblock](https://github.com/dblock).
- [#11](https://github.com/dblock/rust-crate-release/pull/11): Document 0.1.0 installation, project setup, trusted publishing, file-editing lifecycle hooks, release operation, and recovery - [@dblock](https://github.com/dblock).
- [#13](https://github.com/dblock/rust-crate-release/pull/13): Add scoped global literal and regex Markdown section substitutions with capture references - [@dblock](https://github.com/dblock).
- [#14](https://github.com/dblock/rust-crate-release/pull/14): Support character classes, ranges, negation, and escaping in semantic release-rule selectors - [@dblock](https://github.com/dblock).
- [#15](https://github.com/dblock/rust-crate-release/pull/15): Add a changelog-disabled mode with retained numeric or semantic release notes and no changelog file access - [@dblock](https://github.com/dblock).
- [#16](https://github.com/dblock/rust-crate-release/pull/16): Add typed hooks around authentication, local tagging, and separate development commit/push boundaries - [@dblock](https://github.com/dblock).
- [#17](https://github.com/dblock/rust-crate-release/pull/17): Load trusted project Rust runners through CLI configuration and stock Actions while preserving typed hooks and artifact verification - [@dblock](https://github.com/dblock).
- [#18](https://github.com/dblock/rust-crate-release/pull/18): Add terminal success/failure callbacks and credential-free actual Actions step/run context, including external setup failures - [@dblock](https://github.com/dblock).
- [#19](https://github.com/dblock/rust-crate-release/pull/19): Configure Actions toolchains, Git identity, and trusted phase commands with exact-byte publication verification - [@dblock](https://github.com/dblock).
- [#20](https://github.com/dblock/rust-crate-release/pull/20): Add a configured consumer release-testing facade with isolated registry/hosting, project runners, and exact remote-file assertions - [@dblock](https://github.com/dblock).
- [#21](https://github.com/dblock/rust-crate-release/pull/21): Add a manual SDK self-release caller and source-owned runner maintaining released documentation pins in the next-development commit - [@dblock](https://github.com/dblock).
- [#23](https://github.com/dblock/rust-crate-release/pull/23): Make standard releases configuration-free with inferred default branches and GitHub repositories, optional overrides, and an explicit hosted-release opt-out - [@dblock](https://github.com/dblock).
- [#22](https://github.com/dblock/rust-crate-release/pull/22): Simplify release adoption with step-by-step README setup, Cargo first publication, trusted publishing, version examples, and practical configuration, changelog, and recovery guides, with advanced hooks documented separately - [@dblock](https://github.com/dblock).
- [#25](https://github.com/dblock/rust-crate-release/pull/25): Remove the logo background and shadow and align its visible height with sibling release-tool logos - [@dblock](https://github.com/dblock).
- [#24](https://github.com/dblock/rust-crate-release/pull/24): Automatically detect supported handwritten changelogs or skip missing files, reject unknown or ambiguous formats before source edits, and preserve explicit overrides and semantic generated notes - [@dblock](https://github.com/dblock).

[Unreleased]: https://github.com/dblock/rust-crate-release/compare/v0.9.1...master
[0.9.1]: https://github.com/dblock/rust-crate-release/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/dblock/rust-crate-release/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/dblock/rust-crate-release/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/dblock/rust-crate-release/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/dblock/rust-crate-release/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/dblock/rust-crate-release/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/dblock/rust-crate-release/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/dblock/rust-crate-release/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/dblock/rust-crate-release/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/dblock/rust-crate-release/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/dblock/rust-crate-release/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/dblock/rust-crate-release/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/dblock/rust-crate-release/releases/tag/v0.1.0
