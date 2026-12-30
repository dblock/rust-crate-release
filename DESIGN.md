# Design

rust-crate-release releases Rust crates and binaries. It follows the [common release design](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md). This document covers only what is particular to Rust and where rcr differs.

## Names and Toolchain

The repository and crate are `rust-crate-release`, the Rust import is `rust_crate_release`, the command is `rcr`, and the configuration file is `rcr.toml`, which holds data only. Rust 2024 and Rust 1.99.1 are the supported floor and development toolchain. Verify the current stable releases of dependencies against this floor.

## Public Interfaces and Layout

The library in `src/` exposes typed `Step<Input, Output>` contracts and sequential workflows whose adjacent types compose. Release lifecycle types encode that validation, commit and artifact preparation happen first. They do not prove that a custom provider is safe. Keep immutable release identity apart from execution snapshots, platform clients and diagnostics. Use Rust traits, structs, owned data and explicit error types rather than a dynamic context map.

Package, registry, Git, hosting, changelog, version policy, validator, artifact store, verification and execution are independent provider traits. Public provider contracts must not hard-code GitHub as the execution platform or crates.io as every registry. Alternate built-in registries and hosts, and a general parallel scheduler, are out of scope.

A project that needs custom workflows, hooks or providers selects a trusted runner, a program built on `cli::main_with`, conventionally an `xtask`. The stock CLI and Actions keep that selection when they dispatch commands, so both use the same engine. Separate commands hand over through explicit source-input files. GitHub runs also bind them to the repository, workflow, run and attempt. Downloaded execution state and completion flags are never trusted.

The root is one distributable library and CLI crate. The private `xtask/` member provides maintenance commands and is excluded from the archive. `Cargo.lock` is committed for the executable. [CLI and Configuration](docs/cli.md) defines commands, options and defaults.

## Destinations and Packages

