//! Lists the operating system packages of a container image, from the package databases in its layers.
//!
//! Reads the text databases of apk (Alpine, Wolfi) and dpkg (Debian, Ubuntu, distroless). An image
//! with an operating system whose packages it cannot read is an error, never a shorter list.

use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::GzDecoder;

use super::archive::{Image, LIMIT};
use crate::{Error, Result};

/// Where an image names its operating system. The first often links to the second, and comes first if it is a file.
const OS_RELEASE: [&str; 2] = ["etc/os-release", "usr/lib/os-release"];
/// The second path is the one of systems whose `lib` links to `usr/lib`.
const APK: [&str; 2] = ["lib/apk/db/installed", "usr/lib/apk/db/installed"];
const DPKG: &str = "var/lib/dpkg/status";
/// Distroless images have one file per package here.
const DPKG_DIRECTORY: &str = "var/lib/dpkg/status.d/";
/// The databases of rpm and pacman, which this module cannot read.
const UNREADABLE: [&str; 3] = [
    "var/lib/rpm/",
    "usr/lib/sysimage/rpm/",
    "var/lib/pacman/local/",
];

/// The operating system of an image, with its packages.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct System {
    /// The `ID` of `os-release`, such as `alpine`.
    pub id: String,
    /// The `VERSION_ID` of `os-release`, which rolling releases lack.
    pub version: Option<String>,
    pub packages: Vec<Package>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Package {
    /// The package URL type: `apk` or `deb`.
    pub kind: &'static str,
    pub name: String,
    pub version: String,
    pub architecture: String,
    /// The source package, if its name or version differs. Vulnerability databases often list only that one.
    pub source: Option<String>,
    pub license: Option<String>,
}

/// The most bytes that one file can have, and that all files can have together at any point while the layers
/// are read, since they are held in memory.
#[derive(Clone, Copy)]
struct Limits {
    file: u64,
    total: u64,
}

const LIMITS: Limits = Limits {
    file: 64 * MIB,
    total: 256 * MIB,
};
const MIB: u64 = 1024 * 1024;

enum File {
    /// Empty for an unreadable database.
    Contents(Vec<u8>),
    Link,
    /// A file that was not kept, with the reason. The image is readable only if a later layer replaces or
    /// removes it.
    TooLarge(String),
}

impl File {
    fn contents(&self) -> Option<&[u8]> {
        match self {
            Self::Contents(contents) => Some(contents),
            Self::Link | Self::TooLarge(_) => None,
        }
    }

    fn size(&self) -> u64 {
        self.contents().map_or(0, |contents| contents.len() as u64)
    }
}

/// The files of an image that matter here.
#[derive(Default)]
struct Files {
    files: BTreeMap<String, File>,
    /// The size of all contents.
    bytes: u64,
}

impl Files {
    fn insert(&mut self, path: String, file: File) {
        self.remove(&path);
        self.bytes += file.size();
        self.files.insert(path, file);
    }

    fn remove(&mut self, path: &str) {
        if let Some(file) = self.files.remove(path) {
            self.bytes -= file.size();
        }
    }

    fn remove_below(&mut self, directory: &str) {
        if directory.is_empty() {
            *self = Self::default();
            return;
        }
        let start = format!("{directory}/");
        let below: Vec<_> = self
            .files
            .range(start.clone()..)
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(&start))
            .cloned()
            .collect();
        for path in below {
            self.remove(&path);
        }
    }
}

/// The operating system of `image`, or `None` for one without any, such as `FROM scratch`.
pub(crate) fn system(image: &Image) -> Result<Option<System>> {
    system_within(image, LIMITS)
}

