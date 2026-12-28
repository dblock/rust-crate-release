//! Files that binary packaging consumes: artifacts from this run, this repository's release assets, and SHA-256-pinned HTTPS files.

use crate::globs::Entry;
use crate::package::checksum;
use crate::{Error, Result};
use reqwest::blocking::Client;
use reqwest::header::LOCATION;
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// The largest single download: an artifact ZIP, a release asset, or a URL's file.
pub(crate) const DOWNLOAD_LIMIT: u64 = 1024 * 1024 * 1024;

/// One `[[download]]` entry of `rcr.toml`, before validation.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct DownloadEntry {
    /// Artifact name or glob, from the current workflow run.
    pub artifact: Option<String>,
    /// Tag of a published release of this repository.
    pub release: Option<String>,
    /// Asset name or glob, with `release`.
    pub asset: Option<String>,
    /// HTTPS URL of one file, with `sha256`.
    pub url: Option<String>,
    /// Expected SHA-256 of the file at `url`.
    pub sha256: Option<String>,
    /// File name for the file at `url`; the URL's last path segment by default.
    pub name: Option<String>,
    /// Repository-relative, Git-ignored directory that receives the files.
    pub into: PathBuf,
}

/// Where a validated download comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Every artifact of the current run whose name matches, each ZIP extracted.
    Artifact { pattern: String },
    /// Every uploaded asset of the release with this tag whose name matches.
    Release { tag: String, pattern: String },
    /// One file, which must have this SHA-256.
    Url {
        url: Url,
        sha256: String,
        name: String,
    },
}

/// A validated download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub source: Source,
    pub into: PathBuf,
}

/// A downloaded file and the name it had at its source.
pub struct Fetched {
    pub name: String,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for Fetched {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Fetched({}, {} bytes)",
            self.name,
            self.bytes.len()
        )
    }
}

/// Fetches files for downloads; implementations verify sizes and any digests their source publishes.
pub trait Fetch: Send + Sync + fmt::Debug {
    /// Every artifact of the current run whose name `matches`, as ZIP bytes.
    fn artifacts(&self, matches: &dyn Fn(&str) -> bool) -> Result<Vec<Fetched>>;
    /// Every uploaded asset of the published release `tag` whose name `matches`.
    fn release_assets(&self, tag: &str, matches: &dyn Fn(&str) -> bool) -> Result<Vec<Fetched>>;
    /// The file at `url`, without credentials.
    fn url(&self, url: &Url) -> Result<Vec<u8>>;
}

fn pattern(value: &str, field: &str) -> Result<Entry> {
    if value.is_empty() {
        return Err(Error::invalid(format!(
            "download {field} must not be empty"
        )));
    }
    Entry::new(value)
        .map_err(|error| error.context(format!("download {field} is not a valid glob")))
}

/// Keeps only the file that equals the entry, such as `[id].zip`, when there is one.
fn exact(entry: &Entry, mut files: Vec<Fetched>) -> Vec<Fetched> {
    if files.iter().any(|file| entry.is(&file.name)) {
        files.retain(|file| entry.is(&file.name));
    }
    files
}

fn filename(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && !value.contains(['/', '\\', ':'])
        && !value.chars().any(char::is_control)
}

