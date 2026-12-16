# Design

## Scope and Status

rust-crate-release brings the release workflows of [ruby-gem-release](https://github.com/dblock/ruby-gem-release/blob/master/DESIGN.md) and [npm-package-release](https://github.com/dblock/npm-package-release/blob/master/DESIGN.md) to Rust and Cargo. The `0.1.0` interface includes a typed numeric/semantic release engine, rcr CLI/configuration, reusable/composite Actions, workflow/hook/execution building blocks, Markdown/changelogs, Cargo/registry/Git/hosting providers, durable diagnostics, and isolated testing helpers.

Use repository/crate `rust-crate-release`, Rust import `rust_crate_release`, CLI `rcr`, and trusted built-in configuration `rcr.toml`. Rust 2024 and Rust 1.99.1 are the supported floor and development toolchain. Runtime dependencies use public Markdown, SemVer, serde/JSON, error, TOML, archive, temporary-directory, SHA-256, HTTP/TLS, and glob APIs; verify current stable releases against this floor rather than copying the reference ecosystems.

## Public Interfaces and Layout

The library in `src/` exposes typed `Step<Input, Output>` contracts and sequential workflows whose adjacent types compose. Release lifecycle types encode validation, commitment, and artifact preparation prerequisites; they do not prove arbitrary custom providers safe. Keep immutable release identity separate from execution snapshots, platform clients, and diagnostics. Use Rust traits, structs, owned data, and explicit error types rather than a dynamic context map.

Built-in commands are `rcr prepare`, `rcr release`, and read-only `rcr verify`, with numeric defaults and optional data-only `rcr.toml` overrides. Release commands discover the default branch from Actions repository metadata or the configured remote's advertised HEAD, never the current branch. An optional exact `branches` list replaces the default branch as the set of branches a numeric release may run from: the checked-out listed branch receives the release commit, tag, and next development version, the default branch is untouched, and its GitHub Release is created with `make_latest: "false"` unless it is the default branch. Semantic workflows reject the list. GitHub hosting discovers the repository from Actions metadata or a github.com remote URL and has an explicit disable option. Read-only verification and terminal notification do not require Git discovery. Projects needing custom typed workflows, hooks, validators, or providers select a trusted argv runner using `cli::main_with`, conventionally an `xtask`; stock CLI and Actions preserve that configuration through internal dispatch. Both interfaces use the same engine. The SDK's private runner maintains released documentation pins during next-development edits, and its manual `publish.yml` caller binds the reusable workflow/tool to the dispatch SHA without configuring external credentials or protections. [CLI and Configuration](docs/cli.md) defines commands, channels, options, compatibility errors, and defaults. Explicit immutable source-input files bridge separate commands; GitHub transport additionally binds repository/workflow/run/attempt, never downloaded execution state or diagnostic completion flags.

The root is one distributable library/CLI crate. The private `xtask/` workspace member provides maintenance commands and is excluded from the archive. `Cargo.lock` is committed for the executable. Shared fixtures in `tests/support/` run real processes against the source binary and the binary installed from the actual extracted archive, including unset/empty/supplied archive overrides, next-development validation, semantic decisions, historical verification, invalid configuration, and run-bound source inputs.

## Feature Parity

| Area | Capability |
| --- | --- |
| Composition | Typed steps, numeric and semantic workflows, observers, replaceable components, and a public Rust API. |
| Hooks | Ordered typed before/after hooks, trusted preparation/next edits, skipped-operation semantics, and failure context retaining the original error. |
| Providers | Independent package, registry, Git, hosting, changelog, version-policy, validator, artifact-store, verification, and local/GitHub execution interfaces. |
| Release Data | Immutable name/version/source identity, explicit manifest version, step history, outcomes versus conclusions, and credential-free execution snapshots. |
| Cargo | Root package discovery, manifest/lock synchronization, reproducible `.crate` packaging, installed-artifact checks, exact-byte upload, and SHA-256 verification. |
| Changelogs | Intridea and Keep a Changelog conventions, generated semantic notes, source-preserving Markdown section edits, Unicode/CRLF handling, and meaningful-note validation. |
| Semantic Releases | Conventional Commits, highest reachable stable tag, shallow-history rejection, source-bound analysis, explicit version overrides, and optional next-development preparation. |
| Git and Hosting | Clean/default-branch or listed patch-branch and concurrency guards, literal trusted staging, release commits/tags, atomic remote updates, recovery bundles, hosted notes, and archive assets. |
| Recovery | Independently idempotent output reconciliation, durable pre-publication artifacts, diagnostic receipts, standalone verification, and fail-closed conflicts. |
| Consumers | Disposable Git projects, local publication/hosting adapters, hook examples, and shared real-process source/installed CLI tests without live registry mutations. |
| Actions | A reusable workflow and composite action using the same engine, explicit permissions/environment/concurrency, durable artifact preservation, and failure summaries. |

Built-ins initially target one explicitly selected Cargo package, crates.io, Git, and optional GitHub Releases, matching the reference projects' single-package scope. Multi-crate dependency ordering, alternate built-in registries/hosts, prerelease channels, and a general parallel scheduler are not existing peer features and remain outside this port. Public provider contracts must not hard-code GitHub as the execution platform or crates.io as every registry.

The explicit GitHub-only publication target selects one Cargo binary product independently of registry publication policy, including private workspace members. Project commands package and exercise retained assets; a source-bound SHA-256 inventory represents these files without pretending they are Cargo archives. The same typed preparation, preservation, push, hosting, next-development, and verification stages apply, with no registry publisher or authentication stage. GitHub-only asset reconciliation never replaces conflicting hosted bytes or metadata. Workspace path dependency requirements targeting the selected product advance with its explicit manifest version and lockfile, without orchestrating other packages.

## Cargo Artifact Boundary

Without asset configuration, opt-in `publication = "github"` is a source-only lifecycle: there is no package build, archive, registry publisher, registry authentication, or product asset upload. Private packages are accepted only through the explicit source metadata constructor; default Cargo publication policy remains strict. The same typed engine validates and versions source, creates the release commit/tag/bundle, verifies durable recovery bytes, pushes refs, creates immutable matching GitHub metadata, and optionally advances development. Hosting is independently checked before development and again afterward against the captured commit/notes and remote tag. `Verification::Hosted` is distinct from archive verification. See [SDK Migration](UPGRADING.md).

[`cargo package`](https://doc.rust-lang.org/cargo/commands/cargo-package.html) creates and verifies a `.crate`; [`cargo publish`](https://doc.rust-lang.org/cargo/commands/cargo-publish.html) packages again and accepts no retained archive argument. Therefore, invoking `cargo publish` and comparing its output afterward is not evidence that the checked bytes were uploaded.

The publisher uses Cargo's documented [registry Web API](https://doc.rust-lang.org/cargo/reference/registry-web-api.html#publish): a PUT to `/api/v1/crates/new` containing length-prefixed JSON upload metadata followed by the length-prefixed, retained `.crate` bytes. Derive and validate metadata from Cargo's normalized package manifest/metadata, including dependency renames, kinds, target conditions, features, registry mapping, license, README, and Rust version. Check lengths, identity, publish restrictions, and credential origin before mutation. Keep the package builder and registry uploader independent.

Prove this boundary against a local simulated Cargo-compatible registry: capture the request, compare its archive bytes and SHA-256 to the validated artifact, inspect metadata for supported manifest forms, then build consumers from the downloaded archive. A successful Cargo dry run alone is insufficient. No real-registry upload is part of PR tests.

GitHub hosting and local publication adapters use the same single-read archive validation as the registry publisher, so validation and upload consume one byte snapshot. The registry, hosting, and Actions simulators share a bare HTTP(S) loopback-origin check; production endpoint and credential policies remain provider-specific.

## Release Sequence and Recovery

Capture source identity/date once; reject dirty/shallow or conflicting state and branches other than the default or a listed one before edits. Stage only trusted preparation changes and retain the intended tree. Validate, commit, package reproducibly, inspect the normalized manifest, exercise the actual archive, and create the local tag/bundle. Preserve artifacts durably before any publication; Actions upload failure must prevent upload to the registry.

`prepare` stops before publication and whole-release success. `release` repeats preparation and reconciles each actual output; no downloaded checkpoint, phase flag, or diagnostic journal may authorize skipping work. Reuse matching immutable artifacts, registry checksums, tags, commits, and hosted assets; fail on conflicts without moving published tags, discarding changes, or automatically republishing ambiguous uploads.

After registry acceptance, atomically push the release commit/tag, read back refs, create the hosted release with the archive, then validate/commit/push the optional next development version. Final verification uses the captured released version and retained archive, never the advanced manifest or HEAD. Index visibility is separate from upload acceptance: bound retries for structured absence only, retain an unverified outcome on visibility timeout, and fail on authentication, transport, metadata, or checksum errors. Persist diagnostics and summaries without credentials.

Numeric workflows default to automatic changelog detection and a next patch version. Keep a Changelog and Intridea formats are detected from parsed headings in the configured file; absent files select no file updates and fallback `Release X.Y.Z.` notes. Empty, unknown, or mixed formats fail before source edits. Each workflow resolves one concrete provider for preparation and next development; explicit format or disabled settings override detection. Handwritten updates require meaningful notes. Semantic workflows capture Conventional Commits analysis once against the source and highest reachable numeric tag; first release defaults to `1.0.0`, breaking commits imply major even in `0.x`, automatic selects generated changelog updates, and next-development edits default off. Generated notes and source-bound decisions must survive separate Actions preparation/publication commands without reanalyzing against a newly created tag.

## Authentication and Actions

The registry owns authentication through the execution provider; YAML must not embed ecosystem-specific publishing logic. [crates.io Trusted Publishing](https://crates.io/docs/trusted-publishing) currently requires an already published crate and exchanges a GitHub OIDC identity for a short-lived token. The official [`rust-lang/crates-io-auth-action`](https://github.com/rust-lang/crates-io-auth-action) documents that exchange. Do not copy npm token semantics, assume pending-publisher support, or persist tokens in diagnostics, Git, or repository secrets.

The reusable workflow requires manual branch dispatch on GitHub-hosted runners, a Rust guard accepting only the default branch or an exactly listed one, a `release` environment, explicit OIDC/content permissions, artifact-read permission, durable artifacts, and concurrency guards. Composite callers supply equivalent job-level prerequisites. Rust prepares the release and explicit inputs, the standard GitHub upload action preserves selected recovery files, then Rust independently downloads the immutable artifact through GitHub's public REST API. Before registry mutation it checks identity/run/attempt, size/digest, ZIP contents, and exact retained crate/bundle/source-input bytes. An upload-success flag cannot authorize publication. The standard action receives runtime credentials unavailable to composite shell steps, avoiding reimplementation of the artifact upload protocol. Repository tokens never follow signed download redirects. Hidden final diagnostics survive failure. [GitHub Actions and Trusted Publishing](docs/actions.md) covers project setup, permissions, operation, and service-validation limits. External publisher/environment/protection configuration belongs to the consuming repository; it is not performed by installing the crate.

## Validation and Maintenance

Separate Test, Lint, and Package workflows exercise Rust's supported floor and current stable across Linux, macOS, and Windows using explicit `matrix.entry` lists. `cargo xtask lint` combines rustfmt, Clippy, rustdoc warnings, rumdl Markdown structure checks, typos spelling, actionlint, and tested Markdown/YAML-aware policy checks. `cargo xtask package` builds, inspects, extracts, and compiles a consumer against the actual `.crate`, not the source checkout. Distribution validation does not perform registry publication; loopback runtime tests prove the upload boundary separately.

Release Actions cache the tool and consumer Cargo dependencies. Maintainer setup uses checksum-pinned upstream rumdl/typos binaries on the Linux x86_64 release runner instead of source installations. Extracted-archive consumer and CLI builds share a separate persistent Cargo target directory, while their sources and installed executables remain isolated temporary files. The tool package itself is evicted before extracted validation because repeated archive timestamps can otherwise reuse an older executable; dependencies remain cached. All validation phases still run, and build caches never replace durable release artifacts or authorize skipping preservation/publication verification.

Exercise real workflows against isolated Git remotes and local publication boundaries, including hook failures, concurrent/failed pushes, delayed visibility, ambiguous upload recovery, and verification after the manifest advances. Include subprocess coverage and meaningful error paths; aim near 100% of project-owned runtime code without trivial tests or excluding real logic. Coverage includes runtime and maintenance code; production authentication is deliberately not exercised, and unavailable branch instrumentation is reported rather than inferred.

Keep this design focused on the current agreed architecture and relevant constraints; remove superseded proposals rather than appending an implementation diary.

## Artwork

The original open Cargo crate and upward release arrow represent exact packaged bytes moving into a release. GitHub Copilot created the editable SVG specifically for this project on behalf of @dblock; it is covered by the repository's MIT license. No Rust logo, upstream artwork, fonts, or external images were copied or adapted.

Keep `assets/rust-crate-release.svg` as the editable source and `assets/rust-crate-release.png` as its 512-pixel raster counterpart. Use a transparent background with no backplate or drop shadow, showing only the crate and arrow. Match the npm sibling's visible height and vertical placement at the shared 160-pixel README size. README places the logo before the title with descriptive alt text. Both assets are explicitly packaged and required by distribution validation. Regenerate with librsvg's existing `rsvg-convert` command (2.58.1 was used):

```sh
rsvg-convert --width 512 --height 512 --output assets/rust-crate-release.png assets/rust-crate-release.svg
```

Inspect the full-size PNG and a separate 160-pixel render for clipping, legibility, and preserved transparent margins after edits. Keep the SVG self-contained, free of scripts/external references, and retain editable source, licensing, README placement, and packaged files.