fn system_within(image: &Image, limits: Limits) -> Result<Option<System>> {
    if image.os != "linux" {
        return Err(unsupported(&format!("it is a {} image", image.os)));
    }
    let files = files(image, limits)?.files;
    if files.is_empty() {
        return Ok(None);
    }
    // Old systems have such a database and no os-release file.
    if let Some(path) = files.keys().find(|path| is_unreadable(path)) {
        return Err(unsupported(&format!("rcr cannot read {path}")));
    }
    for (path, file) in &files {
        if let File::TooLarge(reason) = file {
            return Err(unsupported(&format!("{path} {reason}")));
        }
    }
    let release = OS_RELEASE
        .iter()
        .find_map(|path| files.get(*path).and_then(File::contents))
        .ok_or_else(|| unsupported("it has no readable os-release file"))?;
    let release = String::from_utf8_lossy(release);
    let release = os_release(&release);
    let id = release
        .get("ID")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| unsupported("its os-release file has no ID"))?;
    let mut packages = Vec::new();
    for (path, file) in &files {
        let parse = match path.as_str() {
            path if OS_RELEASE.contains(&path) => continue,
            path if APK.contains(&path) => apk,
            _ => dpkg,
        };
        let contents = file
            .contents()
            .ok_or_else(|| unsupported(&format!("{path} is a link")))?;
        packages.extend(
            parse(&String::from_utf8_lossy(contents)).map_err(|error| error.context(path))?,
        );
    }
    if packages.is_empty() {
        return Err(unsupported(&format!(
            "it is based on {id} and has no apk or dpkg packages"
        )));
    }
    Ok(Some(System {
        id: id.clone(),
        version: release
            .get("VERSION_ID")
            .filter(|version| !version.is_empty())
            .cloned(),
        packages,
    }))
}

fn unsupported(reason: &str) -> Error {
    Error::invalid(format!(
        "cannot list the operating system packages of the image, because {reason}; set sbom to the path of an SBOM that your project builds"
    ))
}

fn is_unreadable(path: &str) -> bool {
    UNREADABLE
        .iter()
        .any(|directory| path.starts_with(directory))
}

fn is_read(path: &str) -> bool {
    OS_RELEASE.contains(&path)
        || APK.contains(&path)
        || path == DPKG
        || path
            .strip_prefix(DPKG_DIRECTORY)
            .is_some_and(|name| !name.contains('/') && !name.ends_with(".md5sums"))
}

/// The files that this module reads, as a container sees them: later layers replace and remove earlier ones.
fn files(image: &Image, limits: Limits) -> Result<Files> {
    let mut files = Files::default();
    for layer in &image.layers {
        let mut added = Files::default();
        let damaged = |error| Error::invalid(format!("an image layer is damaged: {error}"));
        let mut archive = tar::Archive::new(GzDecoder::new(layer.bytes.as_slice()).take(LIMIT));
        for entry in archive.entries().map_err(damaged)? {
            let mut entry = entry.map_err(damaged)?;
            let kind = entry.header().entry_type();
            let path = normalized(&String::from_utf8_lossy(&entry.path_bytes()));
            let (directory, name) = path.rsplit_once('/').unwrap_or(("", &path));
            // A marker file removes what earlier layers have, and nothing of its own layer.
            if name == ".wh..wh..opq" {
                files.remove_below(directory);
                continue;
            }
            if let Some(name) = name.strip_prefix(".wh.") {
                let removed = normalized(&format!("{directory}/{name}"));
                files.remove_below(&removed);
                files.remove(&removed);
                continue;
            }
            files.remove(&path);
            if kind.is_dir() {
                continue;
            }
            // A file or link can also take the place of a directory.
            files.remove_below(&path);
            if is_unreadable(&path) {
                // Empty files, such as locks, are no database.
                if !kind.is_file() || entry.size() > 0 {
                    added.insert(path, File::Contents(Vec::new()));
                }
                continue;
            }
            if !is_read(&path) {
                continue;
            }
            // A layer can have a path twice, and the last one counts.
            added.remove(&path);
            let held = files.bytes + added.bytes;
            let file = if !kind.is_file() {
                File::Link
            } else if let Some(reason) = too_large(entry.size(), held, limits) {
                File::TooLarge(reason)
            } else {
                let mut contents = Vec::new();
                entry.read_to_end(&mut contents).map_err(damaged)?;
                File::Contents(contents)
            };
            added.insert(path, file);
        }
        for (path, file) in added.files {
            files.insert(path, file);
        }
    }
    Ok(files)
}

