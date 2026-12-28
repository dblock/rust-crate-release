//! The software bill of materials that a release publishes.

use super::*;
use serde::Deserialize;

pub(super) mod cyclonedx;

/// The asset name of an SBOM that rcr generates. A release has one, so it needs no crate name.
pub(super) const GENERATED: &str = "sbom.cdx.json";

/// The largest SBOM that `actions/attest` accepts.
const LIMIT: u64 = 16 * 1024 * 1024;

const RECORD: &str = ".sbom.sha256";

/// Where the SBOM of a release comes from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(
    untagged,
    expecting = "sbom must be a path, such as \"target/release.spdx.json\", or { generate = \"cyclonedx\" }, which can include = [\"target/portal.cdx.json\"]"
)]
pub enum SbomSource {
    /// A file that the project builds before packaging.
    Path(PathBuf),
    /// A document that rcr generates from the dependencies of the crate and the packages of its container images.
    Generate(GeneratedSbom),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GeneratedSbom {
    pub generate: SbomFormat,
    /// CycloneDX files of the project, for what rcr does not find itself. Each has another file name.
    #[serde(default)]
    pub include: Vec<PathBuf>,
}

impl GeneratedSbom {
    /// Checks the names of the included files, before they exist.
    pub(crate) fn validate(&self) -> Result {
        for path in &self.include {
            if !is_inside(path) {
                return Err(Error::invalid(format!(
                    "sbom includes {}, which must be a path inside the repository, such as \"target/portal.cdx.json\"",
                    path.display()
                )));
            }
        }
        self.validate_names()
    }

    fn validate_names(&self) -> Result {
        let mut names = BTreeSet::new();
        for path in &self.include {
            let name = filename(path)?;
            // References in the SBOM start with the name.
            if !names.insert(name) {
                return Err(Error::invalid(format!(
                    "sbom includes two files with the name {name}; rename one"
                )));
            }
        }
        Ok(())
    }

    /// Finds the included files in `root`.
    pub(crate) fn in_directory(&self, root: &Path) -> Self {
        Self {
            generate: self.generate,
            include: self.include.iter().map(|path| root.join(path)).collect(),
        }
    }

    pub(super) fn included(&self) -> Result<Vec<cyclonedx::Part>> {
        self.validate_names()?;
        self.include
            .iter()
            .map(|path| cyclonedx::Part::file(path))
            .collect()
    }
}

/// The format of a generated SBOM.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum SbomFormat {
    Cyclonedx,
}

impl SbomSource {
    /// The name of the SBOM as a release asset.
    pub(crate) fn filename(&self) -> Result<&str> {
        match self {
            Self::Path(path) => filename(path),
            Self::Generate(_) => Ok(GENERATED),
        }
    }
}

/// The retained SBOM of a release.
#[derive(Clone, Debug)]
pub struct Sbom {
    path: PathBuf,
    filename: String,
    checksum: String,
    predicate_type: String,
}

