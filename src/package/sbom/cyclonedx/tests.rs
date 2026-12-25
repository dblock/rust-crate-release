use super::*;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// A workspace whose registry dependencies are vendored, so that Cargo contacts no registry.
///
/// `widget` depends on `core` and `leaf`, builds with `tool`, and tests with `checker`. `core` depends on `tool`.
/// `leaf` has optional dependencies: only the tests of `widget` enable `extra`, and only `private` enables `other`.
fn workspace(root: &Path) -> Result<PathBuf> {
    let write = |path: &str, contents: &str| -> Result {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        Ok(fs::write(path, contents)?)
    };
    let package = |name: &str, version: &str, rest: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\nlicense = \"MIT\"\n{rest}"
        )
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"widget\", \"private\"]\nresolver = \"3\"\n",
    )?;
    write(
        ".cargo/config.toml",
        "[source.crates-io]\nreplace-with = \"vendored\"\n\n[source.vendored]\ndirectory = \"vendor\"\n",
    )?;
    write(
        "widget/Cargo.toml",
        &package(
            "widget",
            "1.2.0+build",
            "\n[dependencies]\ncore-fixture = { path = \"../core\", version = \"1.2.0\" }\nleaf = \"1\"\n\n[build-dependencies]\ntool = \"1\"\n\n[dev-dependencies]\nchecker = \"1\"\nleaf = { version = \"1\", features = [\"extra\"] }\n",
        ),
    )?;
    write("widget/src/lib.rs", "")?;
    write("widget/src/main.rs", "fn main() {}\n")?;
    write(
        "core/Cargo.toml",
        &package("core-fixture", "1.2.0", "\n[dependencies]\ntool = \"1\"\n"),
    )?;
    write("core/src/lib.rs", "")?;
    write(
        "private/Cargo.toml",
        &package(
            "private",
            "0.0.0",
            "\n[dependencies]\nleaf = { version = \"1\", features = [\"other\"] }\n",
        ),
    )?;
    write("private/src/lib.rs", "")?;
    let mut lock = String::from(
        "version = 4\n\n[[package]]\nname = \"core-fixture\"\nversion = \"1.2.0\"\ndependencies = [\n \"tool\",\n]\n\n[[package]]\nname = \"private\"\nversion = \"0.0.0\"\ndependencies = [\n \"leaf\",\n]\n\n[[package]]\nname = \"widget\"\nversion = \"1.2.0+build\"\ndependencies = [\n \"checker\",\n \"core-fixture\",\n \"leaf\",\n \"tool\",\n]\n",
    );
    for name in ["checker", "extra", "leaf", "other", "tool"] {
        let checksum = checksum(name.as_bytes());
        write(
            &format!("vendor/{name}/Cargo.toml"),
            &package(
                name,
                "1.0.0",
                match name {
                    "leaf" => {
                        "\n[dependencies]\nextra = { version = \"1\", optional = true }\nother = { version = \"1\", optional = true }\n"
                    }
                    _ => "",
                },
            ),
        )?;
        write(&format!("vendor/{name}/src/lib.rs"), "")?;
        write(
            &format!("vendor/{name}/.cargo-checksum.json"),
            &format!("{{\"files\":{{}},\"package\":\"{checksum}\"}}"),
        )?;
        lock.push_str(&format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\nsource = \"{REGISTRY}\"\nchecksum = \"{checksum}\"\n{}",
            match name {
                "leaf" => "dependencies = [\n \"extra\",\n \"other\",\n]\n",
                _ => "",
            }
        ));
    }
    write("Cargo.lock", &lock)?;
    Ok(root.join("widget/Cargo.toml"))
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn scopes(document: &Value) -> Vec<(&str, &str)> {
    document["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|component| {
            (
                component["name"].as_str().unwrap(),
                component["scope"].as_str().unwrap(),
            )
        })
        .collect()
}