impl DownloadEntry {
    /// Checks that the entry names exactly one source and a usable directory.
    pub fn validate(&self) -> Result<Download> {
        let into = &self.into;
        if into.as_os_str().is_empty() {
            return Err(Error::invalid("each download requires into"));
        }
        if into.is_absolute()
            || into.components().any(|part| {
                !matches!(part, Component::Normal(_))
                    || part.as_os_str().eq_ignore_ascii_case(".git")
            })
        {
            return Err(Error::invalid(
                "download into must be a repository-relative directory outside .git",
            ));
        }
        let source = match (&self.artifact, &self.release, &self.url) {
            (Some(artifact), None, None) => {
                if self.asset.is_some() || self.sha256.is_some() || self.name.is_some() {
                    return Err(Error::invalid(
                        "an artifact download takes only artifact and into",
                    ));
                }
                pattern(artifact, "artifact")?;
                Source::Artifact {
                    pattern: artifact.clone(),
                }
            }
            (None, Some(tag), None) => {
                if self.sha256.is_some() || self.name.is_some() {
                    return Err(Error::invalid(
                        "a release download takes only release, asset, and into",
                    ));
                }
                if tag.is_empty() || tag.chars().any(char::is_control) {
                    return Err(Error::invalid("download release must be a tag"));
                }
                let asset = self
                    .asset
                    .as_ref()
                    .ok_or_else(|| Error::invalid("a release download requires asset"))?;
                pattern(asset, "asset")?;
                Source::Release {
                    tag: tag.clone(),
                    pattern: asset.clone(),
                }
            }
            (None, None, Some(url)) => {
                if self.asset.is_some() {
                    return Err(Error::invalid(
                        "a URL download takes only url, sha256, name, and into",
                    ));
                }
                let url = Url::parse(url)
                    .ok()
                    .filter(|url| {
                        url.scheme() == "https"
                            && url.host().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.fragment().is_none()
                    })
                    .ok_or_else(|| {
                        Error::invalid("download url must be an HTTPS URL without credentials")
                    })?;
                let sha256 = self
                    .sha256
                    .as_deref()
                    .filter(|digest| {
                        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                    .ok_or_else(|| {
                        Error::invalid("a URL download requires a 64-digit hexadecimal sha256")
                    })?
                    .to_ascii_lowercase();
                let name = match &self.name {
                    Some(name) => name.clone(),
                    None => url
                        .path_segments()
                        .and_then(|mut segments| segments.next_back())
                        .unwrap_or_default()
                        .to_owned(),
                };
                if !filename(&name) {
                    return Err(Error::invalid(
                        "a URL download needs a file name: set name when the URL path doesn't end in one",
                    ));
                }
                Source::Url { url, sha256, name }
            }
            _ => {
                return Err(Error::invalid(
                    "each download takes exactly one of artifact, release, or url",
                ));
            }
        };
        Ok(Download {
            source,
            into: into.clone(),
        })
    }
}

/// rcr's own recovery and diagnostic artifacts, which a download never matches.
fn reserved_artifact(name: &str) -> bool {
    name.starts_with("rcr-release-") || name.starts_with("rcr-diagnostics-")
}

/// Whether Git ignores files under `path`, which may not exist yet.
fn ignored(root: &Path, path: &Path) -> Result<bool> {
    // A file inside the directory matches directory-only patterns such as `/dist/` before it exists.
    let probe = path.join("rcr-download");
    let path = probe
        .to_str()
        .ok_or_else(|| Error::invalid("download into must be UTF-8"))?;
    let status = std::process::Command::new("git")
        .args(["check-ignore", "--quiet", "--", path])
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::invalid("git check-ignore failed")),
    }
}

