# GitHub Release Hosting

This Rust provider creates the GitHub Release and uploads the `.crate`. The CLI and workflow use it for you; see [GitHub-Only Releases](cli.md#github-only-releases).

```rust
use rust_crate_release::hosting::{GitHubReleaseHost, ReleaseHost};
use rust_crate_release::package::Artifact;
use rust_crate_release::{Release, Result};

fn host(release: &Release, commit: &str, notes: &str, artifact: &Artifact) -> Result {
    GitHubReleaseHost::new("owner/repository")?.publish(release, commit, notes, artifact)
}
```

Push the tag first, because hosting never creates, moves or deletes Git refs. `commit` is the full ID of the release commit.

## Authentication

The token comes from `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth token --hostname github.com`. It needs `contents: write`. It is never stored or logged. API calls go only to `api.github.com` and `uploads.github.com`. Asset downloads follow HTTPS redirects without the token. No proxies are used.

## What It Writes

A missing release is created with the tag as its title, your notes, `draft: false` and `prerelease` set from the version. A prerelease, such as `1.2.0-rc.1` or a channel build, is never marked latest. An existing release is updated only where it differs.

Notes are written only when the release is created, in the same request. A rerun keeps the notes of a release that exists, even when a person edited or removed them.

`.latest(false)` also keeps a stable release from becoming the latest one. The CLI uses it for [patch branches](cli.md#patch-branches). A rerun corrects a wrong prerelease or latest flag. A release that should be the latest one takes the flag only from a lower version, and a new one is created with `make_latest: "false"` when the latest release has a higher version.

The asset is `{name}-{version}.crate`. An asset with the same size and checksum is reused. A different one with that name is replaced, and other assets are kept. Duplicates of that name fail.

## Pull Requests

`GitHubReleaseHost` also implements `pull_request::PullRequests`, which finds and opens the pull requests of [releases through tags and pull requests](cli.md#releases-through-pull-requests). It needs `pull-requests: write`. Only branches of the same repository count, never a fork.

## Recovery

GitHub changes are not retried or rolled back. A failure can leave a new release, a removed old asset or an uploaded asset with a lost response. Publish again to reconcile. Only a `404` with `Not Found` counts as a missing release, and other errors stop.

## Isolated Tests

`GitHubReleaseHost::for_test_server(repository, endpoint)` accepts only a loopback IP address and uses a dummy token.