The [`destinations`](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#configuration) key lists `crates-io`, `github` and `container`. Built-ins release one Cargo package. `crates` adds other workspace members to a crates.io release. They share one version, one tag and one GitHub Release named after the `manifest` package. One Cargo packaging invocation builds them, so each crate compiles against the others' archives. They publish in dependency order, and each waits until it is visible before its dependents publish.

A GitHub-only publication selects one Cargo binary, including from a private workspace member. Project commands package and exercise the retained [assets](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#release-assets), and no registry authentication runs. Without asset settings it is a source-only release, with no archive and no upload. Private packages are accepted only through the explicit source metadata constructor, and the default Cargo publication policy stays strict. `Verification::Hosted` is distinct from archive verification. Workspace path requirements that target the selected crate advance with its version and lockfile.

## Cargo Artifact Boundary

[`cargo package`](https://doc.rust-lang.org/cargo/commands/cargo-package.html) creates and verifies a `.crate`, but [`cargo publish`](https://doc.rust-lang.org/cargo/commands/cargo-publish.html) packages again and accepts no retained archive. So running `cargo publish` and comparing its output afterward does not prove that the checked bytes were uploaded.

The publisher therefore uses Cargo's documented [registry Web API](https://doc.rust-lang.org/cargo/reference/registry-web-api.html#publish): a PUT to `/api/v1/crates/new` with length-prefixed JSON metadata followed by the length-prefixed retained `.crate` bytes. It derives and validates the metadata from Cargo's normalized manifest, including dependency renames, kinds, target conditions, features, registry mapping, license, README and Rust version. It checks lengths, identity, publish restrictions and credential origin before any change. The package builder and the registry uploader stay independent. GitHub hosting and the local publication adapters validate the archive from a single read, so validation and upload use one byte snapshot.

The source check allows only Cargo-written files and the listed `generated-files`. With allowances it replaces Cargo's dirty flag as the source proof.

Tests prove this boundary against a local simulated registry: capture the request, compare its archive bytes and SHA-256 with the validated artifact, inspect the metadata of supported manifest forms, then build consumers from the downloaded archive. A successful Cargo dry run alone is not enough.

## Versions, References and Changelogs

[Prereleases](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#prereleases) work as in the common design. crates.io keeps prereleases out of default requirements.

Each workflow resolves one changelog provider for preparation and next development. The provider that writes [GitHub release notes](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#github-release-notes) is not GitHub-specific, so another generator can capture notes the same way. Generated notes and semantic decisions survive separate Actions preparation and publication commands, without analyzing again against a newly created tag. Generation uses the hosting client's credential, bounded responses, redirect and loopback-test policies, and creates no release or tag.

## Tag-Only Releases

[Tag-only releases](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#tag-only-releases) follow the common design. `ReleaseRepository::branch_commit` reads the `Branch-Updates` trailer and is the one place that decides where a release belongs. Version comparison, the start of notes and semantic commits, and reruns all use it. A tag-only release pushes its tag with the code of a channel build.

## Channel Builds

[Channels](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#prerelease-channels) follow the common design, including for builds that also go to crates.io. rcr commits the version edits on top of the tested commit, and a rerun finds the build whose parent is that commit, whatever its base version is. A tagged commit is such a build only when its subject is `Release` and the version of the tag. Any other tagged commit, such as with `tag-updates = "none"`, is the tested commit itself. A rerun only looks for builds of the current setting.

`Git::with_channels` declares the channels of the project, and the checks for a higher release ignore their builds. A build of a channel that is no longer declared is an ordinary prerelease.

`PrereleaseChannel::next_build` selects the version for the release, `rcr channel` and `rcr set-version`. With `branch-updates = "none"`, `ReleaseRepository::highest_stable_release` finds the release that the version is compared with. A stable release can appear between a job that builds files and the job that releases them. So an exact version is also accepted when it was the next build before the latest releases. The commit must have the code of the highest stable release below the build. Otherwise a late run on an older commit would replace the release with older code.

## Releases Through Pull Requests

[Releases through pull requests](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#releases-through-tags-and-pull-requests) follow the common design. They push the tag and find the releases of the branch with the code of a tag-only release, and differ in what comes after publication. The `pull_request` module only finds and opens pull requests, so another host can implement `PullRequests`.

## Container Images

The `container` module implements [container publishing](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#container-images) in three independent parts. The archive reader takes a `docker save` file, from the classic or the OCI layout, and checks every layer against the digests in the image configuration. The registry client logs in with a token or Basic challenge and sends credentials only to the registry origin and its token realm. The tag rules choose the tags of a version.

The registry and its token realm are whatever the configuration and that registry say, so configuration validation rejects `auth = "github-token"`, the default, for any host other than `ghcr.io`, and `ContainerTarget::credentials` returns none for it. Releases run only on github.com, so there is no other GitHub registry to allow.

The publisher reads each repository, writes what is missing and reads it back. It decides the moving tags again after the uploads, so a release that landed meanwhile keeps `latest`. `ContainerReleaseHost` wraps the release host, so images follow the GitHub Release, are read back on verification and need no phase of their own. Preparation checks images and repositories through the host's `check` before the tag exists, so a dry run finds conflicts too.

## New Crates

`reserve`, `trust` and `bootstrap` set up a [new package](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#new-packages). `reserve` publishes an empty `0.0.0` library and yanks it. Cargo publishes and yanks it, attached to the terminal, so Cargo owns authentication. A placeholder has no tag, changelog or retained archive to protect, unlike a release, which never uses `cargo publish`. `bootstrap` validates the placeholder and the publisher, and reads the token, before publishing, because a published name cannot be taken back. It cannot check the token's scopes. The temporary crate lives under Cargo's home, whose parents hold no other user's Cargo configuration.

## Authentication and Actions

The execution provider of the registry owns authentication, so YAML contains no publishing logic. [crates.io Trusted Publishing](https://crates.io/docs/trusted-publishing) requires an already published crate and exchanges a GitHub OIDC identity for a short-lived token, as the official [`rust-lang/crates-io-auth-action`](https://github.com/rust-lang/crates-io-auth-action) documents. Do not assume pending-publisher support. [Preflight](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#preflight) revokes the token it exchanged.

The reusable workflow runs only on GitHub-hosted runners. A Rust guard accepts a manual dispatch of a release branch, or a `workflow_run` of a successful push for a channel build, and checks out its tested commit. A dispatch can name an earlier commit of its branch. The action checks that the commit is in the dispatched history before any step runs Cargo in the project, because Cargo configuration can run code. After setup, rcr requires a clean checkout and names the `.gitignore` lines for untracked setup output.

The standard upload action preserves the recovery files because it receives runtime credentials that composite shell steps cannot, which avoids reimplementing the upload protocol. rcr then downloads the artifact through GitHub's REST API and checks identity, run, attempt, size, digest, ZIP contents and the exact crate, bundle and source-input bytes. A successful upload flag alone cannot authorize publication. Repository tokens never follow signed download redirects, and URL downloads send no credentials.

For [attestations](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#attestations), the pinned GitHub attestation action runs after preservation and before publishing. rcr refuses to publish without its attestation ID and records the ID and subjects in diagnostics. A container image is a subject by the digest of its index, which rcr computes from the retained files before any push. `rcr verify` compares that digest with the registry's version tag and gives the index to `gh` as a file, so `gh` needs no registry login. rcr does not attest how other jobs built downloaded files.

A release has at most one [SBOM](docs/cli.md#sbom). rcr reads its format, keeps it with the recovery files and publishes those bytes. It never edits one that the project builds. For a crate it is kept beside the archive. For a binary release it is an asset in the inventory. The `sbom` kind runs the same attestation action a second time, with the same subjects and the SBOM as the predicate. `rcr verify` asks `gh` for the attestations with the predicate type of the release's SBOM, and one of them must hold that SBOM. The others can come from an attempt that failed and ran again. It compares JSON values and not bytes, because signing rewrites the JSON.

For a [generated SBOM](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#generated-sbom), rcr links `cargo-cyclonedx` as a library instead of running its command, so that a project installs nothing and no file is written into the source tree. That library promises no stable API, so its version is exact. rcr merges the documents of crates released together, replaces checkout paths with package URLs, or with the name and version of a crate that is never published to crates.io, and sets the time and serial number, so that the same commit gives the same bytes. For [container images](docs/cli.md#container-images), rcr reads the package databases of apk and dpkg from the image layers itself. They are text files with few fields. An external scanner such as Syft would be another tool to install and pin. rcr holds them in memory, so it limits the size of each file and of all of them. rcr refuses an operating system whose packages it cannot read, because a list that looks complete and is not is worse than none. It cannot recognize programs that were only copied into an image. A project lists those in CycloneDX files that rcr [includes](docs/cli.md#include-your-own-files). rcr takes their components and dependencies. It leaves out their metadata and annotations, which change with each run of a tool, and refuses a file with anything else instead of dropping it.

## Recovery

After registry acceptance, the order is the [common one](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md#release-order). Index visibility is separate from upload acceptance. A visibility timeout leaves the outcome unverified. [Docs](docs/recovery.md) cover recovery steps.

## Validation and Maintenance

Separate Test, Lint and Package workflows cover the supported floor and current stable Rust across Linux, macOS and Windows with explicit `matrix.entry` lists. [CONTRIBUTING](CONTRIBUTING.md) lists the commands.

Release Actions cache the tool and consumer Cargo dependencies. Maintainer setup uses checksum-pinned rumdl and typos binaries on the Linux x86_64 release runner. Extracted-archive consumer and CLI builds share a separate persistent Cargo target directory, while their sources and installed executables stay in temporary directories. The tool package is evicted before extracted validation, because repeated archive timestamps can otherwise reuse an older executable. Caches never replace release artifacts or skip verification.

Exercise real workflows against isolated Git remotes and local publication boundaries, including hook failures, concurrent and failed pushes, delayed visibility, ambiguous upload recovery and verification after the manifest advances. Include subprocess coverage and meaningful error paths, and aim near 100% of project-owned code without trivial tests. Coverage includes runtime and maintenance code. Production authentication is deliberately not exercised, and unavailable branch instrumentation is reported rather than inferred.

## Artwork

The original open Cargo crate and upward release arrow represent exact packaged bytes moving into a release. GitHub Copilot created the editable SVG specifically for this project on behalf of @dblock, under the repository's MIT license. No Rust logo, upstream artwork, fonts or external images were copied or adapted.

`assets/rust-crate-release.svg` is the editable source and `assets/rust-crate-release.png` its 512-pixel raster counterpart. Use a transparent background with no backplate or drop shadow, showing only the crate and arrow. Keep the visible height and vertical placement at the 160-pixel README size. README places the logo before the title with descriptive alt text. Both assets are packaged and required by distribution validation. Regenerate with librsvg's `rsvg-convert` (2.58.1 was used):

```sh
rsvg-convert --width 512 --height 512 --output assets/rust-crate-release.png assets/rust-crate-release.svg
```

After edits, inspect the full-size PNG and a 160-pixel render for clipping, legibility and transparent margins. Keep the SVG self-contained, with no scripts or external references.
