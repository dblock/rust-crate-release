//! The globs of `rcr.toml`, with the same rules in every setting that accepts them.

use std::collections::BTreeSet;
use std::path::Path;

use crate::{Error, Result};

/// Whether `entry` can mean other names than itself.
pub(crate) fn has_glob_characters(entry: &str) -> bool {
    entry.contains(['*', '?', '[', ']', '{', '}'])
}

/// One entry of a setting: a name, or a glob for names or `/`-separated relative paths.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    text: String,
    glob: Option<globset::GlobMatcher>,
}

impl Entry {
    /// # Errors
    ///
    /// Returns the reason when the entry is empty, absolute or malformed, or has a `..` segment or a backslash.
    pub(crate) fn new(text: &str) -> Result<Self> {
        if text.is_empty() {
            return Err(Error::invalid("it is empty"));
        }
        let drive =
            matches!(text.as_bytes(), [letter, b':', b'/', ..] if letter.is_ascii_alphabetic());
        if text.starts_with('/') || drive {
            return Err(Error::invalid("it must be a relative path"));
        }
        if text.contains('\\') {
            return Err(Error::invalid("it has a backslash; separate paths with /"));
        }
        // An alternative of `{..,dist}` can be a segment too.
        let alternatives: &[char] = if text.contains('{') {
            &['/', '{', ',', '}']
        } else {
            &['/']
        };
        if text.split(alternatives).any(|part| part == "..") {
            return Err(Error::invalid("it has a .. segment"));
        }
        // In a longer path part, `**` would match like `*` and miss files without a message.
        if text
            .split('/')
            .any(|part| part.contains("**") && part != "**")
        {
            return Err(Error::invalid("** must be a whole path segment"));
        }
        let glob = if has_glob_characters(text) {
            let glob = globset::GlobBuilder::new(text)
                .literal_separator(true)
                .empty_alternates(true)
                .build()
                .map_err(|error| Error::invalid(error.kind().to_string()))?;
            Some(glob.compile_matcher())
        } else {
            None
        };
        Ok(Self {
            text: text.to_owned(),
            glob,
        })
    }

    /// Compiles every entry of one setting.
    pub(crate) fn all(entries: &[String]) -> Result<Vec<Self>> {
        entries
            .iter()
            .map(|entry| {
                Self::new(entry)
                    .map_err(|error| error.context(format!("{entry:?} is not a valid glob")))
            })
            .collect()
    }

    /// Whether `name` is the entry itself or matches its glob.
    pub(crate) fn matches(&self, name: &str) -> bool {
        self.is(name) || self.glob.as_ref().is_some_and(|glob| glob.is_match(name))
    }

    /// Whether `name` is the entry itself, such as `[id].md`, which is then not a glob.
    pub(crate) fn is(&self, name: &str) -> bool {
        self.text == name
    }

    /// The entry as the configuration has it.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The `names` that the entry selects: the one that equals it, or else each one that its glob matches.
    pub(crate) fn select<'a>(&self, names: &[&'a str]) -> Vec<&'a str> {
        let named: Vec<_> = names.iter().copied().filter(|name| self.is(name)).collect();
        if !named.is_empty() {
            return named;
        }
        names
            .iter()
            .copied()
            .filter(|name| self.matches(name))
            .collect()
    }
}

