//! CycloneDX files of the project, whose components a generated SBOM lists too.

use super::*;

/// Earlier versions allow unknown fields, which are not valid in the generated document.
const VERSIONS: [&str; 3] = ["1.4", "1.5", "1.6"];

/// What a file can have. Anything else would be missing from the generated document.
///
/// Annotations are comments. The ones of cdxgen describe the file and have the current time.
const FIELDS: [&str; 9] = [
    "$schema",
    "bomFormat",
    "specVersion",
    "serialNumber",
    "version",
    "metadata",
    "annotations",
    "components",
    "dependencies",
];

impl Part {
    /// Reads what the CycloneDX file at `path` lists.
    pub(crate) fn file(path: &Path) -> Result<Self> {
        let part = || {
            let document = serde_json::from_slice(&sbom::read(path)?)
                .map_err(|error| Error::invalid(format!("it is not JSON: {error}")))?;
            of_document(sbom::filename(path)?, document)
        };
        part().map_err(|error| {
            error.context(format!(
                "including {} in the generated SBOM",
                path.display()
            ))
        })
    }
}

/// Takes the components and dependencies of `document`, with references that start with the name of its file.
///
/// The rest of its metadata is left out, because it describes the file, and most tools change it with each run.
fn of_document(file: &str, mut document: Value) -> Result<Part> {
    let version = document["specVersion"].as_str();
    if document["bomFormat"] != "CycloneDX" || !version.is_some_and(|it| VERSIONS.contains(&it)) {
        let mut version = document["specVersion"].clone();
        remove_all_credentials(&mut version, "specVersion")?;
        return Err(Error::invalid(format!(
            "it must be CycloneDX JSON of a version from 1.4 to 1.6, and its specVersion is {version}"
        )));
    }
    for (name, field) in document.as_object().into_iter().flatten() {
        let empty = field.is_null()
            || field.as_array().is_some_and(Vec::is_empty)
            || field.as_object().is_some_and(serde_json::Map::is_empty);
        if !empty && !FIELDS.contains(&name.as_str()) {
            check_name(name, "the document")?;
            return Err(Error::invalid(format!(
                "it has {name}, and rcr includes only components and their dependencies"
            )));
        }
    }
    let mut dependencies = list(&mut document, "dependencies")?;
    let mut components = list(&mut document, "components")?;
    let main = document
        .pointer_mut("/metadata/component")
        .map(Value::take)
        .filter(|component| !component.is_null());
    let has_main = main.is_some();
    // The format does not require a reference.
    let places = (0..components.len()).map(|index| format!("/components/{index}"));
    let places: Vec<_> = main
        .iter()
        .map(|_| "/metadata/component".to_owned())
        .chain(places)
        .collect();
    components.splice(0..0, main);
    if components.is_empty() {
        return Err(Error::invalid("it lists no components"));
    }
    for (component, place) in components.iter_mut().zip(places) {
        remove_unpublished(component);
        remove_all_credentials(component, &place)?;
        if ["type", "name"]
            .iter()
            .any(|field| text(&component[*field]).is_empty())
        {
            return Err(Error::invalid("it has a component without a type or name"));
        }
        if component["bom-ref"].is_null() {
            component["bom-ref"] = place.into();
        }
    }
    let mut components = without_copies(components)?;
    let mut known = BTreeSet::new();
    for component in &mut components {
        prefix_references(component, file, &mut known)?;
    }
    let mut part = Part {
        roots: Vec::new(),
        components,
        dependencies: BTreeMap::new(),
    };
    // Without a main component, nothing says which of them the others belong to.
    let roots = if has_main { 1 } else { part.components.len() };
    part.roots
        .extend(part.components[..roots].iter().map(reference));
    let resolve = |value: &Value| {
        let name = prefixed(file, &text(value));
        if known.contains(&name) {
            return Ok(name);
        }
        Err(Error::invalid(format!(
            "its dependencies name {value}, which is none of its components"
        )))
    };
    for (index, dependency) in dependencies.iter_mut().enumerate() {
        remove_all_credentials(dependency, &format!("/dependencies/{index}"))?;
        if !list(dependency, "provides")?.is_empty() {
            return Err(cryptographic_assets());
        }
        let used = list(dependency, "dependsOn")?
            .iter()
            .map(resolve)
            .collect::<Result<Vec<_>>>()?;
        part.dependencies
            .entry(resolve(&dependency["ref"])?)
            .or_default()
            .extend(used);
    }
    Ok(part)
}

/// Merges the components that are the same package.
///
/// npm before 11.1 lists a package once for each directory it is installed in, always with the same reference.
fn without_copies(components: Vec<Value>) -> Result<Vec<Value>> {
    let same = |one: &Value, other: &Value| {
        ["bom-ref", "type", "group", "name", "version", "purl"]
            .iter()
            .all(|field| one[*field] == other[*field])
    };
    let mut merged: Vec<Value> = Vec::new();
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    for component in components {
        let place = *places.entry(reference(&component)).or_insert(merged.len());
        match merged.get_mut(place) {
            Some(first) if same(first, &component) => {
                let private = |it: &Value| it.as_object().is_some_and(is_private);
                if private(first) != private(&component) {
                    return Err(Error::invalid(format!(
                        "it lists {} both as a private package and as a public one; rename the private package",
                        component["bom-ref"]
                    )));
                }
                merge(first, component);
            }
            _ => merged.push(component),
        }
    }
    Ok(merged)
}

