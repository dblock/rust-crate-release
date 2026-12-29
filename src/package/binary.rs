use super::*;
use crate::download::{Download, Fetch};
use crate::globs::{self, Entry};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AssetManifest {
    name: String,
    version: Version,
    pub(super) commit: String,
    assets: Vec<AssetRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetRecord {
    filename: String,
    checksum: String,
    size: u64,
}

fn regular(path: &Path) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(Error::invalid("release assets must be regular files"));
    }
    Ok(fs::read(path)?)
}

/// Checks that GitHub keeps the name of a release asset as it is.
///
/// GitHub changes other names during the upload, when the tag and the release exist already. Two names that it keeps
/// are different, so names cannot become equal either.
pub(super) fn kept_by_github(name: &str) -> Result {
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-+@".contains(&byte))
    {
        return Err(Error::invalid(format!(
            "GitHub would change the release asset name {name:?}; use only ASCII letters, digits, dots, dashes, underscores, plus signs and at signs, without a dot at the start or end or two in a row"
        )));
    }
    Ok(())
}

/// A file or symbolic link on disk that a glob can select.
struct Listed {
    name: String,
    path: PathBuf,
    symlink: bool,
}

/// Lists every file and symbolic link under `directory`, without Git metadata and without following links.
fn list_files(root: &Path, directory: &Path, files: &mut Vec<Listed>) -> Result {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        // It is a file in a linked worktree and a submodule.
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !dunce::canonicalize(&path)?.starts_with(root) {
                return Err(Error::invalid(
                    "binary asset discovery must stay inside the repository",
                ));
            }
            list_files(root, &path, files)?;
        } else {
            files.push(Listed {
                name: globs::portable(path.strip_prefix(root).unwrap()),
                symlink: kind.is_symlink(),
                path,
            });
        }
    }
    Ok(())
}

impl AssetManifest {
    pub(super) fn lists(&self, sbom: &Sbom) -> bool {
        self.assets
            .iter()
            .any(|asset| asset.filename == sbom.filename() && asset.checksum == sbom.checksum())
    }

    pub(super) fn validate(&self, path: &Path) -> Result {
        crate::Release::new(
            &self.name,
            self.version.clone(),
            self.version.clone(),
            &self.commit,
            "2000/01/01",
        )?;
        if self.assets.is_empty()
            || !matches!(self.commit.len(), 40 | 64)
            || !self.commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(Error::invalid("invalid binary release identity"));
        }
        let parent = path
            .parent()
            .ok_or_else(|| Error::invalid("missing asset directory"))?;
        let mut names = BTreeSet::new();
        for asset in &self.assets {
            kept_by_github(&asset.filename)?;
            if matches!(
                asset.filename.as_str(),
                "release.json" | "execution.json" | "source-inputs.json"
            ) || asset.filename == format!("{}-{}.bundle", self.name, self.version)
                || asset.filename == format!("{}-{}.assets.json", self.name, self.version)
                || !names.insert(&asset.filename)
            {
                return Err(Error::invalid("invalid or duplicate binary asset filename"));
            }
            let bytes = regular(&parent.join(&asset.filename))?;
            if bytes.len() as u64 != asset.size || checksum(&bytes) != asset.checksum {
                return Err(Error::invalid("retained binary asset changed"));
            }
        }
        Ok(())
    }
}

impl Artifact {
    /// Opens a source-bound binary asset inventory, never a Cargo archive.
    pub fn open_assets(path: &Path) -> Result<Self> {
        let bytes = regular(path)?;
        let binary: AssetManifest = serde_json::from_slice(&bytes)?;
        binary.validate(path)?;
        if path.file_name().and_then(|name| name.to_str())
            != Some(format!("{}-{}.assets.json", binary.name, binary.version).as_str())
        {
            return Err(Error::invalid(
                "binary asset inventory filename differs from identity",
            ));
        }
        let artifact = Self {
            path: dunce::canonicalize(path)?,
            name: binary.name.clone(),
            version: binary.version.clone(),
            checksum: checksum(&bytes),
            upload_metadata: Value::Null,
            binary: Some(binary),
            sbom: None,
        };
        Ok(artifact)
    }

