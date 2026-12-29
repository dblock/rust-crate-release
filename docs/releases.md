# Rust API

Use the library when the [CLI](cli.md) and [GitHub Actions](actions.md) are not enough, to add hooks, custom providers or your own steps. To publish from GitHub, start with [GitHub Actions](actions.md).

- [Custom Hooks](#custom-hooks) run your code around release steps.
- [Cargo and Registries](cargo.md), [Git Repositories](providers.md) and [GitHub Hosting](hosting.md) describe the providers.
- [Typed Workflows](workflows.md) compose your own steps.

## Configure Providers

```no_run
use std::sync::Arc;
use rust_crate_release::{
    Result,
    changelog::IntrideaChangelog,
    engine::{ReleaseRequest, ReleaseWorkflow},
    git::{Git, ReleaseRepository},
    package::CargoPackage,
    registry::CratesIoPublisher,
    store::DirectoryReleaseStore,
};

fn release_project() -> Result {
    let repository = Arc::new(Git::new(".", "master", "origin")?);
    let store = Arc::new(DirectoryReleaseStore::new(repository.artifact_directory()?)?);
    let mut workflow = ReleaseWorkflow::new(
        repository,
        Arc::new(CargoPackage::new(".")?),
        Arc::new(CratesIoPublisher::new()?),
        store,
    );
    workflow.components.changelog = Arc::new(IntrideaChangelog::default());
    let prepared = workflow.prepare(ReleaseRequest::default())?;
    let request = ReleaseRequest {
        captured: Some(prepared.captured().clone()),
        ..ReleaseRequest::default()
    };
    let released = workflow.release(request)?;
    assert_eq!(released.release().version(), prepared.release().version());
    Ok(())
}
```

Publication needs credentials and remote write access. In tests, inject `testing::SimulatedRegistry` and `testing::SimulatedReleaseHost` instead.

The defaults are numeric releases, automatic changelog detection, UTC dates, `cargo fmt`, `test` and Clippy validation, a next patch version, local execution and preservation, bounded registry verification and no hosted release. Replace any provider in `workflow.components`: package, registry, repository, changelog, clock, validator, next-version policy, hosting, execution, artifact preservation, verification and diagnostics. For the changelog, use `AutomaticChangelog` (default), `KeepAChangelog`, `IntrideaChangelog` or `NoChangelog`. Set `branch_updates` to `BranchUpdates::None` and `next_version` to `NextVersion::Disabled` for a [tag-only release](cli.md#tag-only-releases). `semantic(history)` switches to [semantic releases](semantic.md) without a next version. Change components before you build or run the workflow.

## Typed Lifecycle

| Method | Steps |
| --- | --- |
| `prepare_workflow()`, `prepare` | Capture, analyze, prepare, validate, commit and build. It tags locally and keeps the archive and a Git bundle. It does not publish or push. |
| `release_workflow()`, `release` | The same, then preserve, publish, push the release branch and tag (or only the tag of a [tag-only release](cli.md#tag-only-releases)), host, move floating tags, prepare the next version and verify. |

`prepare` and `release` also run diagnostics and configured observers. Each step implements `Step<Input>` with its own output marker type. `components.floating_tags` selects the [floating tags](cli.md#floating-tags) and adds a `floating-tags` step after hosting. A disabled host or next version is recorded as `Skipped`.

`pull_requests(...)` takes a `ReleasePullRequests` and makes a release [through a pull request](cli.md#releases-through-pull-requests). It sets `components.pull_requests` and sets `components.branch_updates` to `BranchUpdates::PullRequest`.

## Custom Hooks

Use a hook for project work, such as updating a `VERSION` file. Start with the [example](#edit-a-file-in-a-hook). `ReleaseHooks` has a typed list of hooks for every step, and hooks receive read-only input, output and execution data.

Only these hooks may edit source files:

| Hook | Runs | Edits Go Into |
| --- | --- | --- |
| `prepare.before` | Before manifest and changelog edits. | The release commit and archive. |
| `prepare.after` | After manifest and changelog edits, before staging. | The release commit and archive. |
| `next.before` | After publication, push and hosting, before development edits. | The next development commit. |
| `next.after` | After development edits, before staging. | The next development commit. |

- Implement `LifecycleHook<Analyzed, Edited>` for `prepare`, or `LifecycleHook<Hosted, NextEdited>` for `next`, and add it with `workflow.hooks.prepare = workflow.hooks.prepare.with(hook)`.
- `next` hooks run even without a next version. Check `NextEdited::next_version()` first.
- Hooks may run again during recovery, so make edits repeatable. Do not blindly append text.
- Do not stage, commit or move `HEAD` in a hook, or in a project command. rcr stops with an error that names both commits, and never pushes the extra one. If the commit is made while or after the last crate is published, rcr first pushes the tag and creates the GitHub Release. If it is made between two crates of a workspace, rcr stops before both, but a channel build already has its tag. Change the hook or the command, remove the extra commit from the branch, then [recover the release](recovery.md).
- Do not edit files in other hooks, such as `publish.after`. The archive is already built, and the edits can fail the clean-tree check or stay uncommitted.
- Validators must not change files either. rcr keeps unexpected edits and stops before committing.
- A hook error stops the release.

### Edit a File in a Hook

This example keeps `VERSION` in step with `Cargo.toml`. It is a local runner. To use the hooks with the CLI and Actions workflow instead, register them in a [project runner](cli.md#project-runners).

Add the library as a development dependency:

```sh
cargo add --dev rust-crate-release@0.9.0
```

Create `examples/release.rs`:

```no_run
use rust_crate_release::{
    Result,
    engine::{Analyzed, Edited, Hosted, NextEdited, ReleaseRequest, ReleaseWorkflow},
    execution::ExecutionContext,
    git::{Git, ReleaseRepository},
    hooks::LifecycleHook,
    package::{CargoPackage, PackageProject},
    registry::CratesIoPublisher,
    store::DirectoryReleaseStore,
};
use std::{fs, sync::Arc};

struct VersionFile;

impl VersionFile {
    fn update(&self) -> Result {
        let package = CargoPackage::new(".")?;
        fs::write(
            package.root().join("VERSION"),
            format!("{}\n", package.metadata()?.version),
        )?;
        Ok(())
    }
}

impl LifecycleHook<Analyzed, Edited> for VersionFile {
    fn id(&self) -> &str {
        "release-version-file"
    }

    fn after(&self, _: &Edited, _: &ExecutionContext) -> Result {
        self.update()
    }
}

impl LifecycleHook<Hosted, NextEdited> for VersionFile {
    fn id(&self) -> &str {
        "development-version-file"
    }

    fn after(&self, _: &NextEdited, _: &ExecutionContext) -> Result {
        self.update()
    }
}

fn main() -> Result {
    let repository = Arc::new(Git::new(".", "main", "origin")?);
    let store = Arc::new(DirectoryReleaseStore::new(
        repository.artifact_directory()?,
    )?);
    let mut workflow = ReleaseWorkflow::new(
        repository,
        Arc::new(CargoPackage::new(".")?),
        Arc::new(CratesIoPublisher::new()?),
        store,
    );
    workflow.hooks.prepare = workflow.hooks.prepare.with(VersionFile);
    workflow.hooks.next = workflow.hooks.next.with(VersionFile);

    workflow.release(ReleaseRequest::default())?;
    Ok(())
}
```

Commit the example, `Cargo.toml` and `Cargo.lock`. Set up [local publication](cli.md#local-publication), including `CARGO_REGISTRY_TOKEN` and Git push access. Replace `main` if your default branch differs. Then, on a clean default branch, run:

```sh
cargo run --example release
```

**This publishes and pushes a real release.** The runner uses the library defaults and does not read `rcr.toml`.

`VERSION` holds the released version in the release commit and archive, and the next version in the development commit. Add `VERSION` to your manifest's `include` list if you have one. To try it without publishing or pushing, replace `workflow.release(...)` with `workflow.prepare(...)`. That still edits, commits and tags locally.

### Observe Authentication and Git Operations

These hooks observe and must not edit source or move refs. A hook error stops later changes.

| Hook | Surrounds |
| --- | --- |
| `tag: LifecycleHooks<Committed, Committed>` | Local tag creation, after archive verification. |
| `authenticate: LifecycleHooks<Preserved, Preserved>` | The registry credential exchange. It never sees credentials, and crates.io skips it when the version exists. |
| `commit_next: LifecycleHooks<NextEdited, Development>` | The development commit. |
| `push_next: LifecycleHooks<Development, Development>` | The development push. |

If an `authenticate` after hook fails, the short-lived token is revoked and nothing is uploaded. `commit_next` and `push_next` do not run without a next version, and `push_next` does not run with a release pull request. Custom publishers can override `publish_with_authentication` to mark where they authenticate.

## Test a Consumer Release

`testing::ReleaseTestProject` runs a real release against a temporary Git remote, a local registry and a local release host.

```no_run
use std::path::{Path, PathBuf};
use rust_crate_release::{Result, testing::{CopySelection, GitProject, ReleaseTestProject}};

fn check_release() -> Result {
    let files = ["Cargo.toml", "Cargo.lock", "src/lib.rs", "rcr.toml", "CHANGELOG.md"]
        .map(PathBuf::from).to_vec();
    let project = GitProject::from_project(Path::new("."), &CopySelection::Paths(files))?;
    let mut fixture = ReleaseTestProject::new(project)?;
    fixture.configure_workflow(|workflow| {
        // Register the same project-owned hooks used by the production runner.
        let _ = workflow;
        Ok(())
    });
    let released = fixture.release(None)?;
    assert_eq!(released["verification"]["status"], "verified");
    let release_manifest = fixture.remote_file("v0.1.0", Path::new("Cargo.toml"))?;
    let development_manifest = fixture.remote_file("master", Path::new("Cargo.toml"))?;
    assert_ne!(release_manifest, development_manifest);
    Ok(())
}
```

- `CopySelection::Paths` lists the files to copy. Git metadata and build output are not copied, and your `.gitignore` is kept.
- `configure_workflow` receives the configured production workflow. Register your hooks there. Publication, hosting, execution, preservation and verification are then replaced with local ones.
- `run(&args)` takes normal CLI arguments.
- `remote_file(reference, path)` reads a committed file from the test remote.
- `process(program, prefix_args, &["release"])` tests your runner in a separate process, for example `cargo` with `["run", "--locked", "--example", "release", "--"]`. Production publish commands and publication credentials are removed. Keep the adapters that the fixture selects.
- The process gets `RCR_FIXTURE_ACTIVE=1`. Start a release integration test with `if testing::in_release_fixture() { return Ok(()); }` so that it does not release recursively. For in-process fixtures, leave that test out of validation, for example with `cargo test --locked --lib`.

Fixtures are not a sandbox for untrusted hooks or providers.

## Capture Inputs Once

`prepare` captures package data, the source commit, the remote head, the source time and the release date. To publish exactly what you prepared, pass `prepared.captured().clone()` as `ReleaseRequest::captured`, as in the [first example](#configure-providers). The engine checks it again, including the version and any semantic decision. It holds no progress, so it never skips a step. Do not restore it automatically for a later run.

rcr stops on a dirty checkout, the wrong branch, a diverged remote, a conflicting tag, an invalid version or a semantic result with nothing to release. An explicit version may raise the manifest version but never lower it. Dates use the configured time zone.

## Validate and Preserve Exact Bytes

`CommandValidator` runs commands without a shell. By default it runs `cargo fmt --all -- --check`, `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings`. Set another validator for your own checks.

`ReleaseRequest::archive` selects an archive to publish. An absent or empty path packages the crate or reuses a matching retained archive. An invalid path fails. The archive must match the name, version and release commit, and passes the [consumer check](cargo.md#retained-archives) every time.

The build keeps `<name>-<version>.crate`, `<name>-<version>.bundle`, `release.json` and `execution.json`, without credentials. `ArtifactPreserver::preserve` must succeed before publication. `LocalArtifacts` refuses to run in GitHub Actions, which needs durable storage such as `actions::GitHubArtifacts`.

## Reconcile Partial Releases

To finish a partial release, run it again with the same captured inputs and archive. rcr completes what is missing. It does not publish twice, move tags or rewrite the remote. See [Recovery](recovery.md).

If the registry does not show the version in time, the result is `Verification::NotVisible`, and hosting and the next version still happen. Other registry errors fail the release. If validation fails, `release` and `prepare` [restore the release files](recovery.md). Fix the problem and repeat with the same captured inputs, or capture again if you commit a fix.

To verify without publishing, use `ReleaseVerifier::verify(release, archive, publisher)`. It does not need the current manifest or `HEAD`.
