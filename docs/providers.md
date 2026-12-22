# Release Providers

## Git Repositories

Construct `Git::new(root, default_branch, remote)` and use it through `ReleaseRepository`. The directory must be the canonical Git root; the configured remote is a name, not a URL or arbitrary command option. `inspect` captures the current default-branch head/tree, remote head, and source timestamp; callers separately enforce clean state and the expected concurrency relationship.

Canonical paths use `dunce` to retain normal Windows drive/UNC syntax where safe. Rust's verbatim `\\?\` paths are valid filesystem inputs but can break Git's bundle locking and Cargo's Git-backed package discovery; filesystem identity and containment checks remain canonical.

Trusted preparation starts from a clean checkout. `stage_changes` enumerates changed and untracked paths, stages literal names rather than glob-expanded pathspecs, and returns the index tree. After validation, `assert_prepared(tree)` rejects index, tracked, or untracked changes. `commit` uses only that exact tree and reuses an existing matching HEAD rather than making an empty duplicate. If a remote descendant already contains precisely the staged tree, a compare-and-swap fast-forward adopts that matching commit without rewriting source or creating equivalent divergent history.

`ensure_tag` reuses matching local tags and rejects conflicts without moving them. `ensure_tag_with_message` creates an annotated tag with an exact message the same way, and `tag_message` reads an annotated tag's message without its signature. Their defaults create a lightweight tag and read no message, so with a custom repository provider a run on an existing tag generates its notes again, as before. `preserve_bundle` writes an immutable recovery bundle containing the matching release tag. The default artifact directory is inside Git's private metadata (`git rev-parse --git-path rcr`), so retained diagnostics do not dirty consumer projects or require modifying their ignore files.

`push_release` checks current remote refs, atomically pushes the release branch/tag, then reads them back. A remote descendant already containing the release is preserved rather than rewound; conflicting tags or divergent concurrent history fail. `push_development` likewise reuses matching/descendant output and refuses divergent updates. Only `move_floating_tags` force-pushes, and only the opt-in [floating tags](cli.md#floating-tags): it leases each on the value it read, never moves one backwards, and reads them back. `check_floating_tags` rejects a tag that it cannot move before publication, and `verify_floating_tags` checks them again during final verification. No method resets, discards user edits, or authorizes retrying a registry upload.

## Semantic History

`GitHistory::new(git)` implements `SemanticHistory`. It rejects shallow repositories, selects the highest numerically reachable stable `v<version>` tag, and returns full commit messages after that baseline in chronological history order. Prerelease/build-metadata tags and noncanonical tag formats do not select a baseline. Discovery binds to an explicit complete source object ID rather than whichever HEAD exists later.

## Isolated Consumers

`testing::GitProject::new(files)` creates a disposable real working repository and bare `origin`, with a committed default branch. `cargo_library()` supplies a small dependency-free Cargo project with matching manifest/lockfile and changelog. Fixtures disable signing, inherited hooks, and automatic newline conversion through local configuration; they do not change global Git settings.

`copy_project(source, destination)` recursively includes hidden files but skips Git metadata and its platform aliases, without following symbolic links. `copy_project_selected` accepts `CopySelection::Glob` with portable forward-slash patterns or `CopySelection::Paths` containing exact relative files. Globs include hidden files; arrays retain literal bracket/star semantics, and duplicate selections are deduplicated. Selected files must remain inside their canonical source root. Copying refuses overlapping roots, metadata selections, links, and overwriting existing destination files.

`LocalRegistry` implements the real publisher interface by retaining validated archives in a local directory, refusing version/checksum conflicts, and reusing identical bytes. `DirectoryReleaseHost` retains captured metadata and the exact archive under the release tag; matching output is reused and differing owned metadata/assets are replaced. Both expose mutation counts for behavioral assertions and are selected only by explicit injection.

The helpers are framework-independent and do not sandbox trusted callbacks or replace production publication with a simulation implicitly. Release tests must inject explicit local registry/hosting adapters; no fixture helper authorizes network publication or credential setup.

## Container Images

The `container` module publishes a container image to a repository of any registry that speaks the OCI distribution protocol, such as `ghcr.io`, Docker Hub, or an Azure container registry. A release uses it for the `[[container]]` tables of [`rcr.toml`](cli.md#container-images). Use the module directly to publish from your own code.

Read each platform's image file, then publish them together as one index:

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

`archive::read` takes the file that `docker save` or `podman save --format docker-archive` writes, compressed or not, and the OCI layout that newer Docker writes. It checks every layer against the digests in the image configuration, so the registry gets the image the file describes. It refuses a file that lists more than one image, a layer compressed with zstd, and a file that holds more than 2 GiB. Each file is one platform, taken from its configuration, and two files for the same platform are an error.

`HttpRegistry` takes the registry host, the repository, and optional credentials. It logs in the way `docker login` does, with the token or Basic challenge the registry answers with, and sends the credentials only to the registry and the token realm it names. It refuses an upload location on another origin and never retries a request. To publish to several registries, call `publish` once for each, with its own `HttpRegistry`. A failure in one leaves the others as they were.

A stable version takes three tags: itself, `major.minor`, and `latest`. `major.minor` and `latest` stay where they are when the repository already holds a higher version, so publishing an older release never moves them backwards. A version with a suffix, such as `1.2.3-rc.1`, takes no tag and publishes nothing. `publish` never replaces the tag of a version that holds another index. It checks again after the uploads, so a release that landed meanwhile keeps its tags.

`publish` writes only what the registry lacks, in an order that leaves the registry consistent at every step: blobs, then each platform's manifest, then the index, then the tags. It reads every tag back before it returns. If a run fails partway, run it again. The `Published` it returns marks each tag `Pushed` or `Reused`.

To test code that publishes, implement the `Registry` trait over a directory or memory. The module's own tests use a loopback server that serves the token challenge, uploads, and tag pages.