fn depends_on(document: &Value, name: &str) -> Vec<String> {
    document["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| text(&dependency["ref"]).ends_with(&format!("#{name}@1.0.0")))
        .and_then(|dependency| dependency["dependsOn"].as_array())
        .into_iter()
        .flatten()
        .map(text)
        .collect()
}

#[test]
fn a_feature_that_only_tests_enable_adds_no_dependency() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = dunce::canonicalize(temporary.path())?;
    let manifest = workspace(&root)?;
    // The build script uses `extra`, which `leaf` uses only in tests.
    let source = fs::read_to_string(&manifest)?;
    fs::write(
        &manifest,
        source.replace(
            "[build-dependencies]\n",
            "[build-dependencies]\nextra = \"1\"\n",
        ),
    )?;
    let lock = root.join("Cargo.lock");
    let source = fs::read_to_string(&lock)?;
    fs::write(
        &lock,
        source.replace(
            " \"core-fixture\",\n \"leaf\"",
            " \"core-fixture\",\n \"extra\",\n \"leaf\"",
        ),
    )?;
    let document: Value =
        serde_json::from_slice(&generate(&manifest, &names(&["widget"]), &[], 1)?)?;
    assert_eq!(
        scopes(&document),
        [
            ("core-fixture", "required"),
            ("extra", "excluded"),
            ("leaf", "required"),
            ("tool", "required")
        ]
    );
    assert!(depends_on(&document, "leaf").is_empty());
    Ok(())
}

#[test]
fn a_generated_sbom_describes_the_crate_and_depends_only_on_the_commit() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = dunce::canonicalize(temporary.path())?;
    let first = generate(
        &workspace(&root.join("first"))?,
        &names(&["widget"]),
        &[],
        86400,
    )?;
    let second = generate(
        &workspace(&root.join("second"))?,
        &names(&["widget"]),
        &[],
        86400,
    )?;
    assert_eq!(first, second);
    assert_eq!(predicate_type(&first)?, "https://cyclonedx.org/bom");
    let source = String::from_utf8(first)?;
    assert!(!source.contains("file:"), "{source}");
    let document: Value = serde_json::from_str(&source)?;
    assert_eq!(document["metadata"]["timestamp"], "1970-01-02T00:00:00Z");
    let component = &document["metadata"]["component"];
    assert_eq!(component["bom-ref"], "pkg:cargo/widget@1.2.0+build");
    assert_eq!(component["purl"], component["bom-ref"]);
    let targets = component["components"].as_array().unwrap();
    assert_eq!(targets.len(), 2);
    assert_eq!(
        targets[0]["bom-ref"],
        "pkg:cargo/widget@1.2.0+build bin-target-0"
    );
    assert_eq!(
        targets[0]["purl"],
        "pkg:cargo/widget@1.2.0+build#src/lib.rs"
    );
    // Not part of the crate: the test dependency, the other workspace member, and the features that they enable.
    assert_eq!(
        scopes(&document),
        [
            ("core-fixture", "required"),
            ("leaf", "required"),
            ("tool", "required")
        ]
    );
    assert_eq!(
        document["components"][1]["hashes"][0]["content"],
        checksum(b"leaf")
    );
    let references: Vec<&str> = document["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|dependency| dependency["ref"].as_str().unwrap())
        .collect();
    let registry = |name: &str| format!("{REGISTRY}#{name}@1.0.0");
    assert_eq!(references.len(), 4);
    for expected in [
        "pkg:cargo/widget@1.2.0+build",
        "pkg:cargo/core-fixture@1.2.0",
        &registry("leaf"),
        &registry("tool"),
    ] {
        assert!(references.contains(&expected), "{references:?}");
    }
    assert!(
        !source.contains("extra") && !source.contains("other"),
        "{source}"
    );
    Ok(())
}

#[test]
fn another_release_has_another_serial_number() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let manifest = workspace(&dunce::canonicalize(temporary.path())?)?;
    let serial = |epoch| -> std::result::Result<String, Box<dyn std::error::Error>> {
        let document: Value =
            serde_json::from_slice(&generate(&manifest, &names(&["widget"]), &[], epoch)?)?;
        Ok(text(&document["serialNumber"]))
    };
    let first = serial(1)?;
    let digits = first.strip_prefix("urn:uuid:").unwrap();
    assert_eq!(
        digits.split('-').map(str::len).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert_eq!(&digits[14..15], "8");
    assert!("89ab".contains(&digits[19..20]), "{digits}");
    assert_ne!(first, serial(2)?);
    Ok(())
}

