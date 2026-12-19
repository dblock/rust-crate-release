use super::*;
use crate::actions::test_support::{Server, TestResult, zip_files};
use std::collections::BTreeMap;

#[test]
fn guards_require_manual_default_branch_hosted_oidc_context() -> Result {
    let valid: BTreeMap<String, String> = [
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://github.com"),
        ("GITHUB_EVENT_NAME", "workflow_dispatch"),
        ("GITHUB_REF", "refs/heads/main"),
        ("RCR_DEFAULT_BRANCH", "main"),
        ("RUNNER_ENVIRONMENT", "github-hosted"),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), value.into()))
    .collect();
    guard(&|key| valid.get(key).cloned(), &[])?;
    for (key, value) in [
        ("GITHUB_EVENT_NAME", "push"),
        ("GITHUB_REF", "refs/heads/topic"),
        ("RUNNER_ENVIRONMENT", "self-hosted"),
        ("CARGO_REGISTRY_TOKEN", "unexpected-stored-token"),
        ("GITHUB_SERVER_URL", "https://example.invalid"),
    ] {
        let mut invalid = valid.clone();
        invalid.insert(key.into(), value.into());
        assert!(guard(&|key| invalid.get(key).cloned(), &[]).is_err());
    }
    Ok(())
}

#[test]
fn guards_accept_only_exactly_listed_branches_when_branches_are_configured() -> Result {
    let values = |reference: &str| -> BTreeMap<String, String> {
        [
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_EVENT_NAME", "workflow_dispatch"),
            ("GITHUB_REF", reference),
            ("RCR_DEFAULT_BRANCH", "main"),
            ("RUNNER_ENVIRONMENT", "github-hosted"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect()
    };
    let listed = ["main".to_owned(), "1-2-stable".to_owned()];
    for reference in ["refs/heads/main", "refs/heads/1-2-stable"] {
        let values = values(reference);
        guard(&|key| values.get(key).cloned(), &listed)?;
    }
    for reference in [
        "refs/heads/topic",
        "refs/heads/1-2-stable-extra",
        "refs/heads/1-2",
        "refs/tags/1-2-stable",
        "1-2-stable",
    ] {
        let values = values(reference);
        let error = guard(&|key| values.get(key).cloned(), &listed).unwrap_err();
        assert!(error.to_string().contains("listed in branches"));
    }
    // The list replaces the default branch instead of extending it.
    let default = values("refs/heads/main");
    assert!(guard(&|key| default.get(key).cloned(), &["1-2-stable".to_owned()]).is_err());
    // Patterns are compared as literal names.
    let stable = values("refs/heads/1-2-stable");
    assert!(guard(&|key| stable.get(key).cloned(), &["*-stable".to_owned()]).is_err());
    let mut pushed = values("refs/heads/1-2-stable");
    pushed.insert("GITHUB_EVENT_NAME".into(), "push".into());
    assert!(guard(&|key| pushed.get(key).cloned(), &listed).is_err());
    Ok(())
}

#[test]
fn downloaded_snapshot_must_match_exact_recovery_bytes_without_links_or_extra_files() -> TestResult
{
    let temporary = tempfile::tempdir()?;
    let files: Vec<(String, Vec<u8>)> = [
        ("example-0.1.0.crate", "exact crate bytes"),
        ("example-0.1.0.bundle", "recovery bundle"),
        ("source-inputs.json", "{}"),
        ("release.json", "{}"),
        ("execution.json", "{}"),
    ]
    .into_iter()
    .map(|(name, bytes)| (name.into(), bytes.as_bytes().into()))
    .collect();
    for (name, bytes) in &files {
        fs::write(temporary.path().join(name), bytes)?;
    }
    let check = |files: &[(String, Vec<u8>)]| -> TestResult {
        Ok(verify_snapshot(
            &zip_files(files)?,
            temporary.path(),
            "example-0.1.0",
        )?)
    };
    check(&files)?;
    for index in 0..3 {
        let mut missing = files.clone();
        missing.remove(index);
        assert!(check(&missing).is_err());
        let mut changed = files.clone();
        changed[index].1[0] ^= 1;
        assert!(check(&changed).is_err());
    }
    for unexpected in [".env", "../escape", "/absolute", "nested/release.json"] {
        let mut extra = files.clone();
        extra.push((unexpected.into(), b"private".to_vec()));
        assert!(check(&extra).is_err());
    }
    assert!(verify_snapshot(b"not zip", temporary.path(), "example-0.1.0").is_err());
    #[cfg(unix)]
    {
        let path = temporary.path().join("example-0.1.0.bundle");
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink(temporary.path().join("release.json"), path)?;
        assert!(check(&files).is_err());
    }
    Ok(())
}

#[test]
fn artifact_fixture_waits_for_complete_request_headers() -> TestResult {
    let server = Server::new(b"remote exact bytes".to_vec())?;
    let mut stream =
        std::net::TcpStream::connect(server.endpoint.strip_prefix("http://").unwrap())?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET /repos/fixture/project/actions/artifacts/123 HTTP/1.1\r\n")?;
    std::thread::sleep(Duration::from_millis(50));
    stream.write_all(b"Host: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, body) = response
        .split_once("\r\n\r\n")
        .ok_or("missing HTTP response body")?;
    assert_eq!(
        serde_json::from_str::<Value>(body)?,
        *server.metadata.lock().unwrap()
    );
    assert_eq!(
        server.requests.lock().unwrap().as_slice(),
        [
            "GET /repos/fixture/project/actions/artifacts/123 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ]
    );
    Ok(())
}

#[test]
fn rest_download_uses_real_remote_bytes_without_forwarding_authentication() -> TestResult {
    let server = Server::new(b"remote exact bytes".to_vec())?;
    let preserver = GitHubArtifacts::for_test_server(123, &server.endpoint)?;
    let bytes = preserver.http.download(
        Url::parse(&format!(
            "{}/repos/fixture/project/actions/artifacts/123/zip",
            server.endpoint
        ))?,
        18,
    )?;
    assert_eq!(bytes, b"remote exact bytes");
    *server.bytes.lock().unwrap() = b"truncated".to_vec();
    assert!(
        preserver
            .http
            .download(
                Url::parse(&format!(
                    "{}/repos/fixture/project/actions/artifacts/123/zip",
                    server.endpoint
                ))?,
                18
            )
            .is_err()
    );
    let requests = server.requests.lock().unwrap();
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer rcr-loopback-test-token")
    );
    assert!(!requests[1].to_ascii_lowercase().contains("authorization:"));
    drop(requests);
    let valid = server.metadata.lock().unwrap().clone();
    let metadata: StoredArtifact = serde_json::from_value(valid.clone())?;
    metadata.validate(123, "42", "1")?;
    for (field, value) in [
        ("id", json!(124)),
        ("name", json!("rcr-release-42-2")),
        ("expired", json!(true)),
        ("size_in_bytes", json!(0)),
        ("size_in_bytes", json!(ZIP_LIMIT + 1)),
        ("workflow_run", json!({"id":43})),
    ] {
        let mut wrong = valid.clone();
        wrong[field] = value;
        assert!(
            serde_json::from_value::<StoredArtifact>(wrong)?
                .validate(123, "42", "1")
                .is_err()
        );
    }
    assert!(
        preserver
            .http
            .download(Url::parse(&format!("{}/missing", server.endpoint))?, 18)
            .is_err()
    );
    for invalid in [
        "https://example.com",
        "http://localhost",
        "http://127.0.0.1/path",
        "http://127.0.0.1?token=x",
    ] {
        assert!(GitHubArtifacts::for_test_server(123, invalid).is_err());
    }
    assert!(GitHubArtifacts::new(0).is_err());
    Ok(())
}

#[test]
fn attestation_input_requires_an_attestation_only_with_build_provenance() -> Result {
    let values = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    };
    let read = |values: &BTreeMap<String, String>, source_only| {
        attestation_input(&|key| values.get(key).cloned(), source_only)
    };
    for off in [values(&[]), values(&[("RCR_ATTESTATIONS", " , ")])] {
        assert_eq!(read(&off, false)?, None);
    }
    let attested = values(&[
        ("RCR_ATTESTATIONS", "build-provenance, build-provenance"),
        ("RCR_ATTESTATION_ID", "1234"),
        (
            "RCR_ATTESTATION_URL",
            "https://github.com/acme/widget/attestations/1234",
        ),
    ]);
    assert_eq!(
        read(&attested, false)?,
        Some(json!({
            "status":"attested","kinds":["build-provenance"],"id":"1234",
            "url":"https://github.com/acme/widget/attestations/1234",
        }))
    );
    for missing in [
        values(&[("RCR_ATTESTATIONS", "build-provenance")]),
        values(&[
            ("RCR_ATTESTATIONS", "build-provenance"),
            ("RCR_ATTESTATION_ID", ""),
        ]),
    ] {
        let error = read(&missing, false).unwrap_err().to_string();
        assert!(error.contains("nothing was published"), "{error}");
    }
    assert_eq!(
        read(&values(&[("RCR_ATTESTATIONS", "build-provenance")]), true)?,
        Some(json!({
            "status":"skipped","kinds":["build-provenance"],
            "reason":"a source-only GitHub release publishes no files to attest",
        }))
    );
    for invalid in ["true", "provenance", "build-provenance slsa"] {
        let error = read(&values(&[("RCR_ATTESTATIONS", invalid)]), false).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("attestations accepts build-provenance, not "),
            "{error}"
        );
    }
    assert_eq!(
        Attestation::parse_list("build-provenance\tbuild-provenance,")?,
        [Attestation::BuildProvenance]
    );
    Ok(())
}

#[test]
fn attestation_verification_checks_every_published_file() -> TestResult {
    use crate::package::checksum;
    use std::cell::RefCell;

    let temporary = tempfile::tempdir()?;
    let directory = &dunce::canonicalize(temporary.path())?;
    let asset = b"installer bytes";
    fs::write(directory.join("installer.tar.gz"), asset)?;
    let inventory = directory.join("product-0.1.0.assets.json");
    fs::write(
        &inventory,
        serde_json::to_vec(&json!({
            "name": "product", "version": "0.1.0", "commit": "a".repeat(40),
            "assets": [{"filename": "installer.tar.gz", "size": asset.len(), "checksum": checksum(asset)}],
        }))?,
    )?;
    let artifact = Artifact::open_assets(&inventory)?;
    let checked = RefCell::new(Vec::new());
    let verified = verify_attestations(&artifact, "acme/widget", &|file| {
        checked.borrow_mut().push(file.to_owned());
        Ok(())
    })?;
    assert_eq!(
        checked.into_inner(),
        [directory.join("installer.tar.gz"), inventory.clone()]
    );
    assert_eq!(verified["repository"], "acme/widget");
    assert_eq!(verified["subjects"][0]["name"], "installer.tar.gz");
    assert_eq!(verified["subjects"][0]["sha256"], checksum(asset));
    assert_eq!(verified["subjects"][1]["name"], "product-0.1.0.assets.json");
    let error = verify_attestations(&artifact, "acme/widget", &|file| {
        if file.ends_with("installer.tar.gz") {
            Err(Error::invalid("gh failed"))
        } else {
            Ok(())
        }
    })
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(
            "installer.tar.gz has no valid build provenance attestation from acme/widget"
        ),
        "{error}"
    );
    Ok(())
}
