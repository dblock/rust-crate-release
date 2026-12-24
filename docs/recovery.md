# Recovery

## If a Release Fails

**Do not run it again yet.** The crate may already be published, even if a later push or GitHub Release failed. A timeout does not mean that the upload was rejected.

1. Read the failed step and the run summary in GitHub Actions.
2. Look for the version on crates.io.
3. Look for the `vX.Y.Z` tag, the GitHub Release and the next development commit.
4. [Download the release files and diagnostics](actions.md#download-and-verify-release-files). Keep them outside your checkout and do not change them.

Then fix the reported problem. Do not delete published tags, force-push, discard local edits or upload the same version again. When a release fails before its release commit, rcr puts back the tracked files that preparation edited, including those of hooks and `prepare-command`. New files and other changes stay in the checkout, and rcr lists them. Remove them before you run the release again.

To finish the release, run `rcr release --inputs PATH` with the original captured inputs. rcr checks what exists and completes the rest. Matching checksums and tags are reused, conflicts fail and the remote is never rewound. [Floating tags](cli.md#floating-tags) only move forward.

In GitHub Actions, captured inputs belong to one run and attempt. A new dispatch or attempt captures its own, so it does not resume the failed one. It can still finish a release that pushed its release commit and tag. Run from the commit the release was made from, rcr finds that tagged release commit on the branch and continues from it, without a second release commit. It is refused after a higher version was released on the branch, and when the branch moved for another reason. If the next development commit was never pushed and other commits have landed since, the run still fails at that last push, so commit the next version by hand. See [Preservation and Failure Boundaries](actions.md#preservation-and-failure-boundaries) before you start another run.

## Verify Without Publishing

If the upload succeeded but verification timed out, check later. [Install the CLI](../README.md#installation), then use the name, version and archive of the failed run:

```sh
rcr verify --name widget --release-version 0.1.1 \
  --archive ../widget-release-artifacts/widget-0.1.1.crate
```

It checks that version, not the one now in `Cargo.toml`, and changes nothing. `not_visible` means that the registry does not show it yet, so verify again later. Network, authentication and checksum errors are failures.

## Recovery Files

rcr keeps the `.crate`, the [SBOM](cli.md#sbom) if there is one, a `.bundle` of the release commit and `release.json`. The last one records versions, commits, the archive checksum, the last phase and any error. To finish a release with `--archive`, keep its SBOM beside the `.crate`, because the project may already build the SBOM of the next version.

**`release.json` is a record, not proof.** `phase = complete` does not prove that anything happened. Do not use it to skip steps, approve an upload or reset a checkout.

In the Rust API, `DirectoryReleaseStore` writes these files, and `retained_artifact(receipt)` reopens the archive and compares it with the record. A missing or changed archive fails.