#[test]
fn crates_released_together_share_one_sbom() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let manifest = workspace(&dunce::canonicalize(temporary.path())?)?;
    let released = |crates: &[&str]| -> std::result::Result<Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_slice(&generate(
            &manifest,
            &names(crates),
            &[],
            1,
        )?)?)
    };
    let document = released(&["private", "widget"])?;
    assert_eq!(
        document["metadata"]["component"]["bom-ref"],
        "pkg:cargo/private@0.0.0"
    );
    assert_eq!(
        scopes(&document),
        [
            ("core-fixture", "required"),
            ("widget", "required"),
            ("leaf", "required"),
            ("other", "required"),
            ("tool", "required")
        ]
    );
    assert_eq!(document["dependencies"].as_array().unwrap().len(), 6);
    // Only `private` enables `other`, and its edge stays in any order.
    for crates in [["private", "widget"], ["widget", "private"]] {
        assert_eq!(
            depends_on(&released(&crates)?, "leaf"),
            [format!("{REGISTRY}#other@1.0.0")]
        );
    }
    // A released crate keeps its library and binaries in any order, also as a dependency of another.
    for crates in [
        ["private", "widget", "core-fixture"],
        ["private", "core-fixture", "widget"],
    ] {
        let document = released(&crates)?;
        let targets = |index: usize| document["components"][index]["components"].as_array();
        assert_eq!(targets(0).map(Vec::len), Some(1));
        assert_eq!(targets(1).map(Vec::len), Some(2));
    }
    // The first crate stays the subject when another one depends on it.
    let document = released(&["core-fixture", "widget"])?;
    assert_eq!(
        scopes(&document),
        [
            ("widget", "required"),
            ("leaf", "required"),
            ("tool", "required")
        ]
    );
    let error = generate(&manifest, &names(&["widget", "missing"]), &[], 1).unwrap_err();
    assert!(
        error.to_string().contains("does not describe missing"),
        "{error}"
    );
    Ok(())
}

#[test]
fn crates_that_are_never_published_have_no_package_url() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let manifest = workspace(&dunce::canonicalize(temporary.path())?)?;
    let restrict = |path: &Path, publish: &str| -> Result {
        let source = fs::read_to_string(path)?;
        let publish = format!("license = \"MIT\"\npublish = {publish}\n");
        Ok(fs::write(
            path,
            source.replacen("license = \"MIT\"\n", &publish, 1),
        )?)
    };
    let generated = || -> std::result::Result<Value, Box<dyn std::error::Error>> {
        let bytes = generate(&manifest, &names(&["widget"]), &[], 1)?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    let uses = |document: &Value, reference: &str| -> Option<Value> {
        let dependencies = document["dependencies"].as_array()?;
        let found = dependencies.iter().find(|entry| entry["ref"] == reference);
        found.map(|entry| entry["dependsOn"].clone())
    };
    let registry = |name: &str| format!("{REGISTRY}#{name}@1.0.0");

    // A crate for another registry is not on crates.io either.
    restrict(&temporary.path().join("core/Cargo.toml"), "[\"elsewhere\"]")?;
    restrict(&manifest, "[\"crates-io\"]")?;
    let document = generated()?;
    let core = &document["components"][0];
    assert_eq!(core["name"], "core-fixture");
    assert_eq!(core["version"], "1.2.0");
    assert_eq!(core["bom-ref"], "core-fixture@1.2.0");
    assert_eq!(core.get("purl"), None);
    let widget = &document["metadata"]["component"];
    assert_eq!(widget["purl"], "pkg:cargo/widget@1.2.0+build");
    assert_eq!(
        uses(&document, "pkg:cargo/widget@1.2.0+build"),
        Some(json!([
            "core-fixture@1.2.0",
            registry("leaf"),
            registry("tool")
        ]))
    );
    assert_eq!(
        uses(&document, "core-fixture@1.2.0"),
        Some(json!([registry("tool")]))
    );
    // Crates from crates.io keep theirs.
    assert_eq!(document["components"][1]["purl"], "pkg:cargo/leaf@1.0.0");

    // A GitHub-only release can be of a crate that is never published.
    let source = fs::read_to_string(&manifest)?;
    fs::write(&manifest, source.replace("[\"crates-io\"]", "false"))?;
    let document = generated()?;
    let widget = &document["metadata"]["component"];
    assert_eq!(widget["bom-ref"], "widget@1.2.0+build");
    assert_eq!(widget.get("purl"), None);
    let targets = widget["components"].as_array().unwrap();
    assert_eq!(targets.len(), 2);
    for (index, target) in targets.iter().enumerate() {
        assert_eq!(
            target["bom-ref"],
            format!("widget@1.2.0+build bin-target-{index}")
        );
        assert_eq!(target.get("purl"), None);
    }
    assert!(uses(&document, "widget@1.2.0+build").is_some());
    Ok(())
}

