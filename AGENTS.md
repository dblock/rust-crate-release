# Working on rust-crate-release

Read [CONTRIBUTING.md](CONTRIBUTING.md) and [DESIGN.md](DESIGN.md) first. CONTRIBUTING covers setup, checks, tests, documentation, changelogs, pull requests and Git. Follow all of it.

## Scope

rust-crate-release releases Cargo projects with typed workflows, replaceable providers and exact Cargo archives.

| Path | Holds |
| --- | --- |
| `src/` | The library and `rcr`. |
| `src/engine/tests.rs` | Real engine tests. |
| `src/actions.rs`, `src/actions/` | Actions orchestration, verification and tests. |
| `tests/support/` | CLI fixtures shared by the source and installed executables. |
| `xtask/src/` | Maintenance tooling and its tests. |

Keep one distributable crate and a private maintenance workspace member. Consumer releases of several workspace crates share one version and tag, package in one Cargo invocation and publish in dependency order (`src/package/crates.rs`).

## Invariants

Public Interface

- Public parameters take values that say what they mean, not true/false switches. This covers workflow and action inputs, `rcr.toml` keys, CLI flags and documented outputs. For example, `destinations = ["github"]` selects a GitHub-only release and `next-version = "disabled"` skips next development.
- A release is a prerelease because its version is one, such as `1.2.0-rc.1`. `version: next` selects a channel build. Attestations are a list of kinds, as in `attestations: build-provenance sbom`.
- Don't add switches like `prerelease = true`, `github-release = false` or `attest: true`. The `dry-run` input is the exception and stays a boolean. Released booleans stay until a breaking release replaces them.

Code

- Rust 1.99.1 or later is supported. Development is pinned in `rust-toolchain.toml`. Commit `Cargo.lock`.
- Follow the [GitHub Actions](https://github.com/dblock/releases-as-code/blob/master/CONVENTIONS.md#github-actions) convention: workflows name each action by its full version tag, and `.github/workflows/actions.lock` locks it to a commit. `action.yml` keeps a full commit SHA with a trailing version comment. `dtolnay/rust-toolchain` is the exception: its only tag is `v1`, and it rewrites its branches, so a commit from one of them stops being reachable. Run `gh actions-lock` after adding a workflow or an action, and never edit the lockfile by hand.
- Use stable public APIs: pulldown-cmark byte offsets rather than re-rendered Markdown, SemVer, serde, thiserror, Cargo metadata, TOML editing, SHA-256, HTTP and glob APIs.
- Implementation, fixtures and maintenance tooling are Rust.
- Canonicalize paths with `dunce`. Windows `\\?\` paths break Git bundle locking and Cargo's Git-backed package discovery.

Publication

- Releases never use `cargo publish` or replace the retained-archive upload protocol with it. Only the `rcr reserve` placeholder does.
- Validate the actual `.crate`. Prove uploaded bytes at a loopback registry without real credentials.
- Validate archive VCS identity against the prepared commit.
- Keep release identity separate from execution metadata and credentials.
- Before and after preparation and next hooks finish before literal staging. Later validation must not stage files.
- GitHub publication requires verified durable preservation before the registry changes. The standard upload action keeps selected files between preparation and release. Rust must verify the artifact identity, run and attempt, and the downloaded crate, bundle and source-input bytes. An artifact ID or a successful step is not proof.
- Require `actions: read`. Never forward the repository token to signed download URLs.

Recovery

- Reconcile real outputs, not completion flags. Never auto-load diagnostic state.
- Never overwrite published versions or release tags, retry ambiguous uploads, rewind history or discard unrelated changes.
- The only moved tags are the opt-in `floating-tags`: `vX` and `vX.Y` of a stable release, never backwards, with a leased force push after hosting.
- With `branch-updates = "pull-request"`, never push to the release branch or force a `release/` branch.
- Source inputs are immutable and bound to the same GitHub run and attempt.
- Verify against the released version and archive after next-development edits, without reading the current manifest.

## Coverage

Aim near 100% of project-owned runtime code. Cover meaningful failures and installed subprocesses, not trivial constants or excluded logic. Runtime tests need real isolated Git remotes, simulated publication, hook order and failures, concurrency and failed pushes, bounded visibility and explicit-version verification. Report unexercised production credentials and missing branch instrumentation. Never test live OIDC or artifact publication without authorization.

## Versioning

Before any version bump, check whether the current version is published on crates.io, and ask if you can't tell. Keep an unreleased version unchanged. If it is released, bump in the same PR as the change, update `Cargo.toml` and `Cargo.lock`, and keep new changelog entries under `[Unreleased]`.

| Change | `0.x` | `1.x` and Later |
| --- | --- | --- |
| Feature | Minor, reset patch. | Minor, keep patch. |
| Breaking | Minor, reset patch. Don't ask for a major. | Ask before choosing a major. |
| Fix | Patch. | Patch. |

Document migration even for breaking `0.x` changes.

## Release Safety

The root `rcr.toml` is this repository's release configuration. Keep its Keep a Changelog format, its release runner and all workspace, lint and package validation commands. [RELEASING.md](RELEASING.md) describes the maintainer procedure. It does not authorize any release action.

## Sibling Projects

This is one of several [Releases as Code](https://code.dblock.org/2026/11/12/releases-as-code.html) libraries, whose features we keep uniform. Before you add, change or remove a feature, or fix a bug the others may share, read and follow <https://raw.githubusercontent.com/dblock/releases-as-code/master/CONVENTIONS.md>. If you cannot read it, tell the user.
