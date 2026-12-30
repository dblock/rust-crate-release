# Recovery

## If a Release Fails

**Do not run it again yet.** The crate may already be published, even if a later push or GitHub Release failed. A timeout does not mean that the upload was rejected.

1. Read the failed step and the run summary in GitHub Actions.
2. Look for the version on crates.io.
3. Look for the `vX.Y.Z` tag, the GitHub Release and the next development commit.
4. [Download the release files and diagnostics](actions.md#download-and-verify-release-files). Keep them outside your checkout and do not change them.

Then fix the reported problem. Do not delete published tags, force-push, discard local edits or upload the same version again. When a release fails before its release commit, rcr puts back the tracked files that preparation edited, including those of hooks and `prepare-command`. New files and other changes stay in the checkout, and rcr lists them. Remove them before you run the release again.

To finish the release, run `rcr release --inputs PATH` with the original captured inputs. rcr checks what exists and completes the rest. Matching checksums and tags are reused, conflicts fail and the remote is never rewound. A GitHub Release that exists [keeps its notes](hosting.md#what-it-writes), even when a person edited them. [Floating tags](cli.md#floating-tags) only move forward.

In GitHub Actions, captured inputs belong to one run and attempt. A new dispatch or attempt captures its own, so it does not resume the failed one. It can still finish a release that pushed its release commit and tag. Run from the commit the release was made from, rcr finds that tagged release commit on the branch and continues from it, without a second release commit. If the branch moved and has no such commit, the run is refused, unless a [tag-only release](cli.md#tag-only-releases) or a release [through a pull request](cli.md#releases-through-pull-requests) pushed its tag. Those can still be finished from their source commit. If the next development commit was never pushed and other commits have landed since, the run still fails at that last push, so commit the next version by hand. See [Preservation and Failure Boundaries](actions.md#preservation-and-failure-boundaries) before you start another run.

After a higher version was released on the branch, what you can finish depends on what the failed run pushed:

- A release that pushed its release commit to the branch cannot be finished by a new run from its source commit. rcr says so, and you finish it by hand or with the original captured inputs.
- A [tag-only release](cli.md#tag-only-releases) that pushed its tag can be finished with the same version from its source commit, also after the branch moved. On GitHub, it does not take the latest flag from the higher version. In GitHub Actions, give that commit as the [`commit` input](actions.md#release-an-earlier-commit).
- A release whose crate is published but whose tag was never pushed cannot be finished from a fresh clone, because nothing there shows that it was started. Use the original captured inputs in a checkout that has its tag, which the `.bundle` of the failed run holds.
- A [semantic release](semantic.md) without a given version may choose another version from the same commits. When it is refused, use the original captured inputs, or release a new higher version.

A tag that only your checkout has counts as an existing tag, such as one that `rcr prepare` left. To use the original inputs of a run in GitHub Actions, download `source-inputs.json` from the failed run and pass it with `--inputs`.

## Finish a Release Through a Pull Request

With [`branch-updates = "pull-request"`](cli.md#releases-through-pull-requests), a run that cannot open the pull request fails after the crate is published. Change what the error names, then dispatch the release again with the same `version`. rcr finds the tag, publishes nothing twice, and opens the missing pull request. The branch may have moved since.

- A pull request that exists is left alone, whether it is open, merged or closed.
- A `release/vX.Y.Z` branch with the release commit, and at most the next version commit, is reused. rcr stops if it has anything else. Look at the branch, then delete it and run again.
- Do not merge the pull request by hand into another branch, or change the tag.

## Verify Without Publishing

If the upload succeeded but verification timed out, check later. [Install the CLI](../README.md#installation), then use the name, version and archive of the failed run:

```sh
rcr verify --name widget --release-version 0.1.1 \
  --archive ../widget-release-artifacts/widget-0.1.1.crate
```

It checks that version, not the one now in `Cargo.toml`, and changes nothing. `not_visible` means that the registry does not show it yet, so verify again later. Network, authentication and checksum errors are failures.

## Recovery Files

rcr keeps the `.crate`, the [SBOM](cli.md#sbom) if there is one, a `.bundle` of the release commit and `release.json`. The last one records versions, commits, the archive checksum, the last phase and any error. To finish a release with `--archive`, keep its SBOM beside the `.crate`, because the project may already have the next version.

**`release.json` is a record, not proof.** `phase = complete` does not prove that anything happened. Do not use it to skip steps, approve an upload or reset a checkout.

In the Rust API, `DirectoryReleaseStore` writes these files, and `retained_artifact(receipt)` reopens the archive and compares it with the record. A missing or changed archive fails.