#[test]
fn a_dependency_required_by_any_crate_is_required() {
    let document = |name: &str, scope: &str| {
        json!({
            "metadata": {"component": {"bom-ref": name, "name": name, "scope": "required"}},
            "components": [{"bom-ref": "tool", "name": "tool", "scope": scope}],
            "dependencies": [],
        })
    };
    for scopes_of in [["required", "excluded"], ["excluded", "required"]] {
        let merged = merge(vec![
            document("a", scopes_of[0]),
            document("b", scopes_of[1]),
        ]);
        assert_eq!(scopes(&merged), [("b", "required"), ("tool", "required")]);
    }
}

#[test]
fn credentials_in_source_urls_are_removed() -> TestResult {
    for (url, expected) in [
        (
            "git+https://me:s3cret@example.com/org/lib?rev=1#lib@1.0.0",
            "git+https://example.com/org/lib?rev=1#lib@1.0.0",
        ),
        (
            "registry+https://s3cret@example.com/index#lib@1.0.0",
            "registry+https://example.com/index#lib@1.0.0",
        ),
        (
            "https://example.com/@scope/lib",
            "https://example.com/@scope/lib",
        ),
        (
            "pkg:cargo/lib@1.0.0?vcs_url=git%2Bhttps://me:s3cret%40example.com/org/lib%40abc",
            "pkg:cargo/lib@1.0.0?vcs_url=git%2Bhttps://example.com/org/lib%40abc",
        ),
        (
            "pkg:cargo/lib@1.0.0?vcs_url=git%2Bhttps%3A%2F%2Fme%3As3cret%40example.com%2Forg%2Flib%40abc",
            "pkg:cargo/lib@1.0.0?vcs_url=git%2Bhttps%3A%2F%2Fexample.com%2Forg%2Flib%40abc",
        ),
        ("pkg:cargo/lib@1.0.0", "pkg:cargo/lib@1.0.0"),
        (
            "git+https://example.com/lib?token=s3cret#lib@1.0.0",
            "git+https://example.com/lib#lib@1.0.0",
        ),
        (
            "git+https://example.com/lib?token=s3cret&x=1?branch=main#lib@1.0.0",
            "git+https://example.com/lib?branch=main#lib@1.0.0",
        ),
        (
            "git+https://example.com/lib#part?token=s3cret#lib@1.0.0",
            "git+https://example.com/lib#part#lib@1.0.0",
        ),
        (
            "sparse+https://example.com/index/?token=s3cret#lib@1.0.0",
            "sparse+https://example.com/index/#lib@1.0.0",
        ),
        (
            "pkg:cargo/lib@1.0.0?repository_url=https://example.com/index?token=s3cret&x=1#src",
            "pkg:cargo/lib@1.0.0?repository_url=https://example.com/index&x=1#src",
        ),
        (
            "pkg:cargo/lib@1.0.0?repository_url=https:%2F%2Fexample.com%2Findex%3Ftoken=s3cret",
            "pkg:cargo/lib@1.0.0?repository_url=https:%2F%2Fexample.com%2Findex",
        ),
        (
            "https://example.com/?page=lib",
            "https://example.com/?page=lib",
        ),
    ] {
        assert_eq!(without_credentials(url), expected);
    }
    // Cargo refuses a password in a registry URL, but a token can be the user name.
    let temporary = tempfile::tempdir()?;
    let root = dunce::canonicalize(temporary.path())?;
    let manifest = workspace(&root)?;
    let registry = "https://s3cret@example.com/index?token=s3cret";
    let replace = |path: &str, from: &str, to: &str| -> Result {
        let path = root.join(path);
        let source = fs::read_to_string(&path)?;
        assert!(source.contains(from), "{source}");
        Ok(fs::write(path, source.replace(from, to))?)
    };
    let leaf = "name = \"leaf\"\nversion = \"1.0.0\"\nsource = \"";
    replace(
        "Cargo.lock",
        &format!("{leaf}{REGISTRY}"),
        &format!("{leaf}registry+{registry}"),
    )?;
    replace(
        "widget/Cargo.toml",
        "leaf = \"1\"",
        "leaf = { registry = \"own\", version = \"1\" }",
    )?;
    for path in ["widget/Cargo.toml", "private/Cargo.toml"] {
        replace(
            path,
            "leaf = { version",
            "leaf = { registry = \"own\", version",
        )?;
    }
    replace(
        ".cargo/config.toml",
        "[source.crates-io]",
        &format!(
            "[registries.own]\nindex = \"{registry}\"\n\n[source.own]\nregistry = \"{registry}\"\nreplace-with = \"vendored\"\n\n[source.crates-io]"
        ),
    )?;
    let source = String::from_utf8(generate(&manifest, &names(&["widget"]), &[], 1)?)?;
    assert!(source.contains("example.com/index"), "{source}");
    assert!(!source.contains("s3cret"), "{source}");
    Ok(())
}

