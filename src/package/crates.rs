//! Workspace members released together with one shared version.

use super::*;

/// The `manifest` package and the workspace members listed in `crates`, released with one version.
///
/// The manifest package names the release and its tag. Every crate gets the release version,
/// is packaged in one Cargo invocation, and is published in dependency order.
pub struct CrateSet {
    primary: CargoPackage,
    members: Vec<CargoPackage>,
}

impl CrateSet {
    /// Selects the workspace members named in `crates` beside the `primary` package.
    pub fn new(primary: CargoPackage, crates: &[String]) -> Result<Self> {
        let (all, package) = primary.cargo_metadata()?;
        let name = required_string(&package, "name")?;
        let mut seen = BTreeSet::new();
        let mut members = Vec::new();
        for selected in crates {
            if selected == name {
                return Err(Error::invalid(format!(
                    "crates lists {selected}, the manifest package; list only the other crates"
                )));
            }
            if !seen.insert(selected) {
                return Err(Error::invalid(format!("crates lists {selected} twice")));
            }
            let manifest = all["packages"]
                .as_array()
                .ok_or_else(|| Error::invalid("missing workspace packages"))?
                .iter()
                .find(|member| member["name"].as_str() == Some(selected.as_str()))
                .ok_or_else(|| {
                    Error::invalid(format!(
                        "crates lists {selected}, which is not a workspace member"
                    ))
                })?;
            members.push(CargoPackage::from_manifest(required_string(
                manifest,
                "manifest_path",
            )?)?);
        }
        let set = Self { primary, members };
        set.shared_version()?;
        Ok(set)
    }

    fn shared_version(&self) -> Result<PackageMetadata> {
        let primary = self.primary.metadata()?;
        for member in &self.members {
            let metadata = member.metadata()?;
            if metadata.version != primary.version {
                return Err(Error::invalid(format!(
                    "crates share the version of {}: {} is {}, not {}",
                    primary.name, metadata.name, metadata.version, primary.version
                )));
            }
        }
        Ok(primary)
    }

    fn names(&self) -> Result<Vec<String>> {
        let mut names = vec![self.primary.metadata()?.name];
        for member in &self.members {
            names.push(member.metadata()?.name);
        }
        Ok(names)
    }

    fn package(&self, name: &str) -> Result<&CargoPackage> {
        for package in std::iter::once(&self.primary).chain(&self.members) {
            if package.metadata()?.name == name {
                return Ok(package);
            }
        }
        Err(Error::invalid(format!(
            "{name} is not a crate of this release"
        )))
    }
}

impl PackageProject for CrateSet {
    fn root(&self) -> &Path {
        self.primary.root()
    }

    fn metadata(&self) -> Result<PackageMetadata> {
        self.shared_version()
    }

    fn retain_sbom(
        &self,
        archive: &Path,
        provided: Option<&Path>,
        source_date_epoch: i64,
    ) -> Result {
        self.primary
            .retain_sbom_of(|| self.names(), archive, provided, source_date_epoch)
    }

    fn attach_sbom(&self, artifact: Artifact) -> Result<Artifact> {
        self.primary.attach_sbom(artifact)
    }

    fn writes_version(&self) -> bool {
        self.primary.writes_version()
    }

    fn set_version(&self, version: &Version) -> Result {
        self.shared_version()?;
        if !self.writes_version() {
            // The other crates have the same version.
            return self.primary.set_version(version);
        }
        for package in std::iter::once(&self.primary).chain(&self.members) {
            package.set_version(version)?;
        }
        Ok(())
    }

    fn build(&self, directory: &Path, source_date_epoch: i64) -> Result<Artifact> {
        self.shared_version()?;
        let mut artifacts =
            self.primary
                .build_packages(&self.names()?, directory, source_date_epoch)?;
        Ok(artifacts.remove(0))
    }