    pub fn is_binary(&self) -> bool {
        self.binary.is_some()
    }

    /// Single-read snapshots for publication, including the source identity inventory and the SBOM.
    pub fn asset_bytes(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let manifest = self.validated_bytes()?;
        let filename = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::invalid("invalid artifact filename"))?
            .to_owned();
        let mut assets = Vec::new();
        if let Some(binary) = &self.binary {
            for record in &binary.assets {
                let bytes = regular(&self.path.parent().unwrap().join(&record.filename))?;
                if checksum(&bytes) != record.checksum || bytes.len() as u64 != record.size {
                    return Err(Error::invalid("binary asset changed before publication"));
                }
                assets.push((record.filename.clone(), bytes));
            }
        } else if let Some(sbom) = &self.sbom {
            assets.push((sbom.filename().to_owned(), sbom.validated_bytes()?));
        }
        assets.push((filename, manifest));
        Ok(assets)
    }

    /// The assets that a container image pattern can select: not the inventory, and not `sbom`.
    pub(crate) fn image_candidates(&self, sbom: Option<&str>) -> Result<Vec<(String, Vec<u8>)>> {
        let mut assets = self.asset_bytes()?;
        assets.pop();
        assets.retain(|(filename, _)| Some(filename.as_str()) != sbom);
        Ok(assets)
    }
}

/// One explicit Cargo product, packaged and exercised by trusted project commands.
#[derive(Clone, Debug)]
pub struct BinaryPackage {
    package: CargoPackage,
    root: PathBuf,
    package_command: Option<Vec<String>>,
    check_command: Vec<String>,
    assets: Vec<Entry>,
    downloads: Vec<Download>,
    fetch: Option<Arc<dyn Fetch>>,
    sbom: Option<BinarySbom>,
}

#[derive(Clone, Debug)]
enum BinarySbom {
    Path(PathBuf),
    /// Generated, with the image files that each repository gets, by its name and patterns.
    Generated(GeneratedSbom, Vec<(String, Vec<String>)>),
}

impl BinaryPackage {
    /// `downloads` run before `package_command`, which is optional only when there are downloads.
    pub fn new(
        root: &Path,
        manifest: &Path,
        package_command: Option<Vec<String>>,
        check_command: Vec<String>,
        assets: Vec<String>,
        downloads: Vec<Download>,
        fetch: Option<Arc<dyn Fetch>>,
    ) -> Result<Self> {
        if assets.is_empty()
            || package_command.is_none() && downloads.is_empty()
            || package_command
                .iter()
                .chain([&check_command])
                .any(|argv| argv.first().is_none_or(String::is_empty))
        {
            return Err(Error::invalid(
                "binary releases require assets, an artifact-check-command, and a package-command or downloads",
            ));
        }
        if !downloads.is_empty() && fetch.is_none() {
            return Err(Error::invalid("downloads require a fetcher"));
        }
        let assets = Entry::all(&assets).map_err(|error| error.context("invalid assets"))?;
        let root = dunce::canonicalize(root)?;
        let package = CargoPackage::for_github_release(&root, manifest)?;
        Ok(Self {
            package,
            root,
            package_command,
            check_command,
            assets,
            downloads,
            fetch,
            sbom: None,
        })
    }

    /// Keeps the released version in memory, as [`CargoPackage::without_writing_version`] does.
    pub fn without_writing_version(mut self) -> Self {
        self.package = self.package.without_writing_version();
        self
    }

    /// Adds the SBOM that a hook, a download or `package_command` leaves at `path` to the assets.
    pub fn sbom(mut self, path: impl AsRef<Path>) -> Self {
        self.sbom = Some(BinarySbom::Path(self.root.join(path)));
        self
    }