#[test]
fn references_still_match_without_the_query_of_a_git_url() {
    let id = "git+https://example.com/lib?token=s3cret?branch=main#lib@1.0.0";
    let mut document = json!({
        "components": [{
            "bom-ref": id,
            "externalReferences": [{"type": "website", "url": "https://example.com/?page=lib"}],
        }],
        "dependencies": [{"ref": "app", "dependsOn": [id]}, {"ref": id}],
    });
    remove_credentials(&mut document);
    let id = "git+https://example.com/lib?branch=main#lib@1.0.0";
    assert_eq!(
        document,
        json!({
            "components": [{
                "bom-ref": id,
                "externalReferences": [{"type": "website", "url": "https://example.com/?page=lib"}],
            }],
            "dependencies": [{"ref": "app", "dependsOn": [id]}, {"ref": id}],
        })
    );
}

#[test]
fn cargo_errors_leave_out_credentials() -> TestResult {
    for (text, expected) in [
        (
            "unable to update https://me:s3cret@example.com/a?b=c#d\n  `ssh://git@example.com/x` and http://t0ken@host",
            "unable to update https://example.com/a#d\n  `ssh://example.com/x` and http://host",
        ),
        (
            "see https://example.com/@scope",
            "see https://example.com/@scope",
        ),
        ("write to me@example.com", "write to me@example.com"),
        ("http://me:s3(r)'et@host/x", "http://host/x"),
        (
            "invalid url `https://me:s3/cr@et@host/x`: invalid port number",
            "invalid url `https://host/x`: invalid port number",
        ),
        ("https://me:s3?cr#et@host/x", "https://host/x"),
        ("https://me:12/s3cret@host/x", "https://host/x"),
        (
            "https://host:8443/index#lib@1.0.0",
            "https://host:8443/index#lib@1.0.0",
        ),
        ("http://[::1]/@scope", "http://[::1]/@scope"),
        ("http://[::1]:80/index#lib@1", "http://[::1]:80/index#lib@1"),
        ("http://me:s3]/cret@host/x", "http://host/x"),
        ("http://me/#s3cret@host/x", "http://host/x"),
        (
            "sparse+https://host/#lib@1.0.0",
            "sparse+https://host/#lib@1.0.0",
        ),
        (
            "unable to update https://host/lib#part?token=s3cret",
            "unable to update https://host/lib#part",
        ),
        ("http://me:12/#s3cret@host/x", "http://host/x"),
        ("http://me:12/?s3#cret@host/x", "http://host/x"),
        (
            "http://host/lib?next=https://a/b&token=s3cret",
            "http://host/lib",
        ),
        (
            "https://host/https://me:s3cret@b/x",
            "https://host/https://b/x",
        ),
        (
            "lib v1.0.0 (https://host/lib?token=s3cret) and 'http://host/x?token=y/': failed",
            "lib v1.0.0 (https://host/lib) and 'http://host/x': failed",
        ),
        (
            "\u{1b}[1mhttps://host/lib?token=s3cret\u{1b}[0m",
            "\u{1b}[1mhttps://host/lib\u{1b}[0m",
        ),
        (
            "Updating `https://host/lib?token=s3cret?branch=main#0123`",
            "Updating `https://host/lib?branch=main#0123`",
        ),
        ("", ""),
    ] {
        assert_eq!(without_url_credentials(text), expected);
    }
    // The errors of a compiler can have very many URLs.
    let many = "see <https://host/x>\n".repeat(50_000);
    assert_eq!(without_url_credentials(&many), many);
    let temporary = tempfile::tempdir()?;
    let root = dunce::canonicalize(temporary.path())?;
    let manifest = workspace(&root)?;
    // Cargo is offline, so it fails to fetch the repository without using the network.
    let config = root.join(".cargo/config.toml");
    let source = fs::read_to_string(&config)?;
    fs::write(&config, format!("{source}\n[net]\noffline = true\n"))?;
    let source = fs::read_to_string(&manifest)?;
    fs::write(
        &manifest,
        source.replace(
            "[build-dependencies]\n",
            "[build-dependencies]\nmissing = { git = \"http://me:s3(cret@127.0.0.1:9/missing-repository\" }\n",
        ),
    )?;
    let error = generate(&manifest, &names(&["widget"]), &[], 1)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("http://127.0.0.1:9/missing-repository"),
        "{error}"
    );
    assert!(!error.contains("cret"), "{error}");
    // Cargo reads the start of this password as a port and prints the whole URL.
    let source = fs::read_to_string(&manifest)?;
    fs::write(&manifest, source.replace("s3(cret", "s3/cret"))?;
    let error = generate(&manifest, &names(&["widget"]), &[], 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("127.0.0.1:9/missing-repository"), "{error}");
    assert!(!error.contains("cret"), "{error}");
    Ok(())
}

