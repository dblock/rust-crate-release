# Changelog Editing

## Choose a Format

Numeric releases use `changelog-format = "automatic"` by default; no configuration is needed. If `CHANGELOG.md` exists, rcr detects Keep a Changelog or Intridea format. If the file is absent, it skips changelog updates and uses `Release X.Y.Z.` as notes. Neither case disables GitHub Releases or the next version bump.

For Keep a Changelog, add release notes to `CHANGELOG.md`:

```markdown
# Changelog

## [Unreleased]

### Fixed

- Fix widget serialization.
```

Before each release, replace the empty section with real notes. rcr turns `[Unreleased]` into a dated version heading and starts a fresh `[Unreleased]` section afterward. Empty notes are rejected.

Intridea headings such as `## 0.1.1 (Next)` with a `- Your contribution here.` placeholder are also detected automatically. Matching dated version headings allow detection during recovery after the unreleased section has been consumed. Detection uses real Markdown headings, not examples inside code blocks or quotes.

An existing empty, unknown, or mixed-format file stops the release before source edits. Set `changelog-format = "keep-a-changelog"` or `"intridea"` to select a format explicitly, `"github-release-notes"` to use [GitHub Release Notes](#github-release-notes) instead of a file, or `"disabled"` to leave the file untouched. Explicit handwritten formats still require a valid changelog with meaningful notes. The `changelog` setting selects another path; automatic detection uses that path rather than scanning other files.

Semantic releases generate notes and update the changelog by default, including when `automatic` is explicitly selected. To generate notes from commit messages, follow [Semantic Releases](semantic.md). Set `changelog-format = "disabled"` to keep generated notes without file updates.

The remaining sections describe the Rust API and detailed editing rules; they are not required for normal setup.

## Rust API

The `Changelog` trait separates source transformations from file edits. `release` returns `ChangelogEdit { source, notes }`; `next` prepares development notes. Both validate before writing through `release_file` or `next_file`. `AutomaticChangelog` resolves a concrete provider from the file before workflow mutation, retaining that choice throughout preparation and next-development changes. Dates use `YYYY/MM/DD`; prereleases and build metadata are unsupported.

## Handwritten Changelogs

`KeepAChangelog::default()` releases a unique `[Unreleased]` heading as `[X.Y.Z] - YYYY-MM-DD`, preserving categories and historical source. Its default next section is empty. `KeepAChangelog::new(ChangelogTemplate::new(placeholder, sections)?)` optionally removes exact contribution prompts and empty categories during release and restores the configured categories and prompts during next-development preparation.

`IntrideaChangelog::default()` releases a unique `X.Y.Z (Next)` heading as `X.Y.Z (YYYY/MM/DD)`. At least one real `- Your contribution here.` prompt is required; all matching prompts outside code, quotes, and HTML examples are removed. `IntrideaChangelog::new(prompt)?` selects another single-line prompt. Next-development preparation carries direct category headings and adds a prompt below each, without copying historical notes or deeper subsections. Heading levels are retained.

Matching existing release sections are reused without changing their dates; supplied captured notes must match. Duplicate or malformed release headings, ambiguous pending sections, empty notes, conflicting next sections, and non-increasing next versions fail. Keep a Changelog updates an optional HTTP comparison definition from `vOLD...BRANCH` to `vNEW...BRANCH` and adds the released comparison. Before a first release there is no earlier tag to compare with, so `[Unreleased]` may link the branch history instead, as in `https://github.com/acme/widget/commits/main`. The first release changes it to `vNEW...BRANCH` and links the new version to its release page, `releases/tag/vNEW`. Unprefixed numeric tags and other tag prefixes are also supported; next-development preparation verifies the comparison baseline. Duplicate, multiline, and unsupported link definitions fail rather than being guessed.

## GitHub Release Notes

Numeric releases can use GitHub's PR-based release notes without changing version selection. Set this option in `rcr.toml` to publish notes without maintaining a changelog file:

```toml
changelog-format = "github-release-notes"
```

The [GitHub generator](https://docs.github.com/en/repositories/releasing-projects-on-github/automatically-generated-release-notes) uses merged pull requests, their authors, and repository release-note configuration rather than individual commit subjects. The request uses the captured source SHA and the highest reachable stable `vX.Y.Z` tag as its baseline. Without a stable tag, GitHub selects its default baseline. The manifest or explicit override still selects the release version, and next-development preparation keeps its numeric defaults.

Generation happens during preparation and requires full Git history, a GitHub repository, and GitHub authentication through `GH_TOKEN`, `GITHUB_TOKEN`, or `gh auth`. It uses the same Contents write permission as release publication, but creates no tag or release. An API error or empty notes stops preparation. The generated text is retained with the source inputs; publication and retries reuse it even after PRs, repository configuration, tags, or the manifest change. The release tag is then an annotated tag whose message is `Release X.Y.Z.`, an empty line, and the notes. A later run on the tagged commit, such as a new dispatch after a release that pushed its tag and then stopped, reads the notes from the tag and doesn't call GitHub again. Source inputs passed with `--inputs` must carry the same notes as the tag. A lightweight tag from an earlier rcr version keeps no notes, so they are generated again; an annotated tag with another message fails. Creating an annotated tag needs a Git `user.name` and `user.email`, and Git signs it when `tag.gpgSign` is set. Any existing changelog file is left untouched. This format does not accept `placeholder` or `sections` and cannot be combined with semantic mode.

## Generated Changelogs

`GeneratedChangelog` requires meaningful captured notes through `release(..., Some(notes))`. Empty source or a missing file starts with `# Changelog`; a dated level-two section is inserted before existing level-two history. Matching notes reuse the existing section without date changes. Conflicting notes and duplicate release headings fail before writing. `next` leaves the document unchanged and never creates a fake contribution placeholder.

## Disabled Changelogs

Set `changelog-format = "disabled"` explicitly, or assign `Arc::new(NoChangelog)` to `workflow.components.changelog` after selecting numeric or semantic mode. Unlike automatic detection, explicit disabling never resolves or reads a changelog path. The engine does not create or modify any changelog file, including during next-development preparation and recovery. Existing files are left untouched. Handwritten template settings are rejected with this configuration.

Numeric releases retain the note `Release X.Y.Z.` for receipts and hosted releases. Semantic releases retain the captured generated notes and still validate their source-bound decision; disabling the file does not disable semantic analysis or note verification. `NoChangelog` file helpers are also no-ops for filesystem access.

## Markdown Boundaries

`MarkdownDocument` owns UTF-8 source and byte offsets obtained from the Markdown parser. Only actual top-level ATX headings define editable sections; fenced code, lists, quotes, HTML examples, and setext headings cannot impersonate release headings. Unrelated Markdown and LF or CRLF line endings remain intact; mixed or bare-carriage-return line endings fail.

`MarkdownSection::new("## Exact Heading")?` selects one complete exact heading line. `replace(source, body)` replaces its body; `replace_text(source, search, replacement)` replaces the first literal match only within that body. Corresponding file helpers accept `&Path`. Markdown structure alone is not meaningful release content: headings, HTML, comments, link definitions, thematic breaks, and contribution prompts do not count, while code and images with descriptions do.

Use `replace_all_text` for every literal match, or `replace_regex` for global Rust regular-expression matching with capture references such as `${version}` or `$1`. Their `_file` helpers validate the full edit before writing. Matches are limited to the selected body, including nested subsections/code examples, never its heading or surrounding sections. File line endings and unchanged files are preserved; invalid regexes or unsupported replacement line endings fail without writing. Rust regex syntax intentionally excludes backreferences and look-around.
