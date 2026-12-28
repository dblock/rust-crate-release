use super::*;
use crate::execution::LocalExecutionProvider;
use crate::registry::{CratesIoPublisher, PackagePublisher};
use crate::testing::SimulatedRegistry;

fn inventory(directory: &Path) -> PathBuf {
    let bytes = b"actual retained installer bytes";
    fs::write(directory.join("installer.bin"), bytes).unwrap();
    let path = directory.join("product-0.1.0.assets.json");
    fs::write(
        &path,
        serde_json::to_vec(&json!({
            "name":"product", "version":"0.1.0", "commit":"a".repeat(40),
            "assets":[{"filename":"installer.bin","size":bytes.len(),"checksum":checksum(bytes)}],
        }))
        .unwrap(),
    )
    .unwrap();
    path
}

#[test]
fn binary_inventories_never_cross_the_cargo_publication_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let path = inventory(directory.path());
    let artifact = Artifact::open_assets(&path).unwrap();
    assert!(Artifact::open(&path).is_err());
    let registry = SimulatedRegistry::new(directory.path().join("registry")).unwrap();
    assert!(
        registry
            .publish(&artifact, &LocalExecutionProvider)
            .is_err()
    );
    assert_eq!(registry.publication_count(), 0);
    assert!(
        CratesIoPublisher::new()
            .unwrap()
            .publish(&artifact, &LocalExecutionProvider)
            .unwrap_err()
            .to_string()
            .contains("binary assets cannot")
    );
    assert!(
        crate::engine::RegistryVerifier::default()
            .verify_archive("product", artifact.version(), &artifact, &registry)
            .is_err()
    );
}

#[test]
fn asset_names_that_github_keeps_are_accepted() {
    for name in [
        "SHA256SUMS",
        "product-1.2.3+build.5-x86_64.tar.gz",
        "_product.zip",
        "avr-gcc@9-9.5.0_2.arm64_golden_gate.bottle.tar.gz",
        "-product_",
        "+",
    ] {
        kept_by_github(name).unwrap();
    }
}

#[test]
fn inventories_reject_traversal_duplicate_reserved_names_and_changed_retained_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = inventory(directory.path());
    let valid: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for name in [
        "../installer.bin",
        "nested/installer.bin",
        "nested\\installer.bin",
        "release.json",
        "source-inputs.json",
        "product-0.1.0.bundle",
        "installer.bin:stream",
    ] {
        let mut invalid = valid.clone();
        invalid["assets"][0]["filename"] = json!(name);
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(Artifact::open_assets(&path).is_err(), "{name}");
    }
    for name in [
        "",
        "..",
        "My App.zip",
        "app(1).zip",
        "app~1.zip",
        "\u{e9}t\u{e9}.zip",
        ".hidden.zip",
        "app.",
        "app..zip",
    ] {
        let mut renamed = valid.clone();
        fs::write(directory.path().join("retained"), b"retained").unwrap();
        renamed["assets"][0] =
            json!({"filename": name, "size": 8, "checksum": checksum(b"retained")});
        fs::write(&path, serde_json::to_vec(&renamed).unwrap()).unwrap();
        let error = Artifact::open_assets(&path).unwrap_err().to_string();
        assert!(
            error.contains(&format!(
                "GitHub would change the release asset name {name:?}"
            )),
            "{error}"
        );
    }
    let mut duplicate = valid.clone();
    let record = duplicate["assets"][0].clone();
    duplicate["assets"].as_array_mut().unwrap().push(record);
    fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert!(Artifact::open_assets(&path).is_err());
    fs::write(&path, serde_json::to_vec(&valid).unwrap()).unwrap();
    let artifact = Artifact::open_assets(&path).unwrap();
    fs::write(
        directory.path().join("installer.bin"),
        b"modified installer",
    )
    .unwrap();
    assert!(artifact.verify().is_err());
    assert!(artifact.asset_bytes().is_err());
}

/// A committed crate with the ignored `files` on disk, which `assets` and `containers` select from.
struct Project {
    directory: tempfile::TempDir,
    builds: std::cell::Cell<u32>,
}

