//! Idempotent GitHub Releases and retained Cargo archive assets.

use crate::git::BranchUpdates;
use crate::markdown::has_meaningful_notes;
use crate::package::{Artifact, checksum};
use crate::pull_request::{Proposal, PullRequest, PullRequestState, PullRequests};
use crate::semantic::SemanticHistory;
use crate::{Error, Release, Result};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, LOCATION};
use reqwest::{StatusCode, Url};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// What to do when the branch refuses a direct push.
pub(crate) const TAG_ONLY_ADVICE: &str =
    "A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch";

const JSON_LIMIT: u64 = 2 * 1024 * 1024;
const TEST_TOKEN: &str = "rcr-loopback-test-token";
/// Branch rule types that reject a direct release push unless the token can bypass them.
const BRANCH_BLOCKERS: &[&str] = &[
    "pull_request",
    "required_status_checks",
    "required_signatures",
    "update",
    "required_deployments",
    "merge_queue",
];
/// The blockers that only ask for a pull request, or for what one goes through before it merges.
const PULL_REQUEST_SATISFIES: &[&str] = &[
    "pull_request",
    "required_status_checks",
    "required_deployments",
    "merge_queue",
];
/// Everything that releases through pull requests need.
const PULL_REQUEST_SETUP: &str = "set branch-updates = \"pull-request\" in rcr.toml, grant pull-requests: write to the release job, and allow GitHub Actions to create pull requests in the Actions settings of the repository";
/// Branch rule types that reject creating the branch of a release pull request, which needs no pull request itself.
const NEW_BRANCH_BLOCKERS: &[&str] = &[
    "creation",
    "required_signatures",
    "required_status_checks",
    "required_deployments",
];
/// Tag rule types that reject creating an unsigned release tag unless the token can bypass them.
const TAG_BLOCKERS: &[&str] = &["creation", "required_signatures"];
/// Tag rule types that reject creating or moving a floating tag.
const FLOATING_TAG_BLOCKERS: &[&str] = &[
    "creation",
    "update",
    "non_fast_forward",
    "required_signatures",
];

/// Reads and renders release notes before preparation; the engine retains the result for recovery.
pub trait ReleaseNotes: Send + Sync {
    fn generate(&self, source_commit: &str, version: &semver::Version) -> Result<String>;
}

/// GitHub's PR-based generated notes, bounded by the previous stable tag and captured source.
pub struct GitHubReleaseNotes {
    history: Arc<dyn SemanticHistory>,
    github: GitHubReleaseHost,
}

#[derive(Deserialize)]
struct GeneratedNotes {
    body: String,
}

impl GitHubReleaseNotes {
    pub fn new(history: Arc<dyn SemanticHistory>, github: GitHubReleaseHost) -> Self {
        Self { history, github }
    }
}

/// Removes the generated entries of release pull requests, and the headings that they leave empty.
fn without_release_pull_requests(notes: &str) -> String {
    let entry = |line: &str| {
        line.trim_start()
            .strip_prefix("* Release ")
            .and_then(|line| line.split_once(" by @"))
            .filter(|(version, _)| semver::Version::parse(version).is_ok())
            .and_then(|(_, line)| line.rsplit_once(" in "))
            .map(|(_, url)| url.trim().to_string())
    };
    let releases: Vec<_> = notes.lines().filter_map(entry).collect();
    if releases.is_empty() {
        return notes.into();
    }
    let lines: Vec<_> = notes
        .lines()
        .filter(|line| {
            // Also the entry that welcomes the author of its first pull request.
            !(line.trim_start().starts_with("* ")
                && line
                    .rsplit_once(" in ")
                    .is_some_and(|(_, url)| releases.iter().any(|release| release == url.trim())))
        })
        .collect();
    let mut kept = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let level = |line: &str| line.bytes().take_while(|byte| *byte == b'#').count();
        let empty = level(line) > 0
            && lines[index + 1..]
                .iter()
                .find(|next| !next.trim().is_empty())
                .is_none_or(|next| {
                    next.starts_with("**Full Changelog**")
                        || (1..=level(line)).contains(&level(next))
                });
        if !empty {
            kept.push(*line);
        }
    }
    kept.join("\n").trim().into()
}

impl ReleaseNotes for GitHubReleaseNotes {
    fn generate(&self, source_commit: &str, version: &semver::Version) -> Result<String> {
        let history = self.history.read(source_commit)?;
        let github = &self.github;
        let token = github.token()?;
        let mut parameters = json!({
            "tag_name": format!("v{version}"),
            "target_commitish": source_commit,
        });
        if let Some(previous) = history.last_release {
            parameters["previous_tag_name"] = previous.tag.into();
        }
        let request = github.request(
            github
                .client
                .post(github.url("/generate-notes")?)
                .json(&parameters),
            &token,
        )?;
        let response = send(request, "GitHub release notes generation")?;
        expect_status(&response, StatusCode::OK, "GitHub release notes generation")?;
        let mut notes: GeneratedNotes = decode(response, "GitHub release notes generation")?;
        notes.body = without_release_pull_requests(&notes.body);
        // GitHub always appends a comparison link, even when no PR was merged.
        let content = notes
            .body
            .lines()
            .filter(|line| !line.trim_start().starts_with("**Full Changelog**"))
            .collect::<Vec<_>>()
            .join("\n");
        if !has_meaningful_notes(&content)? {
            return Err(Error::invalid("GitHub generated empty release notes"));
        }
        Ok(notes.body)
    }
}

/// Hosts an already tagged release; this interface never creates or moves Git refs.
///
/// The notes are for a release that is created. An existing release keeps its own, which a person may
/// have edited, so different notes are not a conflict for publication or verification.
pub trait ReleaseHost: Send + Sync {
    fn publish(&self, release: &Release, commit: &str, notes: &str, artifact: &Artifact) -> Result;
    fn publish_source(&self, _: &Release, _: &str, _: &str) -> Result {
        Err(Error::invalid("host does not support source-only releases"))
    }
    fn verify_source(&self, _: &Release, _: &str, _: &str) -> Result {
        Err(Error::invalid("host does not verify source-only releases"))
    }

    /// Checks what publication needs before anything is changed, so a dry run finds it. It
    /// writes nothing. The default checks nothing.
    fn check(&self, _: &Release, _: &Artifact) -> Result {
        Ok(())
    }

    fn verify(&self, _: &Release, _: &str, _: &str, _: &Artifact) -> Result {
        Err(Error::invalid(
            "this release host does not support independent verification",
        ))
    }

    /// The tags of every published prerelease, so a channel can keep only its newest builds.
    fn prerelease_tags(&self) -> Result<Vec<String>> {
        Err(Error::invalid(
            "this release host does not list prereleases",
        ))
    }

    /// Deletes the published prerelease of `tag`; the tag itself stays.
    fn remove_prerelease(&self, _tag: &str) -> Result {
        Err(Error::invalid(
            "this release host does not delete prereleases",
        ))
    }
}

/// The public GitHub REST API, with credentials acquired only for API operations.
pub struct GitHubReleaseHost {
    repository: String,
    api: Url,
    uploads: Url,
    client: Client,
    test_server: bool,
    latest: bool,
}

struct SecretToken(String);

impl fmt::Debug for SecretToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretToken([REDACTED])")
    }
}

impl SecretToken {
    fn header(&self) -> Result<HeaderValue> {
        if self.0.is_empty() || !self.0.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Error::invalid("GitHub authentication token is invalid"));
        }
        let mut header = HeaderValue::from_str(&format!("Bearer {}", self.0))
            .map_err(|_| Error::invalid("GitHub authentication token is invalid"))?;
        header.set_sensitive(true);
        Ok(header)
    }
}

#[derive(Deserialize)]
struct HostedRelease {
    id: u64,
    tag_name: String,
    target_commitish: String,
    name: Option<String>,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
}

impl HostedRelease {
    fn validate(&self, release: &Release) -> Result {
        if self.id == 0 || self.tag_name != release.tag() {
            return Err(Error::invalid(
                "GitHub release identity does not match the requested tag",
            ));
        }
        Ok(())
    }

    /// The version of a `vX.Y.Z` tag.
    fn version(&self) -> Option<Version> {
        Version::parse(self.tag_name.strip_prefix('v')?).ok()
    }

    /// What differs from the release, except its notes, which are written only when it is created.
    fn changes(&self, release: &Release, commit: &str) -> Value {
        let mut changes = serde_json::Map::new();
        if self.target_commitish != commit {
            changes.insert("target_commitish".into(), json!(commit));
        }
        if self.name.as_deref() != Some(release.tag()) {
            changes.insert("name".into(), json!(release.tag()));
        }
        if self.draft {
            changes.insert("draft".into(), json!(false));
        }
        if self.prerelease != release.is_prerelease() {
            changes.insert("prerelease".into(), json!(release.is_prerelease()));
        }
        Value::Object(changes)
    }

    fn matches(&self, release: &Release, commit: &str) -> bool {
        self.changes(release, commit)
            .as_object()
            .unwrap()
            .is_empty()
    }

    /// Whether anything that a rerun does not correct differs. It corrects the prerelease and latest flags.
    fn conflicts(&self, release: &Release, commit: &str) -> bool {
        self.changes(release, commit)
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key != "prerelease")
    }
}

#[derive(Clone, Deserialize)]
struct HostedAsset {
    id: u64,
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
}

impl HostedAsset {
    fn validate(&self) -> Result {
        if self.id == 0
            || self.name.is_empty()
            || !matches!(self.state.as_str(), "uploaded" | "starter")
        {
            return Err(Error::invalid("GitHub asset metadata is invalid"));
        }
        if let Some(digest) = &self.digest {
            let checksum = digest.strip_prefix("sha256:").ok_or_else(|| {
                Error::invalid("GitHub asset digest is not a supported SHA-256 digest")
            })?;
            if checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(Error::invalid("GitHub asset SHA-256 digest is malformed"));
            }
        }
        Ok(())
    }
}

impl GitHubReleaseHost {
    /// Selects `owner/name` on github.com, without reading credentials or contacting GitHub.
    pub fn new(repository: impl Into<String>) -> Result<Self> {
        let repository = repository.into();
        validate_repository(&repository)?;
        Ok(Self {
            repository,
            api: Url::parse("https://api.github.com")
                .map_err(|_| Error::invalid("invalid built-in GitHub API endpoint"))?,
            uploads: Url::parse("https://uploads.github.com")
                .map_err(|_| Error::invalid("invalid built-in GitHub upload endpoint"))?,
            client: client(false)?,
            test_server: false,
            latest: true,
        })
    }

    /// An isolated simulator with a fixed dummy token; never reads environment or gh credentials.
    ///
    /// The endpoint must be a bare HTTP(S) origin with a literal loopback IP address.
    pub fn for_test_server(repository: impl Into<String>, endpoint: &str) -> Result<Self> {
        let repository = repository.into();
        validate_repository(&repository)?;
        let endpoint =
            Url::parse(endpoint).map_err(|_| Error::invalid("invalid GitHub test endpoint"))?;
        if !crate::http::is_loopback_origin(&endpoint) {
            return Err(Error::invalid(
                "GitHub test endpoint must be a bare loopback origin",
            ));
        }
        Ok(Self {
            repository,
            api: endpoint.clone(),
            uploads: endpoint,
            client: client(true)?,
            test_server: true,
            latest: true,
        })
    }

    /// Passing `false` sends `make_latest: "false"` so the release never becomes the latest.
    ///
    /// By default GitHub marks a new release as the latest, unless the latest one has a higher version.
    /// A prerelease is created as a GitHub prerelease and never becomes the latest either way.
    pub fn latest(mut self, latest: bool) -> Self {
        self.latest = latest;
        self
    }

    fn url(&self, suffix: &str) -> Result<Url> {
        self.api
            .join(&format!("/repos/{}/releases{suffix}", self.repository))
            .map_err(|_| Error::invalid("invalid GitHub API path"))
    }

    fn request(&self, request: RequestBuilder, token: &SecretToken) -> Result<RequestBuilder> {
        Ok(request
            .header(AUTHORIZATION, token.header()?)
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28"))
    }

    fn token(&self) -> Result<SecretToken> {
        if self.test_server {
            return Ok(SecretToken(TEST_TOKEN.into()));
        }
        for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
            match std::env::var(name) {
                Ok(value) if !value.is_empty() => {
                    let token = SecretToken(value);
                    token.header()?;
                    return Ok(token);
                }
                Err(std::env::VarError::NotUnicode(_)) => {
                    return Err(Error::invalid("GitHub authentication token is invalid"));
                }
                _ => {}
            }
        }
        let output = Command::new("gh")
            .args(["auth", "token", "--hostname", "github.com"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| {
                Error::invalid("GitHub authentication requires GH_TOKEN, GITHUB_TOKEN, or gh auth")
            })?;
        if !output.status.success() {
            return Err(Error::invalid(
                "GitHub authentication requires GH_TOKEN, GITHUB_TOKEN, or gh auth",
            ));
        }
        let value = String::from_utf8(output.stdout)
            .map_err(|_| Error::invalid("GitHub authentication token is invalid"))?;
        let token = SecretToken(value.trim_end_matches(['\r', '\n']).into());
        token.header()?;
        Ok(token)
    }

    fn lookup(&self, release: &Release, token: &SecretToken) -> Result<Option<HostedRelease>> {
        let request = self.request(
            self.client
                .get(self.url(&format!("/tags/{}", release.tag()))?),
            token,
        )?;
        let response = send(request, "GitHub release lookup")?;
        if response.status() == StatusCode::NOT_FOUND {
            let body = response_json(response, "GitHub release lookup")?;
            if body.get("message").and_then(Value::as_str) == Some("Not Found") {
                return Ok(None);
            }
            return Err(Error::invalid(
                "GitHub release lookup returned an unrecognized 404 response",
            ));
        }
        expect_status(&response, StatusCode::OK, "GitHub release lookup")?;
        let hosted: HostedRelease = decode(response, "GitHub release lookup")?;
        hosted.validate(release)?;
        Ok(Some(hosted))
    }

    /// The release that GitHub lists as the latest, if the repository has one.
    fn latest_release(&self, token: &SecretToken) -> Result<Option<HostedRelease>> {
        let request = self.request(self.client.get(self.url("/latest")?), token)?;
        let response = send(request, "GitHub latest release lookup")?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        expect_status(&response, StatusCode::OK, "GitHub latest release lookup")?;
        Ok(Some(decode(response, "GitHub latest release lookup")?))
    }

    /// The `make_latest` value that corrects the latest flag of an existing hosted release.
    ///
    /// A prerelease, or a release this host never marks latest, must not be the latest one. Any other release must
    /// be, unless the latest release has a higher version or a tag that is not a version.
    fn latest_correction(
        &self,
        hosted: &HostedRelease,
        release: &Release,
        token: &SecretToken,
    ) -> Result<Option<&'static str>> {
        let latest = self.latest_release(token)?;
        let ours = latest.as_ref().is_some_and(|latest| latest.id == hosted.id);
        // GitHub may mark a release latest when it stops being a draft or a prerelease, unless told not to.
        let published = hosted.draft || (hosted.prerelease && !release.is_prerelease());
        if !self.latest || release.is_prerelease() {
            return Ok((ours || published).then_some("false"));
        }
        let lower = latest.as_ref().is_none_or(|latest| {
            latest
                .version()
                .is_some_and(|version| version < *release.version())
        });
        Ok(match (ours, lower) {
            (true, _) => None,
            (false, true) => Some("true"),
            (false, false) => published.then_some("false"),
        })
    }

