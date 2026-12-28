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
