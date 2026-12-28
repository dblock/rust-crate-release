# Changelogs

rcr needs no setup. It detects a [Keep a Changelog](https://keepachangelog.com/) or Intridea `CHANGELOG.md`. Add your notes before each release:

```markdown
# Changelog

## [Unreleased]

### Fixed

- Fix widget serialization.
```

rcr turns `[Unreleased]` into a dated version heading and starts a new one. Empty notes stop the release. Intridea headings such as `## 0.1.1 (Next)` with `- Your contribution here.` work the same way.

Without a `CHANGELOG.md`, the notes are `Release X.Y.Z.`.

## Choose a Format

| `changelog-format` | Effect |
| --- | --- |
| `"automatic"` | The default. Detects the format from the file. An empty, unknown or mixed file stops the release. |
| `"keep-a-changelog"`, `"intridea"` | Uses that format and requires a file with notes. |
| [`"github-release-notes"`](#github-release-notes) | Uses GitHub's generated notes and leaves files alone. |
| `"disabled"` | Never reads or writes a changelog. |

The `changelog` setting selects another path. [Semantic releases](semantic.md) write their own notes into the changelog, also with `automatic`.

## GitHub Release Notes

```toml
changelog-format = "github-release-notes"
```

GitHub [generates the notes](https://docs.github.com/en/repositories/releasing-projects-on-github/automatically-generated-release-notes) from merged pull requests since the highest stable `vX.Y.Z` tag, or from GitHub's own starting point without one. The version still comes from `Cargo.toml` or your override.

- Needs full Git history, a GitHub repository and `GH_TOKEN`, `GITHUB_TOKEN` or `gh auth` with contents write access.
- An API error or empty notes stops the release.
- The notes are saved in an annotated release tag, so retries reuse them. That needs a Git `user.name` and `user.email`, and Git signs the tag if `tag.gpgSign` is set.
- A lightweight tag from an earlier rcr version has no notes, so they are generated again. An annotated tag with another message fails, and so do `--inputs` with other notes than the tag.
- [Release pull requests](cli.md#releases-through-pull-requests) are left out, and do not count when the notes are empty otherwise.
- It does not accept `placeholder` or `sections`, or work with semantic releases.

## Handwritten Changelogs

Headings are read as Markdown, so examples in code blocks and quotes are ignored. Duplicate or malformed headings, two pending sections and a next version that is not higher fail. A section that already exists for the version keeps its date.

Keep a Changelog:

- `[Unreleased]` becomes `[X.Y.Z] - YYYY-MM-DD`, with its categories.
- `placeholder` and `sections` remove the prompts and empty categories on release and add them back afterward.
- A comparison link from `vOLD...BRANCH` is updated, and a link for the release is added. Before the first release, `[Unreleased]` may link the branch history, such as `https://github.com/acme/widget/commits/main`. Other tag prefixes and unprefixed tags work. Duplicate or unsupported links fail.

Intridea:

- `X.Y.Z (Next)` becomes `X.Y.Z (YYYY/MM/DD)`. The section needs at least one `- Your contribution here.` line, and `placeholder` selects other text.
- The next section repeats the category headings, each with a placeholder.

## Tag-Only Releases

A [tag-only release](cli.md#tag-only-releases) does not change the changelog on the branch, so rcr stops before it edits anything when the version has no dated section. Date it in a pull request first, such as `## [1.2.0] - 2026-11-11`, and keep an empty `[Unreleased]` section above it. No dated section is needed with `github-release-notes`, `disabled`, no changelog file or a semantic release.

## Rust API

Use `KeepAChangelog`, `IntrideaChangelog`, `GeneratedChangelog`, `AutomaticChangelog` or `NoChangelog`, or implement `Changelog`. `release` returns the new source and notes, and `next` prepares the next section. Both check everything before writing. Release dates use `YYYY/MM/DD`. Prerelease versions are accepted and build metadata is not.

`GeneratedChangelog` requires notes, adds a dated section above older ones and never adds a placeholder.

`MarkdownDocument` and `MarkdownSection::new("## Exact Heading")` edit one section. `replace` replaces its body. `replace_text`, `replace_all_text` and `replace_regex` change matches inside it, and their `_file` variants check the whole edit before writing. Regular expressions use Rust syntax, without backreferences or look-around. Only top-level `#` headings start sections, and mixed line endings fail.
