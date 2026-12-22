# Semantic Releases

Semantic releases choose the version from [Conventional Commits](https://www.conventionalcommits.org/) and write release notes. Without this setting, rcr releases the version in `Cargo.toml`. Add to `rcr.toml`:

```toml
workflow = "semantic"
```

| Commit | Version Change |
| --- | --- |
| `fix: correct widget serialization` | Patch. |
| `feat: add widget export` | Minor. |
| `feat!: change the widget format` | Major, including from `0.x`. |
| Only documentation or other unrecognized changes | No release. rcr stops before editing files. |

- rcr reads the commits since the highest stable `vX.Y.Z` tag.
- **Without such a tag, the first version is `1.0.0`**, whatever the manifest says. For a published crate, tag the previous version first.
- Releases run only from the default branch. [`branches`](cli.md#patch-branches) is rejected.
- There is no next development version. Set `next-version` to `patch`, `minor` or `major` to have one.
- You can give a stable version yourself. It must be higher than the previous release.
- Notes go in the changelog. Set `changelog-format = "disabled"` to leave the file alone; see [Changelogs](changelogs.md).

## Commit Rules

`fix`, `perf` and reverts are patches, `feat` is minor, and `!` or a `BREAKING CHANGE:` or `BREAKING-CHANGE:` footer is major. A commit and its revert cancel out, and a revert of a revert restores it. An ambiguous reverted SHA fails.

## Rust API

`SemanticRelease` combines a `CommitAnalyzer`, a `SemanticVersionPolicy` and `SemanticNotes`. You can replace each one.

`ConventionalCommits::new(rules)` overrides the defaults for commits that match a rule. A rule selects by type, scope, subject, breaking or revert. Strings match the whole value, case-sensitive, with `*`, `?`, `[abc]`, `[a-z]`, `[!a-z]` or `[^a-z]`, and backslash escapes. Braces are literal. The highest matching release wins, `release: None` suppresses a change, and a rule cannot restore a cancelled commit.

`SemanticVersionSelector` accepts another stable first version. It rejects prereleases, build metadata and overflow.

`analyze(source_sha, manifest_version, input_override, history)` returns a `SemanticDecision` and edits nothing. When there is nothing to release, call `require_release()` and fail instead of reporting success. `check` and `validate_prepared` verify a saved decision without analyzing again.

`GeneratedReleaseNotes` groups breaking changes, features, fixes, performance and other changes, with short SHAs. Pass the notes to `GeneratedChangelog`.
