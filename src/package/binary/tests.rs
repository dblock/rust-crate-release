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
