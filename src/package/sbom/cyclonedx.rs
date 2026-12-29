//! A CycloneDX SBOM of released crates, from `cargo-cyclonedx`, and of what is released with them.

mod credentials;
mod include;

use super::*;
use crate::package::sbom;
use cargo_cyclonedx::SbomGenerator;
use cargo_cyclonedx::config::{SbomConfig, Target};
use cyclonedx_bom::models::bom::SpecVersion;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;

/// The times in seconds that an SBOM can have: the years 1970 to 9999.
const SOURCE_DATES: std::ops::RangeInclusive<i64> = 0..=253_402_300_799;

/// How the package URL of a crate on crates.io starts.
const PACKAGE_URL: &str = "pkg:cargo/";

/// Describes the crates `names`, of which the first names the release, all their dependencies, and `parts`.
///
/// The same commit gives the same bytes in any directory.
pub(crate) fn generate(
    manifest: &Path,
    names: &[String],
    parts: &[Part],
    source_date_epoch: i64,
) -> Result<Vec<u8>> {
    generate_release(manifest, names, None, parts, source_date_epoch)
}

/// Like [`generate`], but the first crate has `version`, whatever its manifest says.
pub(crate) fn generate_release(
    manifest: &Path,
    names: &[String],
    version: Option<&Version>,
    parts: &[Part],
    source_date_epoch: i64,
) -> Result<Vec<u8>> {
    check_source_date(std::env::var_os("SOURCE_DATE_EPOCH").as_deref())?;
    // Dependencies of every platform count, and Cargo may not have downloaded those of the others yet.
    let mut command = Command::new("cargo");
    command
        .current_dir(
            manifest
                .parent()
                .ok_or_else(|| Error::invalid("manifest has no parent"))?,
        )
        .args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(manifest);
    let output = run_cargo(&mut command, "Cargo dependency metadata for the SBOM")?;
    let config = SbomConfig {
        target: Some(Target::AllTargets),
        ..SbomConfig::empty_config()
    };
    let mut documents = BTreeMap::new();
    for generated in SbomGenerator::create_sboms(serde_json::from_slice(&output)?, &config)
        .map_err(|error| Error::invalid(format!("generating the SBOM: {error}")))?
    {
        if names.contains(&generated.package_name) {
            let mut bytes = Vec::new();
            generated
                .bom
                .output_as_json(&mut bytes, SpecVersion::V1_6)
                .map_err(|error| Error::invalid(format!("writing the SBOM: {error}")))?;
            let mut document: Value = serde_json::from_slice(&bytes)?;
            let resolved = Resolved::new(manifest, &document)?;
            keep_resolved(&mut document, &resolved);
            documents.insert(generated.package_name, document);
        }
    }
    let documents = names
        .iter()
        .map(|name| {
            documents
                .remove(name)
                .ok_or_else(|| Error::invalid(format!("the SBOM does not describe {name}")))
        })
        .collect::<Result<Vec<Value>>>()?;
    let mut document = merge(documents);
    let local = local_references(&serde_json::from_slice(&output)?)?;
    remove_local_paths(&mut document, &local);
    remove_credentials(&mut document);
    if let Some(version) = version {
        set_version(&mut document, version);
    }
    add_parts(&mut document, parts);
    let time = SOURCE_DATES
        .contains(&source_date_epoch)
        .then(|| chrono::DateTime::from_timestamp(source_date_epoch, 0))
        .flatten()
        .ok_or_else(|| Error::invalid("the release commit has an invalid time"))?;
    document["metadata"]["timestamp"] = time
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        .into();
    document
        .as_object_mut()
        .ok_or_else(|| Error::invalid("the SBOM is not an object"))?
        .remove("serialNumber");
    let serial = serial_number(&serde_json::to_vec(&document)?);
    document["serialNumber"] = serial.into();
    let mut bytes = serde_json::to_vec_pretty(&document)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// `cargo-cyclonedx` panics when the environment has a time that it cannot write, although rcr replaces that time.
fn check_source_date(value: Option<&OsStr>) -> Result {
    let valid = value.is_none_or(|value| {
        value
            .to_str()
            .and_then(|value| value.parse().ok())
            .is_some_and(|epoch| SOURCE_DATES.contains(&epoch))
    });
    if valid {
        return Ok(());
    }
    Err(Error::invalid(
        "SOURCE_DATE_EPOCH in the environment is not a time in seconds; unset it to generate the SBOM",
    ))
}

/// What a release has besides its crates: a container image or the contents of a file.
pub(crate) struct Part {
    /// The references of the components that the release depends on.
    roots: Vec<String>,
    components: Vec<Value>,
    dependencies: BTreeMap<String, BTreeSet<String>>,
}

impl Part {
    /// Reads the image in `file`, which a release of `version` publishes to `repository`.
    ///
    /// The image is a component, and so are its operating system and each of its packages.
    pub(crate) fn image(repository: &str, version: &Version, file: &[u8]) -> Result<Self> {
        let image = crate::container::archive::read(file)?;
        let mut platform = format!("{}/{}", image.os, image.architecture);
        if let Some(variant) = &image.variant {
            platform = format!("{platform}/{variant}");
        }
        let purl = format!(
            "pkg:oci/{}@{}?arch={}&repository_url={}",
            encode(repository.rsplit('/').next().unwrap_or(repository)),
            image.manifest()?.digest,
            encode(&image.architecture),
            encode(repository)
        );
        let component = json!({
            "type": "container",
            "bom-ref": purl,
            "name": repository,
            "version": version.to_string(),
            "description": format!("Container image for {platform}"),
            "purl": purl,
        });
        let mut contents = Vec::new();
        if let Some(system) = crate::container::packages::system(&image)? {
            let version = system.version.as_deref();
            // Scanners choose their vulnerability list by this name and version.
            let distribution = version.map_or_else(
                || system.id.clone(),
                |version| format!("{}-{version}", system.id),
            );
            let mut component = json!({
                "type": "operating-system",
                "bom-ref": format!("os/{distribution}"),
                "name": system.id,
            });
            if let Some(version) = version {
                component["version"] = version.into();
            }
            contents.push(component);
            for package in &system.packages {
                let mut purl = format!(
                    "pkg:{}/{}/{}@{}?arch={}&distro={}",
                    package.kind,
                    encode(&system.id),
                    // Package URLs of both kinds have lowercase names.
                    encode(&package.name.to_lowercase()),
                    encode(&package.version),
                    encode(&package.architecture),
                    encode(&distribution)
                );
                if let Some(source) = &package.source {
                    purl = format!("{purl}&upstream={}", encode(source));
                }
                let mut component = json!({
                    "type": "library",
                    "bom-ref": purl,
                    "name": package.name,
                    "version": package.version,
                    "purl": purl,
                });
                if let Some(license) = &package.license {
                    // A distribution does not promise a valid SPDX expression.
                    component["licenses"] = json!([{"license": {"name": license}}]);
                }
                contents.push(component);
            }
        }
        let name = reference(&component);
        let used = contents.iter().map(reference).collect();
        contents.push(component);
        Ok(Self {
            roots: vec![name.clone()],
            components: contents,
            dependencies: BTreeMap::from([(name, used)]),
        })
    }
}

/// Encodes a part of a package URL.
fn encode(part: &str) -> String {
    let mut encoded = String::new();
    for byte in part.bytes() {
        if byte.is_ascii_alphanumeric() || b".-_~:".contains(&byte) {
            encoded.push(byte.into());
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn reference(component: &Value) -> String {
    text(&component["bom-ref"])
}

/// Gives the main component, with its libraries and binaries, `version`.
fn set_version(document: &mut Value, version: &Version) {
    let main = &mut document["metadata"]["component"];
    let (name, previous) = package(main);
    let version = version.to_string();
    if previous == version {
        return;
    }
    let old = format!("{name}@{previous}");
    let new = format!("{name}@{version}");
    set_component_version(main, &version, &old, &new);
    rename_references(document, &old, &new);
}

fn set_component_version(component: &mut Value, version: &str, old: &str, new: &str) {
    if component.get("version").is_some() {
        component["version"] = version.into();
    }
    if let Some(Value::String(purl)) = component.get_mut("purl") {
        rename_package(purl, old, new);
    }
    if let Some(Value::Array(parts)) = component.get_mut("components") {
        for part in parts {
            set_component_version(part, version, old, new);
        }
    }
}

fn rename_references(value: &mut Value, old: &str, new: &str) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                match (name.as_str(), field) {
                    ("bom-ref" | "ref", Value::String(reference)) => {
                        rename_package(reference, old, new);
                    }
                    ("dependsOn", Value::Array(references)) => {
                        for reference in references {
                            if let Value::String(reference) = reference {
                                rename_package(reference, old, new);
                            }
                        }
                    }
                    (_, field) => rename_references(field, old, new),
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                rename_references(value, old, new);
            }
        }
        _ => {}
    }
}

/// Replaces the local package `old` at the start of a reference or package URL. The rest names a part of it.
fn rename_package(reference: &mut String, old: &str, new: &str) {
    let (prefix, rest) = match reference.strip_prefix(PACKAGE_URL) {
        Some(rest) => (PACKAGE_URL, rest),
        None => ("", reference.as_str()),
    };
    if let Some(rest) = rest.strip_prefix(old)
        && (rest.is_empty() || rest.starts_with(['#', '?', ' ']))
    {
        *reference = format!("{prefix}{new}{rest}");
    }
}

/// Adds the parts, on which the main component depends.
///
/// Images with the same package share its component.
fn add_parts(document: &mut Value, parts: &[Part]) {
    if parts.is_empty() {
        return;
    }
    let root = reference(&document["metadata"]["component"]);
    let mut components: BTreeMap<String, Value> = take_array(&mut document["components"])
        .into_iter()
        .map(|component| (reference(&component), component))
        .collect();
    let mut dependencies: BTreeMap<String, BTreeSet<String>> =
        take_array(&mut document["dependencies"])
            .into_iter()
            .map(|mut dependency| {
                let references = take_array(&mut dependency["dependsOn"]);
                (
                    text(&dependency["ref"]),
                    references.iter().map(text).collect(),
                )
            })
            .collect();
    for part in parts {
        dependencies
            .entry(root.clone())
            .or_default()
            .extend(part.roots.iter().cloned());
        for (name, used) in &part.dependencies {
            dependencies
                .entry(name.clone())
                .or_default()
                .extend(used.iter().cloned());
        }
        for component in &part.components {
            components.insert(reference(component), component.clone());
        }
    }
    document["components"] = components.into_values().collect();
    document["dependencies"] = dependencies_of(dependencies);
}

/// The name and version of a package.
type Package = (String, String);

/// What a build of a crate uses.
///
/// `cargo metadata` also enables the features that tests and other workspace crates ask for, and `cargo tree` does not.
struct Resolved {
    /// The dependencies of each package, with an entry for every package.
    dependencies: BTreeMap<Package, BTreeSet<Package>>,
    /// The packages that are not only used to build.
    required: BTreeSet<Package>,
}

impl Resolved {
    /// Resolves the crate that `document` describes.
    fn new(manifest: &Path, document: &Value) -> Result<Self> {
        let component = &document["metadata"]["component"];
        // The reference is the package ID, which is unique even if a dependency has the same name.
        let id = text(&component["bom-ref"]);
        let mut dependencies: BTreeMap<Package, BTreeSet<Package>> = BTreeMap::new();
        let mut parents: Vec<Package> = Vec::new();
        // Cargo lists the dependencies of a package once, where it first appears.
        for (depth, package) in dependency_tree(manifest, &id, "normal,build")? {
            parents.truncate(depth);
            if let Some(parent) = parents.last() {
                dependencies
                    .entry(parent.clone())
                    .or_default()
                    .insert(package.clone());
            }
            dependencies.entry(package.clone()).or_default();
            parents.push(package);
        }
        if !dependencies.contains_key(&package(component)) {
            return Err(Error::invalid(format!(
                "the Cargo dependency tree does not list {}",
                text(&component["name"])
            )));
        }
        let required = dependency_tree(manifest, &id, "normal")?
            .into_iter()
            .map(|(_, package)| package)
            .collect();
        Ok(Self {
            dependencies,
            required,
        })
    }
}

/// Lists the package `id` and its dependencies of the kinds `edges`, each with its depth.
fn dependency_tree(manifest: &Path, id: &str, edges: &str) -> Result<Vec<(usize, Package)>> {
    let mut command = Command::new("cargo");
    command
        .current_dir(
            manifest
                .parent()
                .ok_or_else(|| Error::invalid("manifest has no parent"))?,
        )
        .args(["tree", "--locked", "--edges", edges, "--target", "all"])
        .args(["--prefix", "depth", "--format", " {p}", "--color", "never"])
        .args(["--package", id, "--manifest-path"])
        .arg(manifest);
    let output = run_cargo(&mut command, "Cargo dependency tree for the SBOM")?;
    String::from_utf8_lossy(&output)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut words = line.split(' ');
            let depth = words.next().and_then(|depth| depth.parse().ok());
            let name = words.next();
            let version = words.next().and_then(|version| version.strip_prefix('v'));
            match (depth, name, version) {
                (Some(depth), Some(name), Some(version)) => {
                    Ok((depth, (name.to_owned(), version.to_owned())))
                }
                _ => Err(Error::invalid(
                    "the Cargo dependency tree has an unknown format",
                )),
            }
        })
        .collect()
}

