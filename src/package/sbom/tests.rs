use super::*;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

const SPDX: &str = r#"{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT"}"#;

#[test]
fn predicate_types_follow_the_document_format() -> TestResult {
    for (document, expected) in [
        (SPDX, "https://spdx.dev/Document/v2.3"),
        (
            r#"{"spdxVersion":"SPDX-2.2","SPDXID":"SPDXRef-DOCUMENT"}"#,
            "https://spdx.dev/Document/v2.2",
        ),
        (
            r#"{"bomFormat":"CycloneDX","serialNumber":"urn:uuid:1","specVersion":"1.6"}"#,
            "https://cyclonedx.org/bom",
        ),
    ] {
        assert_eq!(predicate_type(document.as_bytes())?, expected);
    }
    for refused in [
        "",
        "SPDXVersion: SPDX-2.3",
        "[]",
        "{}",
        r#"{"spdxVersion":"SPDX-2.3"}"#,
        r#"{"spdxVersion":"SPDX-3.0","SPDXID":"SPDXRef-DOCUMENT"}"#,
        r#"{"spdxVersion":"SPDX-2.","SPDXID":"SPDXRef-DOCUMENT"}"#,
        r#"{"bomFormat":"CycloneDX","specVersion":"1.6"}"#,
        r#"{"bomFormat":"CycloneDX","serialNumber":"","specVersion":"1.6"}"#,
        r#"{"bomFormat":"Other","serialNumber":"urn:uuid:1","specVersion":"1.6"}"#,
    ] {
        let error = predicate_type(refused.as_bytes()).unwrap_err().to_string();
        assert!(error.contains("an SBOM must be SPDX 2 JSON"), "{error}");
    }
    Ok(())
}

#[test]
fn an_sbom_is_a_regular_file_of_at_most_16_mib() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("release.spdx.json");
    let error = Sbom::open(&path).unwrap_err().to_string();
    assert!(error.contains("reading the SBOM"), "{error}");
    fs::create_dir(&path)?;
    let error = Sbom::open(&path).unwrap_err().to_string();
    assert!(error.contains("must be a regular file"), "{error}");
    fs::remove_dir(&path)?;

    let mut document = SPDX.as_bytes().to_vec();
    document.resize(LIMIT as usize, b' ');
    fs::write(&path, &document)?;
    let sbom = Sbom::open(&path)?;
    assert_eq!(sbom.filename(), "release.spdx.json");
    document.push(b' ');
    fs::write(&path, &document)?;
    let error = Sbom::open(&path).unwrap_err().to_string();
    assert!(error.contains("larger than 16 MiB"), "{error}");
    fs::write(&path, SPDX)?;
    let error = sbom.validated_bytes().unwrap_err().to_string();
    assert!(error.contains("changed"), "{error}");
    Ok(())
}

#[test]
fn sbom_paths_stay_in_the_repository_and_keep_their_name_as_an_asset() {
    for accepted in ["release.spdx.json", "./target/bom_1.cdx.json"] {
        assert!(validate_path(Path::new(accepted)).is_ok(), "{accepted}");
    }
    for refused in [
        "",
        "..",
        "../release.spdx.json",
        "/tmp/release.spdx.json",
        "target/a b.json",
        "target/.sbom.json",
        "target/widget-1.0.0.crate",
        "target/widget-1.0.0.bundle",
        "target/widget-1.0.0.assets.json",
        "release.json",
        "target/attestation.json",
        "attestation-subjects.txt",
    ] {
        assert!(validate_path(Path::new(refused)).is_err(), "{refused}");
    }
}

#[test]
fn a_retained_sbom_belongs_to_one_archive() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let source = temporary.path().join("release.spdx.json");
    let retained = temporary.path().join("retained/release.spdx.json");
    let first = retained.with_file_name("widget-0.1.0.crate");
    let second = retained.with_file_name("widget-0.2.0.crate");
    fs::write(&source, SPDX)?;
    retain(&source, &first)?;
    Sbom::open(&retained)?.assert_retained_with(&first)?;
    // The next release replaces it, and the first one can no longer take it by mistake.
    let next = format!("{SPDX}\n");
    fs::write(&source, &next)?;
    retain(&source, &second)?;
    assert_eq!(fs::read_to_string(&retained)?, next);
    let sbom = Sbom::open(&retained)?;
    sbom.assert_retained_with(&second)?;
    let error = sbom.assert_retained_with(&first).unwrap_err().to_string();
    assert!(error.contains("is not the one retained with"), "{error}");
    // Files downloaded from another run have no record.
    sbom.assert_retained_with(Path::new("elsewhere/widget-0.1.0.crate"))?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_sbom_is_not_a_symbolic_link() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("release.spdx.json");
    fs::write(temporary.path().join("real.json"), SPDX)?;
    std::os::unix::fs::symlink("real.json", &path)?;
    let error = Sbom::open(&path).unwrap_err().to_string();
    assert!(error.contains("must be a regular file"), "{error}");
    Ok(())
}

#[test]
fn attested_documents_are_compared_by_value() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("widget.cdx.json");
    fs::write(
        &path,
        r#"{"bomFormat":"CycloneDX","serialNumber":"urn:uuid:1","specVersion":"1.6","score":10.0,"list":[0.76762634487247094,null]}"#,
    )?;
    let sbom = Sbom::open(&path)?;
    let attested = |rest: &str| {
        sbom.is_attested_by(
            format!(
                r#"[{{"verificationResult":{{"statement":{{"predicate":{{"specVersion":"1.6","serialNumber":"urn:uuid:1","bomFormat":"CycloneDX"{rest}}}}}}}}}]"#
            )
            .as_bytes(),
        )
    };
    assert!(attested(r#","list":[0.767626344872471,null],"score":10"#)?);
    for other in [
        r#","list":[0.767626344872471,null],"score":9"#,
        r#","list":[0.767626344872471,null],"score":"10""#,
        r#","list":[0.767626344872471],"score":10"#,
        r#","list":[null,0.767626344872471],"score":10"#,
        r#","list":[0.767626344872471,null]"#,
        r#","list":[0.767626344872471,null],"score":10,"more":1"#,
        r#","list":[0.767626344872471,null],"scores":10"#,
    ] {
        assert!(!attested(other)?, "{other}");
    }
    assert!(!sbom.is_attested_by(b"[]")?);
    assert!(!sbom.is_attested_by(b"[{}]")?);
    let error = sbom.is_attested_by(b"").unwrap_err().to_string();
    assert!(
        error.contains("reading the attestations from gh"),
        "{error}"
    );
    Ok(())
}