    /// Generates the SBOM of the crate and of the images among the assets.
    ///
    /// `containers` has the name of each repository and the patterns of its image files.
    pub(crate) fn generated_sbom(
        mut self,
        source: &GeneratedSbom,
        containers: Vec<(String, Vec<String>)>,
    ) -> Self {
        self.sbom = Some(BinarySbom::Generated(
            source.in_directory(&self.root),
            containers,
        ));
        self
    }

    fn command(
        &self,
        argv: &[String],
        directory: &Path,
        epoch: Option<i64>,
        artifact: Option<&Artifact>,
    ) -> Result {
        let directory = directory
            .to_str()
            .ok_or_else(|| Error::invalid("non-UTF-8 asset directory"))?;
        let epoch = epoch.map(|epoch| epoch.to_string());
        let version = match artifact {
            Some(artifact) => artifact.version().to_string(),
            None => self.metadata()?.version.to_string(),
        };
        let commit = match artifact {
            Some(artifact) => artifact
                .vcs_commit()?
                .ok_or_else(|| Error::invalid("missing binary source commit"))?,
            None => crate::command::text(crate::command::run(
                &self.root,
                "git",
                &["rev-parse", "HEAD"],
            )?)?,
        };
        let mut env = vec![
            ("RCR_ASSET_DIRECTORY", directory),
            ("RCR_RELEASE_VERSION", version.as_str()),
            ("RCR_RELEASE_COMMIT", commit.as_str()),
        ];
        if let Some(epoch) = &epoch {
            env.push(("SOURCE_DATE_EPOCH", epoch));
        }
        let expanded: Vec<_> = argv[1..]
            .iter()
            .map(|arg| {
                arg.replace("{artifact-directory}", directory)
                    .replace("{release-version}", &version)
                    .replace("{release-commit}", &commit)
            })
            .collect();
        let args: Vec<_> = expanded.iter().map(String::as_str).collect();
        crate::command::run_with_env_and_remove(&self.root, &argv[0], &args, &env, &[])?;
        Ok(())
    }
}