    /// Another crate of the release is not in any registry yet, so a crate that depends on one
    /// has no isolated consumer check; Cargo's own packaging already compiled it against the others.
    fn verify_consumer(&self, artifact: &Artifact) -> Result {
        let names = self.names()?;
        if dependency_names(artifact, false)?
            .iter()
            .any(|dependency| names.contains(dependency))
        {
            eprintln!(
                "Skipped the isolated consumer check of {}: it depends on another crate of this release.",
                artifact.name()
            );
            return artifact.verify();
        }
        self.package(artifact.name())?.verify_consumer(artifact)
    }

    fn audit_contents(&self, artifact: &Artifact, commit: &str) -> Result {
        self.package(artifact.name())?.audit(artifact, commit)
    }

    fn allows_generated_files(&self) -> bool {
        self.primary.allows_generated_files()
    }

    fn companions(&self, directory: &Path, version: &Version) -> Result<Vec<Artifact>> {
        self.members
            .iter()
            .map(|member| {
                let name = member.metadata()?.name;
                let path = directory.join(format!("{name}-{version}.crate"));
                if !path.is_file() {
                    return Err(Error::invalid(format!(
                        "the retained archive of {name} {version} is missing"
                    )));
                }
                let artifact = Artifact::open(&path)?;
                if artifact.name() != name || artifact.version() != version {
                    return Err(Error::invalid(format!(
                        "the retained archive of {name} has another identity"
                    )));
                }
                Ok(artifact)
            })
            .collect()
    }
}

/// The package names of the archive's dependencies, with or without its dev-dependencies.
fn dependency_names(artifact: &Artifact, development: bool) -> Result<BTreeSet<String>> {
    artifact.upload_metadata()["deps"]
        .as_array()
        .ok_or_else(|| Error::invalid("archive metadata has no dependency list"))?
        .iter()
        .filter(|dependency| development || dependency["kind"] != "dev")
        .map(|dependency| {
            dependency["name"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::invalid("archive dependency has no name"))
        })
        .collect()
}

/// Orders the crates of one release so that every crate follows the crates it depends on.
///
/// crates.io rejects a crate whose dependency it doesn't know yet, so the order is also the
/// publication order. A versioned dev-dependency stays in the published manifest, so it counts.
/// Ties keep the given order. A dependency cycle among the crates fails.
pub fn publication_order(artifacts: Vec<Artifact>) -> Result<Vec<Artifact>> {
    let dependencies = artifacts
        .iter()
        .map(|artifact| {
            Ok((
                artifact.name().to_owned(),
                dependency_names(artifact, true)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let order = dependency_order(&dependencies)?;
    let mut artifacts: Vec<_> = artifacts.into_iter().map(Some).collect();
    Ok(order
        .into_iter()
        .map(|index| artifacts[index].take().unwrap())
        .collect())
}

/// Indexes of `crates`, each a name and its dependency names, with every crate after its dependencies.
fn dependency_order(crates: &[(String, BTreeSet<String>)]) -> Result<Vec<usize>> {
    let names: BTreeSet<&str> = crates.iter().map(|(name, _)| name.as_str()).collect();
    let mut ordered: Vec<usize> = Vec::new();
    let mut done = BTreeSet::new();
    while ordered.len() < crates.len() {
        let next = (0..crates.len()).find(|index| {
            let (name, dependencies) = &crates[*index];
            !done.contains(name.as_str())
                && dependencies.iter().all(|dependency| {
                    dependency == name
                        || !names.contains(dependency.as_str())
                        || done.contains(dependency.as_str())
                })
        });
        let Some(index) = next else {
            let pending: Vec<_> = crates
                .iter()
                .map(|(name, _)| name.as_str())
                .filter(|name| !done.contains(name))
                .collect();
            return Err(Error::invalid(format!(
                "the crates of this release depend on each other in a cycle: {}",
                pending.join(", ")
            )));
        };
        done.insert(crates[index].0.as_str());
        ordered.push(index);
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests;
