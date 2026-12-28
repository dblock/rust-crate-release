# Git, History, Test and Container Providers

## Git Repositories

`Git::new(root, default_branch, remote)` implements `ReleaseRepository`. `root` must be the repository root, and `remote` is a remote name, not a URL.

- Commits contain exactly the staged and validated tree. Any later change fails `assert_prepared`.
- Local tags that match are reused. Conflicting tags fail and are never moved.
- `ensure_tag_with_message` creates an annotated tag, and `tag_message` reads it without its signature. A custom provider that keeps the default methods creates lightweight tags, so reruns generate notes again.
- `preserve_bundle` writes a recovery bundle. Recovery files go in `git rev-parse --git-path rcr`, so your checkout stays clean.
- Pushes send the branch and tag atomically and read them back. A remote that already contains the release is kept, and diverged history fails.
- A [release pull request](cli.md#releases-through-pull-requests) uses `push_tag` and `push_pull_request_branch`, which never force. A custom provider that keeps the default methods fails before it publishes.
- Only [floating tags](cli.md#floating-tags) are force-pushed, with a lease, and never backwards. A tag that rcr cannot move fails before publication.
- Nothing resets your branch or discards your own changes. A release that fails before its commit puts back the files it edited. A custom provider does this through `edited_files` and `restore_files`, which restore nothing by default.

## Semantic History

`GitHistory::new(git)` implements `SemanticHistory`. It returns the commit messages since the highest stable `vX.Y.Z` tag reachable from a given commit. Other tags are ignored. Shallow clones fail. With `branch-updates = "none"`, use `GitHistory::new(git).tag_only()`, which leaves out the releases made from the given commit itself, so that a rerun reads the same commits.

## Isolated Consumers

For a full release test, use [`ReleaseTestProject`](releases.md#test-a-consumer-release). Its parts are in the `testing` module:

- `GitProject::new(files)` creates a temporary repository with a bare `origin`. `cargo_library()` supplies a small Cargo project.
- `copy_project` copies a directory, and `copy_project_selected` copies a `CopySelection::Glob`, with the [same rules](cli.md#file-globs) as `rcr.toml`, or `CopySelection::Paths`. Git metadata is skipped, links are refused and existing files are never overwritten.
- `SimulatedRegistry` and `SimulatedReleaseHost` keep uploads in a directory and count changes.

They do not change your global Git settings, sandbox untrusted code or publish anything.

## Container Images

The `container` module publishes images to any OCI registry, such as `ghcr.io`, Docker Hub or an Azure container registry. Releases use it for [`[[containers]]` tables](cli.md#container-images).

Give one image file per platform, and publish them as one index:

```rust,no_run
use rust_crate_release::container::{self, archive, registry::{Credentials, HttpRegistry}};
use semver::Version;

fn main() -> rust_crate_release::Result {
    let images = ["image-amd64.tar.gz", "image-arm64.tar.gz"]
        .into_iter()
        .map(|file| archive::read(&std::fs::read(file)?))
        .collect::<Result<Vec<_>, _>>()?;
    let credentials = Credentials::new("octocat", std::env::var("REGISTRY_TOKEN").unwrap_or_default());
    let registry = HttpRegistry::new("ghcr.io", "octocat/example", Some(credentials))?;
    match container::publish(&registry, &images, &Version::parse("1.2.3")?)? {
        Some(published) => println!("Published {} as {:?}.", published.digest, published.tags),
        None => println!("A version with a suffix takes no tags, so nothing was published."),
    }
    Ok(())
}
```

`archive::read` reads a `docker save` or `podman save --format docker-archive` file, compressed or not, or an OCI layout from newer Docker. It checks each layer against its digest. It refuses a file with several images, zstd layers or more than 2 GiB, and two files for one platform.

`HttpRegistry::new(host, repository, credentials)` logs in like `docker login`, and sends credentials only to the registry and the token server it names. It never retries. Call `publish` once per registry. A failure in one leaves the others unchanged.

A stable version gets three tags: `X.Y.Z`, `X.Y` and `latest`. `X.Y` and `latest` never move back to an older release. A version with a suffix, such as `1.2.3-rc.1`, publishes nothing. A version tag that holds another image is never replaced.

If publishing fails partway, run it again. It writes only what is missing, tags last, and marks each tag `Pushed` or `Reused`. Implement the `Registry` trait to test your own code.
