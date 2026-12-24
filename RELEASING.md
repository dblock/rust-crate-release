# Releasing

This releases rust-crate-release itself. To release your own project, see [GitHub Actions and Trusted Publishing](docs/actions.md).

These instructions are not permission to publish, dispatch workflows, create tags, set up credentials or change protections.

## Choose the Version

Check the version in `Cargo.toml` against crates.io and follow [Versioning](AGENTS.md#versioning). A documentation example, an archive or a Git tag alone does not show that a version is published.

Keep the notes under `## [Unreleased]` in `CHANGELOG.md`. The release dates that section, updates the comparison links, adds a new one and sets the next patch version. `.rumdl.toml` allows the `[Unreleased]` link while its heading is briefly absent. Never overwrite a published version or move a release tag.

## Validate the Distribution

```sh
cargo test --locked --workspace
cargo xtask lint
cargo xtask package
```

See [what these check](CONTRIBUTING.md#setup-and-validation). Before a release, also read the archive's manifest, lockfile, README, license, changelog and action and workflow files.

The root `rcr.toml` uses Keep a Changelog, GitHub hosting, workspace tests, full lint, package validation and the `rcr-release` runner. These also run for the next version. In that commit, the runner updates the version pins in README and the usage documents to the released version. `rcr.toml` and the runner do not ship in the crate.

rcr also [generates the SBOM](docs/cli.md#sbom) of the crate, `sbom.cdx.json`, and attaches it to the GitHub Release.

## Publish with GitHub Actions

The manual [Publish workflow](.github/workflows/publish.yml) calls the reusable release workflow with `tool-ref: github.sha`, so the tool and runner come from the dispatched commit. It runs `cargo xtask setup` first. Its caller needs `actions: read`, `attestations: write`, `contents: write` and `id-token: write`. The workflow signs [build provenance](docs/actions.md#attest-build-provenance) and the [SBOM](docs/actions.md#attest-an-sbom) for the crate and `sbom.cdx.json` before it publishes anything. A release from your own machine attaches the SBOM but signs nothing. Don't add an authentication action or `CARGO_REGISTRY_TOKEN`. Pin the reusable workflow and `tool-ref` together.

Trusted publishing needs a published crate. Follow the [setup guide](docs/actions.md#configure-the-cratesio-publisher) with owner `dblock`, repository `rust-crate-release`, workflow `publish.yml` and environment `release`. Read back the saved settings. Only a real release proves that they work, so don't dispatch the workflow just to test.

The release pushes its commits and the next version directly, without a PR. Removing a PR requirement lets every writer push directly, so ordinary development still uses PRs. Keep force-push and deletion protection without bypass actors.

## Publish Locally

A crate's first publication has to be local. Use a clean, full-history checkout of the default branch that matches the remote, with a Git author and push access:

```sh
cargo build --locked --bin rcr
./target/debug/rcr prepare --save-inputs .git/rcr/source-inputs.json
```

This validates, commits, packages and tags locally without publishing or pushing. Inspect the archive, notes, commit and tag.

Set a narrowly scoped crates.io token as `CARGO_REGISTRY_TOKEN`, and sign in to GitHub with `gh auth login`, `GH_TOKEN` or `GITHUB_TOKEN`. Keep credentials out of chat, shell history, Git, logs and repository secrets. Check that branch and tag rules allow the pushes, then publish:

```sh
./target/debug/rcr release --inputs .git/rcr/source-inputs.json
unset CARGO_REGISTRY_TOKEN
```

Remove the token even after a failure. rcr uploads the exact checked archive with the [registry upload protocol](https://doc.rust-lang.org/cargo/reference/registry-web-api.html#publish), because `cargo publish` would package it again.

## Confirm and Recover

Check the version and checksum on crates.io, the `vX.Y.Z` tag and commit, the GitHub Release asset and the next development commit on `master`. To verify again later:

```sh
rcr verify --name rust-crate-release --release-version X.Y.Z --archive PATH_TO_RELEASED_CRATE
```

From 0.7.0, also check both attestations of a release from GitHub Actions. Run this from the root of the repository, because `rcr verify` reads the name of the SBOM from `rcr.toml` and expects the file beside the crate. There, both `rcr verify` commands need rcr 0.7.0 or later, because older versions refuse the `sbom` key:

```sh
gh release download vX.Y.Z --repo dblock/rust-crate-release --dir target/released/vX.Y.Z
gh attestation verify target/released/vX.Y.Z/rust-crate-release-X.Y.Z.crate --repo dblock/rust-crate-release \
  --signer-workflow dblock/rust-crate-release/.github/workflows/release.yml
gh attestation verify target/released/vX.Y.Z/rust-crate-release-X.Y.Z.crate --repo dblock/rust-crate-release \
  --signer-workflow dblock/rust-crate-release/.github/workflows/release.yml \
  --predicate-type https://cyclonedx.org/bom
rcr verify --name rust-crate-release --release-version X.Y.Z \
  --archive target/released/vX.Y.Z/rust-crate-release-X.Y.Z.crate --attestations build-provenance,sbom
```

A changed file must fail. Append a byte to a copy of the crate and run `gh attestation verify` on the copy.

If a release fails, follow [Recovery](docs/recovery.md) before you do anything else.

After a release, check that the install command and `vX.Y.Z` workflow refs work, and that README has the crates.io version badge. Dates, versions and badges must show what was actually published.