/// Checks a directory before anything downloads: Git-ignored, inside the repository, and empty or absent.
fn prepare_directory(root: &Path, into: &Path) -> Result {
    let mut existing = root.to_path_buf();
    let mut absent = false;
    for part in into.components() {
        existing.push(part);
        match fs::symlink_metadata(&existing) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(Error::invalid(format!(
                    "download directory {} must not pass through a file or link",
                    into.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                absent = true;
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    if !ignored(root, into)? {
        return Err(Error::invalid(format!(
            "download directory {} must be ignored by Git, for example under target/",
            into.display()
        )));
    }
    if !absent && fs::read_dir(&existing)?.next().is_some() {
        return Err(Error::invalid(format!(
            "download directory {} must be empty or absent; remove it to retry a failed download",
            into.display()
        )));
    }
    Ok(())
}

fn write_new(directory: &Path, relative: &Path, bytes: &[u8]) -> Result {
    let path = directory.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(Error::invalid(
            format!("downloads collide at {}", path.display()),
        )),
        Err(error) => Err(error.into()),
    }
}

fn extract(name: &str, bytes: &[u8], directory: &Path) -> Result {
    let invalid = || Error::invalid(format!("artifact {name} is not a valid ZIP"));
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid())?;
    let mut total = 0u64;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).map_err(|_| invalid())?;
        let relative = file
            .enclosed_name()
            .ok_or_else(|| Error::invalid(format!("artifact {name} has an unsafe file path")))?;
        if file.is_dir() {
            fs::create_dir_all(directory.join(&relative))?;
            continue;
        }
        if !file.is_file()
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != 0o100000)
        {
            return Err(Error::invalid(format!(
                "artifact {name} contains a file that isn't a regular file"
            )));
        }
        let size = file.size();
        total = total.saturating_add(size);
        if total > DOWNLOAD_LIMIT {
            return Err(Error::invalid(format!(
                "artifact {name} expands beyond the download limit"
            )));
        }
        let mut contents = Vec::new();
        (&mut file)
            .take(size + 1)
            .read_to_end(&mut contents)
            .map_err(|_| invalid())?;
        if contents.len() as u64 != size {
            return Err(invalid());
        }
        write_new(directory, &relative, &contents)?;
    }
    Ok(())
}

/// Downloads every entry into its directory, failing before any download when a directory isn't usable.
pub fn run(root: &Path, downloads: &[Download], fetch: &dyn Fetch) -> Result {
    let directories: BTreeSet<_> = downloads.iter().map(|download| &download.into).collect();
    for into in &directories {
        prepare_directory(root, into)?;
    }
    for download in downloads {
        let directory = root.join(&download.into);
        fs::create_dir_all(&directory)?;
        if !dunce::canonicalize(&directory)?.starts_with(dunce::canonicalize(root)?) {
            return Err(Error::invalid(
                "download directories must stay inside the repository",
            ));
        }
        match &download.source {
            Source::Artifact { pattern: glob } => {
                let matcher = pattern(glob, "artifact")?;
                let artifacts = exact(
                    &matcher,
                    fetch.artifacts(&|name| !reserved_artifact(name) && matcher.matches(name))?,
                );
                if artifacts.is_empty() {
                    return Err(Error::invalid(format!(
                        "no artifact of this run matches {glob}"
                    )));
                }
                for artifact in artifacts {
                    extract(&artifact.name, &artifact.bytes, &directory)?;
                    eprintln!(
                        "Downloaded artifact {} into {}.",
                        artifact.name,
                        download.into.display()
                    );
                }
            }
            Source::Release { tag, pattern: glob } => {
                let matcher = pattern(glob, "asset")?;
                let assets = exact(
                    &matcher,
                    fetch.release_assets(tag, &|name| matcher.matches(name))?,
                );
                if assets.is_empty() {
                    return Err(Error::invalid(format!(
                        "no asset of release {tag} matches {glob}"
                    )));
                }
                for asset in assets {
                    if !filename(&asset.name) {
                        return Err(Error::invalid("release asset has an unsafe name"));
                    }
                    write_new(&directory, Path::new(&asset.name), &asset.bytes)?;
                    eprintln!(
                        "Downloaded asset {} of release {tag} into {}.",
                        asset.name,
                        download.into.display()
                    );
                }
            }
            Source::Url { url, sha256, name } => {
                let bytes = fetch.url(url)?;
                if checksum(&bytes) != *sha256 {
                    return Err(Error::invalid(format!(
                        "download {name} has a different SHA-256 than its sha256"
                    )));
                }
                write_new(&directory, Path::new(name), &bytes)?;
                eprintln!("Downloaded {name} into {}.", download.into.display());
            }
        }
    }
    Ok(())
}

/// Fetches public HTTPS files without credentials, following at most five HTTPS redirects.
#[derive(Debug)]
pub struct Web {
    client: Client,
    test_server: bool,
}

