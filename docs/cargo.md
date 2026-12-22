# Cargo Packages and Registries

These Rust providers package one Cargo crate and upload the exact `.crate` bytes. They do not run `cargo publish`. To release several crates with one version, see [Several Crates per Release](cli.md#several-crates-per-release).

## Package Selection

```rust
use rust_crate_release::package::{CargoPackage, PackageProject};
use semver::Version;
use std::path::Path;

fn prepare(root: &Path, artifacts: &Path, timestamp: i64) -> rust_crate_release::Result {
    let package = CargoPackage::new(root)?;
    let metadata = package.metadata()?;
    package.set_version(&Version::new(1, 2, 3))?;
    let artifact = package.build(artifacts, timestamp)?;
    package.verify_consumer(&artifact)?;
    assert_eq!(artifact.name(), metadata.name);
    artifact.verify()
}
```

`CargoPackage::new(root)` selects `root/Cargo.toml`. `CargoPackage::from_manifest(manifest)` selects another manifest, such as a workspace member. A virtual workspace needs one.

A custom `PackageProject` implements `root`, `metadata`, `set_version`, `build` and `verify_consumer`. It can also implement `audit_contents` and `allows_generated_files`, which by default audit and allow nothing. If `allows_generated_files` returns `true`, rcr accepts archives that Cargo marked dirty, so `audit_contents` must check every other file.

## Version and Lockfile Changes

Version updates keep your TOML layout, comments and line endings. They update the crate's entry and local references in `Cargo.lock` without touching other dependencies.

- The crate needs its own `version`. A version inherited from the workspace fails.
- Mixed line endings fail.
- Commit `Cargo.lock` first. rcr never creates it.
- A failed command does not undo earlier edits.

## Retained Archives

`build(directory, source_date_epoch)` runs `cargo package --locked --offline --allow-dirty`, which also compiles the package. Fetch dependencies first. The release engine, not Cargo, requires a clean tree. The result is kept as `directory/name-version.crate`. An existing file is reused only if its bytes match and is never overwritten.

`Artifact::open(path)` reads a `.crate` and takes its identity from the archive itself. It rejects broken gzip data, unsafe paths, links, duplicate entries, several package roots, files outside the package and crates that forbid crates.io publication. `verify()` checks the retained bytes again. `verify_consumer` compiles the archive's libraries and binaries offline, and libraries also through a small dependent project. It never runs your binaries. It works in the system temporary directory, which must not be inside a Cargo project.

`vcs_commit()` returns the commit that Cargo recorded in `.cargo_vcs_info.json`, or `None` without that file. It fails on a dirty or malformed record. `vcs_source()` returns the commit and the dirty flag. Before upload, the archive commit must be the release commit, also for an archive that you supply.

## Archive Contents

Before upload, rcr compares every file in the archive with Git at the release commit. The error names each file that is missing from Git or differs.

- Symbolic links are compared through their targets, which must stay inside the repository.
- Submodule files are compared at the recorded commit.
- `Cargo.toml.orig` is compared with your `Cargo.toml`. A README or license copied from outside the package is compared with its source.
- `Cargo.toml`, `Cargo.lock` and `.cargo_vcs_info.json` are written by Cargo and not compared.
- Git applies your checkout's line-ending and other filters. An archive built with other settings shows differences.

Cargo marks a packaged file that Git does not track as dirty, even if it is ignored and listed in `include`, and rcr rejects it. To ship generated or downloaded files, list them in `generated-files` in `rcr.toml` or with `CargoPackage::generated_files`. Globs are relative to the package, `*` stops at `/` and `**` crosses it. They apply only to files that Git does not have, and each must match a file in the archive.

## Registry Publication

`CratesIoPublisher::new()` publishes to crates.io. Before uploading, it looks up the version:

| Registry Has | Result |
| --- | --- |
| The same checksum | `Reused`, without authentication. |
| Another checksum | An error. |
| No such version | It uploads once and returns `Published`. |

Any other error, including authentication and network errors, stops. Uploads are never retried or redirected. If the connection drops during an upload, check crates.io before you try again. The new version may take a while to appear. Downloads need no credentials and are checked against the registry checksum.

A custom registry implements `PackagePublisher`, with `lookup`, `publish` and `download`.

## Authentication

The publisher uses `CARGO_REGISTRY_TOKEN` if it is set. Otherwise, in GitHub Actions, it gets a short-lived token by [trusted publishing](actions.md#configure-the-cratesio-publisher), which needs `id-token: write` and a crate that already exists. It masks tokens, never stores them and revokes short-lived ones after publishing. A failed revoke after a successful publish is only a warning.

Without either, publication fails. The GitHub Actions workflow rejects a stored `CARGO_REGISTRY_TOKEN` and uses trusted publishing.

## Isolated Registry Tests

`CratesIoPublisher::with_endpoint(endpoint, token)` accepts only a loopback IP address. It never reads production credentials.
