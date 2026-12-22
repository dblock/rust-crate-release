# Semantic Release Analysis

## Use Commit Messages to Choose Versions

This is optional. The standard workflow publishes the version in `Cargo.toml`; semantic mode chooses it from [Conventional Commits](https://www.conventionalcommits.org/) and generates release notes.

Add to `rcr.toml`, then use the same release workflow:

```toml
workflow = "semantic"
```

| Commit | Version Change |
| --- | --- |
| `fix: correct widget serialization` | Patch |
| `feat: add widget export` | Minor |
| `feat!: change the widget format` | Major, including from `0.x` |
| Only documentation or other unrecognized changes | No eligible release; the workflow stops before editing files. |

rcr compares commits with the highest reachable stable `vX.Y.Z` tag. With no previous release tag, the first eligible version is `1.0.0`, regardless of the manifest version. Record the previous published version with its correct Git tag before adopting semantic mode for an existing crate.

Semantic releases run only from the default branch. The [`branches`](cli.md#patch-branches) setting is rejected in semantic mode.

Semantic mode creates notes automatically and does not prepare a next development version by default. You can still set `next-version` to `patch`, `minor` or `major`, or use an explicit stable version override. The reference below explains customization and validation.

## Rust API

`SemanticRelease` composes separate `CommitAnalyzer`, `SemanticVersionPolicy`, and `SemanticNotes` services. Its `analyze(source_sha, manifest_version, input_override, history)` method consumes immutable supplied history and returns an owned `SemanticDecision`; it neither discovers Git history nor edits files. Git adapters implement `SemanticHistory`, rejecting shallow history and selecting the highest numeric reachable stable `vX.Y.Z` tag, not the lexicographically greatest or nearest tag.

## Conventional Commits

`ConventionalCommits` recognizes `type(scope): subject` with optional scopes and `!`, full multiline bodies, and `BREAKING CHANGE:` or `BREAKING-CHANGE:` trailers. Features select minor; fixes, performance changes, and uncancelled reverts select patch; breaking changes select major even from `0.x`. Other commits alone do not release. Original/revert pairs cancel, reverts of reverts restore the original effect, and ambiguous abbreviated reverted SHAs fail.

`ConventionalCommits::new(rules)` replaces defaults for commits matching any rule. Optional type, scope, subject, breaking, and revert selectors are combined; string selectors support `*`, `?`, character classes (`[abc]`), ranges (`[a-z]`), negation (`[!a-z]` or `[^a-z]`), and backslash escaping (`r"\[API\]"` matches literal brackets in a Rust string). Matching is case-sensitive and covers the whole value; wildcards retain their existing Unicode, newline, slash, and leading-dot behavior. Braces are literal, not alternatives; malformed classes or a trailing escape do not match. Matching rules select their highest release type, while `release: None` suppresses a change. Cancelled commits cannot be restored by a rule.

## Version Selection

`SemanticVersionSelector` defaults to a first eligible release of `1.0.0`, independent of the manifest version. Its constructor accepts another stable first version. Subsequent versions increment the selected component and reset lower components. An explicit stable override may replace the classification but must exceed the prior release. Prereleases, build metadata, and numeric overflow fail.

Without eligible commits or an override, analysis returns a non-releasable decision; workflow callers must call `require_release()` and fail before edits rather than report a successful skip. Next-development policy belongs to the workflow and is off by default for semantic releases.

## Captured Decisions and Notes

`SemanticDecision` binds the source SHA, original manifest version and override, previous tag/version, full commit messages, classification, selected release version, and captured generated notes. Accessors are immutable; serialization and validated deserialization support invocation-local transport. `check` verifies original inputs, and `validate_prepared` verifies prepared identity and notes without reanalysis against a new release tag or advanced manifest. This is not a cache or authority to recover another invocation from downloaded artifacts.

`GeneratedReleaseNotes` produces deterministic Markdown groups for breaking changes, features, bug fixes, performance improvements, and other changes. It escapes Markdown text, includes short SHAs, preserves history order within groups, removes duplicate subjects per scope, and omits cancelled pairs. An explicit release with no remaining changes receives a short fallback note. Custom analyzers and notes generators are independent; all selected decisions still require meaningful notes. Pass captured notes to `GeneratedChangelog` during preparation and retain those same notes in release artifacts.