impl Sbom {
    /// Opens an SPDX 2 or CycloneDX JSON document of at most 16 MiB.
    pub fn open(path: &Path) -> Result<Self> {
        let filename = filename(path)?.to_owned();
        let bytes = read(path)?;
        let predicate_type =
            predicate_type(&bytes).map_err(|error| error.context(path.display().to_string()))?;
        Ok(Self {
            path: dunce::canonicalize(path)?,
            filename,
            checksum: checksum(&bytes),
            predicate_type,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// The type of the attestation that `actions/attest` signs for this document.
    pub fn predicate_type(&self) -> &str {
        &self.predicate_type
    }

    pub(super) fn checksum(&self) -> &str {
        &self.checksum
    }

    /// Whether one of the attestations that `gh attestation verify --format json` accepted holds this document.
    ///
    /// One is enough. A release that failed and ran again can leave another SBOM signed for the same file.
    pub(crate) fn is_attested_by(&self, verified: &[u8]) -> Result<bool> {
        let document: Value = serde_json::from_slice(&self.validated_bytes()?)?;
        let verified: Vec<Value> = serde_json::from_slice(verified)
            .map_err(|error| Error::from(error).context("reading the attestations from gh"))?;
        Ok(verified.iter().any(|attestation| {
            same(
                &attestation["verificationResult"]["statement"]["predicate"],
                &document,
            )
        }))
    }

    /// Refuses the SBOM of another release that was retained in the same directory.
    pub(super) fn assert_retained_with(&self, archive: &Path) -> Result {
        match fs::read_to_string(record(archive)) {
            Ok(checksum) if checksum == self.checksum => Ok(()),
            Ok(_) => Err(Error::invalid(format!(
                "the SBOM {} is not the one retained with {}; restore that one",
                self.path.display(),
                archive.display()
            ))),
            // Files restored from another run have no record.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn validated_bytes(&self) -> Result<Vec<u8>> {
        let bytes = read(&self.path)?;
        if checksum(&bytes) != self.checksum {
            return Err(Error::invalid("the retained SBOM changed"));
        }
        Ok(bytes)
    }
}

/// A name that GitHub keeps as it is, and that no other retained file has.
pub(super) fn filename(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            !name.starts_with('.')
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                && ![".crate", ".bundle", ".assets.json", RECORD]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
                && ![
                    "release.json",
                    "execution.json",
                    "source-inputs.json",
                    "attestation.json",
                    "attestation-subjects.txt",
                ]
                .contains(name)
        })
        .ok_or_else(|| {
            Error::invalid(format!(
                "{} cannot be the name of an SBOM; use letters, digits, dots, dashes and underscores, such as release.spdx.json",
                path.display()
            ))
        })
}

fn is_inside(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

/// Checks that `path` names a file inside the repository, before the file exists.
pub(crate) fn validate_path(path: &Path) -> Result {
    if !is_inside(path) {
        return Err(Error::invalid(
            "sbom must be a path inside the repository, such as \"target/release.spdx.json\"",
        ));
    }
    super::binary::kept_by_github(filename(path)?)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        Error::from(error).context(format!("reading the SBOM {}", path.display()))
    })?;
    if !metadata.is_file() {
        return Err(Error::invalid(format!(
            "the SBOM {} must be a regular file",
            path.display()
        )));
    }
    if metadata.len() > LIMIT {
        return Err(Error::invalid(format!(
            "the SBOM {} is larger than 16 MiB, the most that GitHub attests",
            path.display()
        )));
    }
    Ok(fs::read(path)?)
}

/// Recognizes the documents that `actions/attest` accepts, and names the predicate type it gives them.
fn predicate_type(bytes: &[u8]) -> Result<String> {
    let invalid = || {
        Error::invalid(
            "an SBOM must be SPDX 2 JSON, or CycloneDX JSON with a serialNumber and a specVersion",
        )
    };
    let document: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let text = |key: &str| document[key].as_str().filter(|value| !value.is_empty());
    if let (Some(version), Some(_)) = (text("spdxVersion"), text("SPDXID")) {
        return version
            .strip_prefix("SPDX-")
            .filter(|version| {
                version.strip_prefix("2.").is_some_and(|minor| {
                    !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit())
                })
            })
            .map(|version| format!("https://spdx.dev/Document/v{version}"))
            .ok_or_else(invalid);
    }
    if text("bomFormat") == Some("CycloneDX")
        && text("serialNumber").is_some()
        && text("specVersion").is_some()
    {
        return Ok("https://cyclonedx.org/bom".into());
    }
    Err(invalid())
}

/// Compares JSON values, with numbers by value, because signing rewrites `10.0` as `10`.
///
/// This needs the `float_roundtrip` feature of `serde_json`. Without it, two spellings of a long number can differ.
fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| same(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, left)| right.get(key).is_some_and(|right| same(left, right)))
        }
        _ => left == right,
    }
}

/// The file that records which SBOM was retained with `archive`, since an SBOM's name has no version.
fn record(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_owned();
    name.push(RECORD);
    name.into()
}

/// Copies an SBOM next to `archive`, before that is written, and records that they belong together.
///
/// It replaces the SBOM of another release or of a failed build.
pub(super) fn retain(source: &Path, archive: &Path) -> Result {
    retain_document(&Sbom::open(source)?, archive)
}

/// Generates the SBOM of the crates `names` next to `archive`, as [`retain`] does for a file.
pub(super) fn retain_generated(
    source: &GeneratedSbom,
    manifest: &Path,
    names: &[String],
    archive: &Path,
    source_date_epoch: i64,
) -> Result {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join(GENERATED);
    fs::write(
        &path,
        cyclonedx::generate(manifest, names, &source.included()?, source_date_epoch)?,
    )?;
    retain_document(&Sbom::open(&path)?, archive)
}

fn retain_document(sbom: &Sbom, archive: &Path) -> Result {
    let directory = archive
        .parent()
        .ok_or_else(|| Error::invalid("invalid artifact path"))?;
    fs::create_dir_all(directory)?;
    for (path, bytes) in [
        (directory.join(&sbom.filename), sbom.validated_bytes()?),
        (record(archive), sbom.checksum.clone().into_bytes()),
    ] {
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