impl Web {
    pub fn new() -> Result<Self> {
        Self::with(false)
    }

    /// Allows plain HTTP to loopback addresses, for isolated tests only.
    pub fn for_test_server() -> Result<Self> {
        Self::with(true)
    }

    fn with(test_server: bool) -> Result<Self> {
        let mut builder = Client::builder()
            .user_agent("rust-crate-release")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .https_only(!test_server)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(1800));
        if test_server {
            builder = builder.no_proxy();
        }
        Ok(Self {
            client: builder
                .build()
                .map_err(|_| Error::invalid("download HTTP client failed"))?,
            test_server,
        })
    }

    fn allowed(&self, url: &Url) -> bool {
        url.username().is_empty()
            && url.password().is_none()
            && if self.test_server {
                url.host_str()
                    .and_then(|host| {
                        host.trim_matches(['[', ']'])
                            .parse::<std::net::IpAddr>()
                            .ok()
                    })
                    .is_some_and(|address| address.is_loopback())
            } else {
                url.scheme() == "https"
            }
    }

    pub fn get(&self, url: &Url) -> Result<Vec<u8>> {
        let mut url = url.clone();
        for _ in 0..=5 {
            if !self.allowed(&url) {
                return Err(Error::invalid(
                    "download location is not an allowed HTTPS URL",
                ));
            }
            let response = self.client.get(url.clone()).send().map_err(|error| {
                let cause = if error.is_timeout() {
                    "timed out"
                } else if error.is_connect() {
                    "couldn't connect"
                } else {
                    "failed"
                };
                Error::invalid(format!(
                    "download request to {} {cause}",
                    url.host_str().unwrap_or("the server")
                ))
            })?;
            let status = response.status();
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| Error::invalid("download redirect has no location"))?;
                url = url
                    .join(location)
                    .map_err(|_| Error::invalid("download redirect is invalid"))?;
                continue;
            }
            if status != StatusCode::OK
                || response
                    .content_length()
                    .is_some_and(|length| length > DOWNLOAD_LIMIT)
            {
                return Err(Error::invalid(format!(
                    "download failed with HTTP {}",
                    status.as_u16()
                )));
            }
            let mut bytes = Vec::new();
            response
                .take(DOWNLOAD_LIMIT + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::invalid("download could not be read"))?;
            if bytes.len() as u64 > DOWNLOAD_LIMIT {
                return Err(Error::invalid("download exceeds the size limit"));
            }
            return Ok(bytes);
        }
        Err(Error::invalid("download exceeded the redirect limit"))
    }
}

/// Fetches from GitHub and the web; a source that isn't configured fails when an entry needs it.
pub struct GitHubFetch {
    /// The current run's artifacts, or why they aren't available, reported only when an entry needs them.
    pub artifacts: std::result::Result<crate::actions::RunArtifacts, String>,
    pub releases: Option<crate::hosting::GitHubReleaseHost>,
    pub web: Web,
}

impl fmt::Debug for GitHubFetch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("GitHubFetch")
    }
}

impl Fetch for GitHubFetch {
    fn artifacts(&self, matches: &dyn Fn(&str) -> bool) -> Result<Vec<Fetched>> {
        self.artifacts
            .as_ref()
            .map_err(|reason| {
                Error::invalid(format!(
                    "artifact downloads require a GitHub Actions run: {reason}"
                ))
            })?
            .download(matches)
    }

    fn release_assets(&self, tag: &str, matches: &dyn Fn(&str) -> bool) -> Result<Vec<Fetched>> {
        self.releases
            .as_ref()
            .ok_or_else(|| Error::invalid("release downloads require a GitHub repository"))?
            .download_assets(tag, matches)
    }

    fn url(&self, url: &Url) -> Result<Vec<u8>> {
        self.web.get(url)
    }
}

#[cfg(test)]
mod tests;
