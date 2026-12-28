# Contributing

Read [Design](DESIGN.md) and [Agent Instructions](AGENTS.md) before you make changes.

## Setup and Validation

Install [rustup](https://rustup.rs), Git, curl and tar. The toolchain file selects Rust 1.99.1 with rustfmt, Clippy and LLVM tools. Then install the pinned tools that CI and publishing use:

```sh
cargo xtask setup
```

Setup keeps matching tool versions and puts actionlint in Cargo's bin directory, which must be on `PATH`. On Linux x86_64, rumdl and typos come from pinned binaries with SHA-256 checks. Versions and checksums are in `xtask/src/setup.rs`.

Before every push, run tests and lint from the repository root. Run the package check too, before you commit a change to packaging or public entry points:

```sh
cargo test --locked --workspace
cargo xtask lint
cargo xtask package
```

Checks must pass for the exact revision you push. Reuse results until the content or configuration changes. While debugging, run focused tests, such as `cargo test --locked -p xtask docs::tests`.

Compiler and Cargo warnings fail builds (`build.warnings = "deny"`). This applies to contributors, not to users of the crate. Lint covers all workspace features and targets, including benchmarks.

`cargo xtask package` builds `target/package/rust-crate-release-<version>.crate` with `cargo package --locked --allow-dirty`, so you can check before committing. It does not authorize releasing a dirty tree, and nothing is published or signed in. It checks the file allowlist, compiles the archive, runs a separate library consumer, installs `rcr` from it and runs the same CLI fixtures as the source tests. Up to four scenarios run at once, each with its own projects, remotes and destinations. Builds share `target/archive-consumer/`, from which the package itself is removed first so that an old executable is not reused.

## Tests

- Unit tests live beside their modules in `src/`. Rustdoc examples exercise public composition.
- Maintenance tests live in `xtask/src/`, including the Markdown and YAML title policies.
- Implementation tests belong in `tests/`. They run the real release engine against isolated Git remotes and a simulated registry, shared by the source and installed executables. Cover lifecycle order, edit boundaries, exact uploaded bytes, failed pushes, delayed visibility and recovery after partial success.
- Optional artifact overrides must behave the same when set, absent or empty.
- No live publication, credential exchange or registry changes. Don't add trivial tests or fake release commands for coverage.

For coverage, install and run:

```sh
cargo install --locked cargo-llvm-cov --version 0.9.1
cargo install --locked cargo-nextest --version 0.9.154
cargo llvm-cov nextest --locked --workspace --lcov --output-path target/lcov.info
```

The Test workflow sends the report to [Coveralls](https://coveralls.io/github/dblock/rust-crate-release?branch=master) and keeps `lcov.info` in its `coverage` artifact. If Coveralls says the repository is unclaimed, an administrator can claim it in its Coveralls settings to enable commit statuses. See [what real releases still have to verify](docs/actions.md#validation-limits).

### Test-Only CLI Options

The CLI fixtures use hidden options that never read production credentials and are not production configuration:

- `--test-registry DIRECTORY` publishes to a directory. It turns off GitHub hosting and configured publish commands, except an explicit `RCR_PUBLISH_COMMAND`. Verification needs the directory to exist.
- `--test-host DIRECTORY` hosts releases in a directory. GitHub-only fixtures need it without a registry.
- `--test-artifact-api URL` needs the test registry, or GitHub-only mode with the test host.
- `--test-container-registry URL` replaces the registry of every `[[containers]]` table and sends no credentials. It needs the test host.
- `--test-github-api URL` is required for simulated GitHub release notes and release pull requests, with `github-repository` configured.

The URL options accept only a loopback IP address and use a fixed dummy token, except for the container registry, which gets none.

CI runs the tests with [cargo-nextest](https://nexte.st), split across several Windows jobs with `--partition`, and the doctests once per platform with `cargo test --doc`. `cargo test --locked --workspace` runs both locally. The CLI fixtures are split into shards in `tests/cli.rs`, so that the runner can schedule them.

## Benchmarks

`cargo xtask bench-tests` times each test suite once and writes `target/benchmarks/test-suites.json`. The times include Cargo startup and, for doctests, compilation. Run it on an idle machine, more than once.

Criterion benchmarks cover Markdown parsing, changelog changes, semantic analysis, archive checks and local publication:

```sh
cargo bench --locked -p xtask --features benchmarks --bin operations
```

Compare revisions on one machine with `-- --save-baseline before` and then `-- --baseline before`. Results are in `target/criterion/`. Benchmarks use 10, 100 and 1,000 entries and a 256 KiB archive, take 20 samples, and never contact a real registry or host. They don't ship in the crate and don't gate releases.

## Documentation and Tooling

- Keep Markdown paragraphs on one line. Use title case for headings and YAML workflow, job and step names. `cargo xtask lint` checks both, plus Markdown, spelling, Rust and Actions.
- Keep vocabulary exceptions in `.typos.toml` narrow.
- Keep [Design](DESIGN.md) current. It holds only what differs from or adds to the [common design](https://github.com/dblock/releases-as-code/blob/master/DESIGN.md).
- Breaking changes to released behavior, also in `0.x`, need `UPGRADING.md` with the source and target versions, before and after examples, the steps and the PR, linked from README.
- Keep the editable SVG and PNG artwork in `assets/`, MIT licensed, at 160 pixels at the top of README, and in the package. See [Artwork](DESIGN.md#artwork).
- Keep separate Test, Lint and Package workflows and Coveralls. Matrices use explicit `matrix.entry` objects, without `include`, `exclude` or generated combinations.
- Validation workflows cancel superseded runs. Release workflows never cancel.
- A matrix toolchain applies to the whole test job, including caches and child Cargo commands. Install rustfmt and Clippy explicitly, because tests run real release validation and a toolchain override skips `rust-toolchain.toml` components.
- Use current stable dependency and tool versions, keeping the Rust 1.99.1 floor.

## Changelog

Add an entry for each feature, improvement and fix, not for typos. Append it under `## [Unreleased]` in `### Added`, `### Changed` or `### Fixed`, oldest first:

```markdown
- [#123](https://github.com/dblock/rust-crate-release/pull/123): Description - [@author](https://github.com/author).
```

Predict the PR number before you open it, then check it. Release sections are newest first, without a placeholder.

## Pull Requests and Git

- Branch from `master` as `<username>/<topic>`. Check status, branches and worktrees first, and keep unrelated changes. Use a worktree only for parallel work.
- Keep one coherent commit per PR.
- Close issues with closing references in the PR.
- You may amend your own topic branch. First check that it is yours, record the remote tip, reconcile remote changes and run tests and lint. Push with `--force-with-lease=<branch>:<recorded-sha>`.
- Never rewrite someone else's work, commit or push directly to `master`, or force-push it.
- Merge with a rebase merge, never a squash or merge commit.
- In AI-assisted commits, add the co-author trailer your tool specifies. In AI-written PRs and comments, say so and that it is on behalf of @dblock.
- After a merge, fetch with pruning, confirm the merge on GitHub, update `master` and remove your clean worktrees and merged branches. Use `git branch -D` only after you confirm the rebase merge and that no work or dependent PR is lost. Never remove dirty worktrees, active PR branches or `master`.

## Authorization

Don't merge, publish, create tags or releases, set up credentials or trusted publishing, or change protections without explicit authorization. Check the repository's protections before an authorized release. [Releasing](RELEASING.md) explains the procedure but does not authorize it.