impl PackageProject for BinaryPackage {
    fn builds_assets(&self) -> bool {
        true
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn metadata(&self) -> Result<PackageMetadata> {
        self.package.metadata()
    }
    fn set_version(&self, version: &Version) -> Result {
        self.package.set_version(version)
    }
    fn writes_version(&self) -> bool {
        self.package.writes_version()
    }
    fn artifact_filename(&self, name: &str, version: &Version) -> String {
        format!("{name}-{version}.assets.json")
    }
    fn open_artifact(&self, path: &Path) -> Result<Artifact> {
        Artifact::open_assets(path)
    }
    fn attach_sbom(&self, artifact: Artifact) -> Result<Artifact> {
        match &self.sbom {
            Some(BinarySbom::Path(path)) => artifact.with_sbom(sbom::filename(path)?),
            Some(BinarySbom::Generated(..)) => artifact.with_sbom(sbom::GENERATED),
            None => Ok(artifact),
        }
    }
    fn build(&self, directory: &Path, epoch: i64) -> Result<Artifact> {
        if epoch < 0 {
            return Err(Error::invalid("SOURCE_DATE_EPOCH cannot be negative"));
        }
        fs::create_dir_all(directory)?;
        let directory = dunce::canonicalize(directory)?;
        if let Some(fetch) = &self.fetch {
            crate::download::run(&self.root, &self.downloads, fetch.as_ref())?;
        }
        if let Some(package_command) = &self.package_command {
            self.command(package_command, &directory, Some(epoch), None)?;
        }
        let metadata = self.metadata()?;
        let commit = crate::command::text(crate::command::run(
            &self.root,
            "git",
            &["rev-parse", "HEAD"],
        )?)?;
        let mut files = Vec::new();
        list_files(&self.root, &self.root, &mut files)?;
        let names: Vec<_> = files.iter().map(|file| file.name.as_str()).collect();
        let matching = globs::select(&self.assets, &names).map_err(|pattern| {
            Error::invalid(format!("assets pattern {pattern} matches no file"))
        })?;
        let mut selected = BTreeSet::new();
        for file in &files {
            if !matching.contains(file.name.as_str()) {
                continue;
            }
            // Its target may be outside the project.
            if file.symlink {
                return Err(Error::invalid(format!(
                    "assets select {}, which is a symbolic link",
                    file.name
                )));
            }
            selected.insert(file.path.clone());
        }
        if let Some(BinarySbom::Path(sbom)) = &self.sbom {
            Sbom::open(sbom)?;
            selected.insert(sbom.clone());
        }
        let mut records = Vec::new();
        let inventory = self.artifact_filename(&metadata.name, &metadata.version);
        let mut names = BTreeSet::new();
        let mut retain = |filename: String, bytes: &[u8]| -> Result {
            kept_by_github(&filename)?;
            if filename == inventory
                || matches!(
                    filename.as_str(),
                    "release.json"
                        | "execution.json"
                        | "source-inputs.json"
                        | "attestation-subjects.txt"
                )
                || filename == format!("{}-{}.bundle", metadata.name, metadata.version)
                || !names.insert(filename.clone())
            {
                return Err(Error::invalid("binary assets have colliding filenames"));
            }
            let destination = directory.join(&filename);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)
            {
                Ok(mut file) => {
                    file.write_all(bytes)?;
                    file.sync_all()?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if regular(&destination)? != bytes {
                        return Err(Error::invalid(
                            "retained binary asset conflicts with packaged bytes",
                        ));
                    }
                }
                Err(error) => return Err(error.into()),
            }
            records.push(AssetRecord {
                filename,
                checksum: checksum(bytes),
                size: bytes.len() as u64,
            });
            Ok(())
        };
        let containers = match &self.sbom {
            Some(BinarySbom::Generated(_, containers)) => containers
                .iter()
                .map(|(name, patterns)| {
                    let files: Vec<_> = selected
                        .iter()
                        .filter_map(|path| path.file_name()?.to_str())
                        .collect();
                    let patterns = Entry::all(patterns)?;
                    Ok((
                        name,
                        crate::container::host::select(name, &patterns, &files)?,
                    ))
                })
                .collect::<Result<_>>()?,
            _ => Vec::new(),
        };
        let mut parts = Vec::new();
        for source in &selected {
            if !dunce::canonicalize(source)?.starts_with(&self.root) {
                return Err(Error::invalid(
                    "binary assets must stay inside the repository",
                ));
            }
            let filename = source
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| Error::invalid("non-UTF-8 asset filename"))?
                .to_owned();
            let bytes = regular(source)?;
            // Each repository that gets the file has its own image in the SBOM.
            for (name, _) in containers
                .iter()
                .filter(|(_, images)| images.contains(filename.as_str()))
            {
                parts.push(
                    sbom::cyclonedx::Part::image(name, &metadata.version, &bytes)
                        .map_err(|error| error.context(format!("describing {filename}")))?,
                );
            }
            retain(filename, &bytes)?;
        }
        if let Some(BinarySbom::Generated(source, _)) = &self.sbom {
            parts.extend(source.included()?);
            let bytes = sbom::cyclonedx::generate_release(
                &self.package.manifest,
                std::slice::from_ref(&metadata.name),
                Some(&metadata.version),
                &parts,
                epoch,
            )?;
            retain(sbom::GENERATED.to_owned(), &bytes)?;
            // Refuses one that is too large to attest.
            Sbom::open(&directory.join(sbom::GENERATED))?;
        }
        let manifest = AssetManifest {
            name: metadata.name,
            version: metadata.version,
            commit,
            assets: records,
        };
        let path = directory.join(inventory);
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Artifact::open_assets(&path)
    }
    fn verify_consumer(&self, artifact: &Artifact) -> Result {
        artifact.verify()?;
        self.command(
            &self.check_command,
            artifact.path().parent().unwrap(),
            None,
            Some(artifact),
        )?;
        artifact.verify()
    }
}

#[cfg(test)]
mod tests;