/// Adds what only `copy` has to `component`.
fn merge(component: &mut Value, copy: Value) {
    let scopes = [&*component, &copy].map(|it| it["scope"].as_str().unwrap_or("required"));
    // A package that is required in one place is required.
    let scope = ["required", "optional"]
        .into_iter()
        .find(|scope| scopes.contains(scope));
    if let Some(scope) = scope.filter(|_| scopes[0] != scopes[1]) {
        component["scope"] = scope.into();
    }
    let (Value::Object(fields), Value::Object(others)) = (component, copy) else {
        return;
    };
    for (name, other) in others {
        match (fields.get_mut(&name), other) {
            (Some(Value::Array(values)), Value::Array(others)) => {
                for other in others {
                    if !values.contains(&other) {
                        values.push(other);
                    }
                }
            }
            (Some(_), _) => {}
            (None, other) => {
                if name != "scope" {
                    fields.insert(name, other);
                }
            }
        }
    }
}

/// Removes the fields of a component, and of those inside it, that are not published.
fn remove_unpublished(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            // It says where a scanner found the component, with paths of that machine.
            fields.remove("evidence");
            // It signs the references, which change.
            fields.remove("signature");
            fields.values_mut().for_each(remove_unpublished);
        }
        Value::Array(values) => values.iter_mut().for_each(remove_unpublished),
        _ => {}
    }
}

/// Removes user names and passwords from every URL, also inside other text and in the qualifiers of package URLs.
///
/// The error has only the `place` of the component or dependency, because a URL would show the password.
fn remove_all_credentials(value: &mut Value, place: &str) -> Result {
    match value {
        Value::Object(fields) => fields.iter_mut().try_for_each(|(name, field)| {
            check_name(name, place)?;
            remove_all_credentials(field, place)
        }),
        Value::Array(values) => values
            .iter_mut()
            .try_for_each(|value| remove_all_credentials(value, place)),
        Value::String(text) => {
            *text = credentials::removed(text).ok_or_else(|| {
                Error::invalid(format!(
                    "{place} has a URL in which a password cannot be told from the rest; remove or correct the URL in the file"
                ))
            })?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Refuses a field whose name has a URL with a password, because two fields could get the same name without it.
fn check_name(name: &str, place: &str) -> Result {
    if credentials::removed(name).is_some_and(|clean| clean == name) {
        return Ok(());
    }
    Err(Error::invalid(format!(
        "{place} has a field whose name is a URL with a user name or password; remove it from the file"
    )))
}

/// Takes the list `field` of `object`, which can be missing.
fn list(object: &mut Value, field: &str) -> Result<Vec<Value>> {
    match object.get_mut(field).map(Value::take) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(values)) => Ok(values),
        Some(_) => Err(Error::invalid(format!("its {field} are not a list"))),
    }
}

/// They refer to each other in many fields.
fn cryptographic_assets() -> Error {
    Error::invalid("it lists cryptographic assets, which rcr does not include")
}

fn prefixed(file: &str, reference: &str) -> String {
    format!("{file}#{reference}")
}

/// Whether npm refuses to publish the package, so that its package URL would mean another one in the registry.
///
/// The package URL of a Git dependency has the repository, so it is right for a private package too.
fn is_private(component: &serde_json::Map<String, Value>) -> bool {
    let git = |purl: &Value| text(purl).contains("vcs_url=");
    let marked = |property: &Value| {
        property["name"] == "cdx:npm:package:private" && property["value"] == "true"
    };
    !component.get("purl").is_some_and(git)
        && component
            .get("properties")
            .and_then(Value::as_array)
            .is_some_and(|properties| properties.iter().any(marked))
}

/// Makes the references in a component unique among all files, and adds them to `known`.
fn prefix_references(value: &mut Value, file: &str, known: &mut BTreeSet<String>) -> Result {
    match value {
        Value::Object(fields) => {
            if is_private(fields) {
                fields.remove("purl");
            }
            if fields.contains_key("cryptoProperties") {
                return Err(cryptographic_assets());
            }
            for (name, field) in fields {
                // Version 1.6 allows an expression only alone.
                if let ("licenses", Some(licenses)) = (name.as_str(), field.as_array())
                    && licenses.len() > 1
                    && licenses.iter().any(|it| !it["expression"].is_null())
                {
                    return Err(Error::invalid(
                        "it has a component with a license expression and other licenses; join them in one expression",
                    ));
                }
                // The data of a machine learning model.
                if name == "ref" {
                    return Err(Error::invalid(format!(
                        "it has a component that refers to {field}, and rcr includes only references in dependencies"
                    )));
                }
                if name != "bom-ref" {
                    prefix_references(field, file, known)?;
                    continue;
                }
                if text(field).is_empty() {
                    return Err(Error::invalid(format!(
                        "it has the bom-ref {field}, which must be text"
                    )));
                }
                let name = prefixed(file, &text(field));
                if !known.insert(name.clone()) {
                    return Err(Error::invalid(format!(
                        "two of its components have the bom-ref {field}"
                    )));
                }
                *field = name.into();
            }
        }
        Value::Array(values) => {
            for value in values {
                prefix_references(value, file, known)?;
            }
        }
        _ => {}
    }
    Ok(())
}