/// Keeps only the components and dependencies that are in `resolved`.
fn keep_resolved(document: &mut Value, resolved: &Resolved) {
    let mut components = take_array(&mut document["components"]);
    components.retain(|component| resolved.dependencies.contains_key(&package(component)));
    let packages: BTreeMap<String, Package> = components
        .iter()
        .chain([&document["metadata"]["component"]])
        .map(|component| (text(&component["bom-ref"]), package(component)))
        .collect();
    for component in &mut components {
        let required = resolved.required.contains(&package(component));
        component["scope"] = if required { "required" } else { "excluded" }.into();
    }
    document["components"] = components.into();
    let mut dependencies = take_array(&mut document["dependencies"]);
    dependencies.retain(|dependency| packages.contains_key(&text(&dependency["ref"])));
    for dependency in &mut dependencies {
        let used = &resolved.dependencies[&packages[&text(&dependency["ref"])]];
        if let Some(references) = dependency["dependsOn"].as_array_mut() {
            references.retain(|reference| {
                packages
                    .get(&text(reference))
                    .is_some_and(|package| used.contains(package))
            });
        }
    }
    document["dependencies"] = dependencies.into();
}

fn package(component: &Value) -> Package {
    (text(&component["name"]), text(&component["version"]))
}

fn take_array(value: &mut Value) -> Vec<Value> {
    match value.take() {
        Value::Array(values) => values,
        _ => Vec::new(),
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// Adds the crates and dependencies of the other documents to the first one.
fn merge(mut documents: Vec<Value>) -> Value {
    let mut merged = documents.remove(0);
    let root = text(&merged["metadata"]["component"]["bom-ref"]);
    let mut components = BTreeMap::new();
    let mut dependencies: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut released = Vec::new();
    let mut add = |document: &mut Value| {
        for component in take_array(&mut document["components"]) {
            let reference = text(&component["bom-ref"]);
            // A dependency that one crate needs at run time is required, even if another only builds with it.
            if reference != root
                && (component["scope"] == "required" || !components.contains_key(&reference))
            {
                components.insert(reference, component);
            }
        }
        for mut dependency in take_array(&mut document["dependencies"]) {
            // Each crate can enable other features of a dependency, and so other dependencies of it.
            dependencies
                .entry(text(&dependency["ref"]))
                .or_default()
                .extend(take_array(&mut dependency["dependsOn"]).iter().map(text));
        }
    };
    add(&mut merged);
    for mut document in documents {
        released.push(document["metadata"]["component"].take());
        add(&mut document);
    }
    // The document of a released crate describes it best, with its library and binaries.
    for component in released {
        components.insert(text(&component["bom-ref"]), component);
    }
    merged["components"] = components.into_values().collect();
    merged["dependencies"] = dependencies_of(dependencies);
    merged
}

fn dependencies_of(dependencies: BTreeMap<String, BTreeSet<String>>) -> Value {
    dependencies
        .into_iter()
        .map(|(reference, references)| {
            if references.is_empty() {
                json!({"ref": reference})
            } else {
                json!({"ref": reference, "dependsOn": references})
            }
        })
        .collect()
}

/// Maps the ID of each package without a registry or Git source, which contains its path, to another reference.
///
/// That is the package URL of a crate that may be published to crates.io. Such a URL means crates.io, where another crate
/// can have the name of one that is never published, so that one has only its name and version.
fn local_references(metadata: &Value) -> Result<BTreeMap<String, String>> {
    metadata["packages"]
        .as_array()
        .ok_or_else(|| Error::invalid("missing workspace packages"))?
        .iter()
        .filter(|package| package["source"].is_null())
        .map(|package| {
            let registry = if validate_publish(package).is_ok() {
                PACKAGE_URL
            } else {
                ""
            };
            Ok((
                required_string(package, "id")?.to_owned(),
                format!(
                    "{registry}{}@{}",
                    required_string(package, "name")?,
                    required_string(package, "version")?
                ),
            ))
        })
        .collect()
}

/// Replaces checkout paths, which differ between machines and mean nothing to a reader of the SBOM.
///
/// Crates that are never published to crates.io, with their libraries and binaries, lose their package URL.
fn remove_local_paths(value: &mut Value, local: &BTreeMap<String, String>) {
    match value {
        Value::Object(fields) => {
            let unpublished = fields
                .get("bom-ref")
                .and_then(Value::as_str)
                .and_then(|reference| local.get(package_id(reference)))
                .is_some_and(|name| !name.starts_with(PACKAGE_URL));
            if unpublished {
                fields.remove("purl");
            }
            for (name, field) in fields {
                match (name.as_str(), field) {
                    ("bom-ref" | "ref", Value::String(reference)) => rename(reference, local),
                    ("dependsOn", Value::Array(references)) => {
                        for reference in references {
                            if let Value::String(reference) = reference {
                                rename(reference, local);
                            }
                        }
                    }
                    ("purl", Value::String(purl)) => {
                        // Only a local package has a file URL. The path inside the package follows `#`.
                        if let Some((package, rest)) = purl.split_once("?download_url=file:") {
                            *purl = match rest.split_once('#') {
                                Some((_, path)) => format!("{package}#{path}"),
                                None => package.to_owned(),
                            };
                        }
                    }
                    (_, field) => remove_local_paths(field, local),
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                remove_local_paths(value, local);
            }
        }
        _ => {}
    }
}

/// Removes user names, passwords and queries from the URLs of Git and registry sources, because the SBOM is public.
fn remove_credentials(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                match (name.as_str(), field) {
                    ("bom-ref" | "ref" | "purl" | "url", Value::String(url)) => {
                        *url = without_credentials(url);
                    }
                    ("dependsOn", Value::Array(references)) => {
                        for reference in references {
                            if let Value::String(reference) = reference {
                                *reference = without_credentials(reference);
                            }
                        }
                    }
                    (_, field) => remove_credentials(field),
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(remove_credentials),
        _ => {}
    }
}

/// Removes what comes before the host in a URL, also in one that a package URL contains in encoded form.
///
/// Also removes the query of a source, but not the one of a web page, such as the home page of a crate.
fn without_credentials(url: &str) -> String {
    let encoded = url.starts_with("pkg:");
    // The package URL library leaves some of these characters as they are.
    let (starts, ends, separators): (&[&str], &[&str], &[&str]) = if encoded {
        (
            &["%2F%2F", "//"],
            &["%2F", "/", "%3F", "?", "%23", "#", "&"],
            &["%40", "@"],
        )
    } else {
        (&["://"], &["/", "?", "#"], &["@"])
    };
    let Some(start) = starts
        .iter()
        .filter_map(|start| url.find(start).map(|index| index + start.len()))
        .min()
    else {
        return url.to_owned();
    };
    let end = ends
        .iter()
        .filter_map(|end| url[start..].find(end))
        .min()
        .map_or(url.len(), |index| start + index);
    let host = separators
        .iter()
        .filter_map(|separator| {
            url[start..end]
                .rfind(separator)
                .map(|index| start + index + separator.len())
        })
        .max()
        .unwrap_or(start);
    let (scheme, address) = (&url[..start], &url[host..]);
    if encoded {
        // The URL ends at the next qualifier or at the path inside the package.
        let end = address.find(['&', '#']).unwrap_or(address.len());
        let query = ["%3F", "?"]
            .iter()
            .filter_map(|mark| address[..end].find(mark))
            .min()
            .unwrap_or(end);
        format!("{scheme}{}{}", &address[..query], &address[end..])
    } else if ["git+", "registry+", "sparse+"]
        .iter()
        .any(|kind| scheme.starts_with(kind))
    {
        format!("{scheme}{}", without_query(address))
    } else {
        format!("{scheme}{address}")
    }
}

/// The package ID in a reference. The library and binaries of a package add ` bin-target-` and a number to it.
fn package_id(reference: &str) -> &str {
    reference.split(" bin-target-").next().unwrap_or_default()
}

fn rename(reference: &mut String, local: &BTreeMap<String, String>) {
    let id = package_id(reference);
    if let Some(name) = local.get(id) {
        *reference = format!("{name}{}", &reference[id.len()..]);
    }
}

/// A UUID of version 8, which RFC 9562 leaves to the application, from the contents of the document.
fn serial_number(contents: &[u8]) -> String {
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&Sha256::digest(contents)[..16]);
    bytes[6] = bytes[6] & 0x0f | 0x80;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &digits[..8],
        &digits[8..12],
        &digits[12..16],
        &digits[16..20],
        &digits[20..]
    )
}

#[cfg(test)]
mod tests;
