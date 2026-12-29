use super::*;
use crate::testing::GitProject;

fn crates(entries: &[(&str, &[&str])]) -> Vec<(String, BTreeSet<String>)> {
    entries
        .iter()
        .map(|(name, dependencies)| {
            (
                (*name).to_owned(),
                dependencies.iter().map(|name| (*name).to_owned()).collect(),
            )
        })
        .collect()
}

#[test]
fn dependencies_come_first_and_ties_keep_the_given_order() -> Result {
    // widget depends on core and macros, macros on core; serde is outside the release.
    let order = dependency_order(&crates(&[
        ("widget", &["core", "macros", "serde"]),
        ("cli", &["widget"]),
        ("macros", &["core"]),
        ("core", &["serde", "core"]),
        ("extra", &[]),
    ]))?;
    assert_eq!(order, [3, 2, 0, 1, 4]);
    let error =
        dependency_order(&crates(&[("widget", &[]), ("a", &["b"]), ("b", &["a"])])).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the crates of this release depend on each other in a cycle: a, b"
    );
    Ok(())
}

fn workspace(core_version: &str) -> Result<GitProject> {
    GitProject::new(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"widget\", \"tool\"]\nresolver = \"3\"\n",
        ),
        (
            "core/Cargo.toml",
            &format!(
                "[package]\nname = \"set-core\"\nversion = \"{core_version}\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Core\"\n"
            ),
        ),
        ("core/src/lib.rs", "pub fn answer() -> u8 {\n    42\n}\n"),
        (
            "widget/Cargo.toml",
            "[package]\nname = \"set-widget\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Widget\"\n\n[dependencies]\nset-core = { path = \"../core\", version = \"0.1.0\" }\n",
        ),
        ("widget/src/lib.rs", "pub use set_core::answer;\n"),
        (
            "tool/Cargo.toml",
            "[package]\nname = \"set-tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
        ),
        ("tool/src/lib.rs", ""),
        (
            "Cargo.lock",
            &format!(
                "version = 4\n\n[[package]]\nname = \"set-core\"\nversion = \"{core_version}\"\n\n[[package]]\nname = \"set-tool\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"set-widget\"\nversion = \"0.1.0\"\ndependencies = [\n \"set-core\",\n]\n"
            ),
        ),
    ])
}

#[test]
fn listed_crates_must_be_other_publishable_members_with_the_shared_version() -> Result {
    let project = workspace("0.1.0")?;
    let widget = || CargoPackage::from_manifest(project.root().join("widget/Cargo.toml"));
    let set = CrateSet::new(widget()?, &["set-core".into()])?;
    assert_eq!(set.names()?, ["set-widget", "set-core"]);
    for (listed, message) in [
        (
            vec!["set-widget"],
            "crates lists set-widget, the manifest package",
        ),
        (vec!["set-core", "set-core"], "crates lists set-core twice"),
        (
            vec!["serde"],
            "crates lists serde, which is not a workspace member",
        ),
        (vec!["set-tool"], "publication to crates.io is disabled"),
    ] {
        let listed: Vec<String> = listed.into_iter().map(Into::into).collect();
        let error = CrateSet::new(widget()?, &listed).err().unwrap().to_string();
        assert!(error.contains(message), "{error}");
    }
    let drifted = workspace("0.2.0")?;
    let error = CrateSet::new(
        CargoPackage::from_manifest(drifted.root().join("widget/Cargo.toml"))?,
        &["set-core".into()],
    )
    .err()
    .unwrap()
    .to_string();
    assert_eq!(
        error,
        "crates share the version of set-widget: set-core is 0.2.0, not 0.1.0"
    );
    Ok(())
}

#[test]
fn version_edits_move_every_crate_and_the_requirements_between_them() -> Result {
    let project = workspace("0.1.0")?;
    let set = CrateSet::new(
        CargoPackage::from_manifest(project.root().join("widget/Cargo.toml"))?,
        &["set-core".into()],
    )?;
    set.set_version(&Version::parse("0.2.0-rc.1")?)?;
    assert_eq!(set.metadata()?.version, Version::parse("0.2.0-rc.1")?);
    let widget = fs::read_to_string(project.root().join("widget/Cargo.toml"))?;
    assert!(
        widget.contains("version = \"0.2.0-rc.1\"\nedition"),
        "{widget}"
    );
    assert!(
        widget.contains("set-core = { path = \"../core\", version = \"0.2.0-rc.1\" }"),
        "{widget}"
    );
    let core = fs::read_to_string(project.root().join("core/Cargo.toml"))?;
    assert!(core.contains("version = \"0.2.0-rc.1\""), "{core}");
    let lock = fs::read_to_string(project.root().join("Cargo.lock"))?;
    assert_eq!(
        lock.matches("version = \"0.2.0-rc.1\"").count(),
        2,
        "{lock}"
    );
    assert!(lock.contains("name = \"set-tool\"\nversion = \"0.1.0\""));
    Ok(())
}

#[test]
fn an_unwritten_version_leaves_every_crate_unchanged() -> Result {
    let project = workspace("0.1.0")?;
    let root = project.root();
    let set = |package: CargoPackage| CrateSet::new(package, &["set-core".into()]);
    let widget = || CargoPackage::from_manifest(root.join("widget/Cargo.toml"));
    let fixed = set(widget()?.with_version_of_manifest())?;
    assert!(!fixed.writes_version());
    fixed.set_version(&Version::new(0, 1, 0))?;
    let error = fixed.set_version(&Version::new(0, 2, 0)).unwrap_err();
    assert!(
        error.to_string().contains("does not write 0.2.0 into it"),
        "{error}"
    );
    for manifest in ["core/Cargo.toml", "widget/Cargo.toml"] {
        assert!(std::fs::read_to_string(root.join(manifest))?.contains("version = \"0.1.0\""));
    }
    Ok(())
}