impl Project {
    fn new(files: &[(&str, &[u8])]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"product\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        fs::write(root.join(".gitignore"), "/dist/\n").unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--message=Fixture",
            ],
        ] {
            crate::command::run(&root, "git", args).unwrap();
        }
        for (name, bytes) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        Self {
            directory,
            builds: 0.into(),
        }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("project")
    }

    fn package(&self, assets: &[&str]) -> Result<BinaryPackage> {
        let command = || vec!["git".to_owned(), "--version".to_owned()];
        BinaryPackage::new(
            &self.root(),
            &self.root().join("Cargo.toml"),
            Some(command()),
            command(),
            assets.iter().map(|&asset| asset.to_owned()).collect(),
            Vec::new(),
            None,
        )
    }

    fn build(&self, package: &BinaryPackage) -> Result<Vec<String>> {
        self.builds.set(self.builds.get() + 1);
        let retained = self
            .directory
            .path()
            .join(format!("retained-{}", self.builds.get()));
        let artifact = package.build(&retained, 0)?;
        let mut names: Vec<_> = artifact
            .asset_bytes()?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names.pop().unwrap(), "product-0.1.0.assets.json");
        Ok(names)
    }

    fn select(&self, assets: &[&str]) -> Result<Vec<String>> {
        self.build(&self.package(assets)?)
    }
}

#[test]
fn asset_globs_select_files_by_the_shared_rules() {
    let project = Project::new(&[
        ("dist/b.zip", b"b"),
        ("dist/a.zip", b"a"),
        ("dist/[ab].zip", b"named"),
        ("dist/_hidden/.git/c.zip", b"git"),
        ("dist/nested/d.zip", b"d"),
        ("dist/nested/.git", b"gitdir: elsewhere"),
    ]);
    let selected = |assets: &[&str]| project.select(assets).map_err(|error| error.to_string());
    assert_eq!(
        selected(&["dist/?.zip", "dist/a.zip"]).unwrap(),
        ["a.zip", "b.zip"]
    );
    assert_eq!(selected(&["dist/n*/*"]).unwrap(), ["d.zip"]);
    assert_eq!(
        selected(&["dist/**/[a-d].zip"]).unwrap(),
        ["a.zip", "b.zip", "d.zip"]
    );
    // The entry selects only the file with that name, which stops the release because GitHub would change it.
    let error = selected(&["dist/[ab].zip"]).unwrap_err();
    assert!(error.contains("asset name \"[ab].zip\""), "{error}");
    let error = selected(&["dist/a.zip", "dist/*.tar"]).unwrap_err();
    assert!(
        error.contains("assets pattern dist/*.tar matches no file"),
        "{error}"
    );
    let error = selected(&["*/d.zip"]).unwrap_err();
    assert!(error.contains("matches no file"), "{error}");
    let error = selected(&["dist/_hidden/**"]).unwrap_err();
    assert!(error.contains("matches no file"), "{error}");
}

#[test]
fn asset_globs_outside_the_shared_rules_are_refused_before_the_build() {
    let project = Project::new(&[]);
    for invalid in [
        "",
        "/dist/*",
        "../dist/*",
        "dist\\*",
        "dist/**.zip",
        "dist/[a.zip",
        "dist/{a,b.zip",
    ] {
        let error = project.package(&[invalid]).unwrap_err().to_string();
        assert!(
            error.starts_with(&format!(
                "invalid assets: {invalid:?} is not a valid glob: "
            )),
            "{error}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_stops_the_release_only_when_an_asset_selects_it() {
    use std::os::unix::fs::symlink;
    let project = Project::new(&[("dist/a.zip", b"a"), ("dist/nested/d.zip", b"d")]);
    symlink("a.zip", project.root().join("dist/linked.zip")).unwrap();
    symlink("nested", project.root().join("dist/directory")).unwrap();
    assert_eq!(project.select(&["dist/a.*"]).unwrap(), ["a.zip"]);
    assert_eq!(project.select(&["**/d.zip"]).unwrap(), ["d.zip"]);
    for (assets, name) in [
        ("dist/*.zip", "dist/linked.zip"),
        ("dist/linked.zip", "dist/linked.zip"),
        ("dist/d*", "dist/directory"),
    ] {
        let error = project.select(&[assets]).unwrap_err().to_string();
        assert!(
            error.contains(&format!("assets select {name}, which is a symbolic link")),
            "{error}"
        );
    }
}

#[test]
fn a_generated_sbom_needs_an_image_for_every_pattern() {
    let image = crate::container::archive::tests::archive("amd64", &[b"layer"], false);
    let project = Project::new(&[("dist/image-amd64.tar", &image)]);
    let source = GeneratedSbom {
        generate: sbom::SbomFormat::Cyclonedx,
        include: Vec::new(),
    };
    let build = |patterns: &[&str]| {
        let containers = vec![(
            "ghcr.io/o/a".to_owned(),
            patterns.iter().map(|&pattern| pattern.to_owned()).collect(),
        )];
        project.build(
            &project
                .package(&["dist/*"])
                .unwrap()
                .generated_sbom(&source, containers),
        )
    };
    let error = build(&["*-amd64.tar", "*-arm64.tar"])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("container ghcr.io/o/a image pattern *-arm64.tar matches no release asset"),
        "{error}"
    );
}