    /// Corrects the prerelease and latest flags of an existing GitHub-only release, and nothing else.
    fn correct_flags(
        &self,
        hosted: &HostedRelease,
        release: &Release,
        token: &SecretToken,
    ) -> Result {
        let mut changes = serde_json::Map::new();
        if hosted.prerelease != release.is_prerelease() {
            changes.insert("prerelease".into(), json!(release.is_prerelease()));
        }
        if let Some(make_latest) = self.latest_correction(hosted, release, token)? {
            changes.insert("make_latest".into(), json!(make_latest));
        }
        if changes.is_empty() {
            return Ok(());
        }
        let url = self.url(&format!("/{}", hosted.id))?;
        let request = self.request(self.client.patch(url).json(&changes), token)?;
        let response = send(request, "GitHub release update")?;
        expect_status(&response, StatusCode::OK, "GitHub release update")?;
        decode::<HostedRelease>(response, "GitHub release update")?.validate(release)
    }

    fn assets(&self, release_id: u64, token: &SecretToken) -> Result<Vec<HostedAsset>> {
        let mut assets = Vec::new();
        let mut ids = BTreeSet::new();
        for page in 1..=100 {
            let request = self.request(
                self.client
                    .get(self.url(&format!("/{release_id}/assets"))?)
                    .query(&[("per_page", 100), ("page", page)]),
                token,
            )?;
            let response = send(request, "GitHub asset listing")?;
            expect_status(&response, StatusCode::OK, "GitHub asset listing")?;
            let listed: Vec<HostedAsset> = decode(response, "GitHub asset listing")?;
            for asset in &listed {
                asset.validate()?;
                if !ids.insert(asset.id) {
                    return Err(Error::invalid(
                        "GitHub asset listing contains duplicate IDs",
                    ));
                }
            }
            let complete = listed.len() < 100;
            assets.extend(listed);
            if complete {
                return Ok(assets);
            }
        }
        Err(Error::invalid(
            "GitHub asset listing exceeded the bounded page limit",
        ))
    }

    /// Every uploaded asset of the published release `tag` whose name `matches`, checked against GitHub's size and digest.
    pub fn download_assets(
        &self,
        tag: &str,
        matches: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<crate::download::Fetched>> {
        let token = self.token()?;
        let mut url = self.url("/tags")?;
        url.path_segments_mut()
            .map_err(|_| Error::invalid("invalid GitHub API path"))?
            .push(tag);
        let response = send(
            self.request(self.client.get(url), &token)?,
            "GitHub release lookup",
        )?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(Error::invalid(format!(
                "this repository has no published release {tag}"
            )));
        }
        expect_status(&response, StatusCode::OK, "GitHub release lookup")?;
        let hosted: HostedRelease = decode(response, "GitHub release lookup")?;
        if hosted.id == 0 || hosted.tag_name != tag || hosted.draft {
            return Err(Error::invalid(format!(
                "GitHub returned a release other than the published {tag}"
            )));
        }
        let mut fetched = Vec::new();
        for asset in self.assets(hosted.id, &token)? {
            if !matches(&asset.name) {
                continue;
            }
            if asset.state != "uploaded" || asset.size > crate::download::DOWNLOAD_LIMIT {
                return Err(Error::invalid(format!(
                    "asset {} of release {tag} is incomplete or too large",
                    asset.name
                )));
            }
            let bytes = self.download(asset.id, asset.size, &token)?;
            if bytes.len() as u64 != asset.size
                || asset
                    .digest
                    .as_ref()
                    .is_some_and(|digest| !digest[7..].eq_ignore_ascii_case(&checksum(&bytes)))
            {
                return Err(Error::invalid(format!(
                    "asset {} of release {tag} differs from its size or digest",
                    asset.name
                )));
            }
            fetched.push(crate::download::Fetched {
                name: asset.name,
                bytes,
            });
        }
        Ok(fetched)
    }

    fn create(
        &self,
        release: &Release,
        commit: &str,
        notes: &str,
        token: &SecretToken,
    ) -> Result<HostedRelease> {
        let mut body = json!({
            "tag_name": release.tag(),
            "target_commitish": commit,
            "name": release.tag(),
            "body": notes,
            "draft": false,
            "prerelease": release.is_prerelease(),
        });
        // GitHub marks a new release as the latest by default, also one that is finished after a higher version.
        let superseded = || -> Result<bool> {
            Ok(self
                .latest_release(token)?
                .and_then(|latest| latest.version())
                .is_some_and(|version| version > *release.version()))
        };
        if !self.latest || release.is_prerelease() || superseded()? {
            body["make_latest"] = json!("false");
        }
        let request = self.request(self.client.post(self.url("")?).json(&body), token)?;
        let response = send(request, "GitHub release creation")?;
        expect_status(&response, StatusCode::CREATED, "GitHub release creation")?;
        let hosted: HostedRelease = decode(response, "GitHub release creation")?;
        hosted.validate(release)?;
        if !hosted.matches(release, commit) || hosted.body.as_deref() != Some(notes) {
            return Err(Error::invalid(
                "created GitHub release metadata does not match the request",
            ));
        }
        Ok(hosted)
    }

    fn patch(
        &self,
        hosted: &HostedRelease,
        release: &Release,
        commit: &str,
        make_latest: Option<&str>,
        token: &SecretToken,
    ) -> Result {
        let mut changes = hosted.changes(release, commit);
        if make_latest.is_none() && changes.as_object().unwrap().is_empty() {
            return Ok(());
        }
        if let Some(make_latest) = make_latest {
            changes["make_latest"] = json!(make_latest);
        } else if !self.latest || release.is_prerelease() {
            changes["make_latest"] = json!("false");
        }
        let request = self.request(
            self.client
                .patch(self.url(&format!("/{}", hosted.id))?)
                .json(&changes),
            token,
        )?;
        let response = send(request, "GitHub release update")?;
        expect_status(&response, StatusCode::OK, "GitHub release update")?;
        let updated: HostedRelease = decode(response, "GitHub release update")?;
        updated.validate(release)?;
        if updated.id != hosted.id || !updated.matches(release, commit) {
            return Err(Error::invalid(
                "updated GitHub release metadata does not match the request",
            ));
        }
        Ok(())
    }

    fn asset_matches(
        &self,
        asset: &HostedAsset,
        expected_checksum: &str,
        length: u64,
        token: &SecretToken,
    ) -> Result<bool> {
        if asset.state != "uploaded" || asset.size != length {
            return Ok(false);
        }
        if let Some(digest) = &asset.digest {
            return Ok(digest[7..].eq_ignore_ascii_case(expected_checksum));
        }
        let bytes = self.download(asset.id, length, token)?;
        Ok(checksum(&bytes).eq_ignore_ascii_case(expected_checksum))
    }

