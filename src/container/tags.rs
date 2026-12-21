//! The tags a released version takes in a container repository.

use semver::Version;

/// Whether `version` is a stable release, with no pre-release or build suffix.
#[must_use]
pub fn is_stable(version: &Version) -> bool {
    version.pre.is_empty() && version.build.is_empty()
}

/// The tags that `version` takes, given the stable versions the repository already holds.
///
/// A stable version takes its own tag, such as `1.2.3`. It also takes `1.2` unless the repository
/// holds a higher `1.2.x`, and `latest` unless the repository holds a higher version, so
/// publishing or repeating an older release never moves a tag backwards. A version with a
/// pre-release or build suffix takes no tags, since none of them should move `latest`.
#[must_use]
pub fn tags(version: &Version, published: &[Version]) -> Vec<String> {
    if !is_stable(version) {
        return Vec::new();
    }
    let others = || published.iter().filter(|other| is_stable(other));
    let mut tags = vec![version.to_string()];
    if !others().any(|other| {
        (other.major, other.minor) == (version.major, version.minor) && other > version
    }) {
        tags.push(format!("{}.{}", version.major, version.minor));
    }
    if !others().any(|other| other > version) {
        tags.push("latest".to_owned());
    }
    tags
}

/// The stable versions among the `tags` of a repository, ignoring `latest`, `1.2`, and others.
#[must_use]
pub fn versions(tags: &[String]) -> Vec<Version> {
    tags.iter()
        .filter_map(|tag| Version::parse(tag).ok())
        .filter(|version| version.pre.is_empty() && version.build.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(texts: &[&str]) -> Vec<Version> {
        texts
            .iter()
            .map(|text| Version::parse(text).expect("a version"))
            .collect()
    }

    #[test]
    fn a_version_takes_tags_unless_a_higher_one_holds_them() {
        let cases = [
            ("1.2.3", vec![], vec!["1.2.3", "1.2", "latest"]),
            ("1.2.3", vec!["1.2.4", "1.1.9"], vec!["1.2.3"]),
            ("1.2.3", vec!["1.3.0"], vec!["1.2.3", "1.2"]),
            ("1.2.3", vec!["2.0.0", "1.2.1"], vec!["1.2.3", "1.2"]),
            (
                "1.2.3",
                vec!["1.2.2", "1.1.0", "0.9.0"],
                vec!["1.2.3", "1.2", "latest"],
            ),
            (
                "1.2.3",
                vec!["1.2.3", "1.2.2"],
                vec!["1.2.3", "1.2", "latest"],
            ),
            ("1.2.3", vec!["1.2.4-rc.1"], vec!["1.2.3", "1.2", "latest"]),
        ];
        for (version, published, expected) in cases {
            let version = Version::parse(version).expect("a version");
            assert_eq!(
                tags(&version, &parse(&published)),
                expected,
                "{version} {published:?}"
            );
        }
    }

    #[test]
    fn a_suffixed_version_takes_no_tag() {
        for text in ["1.2.3-next.4", "0.2.0-rc.1", "1.2.3+build.5"] {
            let version = Version::parse(text).expect("a version");
            assert!(tags(&version, &[]).is_empty(), "{text}");
        }
    }

    #[test]
    fn only_full_stable_versions_count_among_the_tags_of_a_repository() {
        let found =
            versions(&["latest", "1.2", "1.2.3", "1.2.4-rc.1", "x", "2.0.0"].map(String::from));
        assert_eq!(found, parse(&["1.2.3", "2.0.0"]));
    }
}