/// The relative `path` with `/` between its parts on every platform.
pub(crate) fn portable(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

/// The `names` that `entries` select, each once.
///
/// # Errors
///
/// Returns the text of the first entry that selects nothing.
pub(crate) fn select<'a, 'b>(
    entries: &'b [Entry],
    names: &[&'a str],
) -> std::result::Result<BTreeSet<&'a str>, &'b str> {
    let mut selected = BTreeSet::new();
    for entry in entries {
        let matching = entry.select(names);
        if matching.is_empty() {
            return Err(&entry.text);
        }
        selected.extend(matching);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matching<'a>(entry: &str, names: &[&'a str]) -> Vec<&'a str> {
        select(&[Entry::new(entry).unwrap()], names)
            .unwrap_or_default()
            .into_iter()
            .collect()
    }

    #[test]
    fn wildcards_stay_inside_a_segment_and_only_two_stars_cross_directories() {
        let names = ["a.txt", ".b.txt", "x/a.txt", "x/y/a.txt", "x/y/A.TXT"];
        assert_eq!(matching("*.txt", &names), [".b.txt", "a.txt"]);
        assert_eq!(matching("x/?.txt", &names), ["x/a.txt"]);
        assert!(matching("x?a.txt", &names).is_empty());
        assert!(matching("x[!b]a.txt", &names).is_empty());
        assert!(matching("x[.-0]a.txt", &names).is_empty());
        assert_eq!(
            matching("**/a.txt", &names),
            ["a.txt", "x/a.txt", "x/y/a.txt"]
        );
        assert_eq!(matching("x/**/a.txt", &names), ["x/a.txt", "x/y/a.txt"]);
        assert_eq!(
            matching("x/**", &names),
            ["x/a.txt", "x/y/A.TXT", "x/y/a.txt"]
        );
        assert_eq!(matching("{a,.b}.txt", &names), [".b.txt", "a.txt"]);
        assert_eq!(matching("a{,.txt}", &names), ["a.txt"]);
        assert_eq!(matching("[a-c].txt", &names), ["a.txt"]);
        assert_eq!(matching("[!b].txt", &names), ["a.txt"]);
    }

    #[test]
    fn a_leading_exclamation_mark_or_number_sign_is_ordinary() {
        let names = ["!a.txt", "#a.txt", "a.txt"];
        assert_eq!(matching("!*.txt", &names), ["!a.txt"]);
        assert_eq!(matching("#*.txt", &names), ["#a.txt"]);
    }

    #[test]
    fn an_entry_that_equals_a_name_is_not_a_glob() {
        assert_eq!(matching("[id].md", &["[id].md", "i.md"]), ["[id].md"]);
        assert_eq!(matching("[id].md", &["d.md", "i.md"]), ["d.md", "i.md"]);
        assert_eq!(matching("a.md", &["a.md", "aXmd"]), ["a.md"]);
    }

    #[test]
    fn each_entry_must_select_a_name_and_a_name_counts_once() {
        let entries = |texts: &[&str]| {
            Entry::all(
                &texts
                    .iter()
                    .map(|&text| text.to_owned())
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        let names = ["b.txt", "a.txt"];
        assert_eq!(
            select(&entries(&["*.txt", "a.txt"]), &names)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
        assert_eq!(select(&entries(&["*.txt", "*.zip"]), &names), Err("*.zip"));
    }

    #[test]
    fn entries_outside_the_shared_rules_are_refused() {
        for (entry, reason) in [
            ("", "empty"),
            ("/dist/*", "relative path"),
            ("C:/dist/*", "relative path"),
            ("dist\\*", "backslash"),
            ("dist\\installer", "backslash"),
            ("../*", ".. segment"),
            ("dist/../*", ".. segment"),
            ("{..,dist}/*.zip", ".. segment"),
            ("{dist,..}/*.zip", ".. segment"),
            ("{dist/..,a}/*.zip", ".. segment"),
            ("{src/**,data/**}", "whole path segment"),
            ("dist/**.zip", "whole path segment"),
            ("dist/a**/b", "whole path segment"),
            ("***", "whole path segment"),
            ("[a", "unclosed"),
            ("{a,b", "unclosed"),
        ] {
            let error = Entry::all(&[entry.to_owned()]).unwrap_err().to_string();
            assert!(
                error.starts_with(&format!("{entry:?} is not a valid glob: "))
                    && error.contains(reason),
                "{error}"
            );
        }
        for entry in ["dist/a..b", "a,..,b", "{a..b,c}"] {
            Entry::new(entry).unwrap();
        }
    }
}