/// Why a file of `size` bytes cannot be kept in memory beside the `held` bytes of others, if it cannot.
fn too_large(size: u64, held: u64, limits: Limits) -> Option<String> {
    if size > limits.file {
        return Some(format!("is larger than {} MiB", limits.file / MIB));
    }
    (size + held > limits.total).then(|| {
        format!(
            "and the other system files are larger than {} MiB together",
            limits.total / MIB
        )
    })
}

fn normalized(path: &str) -> String {
    path.split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect::<Vec<_>>()
        .join("/")
}

fn os_release(contents: &str) -> BTreeMap<&str, String> {
    contents
        .lines()
        .filter_map(|line| line.trim().split_once('='))
        .map(|(key, value)| (key, value.trim_matches(['"', '\'']).to_owned()))
        .collect()
}

/// Reads the installed packages of apk, with one-letter fields and an empty line after each package.
fn apk(contents: &str) -> Result<Vec<Package>> {
    records(contents)
        .map(|fields| {
            let (name, version) = (required(&fields, "P")?, required(&fields, "V")?);
            Ok(Package {
                kind: "apk",
                // The source has the version of the package.
                source: fields
                    .get("o")
                    .filter(|origin| **origin != name)
                    .map(|origin| (*origin).to_owned()),
                name,
                version,
                architecture: required(&fields, "A")?,
                license: fields.get("L").map(|license| (*license).to_owned()),
            })
        })
        .collect()
}

/// Reads the packages of dpkg, except those that are removed and left only their configuration.
fn dpkg(contents: &str) -> Result<Vec<Package>> {
    records(contents)
        // The files of distroless images have no status.
        .filter(|fields| {
            !fields
                .get("Status")
                .and_then(|status| status.split_whitespace().last())
                .is_some_and(|state| matches!(state, "not-installed" | "config-files"))
        })
        .map(|fields| {
            let (name, version) = (required(&fields, "Package")?, required(&fields, "Version")?);
            // The version is there only if it differs: `glibc` or `glibc (2.41-12)`.
            let source = fields
                .get("Source")
                .map(|source| match source.split_once(" (") {
                    Some((source, version)) => {
                        format!("{source}@{}", version.trim_end_matches(')'))
                    }
                    None => (*source).to_owned(),
                });
            Ok(Package {
                kind: "deb",
                source: source.filter(|source| *source != name),
                name,
                version,
                architecture: required(&fields, "Architecture")?,
                license: None,
            })
        })
        .collect()
}

/// The fields of each package. Lines that continue a field start with a space, and are left out.
fn records(contents: &str) -> impl Iterator<Item = BTreeMap<&str, &str>> {
    let mut lines = contents.lines();
    std::iter::from_fn(move || {
        let mut fields = BTreeMap::new();
        for line in lines.by_ref() {
            if line.trim().is_empty() {
                if fields.is_empty() {
                    continue;
                }
                break;
            }
            if !line.starts_with([' ', '\t'])
                && let Some((key, value)) = line.split_once(':')
            {
                // apk repeats some fields for the files of a package, but none of those read here.
                fields.entry(key).or_insert(value.trim());
            }
        }
        (!fields.is_empty()).then_some(fields)
    })
}

fn required(fields: &BTreeMap<&str, &str>, name: &str) -> Result<String> {
    fields
        .get(name)
        .filter(|value| !value.is_empty())
        .map(|value| (*value).to_owned())
        .ok_or_else(|| Error::invalid(format!("an installed package has no {name} field")))
}

#[cfg(test)]
mod tests;