    fn download(&self, asset_id: u64, length: u64, token: &SecretToken) -> Result<Vec<u8>> {
        let mut url = self.url(&format!("/assets/{asset_id}"))?;
        let request = self
            .client
            .get(url.clone())
            .header(AUTHORIZATION, token.header()?)
            .header(ACCEPT, "application/octet-stream")
            .header("X-GitHub-Api-Version", "2022-11-28");
        let mut response = send(request, "GitHub asset download")?;
        for _ in 0..5 {
            if response.status() == StatusCode::OK {
                return read_bounded(response, length, "GitHub asset download");
            }
            if !matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                return Err(status_error(&response, "GitHub asset download"));
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    Error::invalid("GitHub asset download redirect has no valid location")
                })?;
            let next = url
                .join(location)
                .map_err(|_| Error::invalid("GitHub asset download redirect is invalid"))?;
            if !next.username().is_empty()
                || next.password().is_some()
                || next.fragment().is_some()
                || if self.test_server {
                    next.origin() != self.api.origin()
                } else {
                    next.scheme() != "https"
                }
            {
                return Err(Error::invalid(
                    "GitHub asset download redirect has an unsafe origin",
                ));
            }
            url = next;
            // A signed location gets a fresh GET, never the API token or an upload body.
            response = send(
                self.client
                    .get(url.clone())
                    .header(ACCEPT, "application/octet-stream"),
                "GitHub asset download",
            )?;
        }
        Err(Error::invalid(
            "GitHub asset download exceeded the redirect limit",
        ))
    }

    fn remove_asset(&self, asset: &HostedAsset, token: &SecretToken) -> Result {
        let request = self.request(
            self.client
                .delete(self.url(&format!("/assets/{}", asset.id))?),
            token,
        )?;
        let response = send(request, "GitHub asset deletion")?;
        expect_status(&response, StatusCode::NO_CONTENT, "GitHub asset deletion")
    }

    fn check_sbom(&self, asset: &HostedAsset, bytes: &[u8], token: &SecretToken) -> Result {
        if self.asset_matches(asset, &checksum(bytes), bytes.len() as u64, token)? {
            return Ok(());
        }
        Err(Error::invalid(format!(
            "the GitHub Release already has another {}; rerun with the rcr version that generated it, or build your own SBOM with a fixed serial number and the time in SOURCE_DATE_EPOCH",
            asset.name
        )))
    }

    fn upload(&self, release_id: u64, name: &str, bytes: Vec<u8>, token: &SecretToken) -> Result {
        // Never trust the upload_url returned in release metadata.
        let endpoint = self
            .uploads
            .join(&format!(
                "/repos/{}/releases/{release_id}/assets",
                self.repository
            ))
            .map_err(|_| Error::invalid("invalid GitHub asset upload path"))?;
        let request = self.request(
            self.client
                .post(endpoint)
                .query(&[("name", name)])
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(bytes),
            token,
        )?;
        let response = send(request, "GitHub asset upload")?;
        expect_status(&response, StatusCode::CREATED, "GitHub asset upload")?;
        let uploaded: HostedAsset = decode(response, "GitHub asset upload")?;
        uploaded.validate()?;
        if uploaded.name != name {
            return Err(Error::invalid(
                "uploaded GitHub asset has an unexpected name",
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct PullRequestResponse {
    number: u64,
    html_url: String,
    state: String,
    merged_at: Option<String>,
    merge_commit_sha: Option<String>,
    head: PullRequestHead,
}

#[derive(Deserialize)]
struct PullRequestHead {
    #[serde(rename = "ref")]
    branch: String,
    /// Missing when the fork was deleted.
    repo: Option<PullRequestRepository>,
}

#[derive(Deserialize)]
struct PullRequestRepository {
    full_name: String,
}

impl From<PullRequestResponse> for PullRequest {
    fn from(response: PullRequestResponse) -> Self {
        Self {
            number: response.number,
            url: response.html_url,
            state: match (response.merged_at, response.state.as_str()) {
                (Some(_), _) => PullRequestState::Merged,
                (None, "open") => PullRequestState::Open,
                (None, _) => PullRequestState::Closed,
            },
        }
    }
}

impl GitHubReleaseHost {
    /// The reason that GitHub gives for a refused pull request, and the setting that allows it.
    fn pull_request_refused(response: Response, operation: &str) -> Error {
        let error = status_error(&response, operation);
        let message = response_json(response, operation)
            .map(|response| {
                let mut reasons =
                    vec![response["message"].as_str().unwrap_or_default().to_string()];
                reasons.extend(
                    response["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|error| error["message"].as_str().map(Into::into)),
                );
                reasons.join(": ")
            })
            .unwrap_or_default();
        let fix = if message.contains("not permitted to create") {
            "; allow GitHub Actions to create pull requests in the Actions settings of the repository"
        } else if message.contains("Resource not accessible") {
            "; grant pull-requests: write to the release job"
        } else {
            ""
        };
        Error::invalid(format!("{error}: {message}{fix}"))
    }

    /// Whether the repository lets GitHub Actions create pull requests, or `None` when the token cannot tell.
    pub(crate) fn actions_create_pull_requests(&self) -> Result<Option<bool>> {
        let operation = "GitHub Actions permissions lookup";
        let url = self.repository_url(&["actions", "permissions", "workflow"], "")?;
        let response = send(
            self.request(self.client.get(url), &self.token()?)?,
            operation,
        )?;
        if response.status() != StatusCode::OK {
            return Ok(None);
        }
        Ok(response_json(response, operation)?["can_approve_pull_request_reviews"].as_bool())
    }

    /// Reads the rules that would reject creating the branch of a release pull request.
    pub(crate) fn check_pull_request_rules(&self, branch: &str) -> Result<String> {
        let token = self.token()?;
        let (failures, _) = self.branch_failures(branch, NEW_BRANCH_BLOCKERS, &token)?;
        if !failures.is_empty() {
            return Err(Error::invalid(format!(
                "GitHub rules would reject the branch of the release pull request: {}. {TAG_ONLY_ADVICE}",
                failures.join("; ")
            )));
        }
        Ok(format!("Verified no GitHub rule blocks pushing {branch}"))
    }
}

impl GitHubReleaseHost {
    fn pull_requests(&self, branch: &str, base: Option<&str>) -> Result<Vec<PullRequestResponse>> {
        let operation = "GitHub pull request lookup";
        let (owner, _) = self.repository.split_once('/').unwrap_or_default();
        let mut url = self.repository_url(&["pulls"], "")?;
        url.query_pairs_mut()
            .append_pair("state", "all")
            .append_pair("head", &format!("{owner}:{branch}"))
            .append_pair("sort", "created")
            .append_pair("direction", "desc")
            .append_pair("per_page", "100");
        if let Some(base) = base {
            url.query_pairs_mut().append_pair("base", base);
        }
        let response = send(
            self.request(self.client.get(url), &self.token()?)?,
            operation,
        )?;
        if response.status() != StatusCode::OK {
            return Err(Self::pull_request_refused(response, operation));
        }
        // An owner may have several repositories of one fork network, so the head names more than this one.
        Ok(decode::<Vec<PullRequestResponse>>(response, operation)?
            .into_iter()
            .filter(|found| {
                found.head.branch == branch
                    && found.head.repo.as_ref().is_some_and(|repository| {
                        repository.full_name.eq_ignore_ascii_case(&self.repository)
                    })
            })
            .collect())
    }
}

impl PullRequests for GitHubReleaseHost {
    fn find(&self, branch: &str, base: Option<&str>) -> Result<Vec<PullRequest>> {
        let found = self.pull_requests(branch, base)?;
        Ok(found.into_iter().map(Into::into).collect())
    }

    fn merge_commits(&self, branch: &str) -> Result<Vec<String>> {
        // For one that is not merged, GitHub names the commit of a trial merge.
        Ok(self
            .pull_requests(branch, None)?
            .into_iter()
            .filter(|found| found.merged_at.is_some())
            .filter_map(|found| found.merge_commit_sha)
            .collect())
    }

    fn create(&self, proposal: &Proposal) -> Result<PullRequest> {
        let operation = "GitHub pull request creation";
        let request = self
            .client
            .post(self.repository_url(&["pulls"], "")?)
            .json(&json!({
                "title": proposal.title,
                "body": proposal.body,
                "head": proposal.branch,
                "base": proposal.base,
            }));
        let response = send(self.request(request, &self.token()?)?, operation)?;
        if response.status() != StatusCode::CREATED {
            return Err(Self::pull_request_refused(response, operation));
        }
        Ok(decode::<PullRequestResponse>(response, operation)?.into())
    }
}

impl GitHubReleaseHost {
    /// Reads the repository rules that would reject pushing the release commit to `branch` or creating `tag`,
    /// without changing anything. Rules the token can always bypass are allowed.
    ///
    /// Classic branch protection is readable only with admin access, so a protected branch adds a warning.
    pub fn check_release_rules(&self, branch: &str, tag: Option<&str>) -> Result<Vec<String>> {
        let token = self.token()?;
        let (mut failures, kinds) = self.branch_failures(branch, BRANCH_BLOCKERS, &token)?;
        let advice = if kinds.is_empty() {
            String::new()
        } else {
            format!(
                ". {}. {TAG_ONLY_ADVICE}",
                self.pull_request_advice(branch, &kinds, tag, &token)
            )
        };
        if let Some(tag) = tag {
            failures.extend(self.tag_failures(tag, TAG_BLOCKERS, &token)?);
        }
        if !failures.is_empty() {
            return Err(Error::invalid(format!(
                "GitHub rules would reject the release push: {}{advice}",
                failures.join("; ")
            )));
        }
        let mut report = vec![match tag {
            Some(tag) => format!("Verified no GitHub rule blocks pushing {branch} and tag {tag}"),
            None => format!("Verified no GitHub rule blocks pushing {branch}"),
        }];
        let response = send(
            self.request(
                self.client.get(self.repository_url(&["branches"], branch)?),
                &token,
            )?,
            "GitHub branch lookup",
        )?;
        expect_status(&response, StatusCode::OK, "GitHub branch lookup")?;
        if response_json(response, "GitHub branch lookup")?["protected"].as_bool() == Some(true) {
            report.push(format!(
                "Warning: {branch} has branch protection, which needs admin access to read; confirm the release token may push to it, since a dry run cannot and a refused push fails after publication. If it requires pull requests or status checks, {PULL_REQUEST_SETUP}. {TAG_ONLY_ADVICE}"
            ));
        }
        Ok(report)
    }

    /// Whether a release through a pull request gets past the rules `kinds` that refuse a push to `branch`.
    fn pull_request_advice(
        &self,
        branch: &str,
        kinds: &[String],
        tag: Option<&str>,
        token: &SecretToken,
    ) -> String {
        let refused = refused_kinds(kinds);
        if !refused.is_empty() {
            return format!(
                "A release with branch-updates = \"pull-request\" does not satisfy {} either",
                refused.join(", ")
            );
        }
        let head = format!("release/{}", tag.unwrap_or("v0.0.0-preflight"));
        // This only words the advice, so a failed lookup must not hide the refusal.
        let (head, _) = self
            .branch_failures(&head, NEW_BRANCH_BLOCKERS, token)
            .unwrap_or_default();
        if !head.is_empty() {
            return format!(
                "A release with branch-updates = \"pull-request\" would not help, because GitHub rules would also reject the branch of its pull request: {}",
                head.join("; ")
            );
        }
        format!("A pull request satisfies the rules of {branch}: {PULL_REQUEST_SETUP}")
    }

    /// Recommends how releases update `branches`, or the default branch when there are none, to the person who
    /// sets them up. Has nothing on a branch when the current setting `updates` fits the rules.
    ///
    /// The token is that person's, so what it bypasses says nothing about the release token.
    pub(crate) fn branch_updates_advice(
        &self,
        updates: BranchUpdates,
        branches: &[String],
    ) -> Result<Vec<String>> {
        // A release that never changes a branch fits any rule of it.
        if updates == BranchUpdates::None {
            return Ok(Vec::new());
        }
        let token = self.token()?;
        let default;
        let branches = if branches.is_empty() {
            let repository =
                self.read_object(&self.repository_url(&[], "")?, "repository", &token)?;
            default = [repository["default_branch"]
                .as_str()
                .ok_or_else(|| Error::invalid("GitHub repository has no default branch"))?
                .to_owned()];
            &default
        } else {
            branches
        };
        branches
            .iter()
            .filter_map(|branch| self.advice_for(updates, branch, &token).transpose())
            .collect()
    }

    fn advice_for(
        &self,
        updates: BranchUpdates,
        branch: &str,
        token: &SecretToken,
    ) -> Result<Option<String>> {
        let kinds_of = |branch: &str, blockers: &[&str]| -> Result<Vec<String>> {
            Ok(unique(
                self.blocking_rules(branch, blockers, token)?
                    .into_values()
                    .flatten(),
            ))
        };
        let url = self.repository_url(&["branches"], branch)?;
        let protected = self.read_object(&url, "branch", token)?["protected"].as_bool();
        let rules = kinds_of(branch, BRANCH_BLOCKERS)?;
        let classic = if protected == Some(true) {
            self.classic_protection(branch, token)?
        } else {
            Some(Vec::new())
        };
        let new_branch = || kinds_of("release/v0.0.0-preflight", NEW_BRANCH_BLOCKERS);
        if updates == BranchUpdates::PullRequest {
            let kinds = unique(rules.into_iter().chain(classic.unwrap_or_default()));
            let mut advice = Vec::new();
            let refused = refused_kinds(&kinds);
            if !refused.is_empty() {
                advice.push(format!(
                    "{branch} requires {}, which a release pull request does not satisfy.",
                    refused.join(", ")
                ));
            }
            let new_branch = new_branch()?;
            if !new_branch.is_empty() {
                advice.push(format!(
                    "The rules of release/ branches require {}. Unless the release token bypasses that, they refuse the branch of the release pull request.",
                    new_branch.join(", ")
                ));
            }
            if advice.is_empty() {
                return Ok(None);
            }
            return Ok(Some(format!("{} {TAG_ONLY_ADVICE}.", advice.join(" "))));
        }
        if classic.is_none() && rules.is_empty() {
            return Ok(Some(format!(
                "{branch} has branch protection, which needs admin access to read. If it requires pull requests or status checks, {PULL_REQUEST_SETUP}. {TAG_ONLY_ADVICE}."
            )));
        }
        let confirmed = match (
            rules.is_empty(),
            classic.as_ref().is_some_and(Vec::is_empty),
        ) {
            (_, true) => "The first dry run confirms it.",
            (true, false) => {
                "A dry run cannot confirm it, because the release token cannot read classic branch protection."
            }
            (false, false) => {
                "The first dry run confirms it for rulesets, but not for classic branch protection."
            }
        };
        let kinds = unique(rules.into_iter().chain(classic.unwrap_or_default()));
        if kinds.is_empty() {
            return Ok(None);
        }
        let refused = refused_kinds(&kinds);
        let new_branch = new_branch()?;
        let advice = if !refused.is_empty() {
            format!(
                "neither a push nor a pull request of a release satisfies {}",
                refused.join(", ")
            )
        } else if !new_branch.is_empty() {
            format!(
                "{PULL_REQUEST_SETUP}. The rules of release/ branches must allow the branch of the pull request too, and they require {}",
                new_branch.join(", ")
            )
        } else {
            PULL_REQUEST_SETUP.into()
        };
        Ok(Some(format!(
            "{branch} requires {}. Unless the release token bypasses that, {advice}. {confirmed} {TAG_ONLY_ADVICE}.",
            kinds.join(", ")
        )))
    }

    /// What classic protection requires of a push to `branch`, named as the rules of rulesets where there is one,
    /// or `None` when the token may not read it.
    fn classic_protection(&self, branch: &str, token: &SecretToken) -> Result<Option<Vec<String>>> {
        let operation = "GitHub branch protection lookup";
        let mut url = self.repository_url(&["branches"], branch)?;
        url.path_segments_mut()
            .map_err(|_| Error::invalid("invalid GitHub API path"))?
            .push("protection");
        let response = send(self.request(self.client.get(url), token)?, operation)?;
        if response.status() == StatusCode::NOT_FOUND {
            // Only an administrator learns that rulesets alone protect the branch.
            let message = response_json(response, operation)?;
            return Ok(
                (message["message"].as_str() == Some("Branch not protected")).then(Vec::new),
            );
        }
        if response.status() != StatusCode::OK {
            return Ok(None);
        }
        let protection = response_json(response, operation)?;
        let enabled = |key: &str| protection[key]["enabled"].as_bool() == Some(true);
        Ok(Some(
            [
                (
                    "pull_request",
                    protection["required_pull_request_reviews"].is_object(),
                ),
                (
                    "required_status_checks",
                    protection["required_status_checks"].is_object(),
                ),
                ("required_signatures", enabled("required_signatures")),
                ("push restrictions", protection["restrictions"].is_object()),
                ("a locked branch", enabled("lock_branch")),
            ]
            .into_iter()
            .filter(|(_, required)| *required)
            .map(|(kind, _)| kind.into())
            .collect(),
        ))
    }

    fn read_object(&self, url: &Url, subject: &str, token: &SecretToken) -> Result<Value> {
        let operation = format!("GitHub {subject} lookup");
        let response = send(
            self.request(self.client.get(url.clone()), token)?,
            &operation,
        )?;
        expect_status(&response, StatusCode::OK, &operation)?;
        response_json(response, &operation)
    }

    /// The rules of `branch` among `blockers`, by the ID of their ruleset.
    fn blocking_rules(
        &self,
        branch: &str,
        blockers: &[&str],
        token: &SecretToken,
    ) -> Result<std::collections::BTreeMap<u64, Vec<String>>> {
        let mut blocked = std::collections::BTreeMap::<u64, Vec<String>>::new();
        for rule in self.read_list(&["rules", "branches"], branch, "", token)? {
            let kind = rule["type"].as_str().unwrap_or_default();
            // A rule for checks can leave out new branches, and the branch of a release pull request is new.
            let new_branch_allowed = blockers == NEW_BRANCH_BLOCKERS
                && rule["parameters"]["do_not_enforce_on_create"].as_bool() == Some(true);
            if blockers.contains(&kind) && !new_branch_allowed {
                let id = rule["ruleset_id"]
                    .as_u64()
                    .ok_or_else(|| Error::invalid("GitHub branch rule has no ruleset ID"))?;
                let types = blocked.entry(id).or_default();
                if !types.iter().any(|known| known == kind) {
                    types.push(kind.into());
                }
            }
        }
        Ok(blocked)
    }

    /// The rulesets of `branch` with any of the rules `blockers` that the token cannot bypass, and those rules.
    fn branch_failures(
        &self,
        branch: &str,
        blockers: &[&str],
        token: &SecretToken,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let mut failures = Vec::new();
        let mut kinds = Vec::new();
        for (id, types) in self.blocking_rules(branch, blockers, token)? {
            let ruleset = self.ruleset(id, token)?;
            if !bypassed(&ruleset) {
                failures.push(format!(
                    "branch {branch}: {} requires {}",
                    ruleset_name(&ruleset, id),
                    types.join(", ")
                ));
                kinds.extend(types);
            }
        }
        Ok((failures, unique(kinds)))
    }

    /// Reads the tag rulesets that would reject creating `tag`, for a channel build or a tag-only release,
    /// which push no branch.
    pub fn check_tag_rules(&self, tag: &str) -> Result<String> {
        let failures = self.tag_failures(tag, TAG_BLOCKERS, &self.token()?)?;
        if !failures.is_empty() {
            return Err(Error::invalid(format!(
                "GitHub rules would reject the release push: {}",
                failures.join("; ")
            )));
        }
        Ok(format!("Verified no GitHub rule blocks pushing tag {tag}"))
    }

    /// Reads the tag rulesets that would reject creating or moving any of the floating tags `names`.
    pub fn check_floating_tag_rules(&self, names: &[String]) -> Result<String> {
        let token = self.token()?;
        let mut failures = Vec::new();
        for name in names {
            failures.extend(self.tag_failures(name, FLOATING_TAG_BLOCKERS, &token)?);
        }
        if !failures.is_empty() {
            return Err(Error::invalid(format!(
                "GitHub rules would reject moving floating tags: {}",
                failures.join("; ")
            )));
        }
        Ok(format!(
            "Verified no GitHub rule blocks moving floating tags {}",
            names.join(" and ")
        ))
    }

    fn tag_failures(
        &self,
        tag: &str,
        blockers: &[&str],
        token: &SecretToken,
    ) -> Result<Vec<String>> {
        let reference = format!("refs/tags/{tag}");
        let mut failures = Vec::new();
        for summary in self.read_list(
            &["rulesets"],
            "",
            "targets=tag&includes_parents=true",
            token,
        )? {
            let id = summary["id"]
                .as_u64()
                .ok_or_else(|| Error::invalid("GitHub tag ruleset has no ID"))?;
            let ruleset = self.ruleset(id, token)?;
            if ruleset["enforcement"].as_str() != Some("active")
                || !ruleset_matches(&ruleset, &reference)?
                || bypassed(&ruleset)
            {
                continue;
            }
            let types: Vec<_> = ruleset["rules"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|rule| rule["type"].as_str())
                .filter(|kind| blockers.contains(kind))
                .collect();
            if !types.is_empty() {
                failures.push(format!(
                    "tag {tag}: {} requires {}",
                    ruleset_name(&ruleset, id),
                    types.join(", ")
                ));
            }
        }
        Ok(failures)
    }

    /// `/repos/{repository}/{prefix...}/{branch segments...}`, encoding each segment.
    fn repository_url(&self, prefix: &[&str], branch: &str) -> Result<Url> {
        let mut url = self.api.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::invalid("invalid GitHub API path"))?;
            segments.clear().push("repos");
            segments.extend(self.repository.split('/'));
            segments.extend(prefix);
            segments.extend(branch.split('/').filter(|segment| !segment.is_empty()));
        }
        Ok(url)
    }

    /// A bounded single page of a rules listing; a missing listing has no rules.
    fn read_list(
        &self,
        prefix: &[&str],
        branch: &str,
        query: &str,
        token: &SecretToken,
    ) -> Result<Vec<Value>> {
        let mut url = self.repository_url(prefix, branch)?;
        url.set_query(Some(&format!(
            "per_page=100{}{query}",
            if query.is_empty() { "" } else { "&" }
        )));
        let response = send(
            self.request(self.client.get(url), token)?,
            "GitHub rules lookup",
        )?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        expect_status(&response, StatusCode::OK, "GitHub rules lookup")?;
        match response_json(response, "GitHub rules lookup")? {
            Value::Array(items) => Ok(items),
            _ => Err(Error::invalid("GitHub rules lookup response is malformed")),
        }
    }

    fn ruleset(&self, id: u64, token: &SecretToken) -> Result<Value> {
        let mut url = self.repository_url(&["rulesets", &id.to_string()], "")?;
        url.set_query(Some("includes_parents=true"));
        let response = send(
            self.request(self.client.get(url), token)?,
            "GitHub ruleset lookup",
        )?;
        expect_status(&response, StatusCode::OK, "GitHub ruleset lookup")?;
        response_json(response, "GitHub ruleset lookup")
    }
}

/// The `kinds` in order, each once.
fn unique(kinds: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut found = Vec::new();
    for kind in kinds {
        if !found.contains(&kind) {
            found.push(kind);
        }
    }
    found
}

/// The `kinds` that a release does not satisfy through a pull request either.
fn refused_kinds(kinds: &[String]) -> Vec<&str> {
    kinds
        .iter()
        .map(String::as_str)
        .filter(|kind| !PULL_REQUEST_SATISFIES.contains(kind))
        .collect()
}

/// A bypass that only applies to pull requests does not allow a direct push.
fn bypassed(ruleset: &Value) -> bool {
    matches!(
        ruleset["current_user_can_bypass"].as_str(),
        Some("always" | "exempt")
    )
}

fn ruleset_name(ruleset: &Value, id: u64) -> String {
    match ruleset["name"].as_str() {
        Some(name) => format!("ruleset {name:?}"),
        None => format!("ruleset {id}"),
    }
}

/// GitHub ref conditions are fnmatch patterns, where `*` stops at `/` and `**` crosses it, plus `~ALL`.
fn ruleset_matches(ruleset: &Value, reference: &str) -> Result<bool> {
    let names = &ruleset["conditions"]["ref_name"];
    let matches = |key: &str| -> Result<bool> {
        for pattern in names[key].as_array().into_iter().flatten() {
            let pattern = pattern.as_str().unwrap_or_default();
            if pattern == "~ALL"
                || globset::GlobBuilder::new(pattern)
                    .literal_separator(true)
                    .build()
                    .map_err(|_| Error::invalid("GitHub ruleset has an invalid ref pattern"))?
                    .compile_matcher()
                    .is_match(reference)
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    Ok(matches("include")? && !matches("exclude")?)
}

impl ReleaseHost for GitHubReleaseHost {
    fn prerelease_tags(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Listed {
            tag_name: String,
            draft: bool,
            prerelease: bool,
        }
        let token = self.token()?;
        let mut tags = Vec::new();
        for page in 1..=100 {
            let request = self.request(
                self.client
                    .get(self.url("")?)
                    .query(&[("per_page", 100), ("page", page)]),
                &token,
            )?;
            let response = send(request, "GitHub release listing")?;
            expect_status(&response, StatusCode::OK, "GitHub release listing")?;
            let listed: Vec<Listed> = decode(response, "GitHub release listing")?;
            let complete = listed.len() < 100;
            tags.extend(
                listed
                    .into_iter()
                    .filter(|release| release.prerelease && !release.draft)
                    .map(|release| release.tag_name),
            );
            if complete {
                return Ok(tags);
            }
        }
        Err(Error::invalid(
            "GitHub release listing exceeded the bounded page limit",
        ))
    }

    fn remove_prerelease(&self, tag: &str) -> Result {
        let token = self.token()?;
        let mut url = self.url("/tags")?;
        url.path_segments_mut()
            .map_err(|_| Error::invalid("invalid GitHub API path"))?
            .push(tag);
        let response = send(
            self.request(self.client.get(url), &token)?,
            "GitHub release lookup",
        )?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        expect_status(&response, StatusCode::OK, "GitHub release lookup")?;
        let hosted: HostedRelease = decode(response, "GitHub release lookup")?;
        if hosted.id == 0 || hosted.tag_name != tag || !hosted.prerelease || hosted.draft {
            return Err(Error::invalid(format!(
                "GitHub release {tag} is not a prerelease, so it is not deleted"
            )));
        }
        let response = send(
            self.request(
                self.client.delete(self.url(&format!("/{}", hosted.id))?),
                &token,
            )?,
            "GitHub release deletion",
        )?;
        expect_status(&response, StatusCode::NO_CONTENT, "GitHub release deletion")
    }

    fn publish_source(&self, release: &Release, commit: &str, notes: &str) -> Result {
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(Error::invalid(
                "hosting requires a complete Git commit object ID",
            ));
        }
        let token = self.token()?;
        match self.lookup(release, &token)? {
            Some(hosted) => {
                if hosted.conflicts(release, commit) {
                    return Err(Error::invalid(
                        "existing GitHub release conflicts with source release",
                    ));
                }
                self.correct_flags(&hosted, release, &token)?;
            }
            None => {
                self.create(release, commit, notes, &token)?;
            }
        }
        self.verify_source(release, commit, notes)
    }

    fn verify_source(&self, release: &Release, commit: &str, _: &str) -> Result {
        let hosted = self
            .lookup(release, &self.token()?)?
            .ok_or_else(|| Error::invalid("GitHub source release is missing"))?;
        if !hosted.matches(release, commit) {
            return Err(Error::invalid(
                "GitHub source release metadata differs from release",
            ));
        }
        Ok(())
    }

    fn publish(&self, release: &Release, commit: &str, notes: &str, artifact: &Artifact) -> Result {
        if artifact.is_binary() {
            return self.publish_binary(release, commit, notes, artifact);
        }
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(Error::invalid(
                "hosting requires a complete Git commit object ID",
            ));
        }
        if artifact.name() != release.name() || artifact.version() != release.version() {
            return Err(Error::invalid(
                "hosted archive identity does not match the captured release",
            ));
        }
        let bytes = artifact.validated_bytes()?;
        let checksum = artifact.checksum();
        let length = bytes.len() as u64;
        let sbom = artifact
            .sbom()
            .map(|sbom| Ok::<_, Error>((sbom.filename(), sbom.validated_bytes()?)))
            .transpose()?;
        let name = format!("{}-{}.crate", release.name(), release.version());
        let token = self.token()?;
        // A new release is created with the right flag; only an existing one can have a wrong one.
        let (hosted, make_latest) = match self.lookup(release, &token)? {
            Some(hosted) => {
                let make_latest = self.latest_correction(&hosted, release, &token)?;
                (hosted, make_latest)
            }
            None => (self.create(release, commit, notes, &token)?, None),
        };
        let assets = self.assets(hosted.id, &token)?;
        let existing = canonical_asset(&assets, &name)?;
        // crates.io is the record of the crate, but nothing else holds the SBOM, so it is never replaced.
        let attach_sbom = match &sbom {
            Some((name, bytes)) => match canonical_asset(&assets, name)? {
                Some(asset) => {
                    self.check_sbom(asset, bytes, &token)?;
                    false
                }
                None => true,
            },
            None => false,
        };
        self.patch(&hosted, release, commit, make_latest, &token)?;
        let reuse = match existing {
            Some(asset) => self.asset_matches(asset, checksum, length, &token)?,
            None => false,
        };
        if !reuse {
            if let Some(asset) = existing {
                self.remove_asset(asset, &token)?;
            }
            self.upload(hosted.id, &name, bytes, &token)?;
        }
        if let Some((name, bytes)) = &sbom
            && attach_sbom
        {
            self.upload(hosted.id, name, bytes.clone(), &token)?;
        }
        let fresh = self
            .lookup(release, &token)?
            .ok_or_else(|| Error::invalid("GitHub release is missing after hosting"))?;
        if fresh.id != hosted.id || !fresh.matches(release, commit) {
            return Err(Error::invalid(
                "fresh GitHub release metadata does not match the requested release",
            ));
        }
        let assets = self.assets(fresh.id, &token)?;
        let asset = canonical_asset(&assets, &name)?
            .ok_or_else(|| Error::invalid("GitHub archive asset is missing after hosting"))?;
        if !self.asset_matches(asset, checksum, length, &token)? {
            return Err(Error::invalid(
                "fresh GitHub archive asset does not match retained bytes",
            ));
        }
        if let Some((name, bytes)) = &sbom {
            let asset = canonical_asset(&assets, name)?
                .ok_or_else(|| Error::invalid("GitHub SBOM asset is missing after hosting"))?;
            self.check_sbom(asset, bytes, &token)?;
        }
        Ok(())
    }
    fn verify(&self, release: &Release, commit: &str, _: &str, artifact: &Artifact) -> Result {
        let bytes = self.validate_binary(release, commit, artifact)?;
        let token = self.token()?;
        let hosted = self
            .lookup(release, &token)?
            .ok_or_else(|| Error::invalid("GitHub binary release is missing"))?;
        if !hosted.matches(release, commit) {
            return Err(Error::invalid(
                "GitHub binary release metadata conflicts with retained identity",
            ));
        }
        let assets = self.assets(hosted.id, &token)?;
        for (name, bytes) in bytes {
            let asset = canonical_asset(&assets, &name)?
                .ok_or_else(|| Error::invalid("GitHub binary release asset is missing"))?;
            if !self.asset_matches(asset, &checksum(&bytes), bytes.len() as u64, &token)? {
                return Err(Error::invalid(
                    "GitHub binary release asset differs from retained bytes",
                ));
            }
        }
        Ok(())
    }
}

impl GitHubReleaseHost {
    /// Read-only verification against an explicit released inventory, not current HEAD.
    pub fn verify_archive(
        &self,
        name: &str,
        version: &semver::Version,
        artifact: &Artifact,
    ) -> Result {
        let commit = artifact
            .vcs_commit()?
            .ok_or_else(|| Error::invalid("missing binary source commit"))?;
        let release = Release::new(
            name,
            version.clone(),
            version.clone(),
            &commit,
            "2000/01/01",
        )?;
        self.verify(&release, &commit, "", artifact)
    }

    fn validate_binary(
        &self,
        release: &Release,
        commit: &str,
        artifact: &Artifact,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        if !artifact.is_binary()
            || artifact.name() != release.name()
            || artifact.version() != release.version()
            || artifact.vcs_commit()?.as_deref() != Some(commit)
        {
            return Err(Error::invalid(
                "binary release assets differ from prepared source identity",
            ));
        }
        artifact.asset_bytes()
    }

    fn publish_binary(
        &self,
        release: &Release,
        commit: &str,
        notes: &str,
        artifact: &Artifact,
    ) -> Result {
        let snapshots = self.validate_binary(release, commit, artifact)?;
        let token = self.token()?;
        let (hosted, existed) = match self.lookup(release, &token)? {
            Some(hosted) => (hosted, true),
            None => (self.create(release, commit, notes, &token)?, false),
        };
        if hosted.conflicts(release, commit) {
            return Err(Error::invalid(
                "existing GitHub binary release conflicts with retained identity",
            ));
        }
        let assets = self.assets(hosted.id, &token)?;
        for (name, bytes) in &snapshots {
            if let Some(existing) = canonical_asset(&assets, name)?
                && !self.asset_matches(existing, &checksum(bytes), bytes.len() as u64, &token)?
            {
                return Err(Error::invalid(
                    "existing GitHub binary asset conflicts; refusing to overwrite",
                ));
            }
        }
        // Only after every asset check, so a conflicting release is left as it is.
        if existed {
            self.correct_flags(&hosted, release, &token)?;
        }
        for (name, bytes) in snapshots {
            if canonical_asset(&assets, &name)?.is_none() {
                self.upload(hosted.id, &name, bytes, &token)?;
            }
        }
        self.verify(release, commit, notes, artifact)
    }
}

pub(crate) fn validate_repository(repository: &str) -> Result {
    let invalid = || Error::invalid("GitHub repository must be a literal owner/name");
    let (owner, name) = repository.split_once('/').ok_or_else(invalid)?;
    if owner.is_empty()
        || owner.len() > 39
        || !owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || owner.starts_with('-')
        || owner.ends_with('-')
        || name.is_empty()
        || name.len() > 100
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(invalid());
    }
    Ok(())
}

fn canonical_asset<'a>(assets: &'a [HostedAsset], name: &str) -> Result<Option<&'a HostedAsset>> {
    let mut matching = assets.iter().filter(|asset| asset.name == name);
    let first = matching.next();
    if matching.next().is_some() {
        return Err(Error::invalid(
            "GitHub release contains duplicate canonical archive assets",
        ));
    }
    Ok(first)
}