#[test]
fn an_environment_time_that_cannot_be_written_is_an_error() {
    for valid in [None, Some("0"), Some("86400"), Some("253402300799")] {
        assert!(check_source_date(valid.map(OsStr::new)).is_ok());
    }
    // The fourth one is in milliseconds, and the fifth one is the year 10000.
    for invalid in [
        "",
        "today",
        "-1",
        "1766534400000",
        "253402300800",
        "9223372036854775807",
    ] {
        let error = check_source_date(Some(OsStr::new(invalid))).unwrap_err();
        assert!(error.to_string().contains("unset it"), "{error}");
    }
}

#[test]
fn an_outdated_lockfile_and_an_invalid_time_stop_generation() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let root = dunce::canonicalize(temporary.path())?;
    let manifest = workspace(&root)?;
    assert!(generate(&manifest, &names(&["widget"]), &[], i64::MAX).is_err());
    let lock = root.join("Cargo.lock");
    let source = fs::read_to_string(&lock)?;
    fs::write(&lock, source.replace(" \"leaf\",\n", ""))?;
    let error = generate(&manifest, &names(&["widget"]), &[], 1).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Cargo dependency metadata for the SBOM failed"),
        "{error}"
    );
    Ok(())
}

/// An image file with one layer that holds `files`.
fn image(architecture: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let mut layer = tar::Builder::new(Vec::new());
    for (path, contents) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(contents.len() as u64);
        layer
            .append_data(&mut header, path, contents.as_bytes())
            .unwrap();
    }
    let layer = layer.into_inner().unwrap();
    crate::container::archive::tests::archive(architecture, &[&layer], false)
}