fn client(test_server: bool) -> Result<Client> {
    Client::builder()
        .user_agent("rust-crate-release")
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .no_proxy()
        .https_only(!test_server)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| Error::invalid("GitHub HTTP client initialization failed"))
}

fn send(request: RequestBuilder, operation: &str) -> Result<Response> {
    request.send().map_err(|error| {
        let _ = error.without_url();
        Error::invalid(format!(
            "{operation} request failed; reconcile hosted state before retrying"
        ))
    })
}

fn status_error(response: &Response, operation: &str) -> Error {
    Error::invalid(format!(
        "{operation} failed with HTTP {}",
        response.status().as_u16()
    ))
}

fn expect_status(response: &Response, expected: StatusCode, operation: &str) -> Result {
    if response.status() != expected {
        return Err(status_error(response, operation));
    }
    Ok(())
}

fn read_bounded(response: Response, limit: u64, operation: &str) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(Error::invalid(format!(
            "{operation} response exceeds the expected size"
        )));
    }
    let mut bytes = Vec::new();
    response
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Error::invalid(format!("{operation} response could not be read")))?;
    if bytes.len() as u64 > limit {
        return Err(Error::invalid(format!(
            "{operation} response exceeds the expected size"
        )));
    }
    Ok(bytes)
}

fn response_json(response: Response, operation: &str) -> Result<Value> {
    let bytes = read_bounded(response, JSON_LIMIT, operation)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| Error::invalid(format!("{operation} response is not valid JSON")))
}