#[test]
fn images_are_described_with_the_packages_of_their_operating_system() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let manifest = workspace(&dunce::canonicalize(temporary.path())?)?;
    let version = Version::parse("1.2.0+build")?;
    let read = |repository: &str, file: &[u8]| ContainerImage::read(repository, &version, file);
    let status = "Package: tzdata\nArchitecture: all\nVersion: 1:2026c-0+deb13u1\n\n\
        Package: libc6\nArchitecture: ARCH\nSource: glibc (2.41-12)\nVersion: 2.41-12+b1\n";
    let debian = |architecture: &str| {
        image(
            architecture,
            &[
                ("etc/os-release", "ID=debian\nVERSION_ID=\"13\"\n"),
                ("var/lib/dpkg/status", &status.replace("ARCH", architecture)),
            ],
        )
    };
    let files = [
        debian("amd64"),
        debian("arm64"),
        image("amd64", &[("widget", "program")]),
        image(
            "amd64",
            &[
                ("etc/os-release", "ID=wolfi\n"),
                (
                    "usr/lib/apk/db/installed",
                    "P:PQC-musl\nV:1-r0\nA:x86_64\nL:MIT\n",
                ),
            ],
        ),
    ];
    let images = [
        read("ghcr.io/example/widget", &files[0])?,
        read("ghcr.io/example/widget", &files[1])?,
        read("docker.io/example/scratch", &files[2])?,
        read("docker.io/example/wolfi", &files[3])?,
    ];
    let describe =
        |images: &[ContainerImage]| -> std::result::Result<Value, Box<dyn std::error::Error>> {
            Ok(serde_json::from_slice(&generate(
                &manifest,
                &names(&["widget"]),
                images,
                1,
            )?)?)
        };
    let document = describe(&images)?;
    let plain = describe(&[])?;
    assert_ne!(document["serialNumber"], plain["serialNumber"]);

    let digest = |index: usize| -> Result<String> {
        Ok(crate::container::archive::read(&files[index])?
            .manifest()?
            .digest)
    };
    let purl = |name: &str, index: usize, architecture: &str, registry: &str| -> Result<String> {
        Ok(format!(
            "pkg:oci/{name}@{}?arch={architecture}&repository_url={registry}%2Fexample%2F{name}",
            digest(index)?
        ))
    };
    let expected_images = [
        purl("widget", 0, "amd64", "ghcr.io")?,
        purl("widget", 1, "arm64", "ghcr.io")?,
        purl("scratch", 2, "amd64", "docker.io")?,
        purl("wolfi", 3, "amd64", "docker.io")?,
    ];
    let zone = "pkg:deb/debian/tzdata@1:2026c-0%2Bdeb13u1?arch=all&distro=debian-13";
    let libc = |architecture: &str| {
        format!(
            "pkg:deb/debian/libc6@2.41-12%2Bb1?arch={architecture}&distro=debian-13&upstream=glibc%402.41-12"
        )
    };
    let depends_on = |reference: &str| -> BTreeSet<String> {
        document["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|dependency| dependency["ref"] == reference)
            .flat_map(|dependency| dependency["dependsOn"].as_array().into_iter().flatten())
            .map(text)
            .collect()
    };
    let set = |references: &[&str]| -> BTreeSet<String> {
        references.iter().map(|name| (*name).to_owned()).collect()
    };
    assert_eq!(
        depends_on(&expected_images[0]),
        set(&["os/debian-13", zone, &libc("amd64")])
    );
    assert_eq!(
        depends_on(&expected_images[1]),
        set(&["os/debian-13", zone, &libc("arm64")])
    );
    assert!(depends_on(&expected_images[2]).is_empty());
    assert_eq!(
        depends_on(&expected_images[3]),
        set(&[
            "os/wolfi",
            "pkg:apk/wolfi/pqc-musl@1-r0?arch=x86_64&distro=wolfi"
        ])
    );
    // The crate keeps its own dependencies.
    let root = depends_on("pkg:cargo/widget@1.2.0+build");
    assert!(expected_images.iter().all(|image| root.contains(image)));
    assert_eq!(root.len(), 4 + 3);

    // A package of two images is one component, and every reference has one.
    let components = document["components"].as_array().unwrap();
    let references: Vec<_> = components
        .iter()
        .map(|component| text(&component["bom-ref"]))
        .collect();
    assert_eq!(
        references.iter().collect::<BTreeSet<_>>().len(),
        references.len()
    );
    assert_eq!(references.len(), 3 + 4 + 2 + 4);
    let component = |reference: &str| {
        components
            .iter()
            .find(|component| component["bom-ref"] == reference)
            .unwrap()
    };
    assert_eq!(
        *component(&expected_images[1]),
        json!({
            "type": "container",
            "bom-ref": expected_images[1],
            "name": "ghcr.io/example/widget",
            "version": "1.2.0+build",
            "description": "Container image for linux/arm64",
            "purl": expected_images[1],
        })
    );
    assert_eq!(
        *component("os/wolfi"),
        json!({"type": "operating-system", "bom-ref": "os/wolfi", "name": "wolfi"})
    );
    assert_eq!(
        component("pkg:apk/wolfi/pqc-musl@1-r0?arch=x86_64&distro=wolfi")["licenses"],
        json!([{"license": {"name": "MIT"}}])
    );

    let damaged = read("ghcr.io/example/widget", b"not an image");
    assert!(damaged.is_err());
    Ok(())
}