fn decode<T: serde::de::DeserializeOwned>(response: Response, operation: &str) -> Result<T> {
    serde_json::from_value(response_json(response, operation)?)
        .map_err(|_| Error::invalid(format!("{operation} response metadata is malformed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{Git, ReleaseRepository};
    use crate::package::{CargoPackage, PackageProject};
    use crate::testing::GitProject;
    use semver::Version;
    use std::collections::BTreeMap;
    use std::io::{self, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    const REPOSITORY: &str = "owner/repository";
    const ASSET_NAME: &str = "release-fixture-0.1.0.crate";
    const LATEST: &str = "/repos/owner/repository/releases/latest";
    const NOTES: &str = "## Changes\n\n- Retain the checked Cargo archive.\n";

    #[test]
    fn generated_pull_request_notes_bind_the_range_and_reject_api_failures() -> Result {
        use crate::semantic::{SemanticHistoryData, SemanticTag};
        struct History(bool);
        impl SemanticHistory for History {
            fn read(&self, _: &str) -> Result<SemanticHistoryData> {
                Ok(SemanticHistoryData {
                    last_release: self.0.then(|| SemanticTag {
                        tag: "v0.0.1".into(),
                        version: Version::new(0, 0, 1),
                        commit: "a".repeat(40),
                    }),
                    commits: Vec::new(),
                })
            }
        }
        for previous in [false, true] {
            let server = Server::new();
            let notes = GitHubReleaseNotes::new(Arc::new(History(previous)), server.host());
            assert_eq!(
                notes.generate(&"b".repeat(40), &Version::new(0, 1, 0))?,
                NOTES
            );
            {
                let state = server.state.lock().unwrap();
                let request: Value = serde_json::from_slice(&state.mutations[0].body)?;
                assert_eq!(request["tag_name"], "v0.1.0");
                assert_eq!(request["target_commitish"], "b".repeat(40));
                assert_eq!(
                    request.get("previous_tag_name"),
                    previous.then_some(&json!("v0.0.1"))
                );
                assert!(state.release.is_none());
                assert!(state.api_authenticated);
            }
            for response in [
                json!({"body":""}),
                json!({"body":"## Changes\n\n<!-- Empty. -->"}),
                json!({"body":"\n\n**Full Changelog**: https://github.com/owner/repository/compare/v0.0.1...v0.1.0"}),
                json!({"body":"## What's Changed\n\n\n**Full Changelog**: https://github.com/owner/repository/commits/v0.1.0"}),
                json!({}),
            ] {
                server.state.lock().unwrap().generated_notes = Some(response);
                assert!(
                    notes
                        .generate(&"b".repeat(40), &Version::new(0, 1, 0))
                        .is_err()
                );
            }
            server.state.lock().unwrap().lookup_failure =
                Some((403, br#"{"message":"Forbidden"}"#.to_vec()));
            assert!(
                notes
                    .generate(&"b".repeat(40), &Version::new(0, 1, 0))
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn generated_notes_leave_release_pull_requests_out() {
        let url = "https://github.com/owner/repository/pull";
        let changelog =
            "**Full Changelog**: https://github.com/owner/repository/compare/v0.0.1...v0.1.0";
        let notes = format!(
            "## What's Changed\n### Features\n* Add a thing by @dev in {url}/1\n### Other\n* Release 0.0.1 by @github-actions[bot] in {url}/2\n\n## New Contributors\n* @github-actions[bot] made their first contribution in {url}/2\n\n{changelog}"
        );
        assert_eq!(
            without_release_pull_requests(&notes),
            format!(
                "## What's Changed\n### Features\n* Add a thing by @dev in {url}/1\n\n\n{changelog}"
            )
        );
        // A release pull request alone leaves nothing, which the check for empty notes finds.
        assert_eq!(
            without_release_pull_requests(&format!(
                "## What's Changed\n* Release 1.2.0-rc.1 by @dev in {url}/2\n\n{changelog}"
            )),
            changelog
        );
        // Other titles stay, with the notes exactly as GitHub wrote them.
        let kept = format!(
            "## What's Changed\n* Release notes by @dev in {url}/2\n* Release 1.2 by @dev in {url}/3\n\n\n{changelog}\n"
        );
        assert_eq!(without_release_pull_requests(&kept), kept);
    }

    #[test]
    fn pull_requests_are_found_and_created_in_this_repository_only() -> Result {
        let server = Server::new();
        let path = "/repos/owner/repository/pulls";
        let found = |number: u64, state: &str, merged: Option<&str>, repository: Value| {
            json!({"number": number, "html_url": format!("https://github.com/owner/repository/pull/{number}"),
                "state": state, "merged_at": merged, "merge_commit_sha": format!("{number:040}"),
                "head": {"ref": "release/v1.2.0", "repo": repository}})
        };
        let this = json!({"full_name": "Owner/Repository"});
        server.edit(|state| {
            state.reads.insert(
                path.into(),
                (
                    200,
                    json!([
                        found(5, "open", None, json!({"full_name": "owner/fork"})),
                        found(4, "open", None, Value::Null),
                        found(3, "open", None, this.clone()),
                        found(2, "closed", None, this.clone()),
                        found(1, "closed", Some("2026-11-11T00:00:00Z"), this.clone()),
                    ]),
                ),
            )
        });
        let pull_requests = server.host().find("release/v1.2.0", Some("main"))?;
        assert_eq!(
            pull_requests
                .iter()
                .map(|found| (found.number, found.state))
                .collect::<Vec<_>>(),
            [
                (3, PullRequestState::Open),
                (2, PullRequestState::Closed),
                (1, PullRequestState::Merged),
            ]
        );
        // GitHub names the commit of a trial merge for one that is not merged.
        assert_eq!(
            server.host().merge_commits("release/v1.2.0")?,
            [format!("{:040}", 1)]
        );
        assert_eq!(
            server.edit(|state| state.read_queries.clone()),
            [
                "/repos/owner/repository/pulls?state=all&head=owner%3Arelease%2Fv1.2.0&sort=created&direction=desc&per_page=100&base=main",
                "/repos/owner/repository/pulls?state=all&head=owner%3Arelease%2Fv1.2.0&sort=created&direction=desc&per_page=100"
            ]
        );
        let proposal = Proposal {
            branch: "release/v1.2.0".into(),
            base: "main".into(),
            commit: "a".repeat(40),
            title: "Release 1.2.0".into(),
            body: "Body.".into(),
        };
        let create = |status: u16, body: Value| {
            server.edit(|state| state.created_pull_request = Some((status, body)));
            PullRequests::create(&server.host(), &proposal)
        };
        let created = create(201, found(6, "open", None, this))?;
        assert_eq!(created.url, "https://github.com/owner/repository/pull/6");
        let request: Value =
            serde_json::from_slice(&server.edit(|state| state.mutations[0].body.clone()))?;
        assert_eq!(
            request,
            json!({"title": "Release 1.2.0", "body": "Body.", "head": "release/v1.2.0", "base": "main"})
        );
        for (status, message, fix) in [
            (
                403,
                "GitHub Actions is not permitted to create or approve pull requests.",
                "; allow GitHub Actions to create pull requests in the Actions settings of the repository",
            ),
            (
                403,
                "Resource not accessible by integration",
                "; grant pull-requests: write to the release job",
            ),
        ] {
            assert_eq!(
                create(status, json!({"message": message}))
                    .unwrap_err()
                    .to_string(),
                format!("GitHub pull request creation failed with HTTP {status}: {message}{fix}")
            );
        }
        assert_eq!(
            create(
                422,
                json!({"message": "Validation Failed", "errors": [{"message": "No commits"}]})
            )
            .unwrap_err()
            .to_string(),
            "GitHub pull request creation failed with HTTP 422: Validation Failed: No commits"
        );
        Ok(())
    }

    #[test]
    fn a_refused_push_recommends_pull_requests_only_when_they_help() -> Result {
        let server = Server::new();
        let read = |path: &str, status: u16, body: Value| {
            server.edit(|state| state.reads.insert(path.into(), (status, body)));
        };
        let rules = |branch: &str, kinds: &[(&str, u64)]| {
            let rules: Value = kinds
                .iter()
                .map(|(kind, id)| json!({"type": kind, "ruleset_id": id}))
                .collect();
            read(
                &format!("/repos/owner/repository/rules/branches/{branch}"),
                200,
                rules,
            );
        };
        let ruleset = |id: u64, bypass: &str| {
            read(
                &format!("/repos/owner/repository/rulesets/{id}"),
                200,
                json!({"name": format!("R{id}"), "current_user_can_bypass": bypass}),
            );
        };
        read(
            "/repos/owner/repository/branches/main",
            200,
            json!({"protected": false}),
        );
        let check = || server.host().check_release_rules("main", None);
        let refused = || check().unwrap_err().to_string();
        let setting =
            "set branch-updates = \"pull-request\" in rcr.toml, grant pull-requests: write";
        // Every refusal of the branch offers the setting that needs no push to it.
        let none = format!(". {TAG_ONLY_ADVICE}");
        ruleset(2, "never");
        // A bypass for pull requests only does not allow a direct push.
        for bypass in ["never", "pull_requests_only"] {
            ruleset(1, bypass);
            for kind in ["pull_request", "required_status_checks", "merge_queue"] {
                rules("main", &[(kind, 1)]);
                let error = refused();
                assert!(error.contains(setting), "{error}");
                assert!(error.ends_with(&none), "{error}");
            }
        }
        // Other rules refuse the pull request too.
        rules("main", &[("required_signatures", 1)]);
        assert_eq!(
            refused(),
            "GitHub rules would reject the release push: branch main: ruleset \"R1\" requires required_signatures. A release with branch-updates = \"pull-request\" does not satisfy required_signatures either. A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch"
        );
        rules("main", &[("pull_request", 1), ("update", 2)]);
        let error = refused();
        assert!(
            error.ends_with(&format!("does not satisfy update either{none}")),
            "{error}"
        );
        // Nor does it help when its own branch is refused.
        rules("main", &[("pull_request", 1)]);
        rules("release/v0.0.0-preflight", &[("creation", 2)]);
        let error = refused();
        assert!(
            error.ends_with(&format!("would also reject the branch of its pull request: branch release/v0.0.0-preflight: ruleset \"R2\" requires creation{none}")),
            "{error}"
        );
        // A failed lookup of it does not hide the refusal.
        read(
            "/repos/owner/repository/rules/branches/release/v0.0.0-preflight",
            500,
            json!({}),
        );
        let error = refused();
        assert!(error.contains(setting), "{error}");
        assert!(error.contains("\"R1\" requires pull_request"), "{error}");
        rules("release/v0.0.0-preflight", &[]);
        // A rule that the token bypasses needs no advice.
        ruleset(1, "always");
        assert_eq!(check()?, ["Verified no GitHub rule blocks pushing main"]);
        rules("main", &[("pull_request", 1), ("required_signatures", 2)]);
        assert!(refused().contains("does not satisfy required_signatures either"));
        Ok(())
    }

    #[test]
    fn setup_advice_reads_rules_and_classic_protection_without_a_bypass() -> Result {
        let server = Server::new();
        let read = |path: &str, status: u16, body: Value| {
            let path = format!("/repos/owner/repository{path}");
            server.edit(|state| state.reads.insert(path, (status, body)));
        };
        let advice = || -> Result<Option<String>> {
            Ok(server
                .host()
                .branch_updates_advice(BranchUpdates::Push, &[])?
                .pop())
        };
        read("", 200, json!({"default_branch": "main"}));
        read("/branches/main", 200, json!({"protected": false}));
        read("/rules/branches/main", 200, json!([]));
        assert_eq!(advice()?, None);

        // Whether this person bypasses the ruleset does not matter, so it is not even read.
        read(
            "/rules/branches/main",
            200,
            json!([{"type": "pull_request", "ruleset_id": 1}]),
        );
        assert_eq!(
            advice()?.unwrap(),
            format!(
                "main requires pull_request. Unless the release token bypasses that, {PULL_REQUEST_SETUP}. The first dry run confirms it. {TAG_ONLY_ADVICE}."
            )
        );
        read(
            "/rules/branches/release/v0.0.0-preflight",
            200,
            json!([{"type": "creation", "ruleset_id": 1}]),
        );
        let found = advice()?.unwrap();
        assert!(
            found.contains("The rules of release/ branches must allow the branch of the pull request too, and they require creation."),
            "{found}"
        );
        read(
            "/rules/branches/main",
            200,
            json!([{"type": "update", "ruleset_id": 1}]),
        );
        let found = advice()?.unwrap();
        assert!(
            found.contains("neither a push nor a pull request of a release satisfies update."),
            "{found}"
        );
        assert!(!found.contains("pull-request"), "{found}");
        assert!(found.ends_with(&format!("{TAG_ONLY_ADVICE}.")), "{found}");

        // Classic protection, as an administrator and as someone else.
        read("/rules/branches/main", 200, json!([]));
        read("/rules/branches/release/v0.0.0-preflight", 200, json!([]));
        read("/branches/main", 200, json!({"protected": true}));
        let protection = "/branches/main/protection";
        read(
            protection,
            200,
            json!({
                "required_pull_request_reviews": {"required_approving_review_count": 1},
                "required_signatures": {"enabled": false},
                "lock_branch": {"enabled": false},
            }),
        );
        assert_eq!(
            advice()?.unwrap(),
            format!(
                "main requires pull_request. Unless the release token bypasses that, {PULL_REQUEST_SETUP}. A dry run cannot confirm it, because the release token cannot read classic branch protection. {TAG_ONLY_ADVICE}."
            )
        );
        read(
            protection,
            200,
            json!({"restrictions": {"users": []}, "lock_branch": {"enabled": true}}),
        );
        let found = advice()?.unwrap();
        assert!(
            found.contains("satisfies push restrictions, a locked branch."),
            "{found}"
        );
        read(
            protection,
            200,
            json!({"enforce_admins": {"enabled": true}}),
        );
        assert_eq!(advice()?, None);
        read(protection, 404, json!({"message": "Branch not protected"}));
        assert_eq!(advice()?, None);
        for (status, message) in [(404, "Not Found"), (403, "Forbidden")] {
            read(protection, status, json!({"message": message}));
            let found = advice()?.unwrap();
            assert!(
                found.starts_with("main has branch protection, which needs admin access to read. If it requires pull requests"),
                "{found}"
            );
        }

        // A rule that is known does not hide that the protection is not.
        read(
            "/rules/branches/main",
            200,
            json!([{"type": "pull_request", "ruleset_id": 1}]),
        );
        let found = advice()?.unwrap();
        assert!(found.starts_with("main requires pull_request."), "{found}");
        assert!(
            found.contains(
                "The first dry run confirms it for rulesets, but not for classic branch protection."
            ),
            "{found}"
        );

        // The listed release branches replace the default one.
        read("/branches/1.x", 200, json!({"protected": false}));
        let listed = ["1.x".to_owned()];
        assert!(
            server
                .host()
                .branch_updates_advice(BranchUpdates::Push, &listed)?
                .is_empty()
        );
        let both = ["1.x".to_owned(), "main".to_owned(), "main".to_owned()];
        assert_eq!(
            server
                .host()
                .branch_updates_advice(BranchUpdates::Push, &both)?
                .len(),
            2
        );
        read("/rules/branches/1.x", 403, json!({"message": "Forbidden"}));
        assert!(
            server
                .host()
                .branch_updates_advice(BranchUpdates::Push, &listed)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn setup_advice_depends_on_the_current_setting() -> Result {
        let server = Server::new();
        let read = |path: &str, body: Value| {
            let path = format!("/repos/owner/repository{path}");
            server.edit(|state| state.reads.insert(path, (200, body)));
        };
        let main = ["main".to_owned()];
        // Nothing can be read, and `none` does not ask.
        assert!(
            server
                .host()
                .branch_updates_advice(BranchUpdates::None, &main)?
                .is_empty()
        );
        let advice = || -> Result<Vec<String>> {
            server
                .host()
                .branch_updates_advice(BranchUpdates::PullRequest, &main)
        };
        assert!(advice().is_err());
        read("/branches/main", json!({"protected": false}));
        read("/rules/branches/release/v0.0.0-preflight", json!([]));
        read(
            "/rules/branches/main",
            json!([
                {"type": "pull_request", "ruleset_id": 1},
                {"type": "required_status_checks", "ruleset_id": 1},
            ]),
        );
        assert!(advice()?.is_empty());
        read(
            "/rules/branches/main",
            json!([{"type": "pull_request", "ruleset_id": 1}, {"type": "update", "ruleset_id": 1}]),
        );
        assert_eq!(
            advice()?,
            [format!(
                "main requires update, which a release pull request does not satisfy. {TAG_ONLY_ADVICE}."
            )]
        );
        read("/rules/branches/main", json!([]));
        read(
            "/rules/branches/release/v0.0.0-preflight",
            json!([{"type": "creation", "ruleset_id": 1}]),
        );
        assert_eq!(
            advice()?,
            [format!(
                "The rules of release/ branches require creation. Unless the release token bypasses that, they refuse the branch of the release pull request. {TAG_ONLY_ADVICE}."
            )]
        );
        Ok(())
    }

    #[test]
    fn pull_request_checks_read_the_rules_and_permissions_that_apply() -> Result {
        let server = Server::new();
        let read = |path: &str, status: u16, body: Value| {
            server.edit(|state| state.reads.insert(path.into(), (status, body)));
        };
        let permissions = "/repos/owner/repository/actions/permissions/workflow";
        for allowed in [true, false] {
            read(
                permissions,
                200,
                json!({"can_approve_pull_request_reviews": allowed}),
            );
            assert_eq!(server.host().actions_create_pull_requests()?, Some(allowed));
        }
        read(permissions, 403, json!({"message": "Forbidden"}));
        assert_eq!(server.host().actions_create_pull_requests()?, None);

        let rules = "/repos/owner/repository/rules/branches/release/v1.2.0";
        read(
            "/repos/owner/repository/rulesets/1",
            200,
            json!({"name": "Branches", "current_user_can_bypass": "never"}),
        );
        // A new branch needs no pull request, and its checks only if their rule says so.
        read(
            rules,
            200,
            json!([
                {"type": "pull_request", "ruleset_id": 1},
                {"type": "required_status_checks", "ruleset_id": 1,
                    "parameters": {"do_not_enforce_on_create": true}},
            ]),
        );
        assert_eq!(
            server.host().check_pull_request_rules("release/v1.2.0")?,
            "Verified no GitHub rule blocks pushing release/v1.2.0"
        );
        read(
            rules,
            200,
            json!([
                {"type": "creation", "ruleset_id": 1},
                {"type": "required_signatures", "ruleset_id": 1},
                {"type": "required_status_checks", "ruleset_id": 1,
                    "parameters": {"do_not_enforce_on_create": false}},
            ]),
        );
        assert_eq!(
            server
                .host()
                .check_pull_request_rules("release/v1.2.0")
                .unwrap_err()
                .to_string(),
            "GitHub rules would reject the branch of the release pull request: branch release/v1.2.0: ruleset \"Branches\" requires creation, required_signatures, required_status_checks. A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch"
        );
        Ok(())
    }

    #[test]
    fn floating_tag_rules_also_block_moves() -> Result {
        let server = Server::new();
        let read = |path: &str, body: Value| {
            server.edit(|state| state.reads.insert(path.into(), (200, body)));
        };
        let ruleset = |kind: &str| {
            json!({"name": "Tags", "enforcement": "active", "current_user_can_bypass": "never",
                "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
                "rules": [{"type": kind}]})
        };
        read("/repos/owner/repository/rulesets", json!([{"id": 1}]));
        let names = ["v1".to_owned(), "v1.2".to_owned()];
        for kind in ["update", "non_fast_forward"] {
            read("/repos/owner/repository/rulesets/1", ruleset(kind));
            assert_eq!(
                server
                    .host()
                    .check_floating_tag_rules(&names)
                    .unwrap_err()
                    .to_string(),
                format!(
                    "GitHub rules would reject moving floating tags: tag v1: ruleset \"Tags\" requires {kind}; tag v1.2: ruleset \"Tags\" requires {kind}"
                )
            );
            // Release tags are only created, so these rules do not block them.
            server.host().check_tag_rules("v1.2.3")?;
        }
        read("/repos/owner/repository/rulesets/1", ruleset("deletion"));
        assert_eq!(
            server.host().check_floating_tag_rules(&names)?,
            "Verified no GitHub rule blocks moving floating tags v1 and v1.2"
        );
        Ok(())
    }

    #[test]
    fn release_rules_fail_on_unbypassable_blockers_and_warn_on_classic_protection() -> Result {
        let server = Server::new();
        let branch_rules = "/repos/owner/repository/rules/branches/release/1.x";
        let read = |path: &str, status: u16, body: Value| {
            server.edit(|state| state.reads.insert(path.into(), (status, body)));
        };
        read(
            branch_rules,
            200,
            json!([
                {"type": "pull_request", "ruleset_id": 1},
                {"type": "required_status_checks", "ruleset_id": 1},
                {"type": "deletion", "ruleset_id": 1},
                {"type": "pull_request", "ruleset_id": 2},
            ]),
        );
        read(
            "/repos/owner/repository/rulesets/1",
            200,
            json!({"name": "Protect", "current_user_can_bypass": "never"}),
        );
        read(
            "/repos/owner/repository/rulesets/2",
            200,
            json!({"name": "Admins", "current_user_can_bypass": "always"}),
        );
        read(
            "/repos/owner/repository/rulesets",
            200,
            json!([{"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}]),
        );
        read(
            "/repos/owner/repository/rulesets/3",
            200,
            json!({"name": "Tags", "enforcement": "active", "current_user_can_bypass": "pull_requests_only",
                "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": ["refs/tags/v0.*"]}},
                "rules": [{"type": "creation"}, {"type": "deletion"}]}),
        );
        read(
            "/repos/owner/repository/rulesets/4",
            200,
            json!({"enforcement": "evaluate", "conditions": {"ref_name": {"include": ["~ALL"]}},
                "rules": [{"type": "creation"}]}),
        );
        read(
            "/repos/owner/repository/rulesets/5",
            200,
            json!({"enforcement": "active", "conditions": {"ref_name": {"include": ["refs/tags/other", "refs/*"]}},
                "rules": [{"type": "creation"}]}),
        );
        read(
            "/repos/owner/repository/rulesets/6",
            200,
            json!({"enforcement": "active", "current_user_can_bypass": "exempt",
                "conditions": {"ref_name": {"include": ["~ALL"]}}, "rules": [{"type": "required_signatures"}]}),
        );
        read(
            "/repos/owner/repository/branches/release/1.x",
            200,
            json!({"protected": true}),
        );
        let error = server
            .host()
            .check_release_rules("release/1.x", Some("v1.2.3"))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "GitHub rules would reject the release push: branch release/1.x: ruleset \"Protect\" requires pull_request, required_status_checks; tag v1.2.3: ruleset \"Tags\" requires creation. A pull request satisfies the rules of release/1.x: set branch-updates = \"pull-request\" in rcr.toml, grant pull-requests: write to the release job, and allow GitHub Actions to create pull requests in the Actions settings of the repository. A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch"
        );
        let queries = server.edit(|state| state.read_queries.clone());
        assert!(
            queries.contains(
                &"/repos/owner/repository/rulesets?per_page=100&targets=tag&includes_parents=true"
                    .to_owned()
            )
        );
        assert!(queries.contains(&format!("{branch_rules}?per_page=100")));

        read(
            "/repos/owner/repository/rulesets/1",
            200,
            json!({"name": "Protect", "current_user_can_bypass": "always"}),
        );
        assert_eq!(
            server
                .host()
                .check_release_rules("release/1.x", Some("v0.9.0"))?,
            [
                "Verified no GitHub rule blocks pushing release/1.x and tag v0.9.0",
                "Warning: release/1.x has branch protection, which needs admin access to read; confirm the release token may push to it, since a dry run cannot and a refused push fails after publication. If it requires pull requests or status checks, set branch-updates = \"pull-request\" in rcr.toml, grant pull-requests: write to the release job, and allow GitHub Actions to create pull requests in the Actions settings of the repository. A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch",
            ]
        );
        read(branch_rules, 404, json!({"message": "Not Found"}));
        read(
            "/repos/owner/repository/branches/release/1.x",
            200,
            json!({"protected": false}),
        );
        assert_eq!(
            server.host().check_release_rules("release/1.x", None)?,
            ["Verified no GitHub rule blocks pushing release/1.x"]
        );
        read(branch_rules, 403, json!({"message": "Forbidden"}));
        assert_eq!(
            server
                .host()
                .check_release_rules("release/1.x", None)
                .unwrap_err()
                .to_string(),
            "GitHub rules lookup failed with HTTP 403"
        );
        read(branch_rules, 200, json!([{"type": "pull_request"}]));
        assert_eq!(
            server
                .host()
                .check_release_rules("release/1.x", None)
                .unwrap_err()
                .to_string(),
            "GitHub branch rule has no ruleset ID"
        );
        read(branch_rules, 200, json!({"rules": []}));
        assert_eq!(
            server
                .host()
                .check_release_rules("release/1.x", None)
                .unwrap_err()
                .to_string(),
            "GitHub rules lookup response is malformed"
        );
        Ok(())
    }

    struct Mutation {
        method: String,
        path: String,
        body: Vec<u8>,
    }

    #[derive(Default)]
    struct Simulation {
        release: Option<Value>,
        assets: Vec<Value>,
        payloads: BTreeMap<u64, Vec<u8>>,
        mutations: Vec<Mutation>,
        requests: usize,
        lookup_failure: Option<(u16, Vec<u8>)>,
        generated_notes: Option<Value>,
        redirect_downloads: bool,
        unsafe_redirect: Option<String>,
        download_auth_leaked: bool,
        api_authenticated: bool,
        downloads: usize,
        upload_without_digest: bool,
        lose_upload_response: bool,
        corrupt_uploaded_metadata: bool,
        next_id: u64,
        reads: BTreeMap<String, (u16, Value)>,
        read_queries: Vec<String>,
        /// The reply to a request for a pull request.
        created_pull_request: Option<(u16, Value)>,
        /// The ID and tag of the release that GitHub lists as the latest, or none. By default it is the
        /// simulated release, when that is neither a draft nor a prerelease.
        latest: Option<Option<(u64, String)>>,
    }

    struct Server {
        endpoint: String,
        state: Arc<Mutex<Simulation>>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl Server {
        fn new() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(Mutex::new(Simulation {
                api_authenticated: true,
                next_id: 1000,
                ..Simulation::default()
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let worker_state = Arc::clone(&state);
            let worker_stop = Arc::clone(&stop);
            let worker_endpoint = endpoint.clone();
            let worker = thread::spawn(move || {
                while !worker_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            stream
                                .set_write_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            if let Ok(Some(request)) = read_request(&mut stream) {
                                let response = respond(
                                    &request,
                                    &mut worker_state.lock().unwrap(),
                                    &worker_endpoint,
                                );
                                let _ = write_response(&mut stream, response);
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                endpoint,
                state,
                stop,
                worker: Some(worker),
            }
        }

        fn host(&self) -> GitHubReleaseHost {
            GitHubReleaseHost::for_test_server(REPOSITORY, &self.endpoint).unwrap()
        }

        fn edit<T>(&self, edit: impl FnOnce(&mut Simulation) -> T) -> T {
            edit(&mut self.state.lock().unwrap())
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let address = self.endpoint.trim_start_matches("http://").parse().unwrap();
            let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    struct Request {
        method: String,
        target: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    fn read_request(stream: &mut TcpStream) -> io::Result<Option<Request>> {
        let mut bytes = Vec::new();
        let end = loop {
            let mut chunk = [0; 4096];
            let count = stream.read(&mut chunk)?;
            if count == 0 {
                return Ok(None);
            }
            bytes.extend_from_slice(&chunk[..count]);
            if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                break end + 4;
            }
            if bytes.len() > 64 * 1024 {
                return Err(io::Error::other("simulator request headers are too large"));
            }
        };
        let head = std::str::from_utf8(&bytes[..end])
            .map_err(|_| io::Error::other("invalid simulator request headers"))?;
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap().split_whitespace();
        let method = first.next().unwrap_or_default().into();
        let target = first.next().unwrap_or_default().into();
        let headers: BTreeMap<_, _> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let length: usize = headers
            .get("content-length")
            .map(|value| value.parse())
            .transpose()
            .map_err(|_| io::Error::other("invalid simulator request length"))?
            .unwrap_or_default();
        if length > 8 * 1024 * 1024 {
            return Err(io::Error::other("simulator request body is too large"));
        }
        while bytes.len() - end < length {
            let mut chunk = [0; 4096];
            let count = stream.read(&mut chunk)?;
            if count == 0 {
                return Err(io::Error::other("incomplete simulator request"));
            }
            bytes.extend_from_slice(&chunk[..count]);
        }
        Ok(Some(Request {
            method,
            target,
            headers,
            body: bytes[end..end + length].to_vec(),
        }))
    }

    struct Reply {
        status: u16,
        body: Vec<u8>,
        location: Option<String>,
    }

    fn reply(status: u16, body: Value) -> Reply {
        Reply {
            status,
            body: serde_json::to_vec(&body).unwrap(),
            location: None,
        }
    }

    fn write_response(stream: &mut TcpStream, response: Reply) -> io::Result<()> {
        write!(
            stream,
            "HTTP/1.1 {} Simulator\r\nContent-Length: {}\r\nConnection: close\r\n",
            response.status,
            response.body.len()
        )?;
        if let Some(location) = response.location {
            write!(stream, "Location: {location}\r\n")?;
        }
        stream.write_all(b"\r\n")?;
        stream.write_all(&response.body)
    }

    fn respond(request: &Request, state: &mut Simulation, endpoint: &str) -> Reply {
        state.requests += 1;
        let url = Url::parse(&format!("{endpoint}{}", request.target)).unwrap();
        let path = url.path();
        if let Some(id) = path.strip_prefix("/download/") {
            state.download_auth_leaked |= request.headers.contains_key("authorization");
            state.downloads += 1;
            return Reply {
                status: 200,
                body: state.payloads[&id.parse::<u64>().unwrap()].clone(),
                location: None,
            };
        }
        if request.headers.get("authorization").map(String::as_str)
            != Some(&format!("Bearer {TEST_TOKEN}"))
        {
            state.api_authenticated = false;
            return reply(401, json!({"message": "Unauthorized"}));
        }
        // Later versions leave out the merge commit of a pull request.
        if request
            .headers
            .get("x-github-api-version")
            .map(String::as_str)
            != Some("2022-11-28")
        {
            return reply(400, json!({"message": "Unexpected API version"}));
        }
        if request.method == "GET"
            && let Some((status, body)) = state.reads.get(path)
        {
            state.read_queries.push(request.target.clone());
            return reply(*status, body.clone());
        }
        let suffix = path
            .strip_prefix("/repos/owner/repository/releases")
            .unwrap_or("");
        if request.method == "GET" && suffix == "/latest" {
            let latest = state.latest.clone().unwrap_or_else(|| {
                state
                    .release
                    .as_ref()
                    .filter(|release| release["draft"] != true && release["prerelease"] != true)
                    .map(|release| (7, release["tag_name"].as_str().unwrap().to_owned()))
            });
            return match latest {
                Some((id, tag)) => reply(
                    200,
                    json!({"id": id, "tag_name": tag, "target_commitish": "", "name": tag,
                        "body": "", "draft": false, "prerelease": false}),
                ),
                None => reply(404, json!({"message": "Not Found"})),
            };
        }
        if request.method == "GET" && suffix.starts_with("/tags/") {
            if let Some((status, body)) = &state.lookup_failure {
                return Reply {
                    status: *status,
                    body: body.clone(),
                    location: None,
                };
            }
            return match &state.release {
                Some(release) => reply(200, release.clone()),
                None => reply(404, json!({"message": "Not Found"})),
            };
        }
        if request.method == "GET" && suffix == "/7/assets" {
            let page: usize = url
                .query_pairs()
                .find(|(key, _)| key == "page")
                .map(|(_, value)| value.parse().unwrap())
                .unwrap_or(1);
            return reply(
                200,
                Value::Array(
                    state
                        .assets
                        .iter()
                        .skip((page - 1) * 100)
                        .take(100)
                        .cloned()
                        .collect(),
                ),
            );
        }
        if request.method == "GET" && suffix.starts_with("/assets/") {
            let id: u64 = suffix.trim_start_matches("/assets/").parse().unwrap();
            if request.headers.get("accept").map(String::as_str) != Some("application/octet-stream")
            {
                return reply(406, json!({"message": "An octet stream was not requested"}));
            }
            if let Some(location) = &state.unsafe_redirect {
                return Reply {
                    status: 302,
                    body: Vec::new(),
                    location: Some(location.clone()),
                };
            }
            if state.redirect_downloads {
                return Reply {
                    status: 302,
                    body: Vec::new(),
                    location: Some(format!("{endpoint}/download/{id}?signature=dummy")),
                };
            }
            state.downloads += 1;
            return Reply {
                status: 200,
                body: state.payloads[&id].clone(),
                location: None,
            };
        }
        if !matches!(request.method.as_str(), "POST" | "PATCH" | "DELETE") {
            return reply(404, json!({"message": "Unknown simulator operation"}));
        }
        state.mutations.push(Mutation {
            method: request.method.clone(),
            path: request.target.clone(),
            body: request.body.clone(),
        });
        if path == "/repos/owner/repository/pulls"
            && let Some((status, body)) = &state.created_pull_request
        {
            return reply(*status, body.clone());
        }
        if request.method == "POST" && suffix == "/generate-notes" {
            if let Some((status, body)) = &state.lookup_failure {
                return Reply {
                    status: *status,
                    body: body.clone(),
                    location: None,
                };
            }
            return reply(
                200,
                state
                    .generated_notes
                    .clone()
                    .unwrap_or_else(|| json!({"body": NOTES})),
            );
        }
        if request.method == "POST" && suffix.is_empty() {
            let mut release: Value = serde_json::from_slice(&request.body).unwrap();
            release["id"] = json!(7);
            release["upload_url"] = json!("https://untrusted.invalid/never-upload-here{?name}");
            state.release = Some(release.clone());
            return reply(201, release);
        }
        if request.method == "PATCH" && suffix == "/7" {
            let changes: Value = serde_json::from_slice(&request.body).unwrap();
            let release = state.release.as_mut().unwrap();
            for (key, value) in changes.as_object().unwrap() {
                release[key] = value.clone();
            }
            return reply(200, release.clone());
        }
        if request.method == "DELETE"
            && suffix.len() > 1
            && suffix[1..].bytes().all(|byte| byte.is_ascii_digit())
        {
            return Reply {
                status: 204,
                body: Vec::new(),
                location: None,
            };
        }
        if request.method == "DELETE" && suffix.starts_with("/assets/") {
            let id: u64 = suffix.trim_start_matches("/assets/").parse().unwrap();
            state
                .assets
                .retain(|asset| asset["id"].as_u64() != Some(id));
            state.payloads.remove(&id);
            return Reply {
                status: 204,
                body: Vec::new(),
                location: None,
            };
        }
        if request.method == "POST" && suffix == "/7/assets" {
            let name = url
                .query_pairs()
                .find(|(key, _)| key == "name")
                .unwrap()
                .1
                .into_owned();
            state.next_id += 1;
            let id = state.next_id;
            let asset = asset_json(id, &name, &request.body, !state.upload_without_digest);
            let mut stored = asset.clone();
            if state.corrupt_uploaded_metadata {
                stored["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
            }
            state.assets.push(stored);
            state.payloads.insert(id, request.body.clone());
            if state.lose_upload_response {
                state.lose_upload_response = false;
                return reply(500, json!({"message": "private-response-body"}));
            }
            return reply(201, asset);
        }
        reply(404, json!({"message": "Unknown simulator mutation"}))
    }

    fn asset_json(id: u64, name: &str, bytes: &[u8], digest: bool) -> Value {
        json!({
            "id": id,
            "name": name,
            "size": bytes.len(),
            "state": "uploaded",
            "digest": if digest {
                Some(format!("sha256:{}", checksum(bytes)))
            } else {
                None
            },
        })
    }

    fn release_json(release: &Release, commit: &str, notes: &str) -> Value {
        json!({
            "id": 7,
            "tag_name": release.tag(),
            "target_commitish": commit,
            "name": release.tag(),
            "body": notes,
            "draft": false,
            "prerelease": false,
        })
    }

    fn fixture() -> (GitProject, Artifact, Release, String) {
        let project = GitProject::cargo_library().unwrap();
        let source = Git::new(project.root(), "master", "origin")
            .unwrap()
            .inspect()
            .unwrap()
            .head;
        let artifact = CargoPackage::new(project.root())
            .unwrap()
            .build(
                &project.temporary_directory().join("hosting-artifacts"),
                1_762_000_000,
            )
            .unwrap();
        let release = Release::new(
            artifact.name(),
            artifact.version().clone(),
            artifact.version().clone(),
            source,
            "2026/11/12",
        )
        .unwrap();
        (project, artifact, release, "b".repeat(40))
    }

    fn binary_fixture() -> (tempfile::TempDir, Artifact, Release, String) {
        let directory = tempfile::tempdir().unwrap();
        let commit = "b".repeat(40);
        let release = Release::new(
            "product",
            semver::Version::new(0, 1, 0),
            semver::Version::new(0, 1, 0),
            "a".repeat(40),
            "2026/12/15",
        )
        .unwrap();
        let assets = [
            ("installer.tar.gz", b"retained binary archive".as_slice()),
            ("SHA256SUMS", b"project supplied checksums".as_slice()),
        ];
        let records: Vec<_> = assets
            .iter()
            .map(|(name, bytes)| {
                std::fs::write(directory.path().join(name), bytes).unwrap();
                json!({"filename":name,"size":bytes.len(),"checksum":checksum(bytes)})
            })
            .collect();
        let path = directory.path().join("product-0.1.0.assets.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "name":"product","version":"0.1.0","commit":commit,"assets":records,
            }))
            .unwrap(),
        )
        .unwrap();
        let artifact = Artifact::open_assets(&path).unwrap();
        (directory, artifact, release, commit)
    }

    #[test]
    fn binary_assets_reconcile_partial_uploads_without_replacing_published_bytes() {
        let (_directory, artifact, release, commit) = binary_fixture();
        let server = Server::new();
        server.edit(|state| state.lose_upload_response = true);
        let host = server.host();
        assert!(host.publish(&release, &commit, NOTES, &artifact).is_err());
        server.edit(|state| {
            assert_eq!(state.assets.len(), 1);
            assert_eq!(state.mutations.len(), 2);
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        host.verify_archive("product", release.version(), &artifact)
            .unwrap();
        server.edit(|state| {
            assert_eq!(state.assets.len(), 3);
            assert_eq!(state.mutations.len(), 4);
            for (name, bytes) in artifact.asset_bytes().unwrap() {
                let asset = state
                    .assets
                    .iter()
                    .find(|asset| asset["name"] == name)
                    .unwrap();
                assert_eq!(state.payloads[&asset["id"].as_u64().unwrap()], bytes);
            }
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 4);
            state.assets[0]["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
        });
        assert!(host.publish(&release, &commit, NOTES, &artifact).is_err());
        assert!(host.verify(&release, &commit, NOTES, &artifact).is_err());
        server.edit(|state| assert_eq!(state.mutations.len(), 4));
    }

    #[test]
    fn binary_asset_tampering_and_source_or_host_identity_conflicts_fail_closed() {
        let (directory, artifact, release, commit) = binary_fixture();
        let server = Server::new();
        let host = server.host();
        assert!(
            host.publish(&release, &"c".repeat(40), NOTES, &artifact)
                .is_err()
        );
        server.edit(|state| assert_eq!(state.requests, 0));
        server.edit(|state| state.release = Some(release_json(&release, &"c".repeat(40), NOTES)));
        assert!(host.publish(&release, &commit, NOTES, &artifact).is_err());
        server.edit(|state| assert!(state.mutations.is_empty()));
        std::fs::write(directory.path().join("installer.tar.gz"), b"changed").unwrap();
        assert!(artifact.verify().is_err());
        let requests = server.edit(|state| state.requests);
        assert!(host.publish(&release, &commit, NOTES, &artifact).is_err());
        server.edit(|state| assert_eq!(state.requests, requests));
    }

    #[test]
    fn source_release_creates_only_metadata_retries_and_rejects_conflicts() {
        let release = Release::new(
            "source-fixture",
            Version::new(0, 1, 0),
            Version::new(0, 1, 0),
            "a".repeat(40),
            "2026/01/01",
        )
        .unwrap();
        let commit = "b".repeat(40);
        let server = Server::new();
        let host = server.host();
        assert!(host.verify_source(&release, &commit, NOTES).is_err());
        assert!(host.publish_source(&release, "invalid", NOTES).is_err());
        host.publish_source(&release, &commit, NOTES).unwrap();
        host.publish_source(&release, &commit, NOTES).unwrap();
        host.verify_source(&release, &commit, NOTES).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 1);
            assert_eq!(state.mutations[0].method, "POST");
            assert!(state.assets.is_empty());
            assert!(state.payloads.is_empty());
            assert!(state.api_authenticated);
        });
        for (field, value) in [
            ("target_commitish", json!("c".repeat(40))),
            ("name", json!("another release")),
            ("draft", json!(true)),
        ] {
            server.edit(|state| state.release.as_mut().unwrap()[field] = value);
            assert!(host.publish_source(&release, &commit, NOTES).is_err());
            assert!(host.verify_source(&release, &commit, NOTES).is_err());
            server.edit(|state| {
                assert_eq!(state.mutations.len(), 1);
                state.release = Some(release_json(&release, &commit, NOTES));
            });
        }
    }

    #[test]
    fn creates_release_and_uploads_exact_retained_bytes_then_reuses_everything() {
        let (_project, artifact, release, commit) = fixture();
        let bytes = std::fs::read(artifact.path()).unwrap();
        let server = Server::new();
        let host = server.host();
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| {
            assert!(state.api_authenticated);
            assert_eq!(state.mutations.len(), 2);
            let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(
                creation,
                json!({
                    "tag_name": release.tag(),
                    "target_commitish": commit,
                    "name": release.tag(),
                    "body": NOTES,
                    "draft": false,
                    "prerelease": false,
                })
            );
            assert_eq!(state.mutations[1].body, bytes);
            assert_eq!(state.assets[0]["name"], ASSET_NAME);
            assert_eq!(state.payloads[&1001], bytes);
            assert_eq!(
                state.mutations[1].path,
                format!("/repos/{REPOSITORY}/releases/7/assets?name={ASSET_NAME}")
            );
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| assert_eq!(state.mutations.len(), 2));
    }

    #[test]
    fn an_sbom_is_attached_beside_the_crate_and_never_replaced() {
        const SBOM: &str = "release.spdx.json";
        let (_project, artifact, release, commit) = fixture();
        let path = artifact.path().with_file_name(SBOM);
        let document = r#"{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT"}"#;
        std::fs::write(&path, document).unwrap();
        let first = artifact.clone().with_sbom(SBOM).unwrap();
        let server = Server::new();
        let host = server.host();
        host.publish(&release, &commit, NOTES, &first).unwrap();
        host.publish(&release, &commit, NOTES, &first).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 3);
            assert_eq!(state.assets[1]["name"], SBOM);
            assert_eq!(state.payloads[&1002], document.as_bytes());
        });
        // A rebuilt SBOM stops before the title, the crate or the SBOM change.
        server.edit(|state| state.release.as_mut().unwrap()["name"] = json!("Old title"));
        std::fs::write(&path, format!("{document}\n")).unwrap();
        let rebuilt = artifact.with_sbom(SBOM).unwrap();
        let error = host
            .publish(&release, &commit, NOTES, &rebuilt)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("already has another release.spdx.json"),
            "{error}"
        );
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 3);
            assert_eq!(state.payloads[&1002], document.as_bytes());
            state.release.as_mut().unwrap()["name"] = json!(release.tag());
            state.assets.remove(1);
        });
        // A lost upload is completed on a rerun.
        host.publish(&release, &commit, NOTES, &rebuilt).unwrap();
        server.edit(|state| assert_eq!(state.mutations.len(), 4));
    }

    #[test]
    fn prereleases_are_github_prereleases_and_never_the_latest() {
        let release = Release::new(
            "source-fixture",
            Version::parse("0.2.0-rc.1").unwrap(),
            Version::parse("0.2.0-rc.1").unwrap(),
            "a".repeat(40),
            "2026/01/01",
        )
        .unwrap();
        let commit = "b".repeat(40);
        let server = Server::new();
        // Even a host allowed to mark the latest release never marks a prerelease.
        let host = server.host().latest(true);
        host.publish_source(&release, &commit, NOTES).unwrap();
        host.publish_source(&release, &commit, NOTES).unwrap();
        host.verify_source(&release, &commit, NOTES).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 1);
            let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(creation["prerelease"], true);
            assert_eq!(creation["make_latest"], "false");
            assert_eq!(creation["tag_name"], "v0.2.0-rc.1");
            state.release.as_mut().unwrap()["prerelease"] = json!(false);
        });
        // A prerelease that GitHub lists as a regular release conflicts with it.
        assert!(host.verify_source(&release, &commit, NOTES).is_err());
    }

    #[test]
    fn releases_not_marked_latest_say_so_when_created_and_when_updated() {
        let (_project, artifact, release, commit) = fixture();
        let server = Server::new();
        // Another release is the latest, so there is no flag to correct.
        server.edit(|state| state.latest = Some(None));
        let host = server.host().latest(false);
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 2);
            let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(creation["make_latest"], "false");
            assert_eq!(creation["tag_name"], release.tag());
            state.release.as_mut().unwrap()["name"] = json!("Old title");
            state.mutations.clear();
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 1);
            assert_eq!(state.mutations[0].method, "PATCH");
            let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(
                changes,
                json!({"name": release.tag(), "make_latest": "false"})
            );
        });
        let source = Server::new();
        source
            .host()
            .latest(false)
            .publish_source(&release, &commit, NOTES)
            .unwrap();
        source.edit(|state| {
            let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(creation["make_latest"], "false");
        });
    }

    #[test]
    fn a_new_release_leaves_the_latest_flag_to_a_higher_version() {
        let (_project, artifact, release, commit) = fixture();
        let (_binary_project, binary, binary_release, binary_commit) = binary_fixture();
        for (latest, flag) in [
            (None, None),
            (Some("v0.0.1"), None),
            (Some("nightly"), None),
            (Some("v99.0.0"), Some("false")),
        ] {
            for kind in ["crate", "source", "binary"] {
                let server = Server::new();
                server.edit(|state| state.latest = Some(latest.map(|tag| (9, tag.to_owned()))));
                let host = server.host();
                match kind {
                    "crate" => host.publish(&release, &commit, NOTES, &artifact),
                    "source" => host.publish_source(&release, &commit, NOTES),
                    _ => host.publish_binary(&binary_release, &binary_commit, NOTES, &binary),
                }
                .unwrap();
                server.edit(|state| {
                    assert_eq!(state.mutations[0].method, "POST");
                    let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
                    assert_eq!(
                        creation.get("make_latest").and_then(Value::as_str),
                        flag,
                        "{kind} after {latest:?}"
                    );
                });
            }
        }
    }

    #[test]
    fn a_failed_latest_lookup_stops_the_creation_and_a_rerun_finishes_it() {
        let (_project, artifact, release, commit) = fixture();
        let server = Server::new();
        server.edit(|state| {
            state
                .reads
                .insert(LATEST.to_owned(), (502, json!({"message": "Bad Gateway"})));
        });
        let host = server.host();
        let error = host
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap_err()
            .to_string();
        assert!(error.contains("GitHub latest release lookup"), "{error}");
        assert!(error.contains("502"), "{error}");
        server.edit(|state| {
            assert!(state.mutations.is_empty());
            assert!(state.release.is_none());
            state.reads.clear();
            state.latest = Some(Some((9, "v99.0.0".to_owned())));
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 2);
            let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(creation["tag_name"], release.tag());
            assert_eq!(creation["make_latest"], "false");
            assert_eq!(state.assets[0]["name"], ASSET_NAME);
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| assert_eq!(state.mutations.len(), 2));
    }

    #[test]
    fn releases_that_are_never_the_latest_are_created_without_a_lookup() {
        // A prerelease, a channel build and a release from a maintenance branch.
        for (version, latest) in [
            ("0.2.0-rc.1", true),
            ("0.2.0-next.3", true),
            ("0.1.1", false),
        ] {
            let version: semver::Version = version.parse().unwrap();
            let release = Release::new(
                "release-test",
                version.clone(),
                version,
                "a".repeat(40),
                "2026/01/01",
            )
            .unwrap();
            let server = Server::new();
            server.edit(|state| {
                state
                    .reads
                    .insert(LATEST.to_owned(), (502, json!({"message": "Bad Gateway"})));
            });
            server
                .host()
                .latest(latest)
                .publish_source(&release, &"b".repeat(40), NOTES)
                .unwrap();
            server.edit(|state| {
                assert!(state.read_queries.is_empty(), "{}", release.tag());
                assert_eq!(state.mutations.len(), 1);
                let creation: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
                assert_eq!(creation["make_latest"], "false", "{}", release.tag());
            });
        }
    }

    #[test]
    fn reruns_correct_the_latest_flag_of_an_existing_release() {
        let (_project, artifact, release, commit) = fixture();
        let server = Server::new();
        let host = server.host().latest(true);
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        // A lower version or no release is the latest, so this one takes over.
        for latest in [None, Some((9, "v0.0.1".to_owned()))] {
            server.edit(|state| {
                state.latest = Some(latest);
                state.mutations.clear();
            });
            host.publish(&release, &commit, NOTES, &artifact).unwrap();
            server.edit(|state| {
                assert_eq!(state.mutations.len(), 1);
                assert_eq!(state.mutations[0].method, "PATCH");
                let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
                assert_eq!(changes, json!({"make_latest": "true"}));
            });
        }
        // It is the latest already, or a higher version or another kind of tag is.
        for latest in [
            (7, release.tag().to_owned()),
            (9, "v99.0.0".to_owned()),
            (9, "nightly".to_owned()),
        ] {
            server.edit(|state| {
                state.latest = Some(Some(latest));
                state.mutations.clear();
            });
            host.publish(&release, &commit, NOTES, &artifact).unwrap();
            server.edit(|state| assert!(state.mutations.is_empty()));
        }
        // A release from another branch gives the flag back.
        server.edit(|state| state.latest = Some(Some((7, release.tag().to_owned()))));
        server
            .host()
            .latest(false)
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 1);
            let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(changes, json!({"make_latest": "false"}));
        });
    }

    #[test]
    fn a_release_that_stops_being_a_prerelease_does_not_take_the_latest_flag_by_default() {
        let (_project, _artifact, release, commit) = fixture();
        for host_latest in [true, false] {
            let server = Server::new();
            let host = server.host().latest(host_latest);
            host.publish_source(&release, &commit, NOTES).unwrap();
            server.edit(|state| {
                state.release.as_mut().unwrap()["prerelease"] = json!(true);
                state.latest = Some(Some((9, "v99.0.0".to_owned())));
                state.mutations.clear();
            });
            host.publish_source(&release, &commit, NOTES).unwrap();
            server.edit(|state| {
                assert_eq!(state.mutations.len(), 1);
                let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
                assert_eq!(
                    changes,
                    json!({"prerelease": false, "make_latest": "false"})
                );
            });
        }
    }

    #[test]
    fn github_only_reruns_correct_the_flags_and_keep_other_metadata() {
        let (_project, _artifact, release, commit) = fixture();
        let server = Server::new();
        let host = server.host().latest(true);
        host.publish_source(&release, &commit, NOTES).unwrap();
        server.edit(|state| {
            state.release.as_mut().unwrap()["prerelease"] = json!(true);
            state.mutations.clear();
        });
        host.publish_source(&release, &commit, NOTES).unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 1);
            assert_eq!(state.mutations[0].method, "PATCH");
            let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(changes, json!({"prerelease": false, "make_latest": "true"}));
            state.release.as_mut().unwrap()["prerelease"] = json!(true);
            state.release.as_mut().unwrap()["name"] = json!("another release");
            state.mutations.clear();
        });
        assert!(host.publish_source(&release, &commit, NOTES).is_err());
        server.edit(|state| assert!(state.mutations.is_empty()));
    }

    #[test]
    fn reruns_keep_the_notes_of_an_existing_release() {
        let (_project, artifact, release, commit) = fixture();
        let (_directory, binary, binary_release, binary_commit) = binary_fixture();
        for kind in ["crate", "source", "binary"] {
            let server = Server::new();
            let host = server.host();
            let publish = || match kind {
                "crate" => host.publish(&release, &commit, NOTES, &artifact),
                "source" => host
                    .publish_source(&release, &commit, NOTES)
                    .and_then(|()| host.verify_source(&release, &commit, NOTES)),
                _ => host
                    .publish(&binary_release, &binary_commit, NOTES, &binary)
                    .and_then(|()| host.verify(&binary_release, &binary_commit, NOTES, &binary)),
            };
            publish().unwrap();
            for notes in [json!("Edited notes."), json!(""), Value::Null] {
                server.edit(|state| {
                    state.release.as_mut().unwrap()["body"] = notes.clone();
                    state.mutations.clear();
                });
                publish().unwrap_or_else(|error| panic!("{kind} with {notes}: {error}"));
                server.edit(|state| {
                    assert!(state.mutations.is_empty(), "{kind} with {notes}");
                    state.release.as_mut().unwrap()["prerelease"] = json!(true);
                });
                // Correcting a flag does not send the notes either.
                publish().unwrap();
                server.edit(|state| {
                    assert_eq!(state.mutations.len(), 1, "{kind} with {notes}");
                    let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
                    assert_eq!(changes["prerelease"], false);
                    assert!(changes.get("body").is_none(), "{kind} with {notes}");
                    assert_eq!(state.release.as_ref().unwrap()["body"], notes);
                });
            }
        }
    }

    #[test]
    fn patches_only_changed_metadata_and_replaces_only_the_differing_archive() {
        let (_project, artifact, release, commit) = fixture();
        let bytes = std::fs::read(artifact.path()).unwrap();
        let server = Server::new();
        server.edit(|state| {
            let mut hosted = release_json(&release, &"a".repeat(40), "Old notes");
            hosted["draft"] = json!(true);
            state.release = Some(hosted);
            state.assets = vec![
                asset_json(8, ASSET_NAME, b"old archive", true),
                asset_json(9, "unrelated.txt", b"preserve me", true),
            ];
            state.payloads.insert(8, b"old archive".to_vec());
            state.payloads.insert(9, b"preserve me".to_vec());
        });
        server
            .host()
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap();
        server.edit(|state| {
            assert_eq!(
                state
                    .mutations
                    .iter()
                    .map(|mutation| mutation.method.as_str())
                    .collect::<Vec<_>>(),
                ["PATCH", "DELETE", "POST"]
            );
            let changes: Value = serde_json::from_slice(&state.mutations[0].body).unwrap();
            assert_eq!(
                changes,
                json!({
                    "target_commitish": commit,
                    "draft": false,
                    "make_latest": "true",
                })
            );
            assert_eq!(
                state.mutations[1].path,
                "/repos/owner/repository/releases/assets/8"
            );
            assert_eq!(state.release.as_ref().unwrap()["body"], "Old notes");
            assert_eq!(state.assets.len(), 2);
            assert_eq!(state.payloads[&9], b"preserve me");
            assert_eq!(state.payloads[&1001], bytes);
            assert!(!state.payloads.contains_key(&8));
        });
    }

    #[test]
    fn missing_digests_download_bytes_without_forwarding_authentication_to_signed_locations() {
        let (_project, artifact, release, commit) = fixture();
        let bytes = std::fs::read(artifact.path()).unwrap();
        let server = Server::new();
        server.edit(|state| {
            state.release = Some(release_json(&release, &commit, NOTES));
            state.assets.push(asset_json(8, ASSET_NAME, &bytes, false));
            state.payloads.insert(8, bytes);
            state.redirect_downloads = true;
        });
        server
            .host()
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap();
        server.edit(|state| {
            assert!(state.api_authenticated);
            assert!(!state.download_auth_leaked);
            assert_eq!(state.downloads, 2);
            assert!(state.mutations.is_empty());
        });
    }

    #[test]
    fn absent_digests_still_detect_different_bytes_and_verify_fresh_uploads() {
        let (_project, artifact, release, commit) = fixture();
        let bytes = std::fs::read(artifact.path()).unwrap();
        let mut different = bytes.clone();
        different[0] ^= 1;
        let server = Server::new();
        server.edit(|state| {
            state.release = Some(release_json(&release, &commit, NOTES));
            state
                .assets
                .push(asset_json(8, ASSET_NAME, &different, false));
            state.payloads.insert(8, different);
            state.upload_without_digest = true;
        });
        server
            .host()
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap();
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 2);
            assert_eq!(state.mutations[0].method, "DELETE");
            assert_eq!(state.mutations[1].method, "POST");
            assert_eq!(state.payloads[&1001], bytes);
            assert_eq!(state.downloads, 2);
        });
    }

    #[test]
    fn only_a_structured_not_found_response_authorizes_creation() {
        let (_project, artifact, release, commit) = fixture();
        let invalid_release = release_json(&release, &commit, NOTES);
        let mut wrong_tag = invalid_release.clone();
        wrong_tag["tag_name"] = json!("v9.0.0");
        let mut zero_id = invalid_release.clone();
        zero_id["id"] = json!(0);
        for (status, body) in [
            (401, br#"{"message":"private-response-body"}"#.to_vec()),
            (403, br#"{"message":"private-response-body"}"#.to_vec()),
            (404, br#"{"message":"Not an authorized absence"}"#.to_vec()),
            (404, b"private-response-body".to_vec()),
            (200, b"private-response-body".to_vec()),
            (200, br#"{"id":7}"#.to_vec()),
            (200, serde_json::to_vec(&wrong_tag).unwrap()),
            (200, serde_json::to_vec(&zero_id).unwrap()),
        ] {
            let server = Server::new();
            server.edit(|state| state.lookup_failure = Some((status, body)));
            let error = server
                .host()
                .publish(&release, &commit, NOTES, &artifact)
                .unwrap_err();
            let diagnostic = format!("{error} {error:?}");
            assert!(!diagnostic.contains("private-response-body"));
            assert!(!diagnostic.contains(TEST_TOKEN));
            server.edit(|state| {
                assert_eq!(state.requests, 1);
                assert!(state.mutations.is_empty());
            });
        }
    }

    #[test]
    fn duplicate_canonical_assets_across_pages_fail_before_metadata_or_asset_mutation() {
        let (_project, artifact, release, commit) = fixture();
        let bytes = std::fs::read(artifact.path()).unwrap();
        let server = Server::new();
        server.edit(|state| {
            state.release = Some(release_json(&release, &commit, "Needs a patch"));
            state.assets.push(asset_json(8, ASSET_NAME, &bytes, true));
            for id in 10..109 {
                state
                    .assets
                    .push(asset_json(id, &format!("other-{id}"), b"other", true));
            }
            state.assets.push(asset_json(9, ASSET_NAME, &bytes, true));
        });
        let error = server
            .host()
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap_err();
        assert!(error.to_string().contains("duplicate canonical"));
        server.edit(|state| {
            assert_eq!(state.requests, 4);
            assert!(state.mutations.is_empty());
        });
    }

    #[test]
    fn invalid_identity_commit_and_modified_archive_fail_before_any_http_request() {
        let (_project, artifact, release, commit) = fixture();
        let server = Server::new();
        let host = server.host();
        for (name, version) in [
            (release.name(), Version::new(0, 2, 0)),
            ("another-package", release.version().clone()),
        ] {
            let wrong = Release::new(
                name,
                version,
                release.manifest_version().clone(),
                release.source_commit(),
                release.date(),
            )
            .unwrap();
            assert!(host.publish(&wrong, &commit, NOTES, &artifact).is_err());
        }
        assert!(host.publish(&release, "HEAD", NOTES, &artifact).is_err());
        let mut bytes = std::fs::read(artifact.path()).unwrap();
        bytes.push(0);
        std::fs::write(artifact.path(), bytes).unwrap();
        assert!(host.publish(&release, &commit, NOTES, &artifact).is_err());
        server.edit(|state| assert_eq!(state.requests, 0));
    }

    #[test]
    fn repositories_and_simulator_endpoints_cannot_inject_paths_or_select_external_hosts() {
        for repository in [
            "",
            "owner",
            "owner/repository/extra",
            "../repository",
            "owner/..",
            "owner/%2fother",
            "owner/repository?query",
            "owner/repository#fragment",
            "-owner/repository",
            "owner/repository\n",
        ] {
            assert!(GitHubReleaseHost::new(repository).is_err());
            assert!(GitHubReleaseHost::for_test_server(repository, "http://127.0.0.1").is_err());
        }
        for endpoint in [
            "https://api.github.com",
            "http://example.invalid",
            "http://localhost",
            "file:///127.0.0.1",
            "http://127.0.0.1/path",
            "http://127.0.0.1?query",
            "http://127.0.0.1#fragment",
            "http://private-token@127.0.0.1",
        ] {
            assert!(GitHubReleaseHost::for_test_server(REPOSITORY, endpoint).is_err());
        }
        assert!(GitHubReleaseHost::new(REPOSITORY).is_ok());
        assert!(GitHubReleaseHost::for_test_server(REPOSITORY, "http://[::1]:8080").is_ok());
    }

    #[test]
    fn unsafe_signed_locations_and_secret_token_diagnostics_are_redacted() {
        let (_project, artifact, release, commit) = fixture();
        let bytes = std::fs::read(artifact.path()).unwrap();
        for location in [
            "http://example.invalid/archive?private-signed-token",
            "https://example.invalid/archive?private-signed-token",
            "http://private-signed-token@127.0.0.1/archive",
        ] {
            let server = Server::new();
            server.edit(|state| {
                state.release = Some(release_json(&release, &commit, NOTES));
                state.assets.push(asset_json(8, ASSET_NAME, &bytes, false));
                state.payloads.insert(8, bytes.clone());
                state.unsafe_redirect = Some(location.into());
            });
            let error = server
                .host()
                .publish(&release, &commit, NOTES, &artifact)
                .unwrap_err();
            let diagnostic = format!("{error} {error:?}");
            assert!(
                diagnostic.contains("unsafe origin"),
                "expected an unsafe-origin rejection, got: {diagnostic}"
            );
            assert!(!diagnostic.contains("private-signed-token"));
            assert!(!diagnostic.contains(TEST_TOKEN));
            server.edit(|state| assert!(state.mutations.is_empty()));
        }
        let token = SecretToken("private-token-value".into());
        assert!(!format!("{token:?}").contains("private-token-value"));
        let invalid = SecretToken("private-token-value\ninjected".into());
        let error = invalid.header().unwrap_err();
        assert!(!format!("{error} {error:?}").contains("private-token-value"));
    }

    #[test]
    fn ambiguous_upload_is_not_retried_and_the_next_call_reconciles_hosted_state() {
        let (_project, artifact, release, commit) = fixture();
        let server = Server::new();
        server.edit(|state| state.lose_upload_response = true);
        let host = server.host();
        let error = host
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap_err();
        assert!(error.to_string().contains("HTTP 500"));
        assert!(!format!("{error:?}").contains("private-response-body"));
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 2);
            assert_eq!(state.assets.len(), 1);
        });
        host.publish(&release, &commit, NOTES, &artifact).unwrap();
        server.edit(|state| assert_eq!(state.mutations.len(), 2));
    }

    #[test]
    fn fresh_metadata_must_match_even_after_a_successful_upload_response() {
        let (_project, artifact, release, commit) = fixture();
        let server = Server::new();
        server.edit(|state| state.corrupt_uploaded_metadata = true);
        let error = server
            .host()
            .publish(&release, &commit, NOTES, &artifact)
            .unwrap_err();
        assert!(error.to_string().contains("fresh GitHub archive asset"));
        server.edit(|state| assert_eq!(state.mutations.len(), 2));
    }

    #[test]
    fn prereleases_are_listed_and_only_prereleases_are_deleted() -> Result {
        let server = Server::new();
        let read = |path: &str, status: u16, body: Value| {
            server.edit(|state| state.reads.insert(path.into(), (status, body)));
        };
        read(
            "/repos/owner/repository/releases",
            200,
            json!([
                {"tag_name": "v0.2.0-next.2", "draft": false, "prerelease": true},
                {"tag_name": "v0.1.0", "draft": false, "prerelease": false},
                {"tag_name": "v0.2.0-next.3", "draft": true, "prerelease": true},
                {"tag_name": "v0.2.0-next.1", "draft": false, "prerelease": true},
            ]),
        );
        assert_eq!(
            server.host().prerelease_tags()?,
            ["v0.2.0-next.2", "v0.2.0-next.1"]
        );
        let hosted = |tag: &str, prerelease: bool| {
            json!({
                "id": 5, "tag_name": tag, "target_commitish": "c".repeat(40),
                "name": tag, "body": "", "draft": false, "prerelease": prerelease,
            })
        };
        read(
            "/repos/owner/repository/releases/tags/v0.2.0-next.1",
            200,
            hosted("v0.2.0-next.1", true),
        );
        server.host().remove_prerelease("v0.2.0-next.1")?;
        server.edit(|state| {
            assert_eq!(state.mutations.len(), 1);
            assert_eq!(state.mutations[0].method, "DELETE");
            assert_eq!(
                state.mutations[0].path,
                "/repos/owner/repository/releases/5"
            );
        });
        read(
            "/repos/owner/repository/releases/tags/v0.2.0",
            200,
            hosted("v0.2.0", false),
        );
        let error = server.host().remove_prerelease("v0.2.0").unwrap_err();
        assert_eq!(
            error.to_string(),
            "GitHub release v0.2.0 is not a prerelease, so it is not deleted"
        );
        // A release that is already gone needs no deletion.
        read(
            "/repos/owner/repository/releases/tags/v0.2.0-next.9",
            404,
            json!({"message": "Not Found"}),
        );
        server.host().remove_prerelease("v0.2.0-next.9")?;
        server.edit(|state| assert_eq!(state.mutations.len(), 1));
        Ok(())
    }
}
