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
    guard(&|key| valid.get(key).cloned(), &[], false)?;
    for (key, value) in [
        ("GITHUB_EVENT_NAME", "push"),
        ("GITHUB_REF", "refs/heads/topic"),
        ("RUNNER_ENVIRONMENT", "self-hosted"),
        ("CARGO_REGISTRY_TOKEN", "unexpected-stored-token"),
        ("GITHUB_SERVER_URL", "https://example.invalid"),
    ] {
        let mut invalid = valid.clone();
        invalid.insert(key.into(), value.into());
        assert!(guard(&|key| invalid.get(key).cloned(), &[], false).is_err());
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
        guard(&|key| values.get(key).cloned(), &listed, false)?;
    }
    for reference in [
        "refs/heads/topic",
        "refs/heads/1-2-stable-extra",
        "refs/heads/1-2",
        "refs/tags/1-2-stable",
        "1-2-stable",
    ] {
        let values = values(reference);
        let error = guard(&|key| values.get(key).cloned(), &listed, false).unwrap_err();
        assert!(error.to_string().contains("listed in branches"));
    }
    // The list replaces the default branch instead of extending it.
    let default = values("refs/heads/main");
    assert!(
        guard(
            &|key| default.get(key).cloned(),
            &["1-2-stable".to_owned()],
            false
        )
        .is_err()
    );
    // Patterns are compared as literal names.
    let stable = values("refs/heads/1-2-stable");
    assert!(
        guard(
            &|key| stable.get(key).cloned(),
            &["*-stable".to_owned()],
            false
        )
        .is_err()
    );
    let mut pushed = values("refs/heads/1-2-stable");
    pushed.insert("GITHUB_EVENT_NAME".into(), "push".into());
    assert!(guard(&|key| pushed.get(key).cloned(), &listed, false).is_err());
    Ok(())
}

#[test]
fn channel_builds_accept_workflow_run_of_a_successful_push_to_a_release_branch() -> Result {
    let temporary = tempfile::tempdir()?;
    let sha = "a".repeat(40);
    let event = |change: &dyn Fn(&mut Value)| -> Result<std::path::PathBuf> {
        let mut event = json!({"workflow_run": {
            "conclusion": "success", "event": "push", "head_branch": "main", "head_sha": sha,
            "head_repository": {"full_name": "acme/widget"},
        }});
        change(&mut event);
        let path = temporary.path().join(format!("{}.json", rand_name(&event)));
        fs::write(&path, serde_json::to_vec(&event)?)?;
        Ok(path)
    };
    let values = |path: &Path| -> BTreeMap<String, String> {
        [
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_EVENT_NAME", "workflow_run"),
            ("GITHUB_EVENT_PATH", path.to_str().unwrap()),
            ("GITHUB_REF", "refs/heads/main"),
            ("GITHUB_REPOSITORY", "acme/widget"),
            ("RCR_DEFAULT_BRANCH", "main"),
            ("RUNNER_ENVIRONMENT", "github-hosted"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect()
    };
    let valid = values(&event(&|_| {})?);
    assert_eq!(
        guard(&|key| valid.get(key).cloned(), &[], true)?,
        Some(SourceCommit {
            branch: "main".into(),
            sha: sha.clone(),
            origin: "github.event.workflow_run.head_sha",
        })
    );
    // Only a channel build runs from workflow_run.
    assert!(guard(&|key| valid.get(key).cloned(), &[], false).is_err());
    // A listed branch other than the default qualifies too, but only a listed one.
    let stable = values(&event(&|event| {
        event["workflow_run"]["head_branch"] = "1-x".into()
    })?);
    assert!(guard(&|key| stable.get(key).cloned(), &[], true).is_err());
    assert!(guard(&|key| stable.get(key).cloned(), &["1-x".to_owned()], true).is_ok());
    let changes: [&dyn Fn(&mut Value); 5] = [
        &|event| event["workflow_run"]["conclusion"] = "failure".into(),
        &|event| event["workflow_run"]["event"] = "pull_request".into(),
        &|event| event["workflow_run"]["head_repository"]["full_name"] = "fork/widget".into(),
        &|event| event["workflow_run"]["head_branch"] = "topic".into(),
        &|event| event["workflow_run"]["head_sha"] = "HEAD".into(),
    ];
    for change in changes {
        let invalid = values(&event(change)?);
        let error = guard(&|key| invalid.get(key).cloned(), &[], true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("successful run for a push"), "{error}");
    }
    let mut hosted = valid.clone();
    hosted.insert("RUNNER_ENVIRONMENT".into(), "self-hosted".into());
    assert!(guard(&|key| hosted.get(key).cloned(), &[], true).is_err());
    // A dispatched channel build needs no event payload.
    let mut dispatched = valid.clone();
    dispatched.insert("GITHUB_EVENT_NAME".into(), "workflow_dispatch".into());
    dispatched.remove("GITHUB_EVENT_PATH");
    assert_eq!(guard(&|key| dispatched.get(key).cloned(), &[], true)?, None);
    // The event already names the commit.
    let mut both = valid.clone();
    both.insert("RCR_COMMIT".into(), sha);
    let error = guard(&|key| both.get(key).cloned(), &[], true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("accepts no commit input"), "{error}");
    Ok(())
}

#[test]
fn a_dispatch_accepts_a_full_commit_sha_on_the_dispatched_branch() -> Result {
    let sha = "a".repeat(40);
    let request = |reference: &str, commit: &str| {
        let values: BTreeMap<String, String> = [
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_EVENT_NAME", "workflow_dispatch"),
            ("GITHUB_REF", reference),
            ("RCR_DEFAULT_BRANCH", "main"),
            ("RCR_COMMIT", commit),
            ("RUNNER_ENVIRONMENT", "github-hosted"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        guard(
            &|key| values.get(key).cloned(),
            &["main".to_owned(), "release/1-x".to_owned()],
            false,
        )
    };
    for branch in ["main", "release/1-x"] {
        assert_eq!(
            request(&format!("refs/heads/{branch}"), &sha)?,
            Some(SourceCommit {
                branch: branch.into(),
                sha: sha.clone(),
                origin: "the commit input",
            })
        );
    }
    assert_eq!(request("refs/heads/main", "")?, None);
    for invalid in ["main", "HEAD", &sha[..39], &format!("{sha}0")] {
        let error = request("refs/heads/main", invalid).unwrap_err().to_string();
        assert!(error.contains("full 40-character commit SHA"), "{error}");
    }
    // The commit does not replace the check of the branch.
    assert!(request("refs/heads/topic", &sha).is_err());
    Ok(())
}

#[test]
fn only_a_release_that_starts_at_the_branch_head_refuses_a_commit() {
    for updates in [BranchUpdates::Push, BranchUpdates::PullRequest] {
        let error = check_commit_input(updates, false).unwrap_err().to_string();
        assert!(
            error.contains("starts at the head of its branch"),
            "{error}"
        );
        assert!(check_commit_input(updates, true).is_ok(), "{updates:?}");
    }
    for channel in [true, false] {
        assert!(check_commit_input(BranchUpdates::None, channel).is_ok());
    }
}

fn rand_name(value: &Value) -> String {
    checksum(value.to_string().as_bytes())
}

#[test]
fn attaching_checks_out_the_tested_commit_on_its_branch() -> Result {
    let project = crate::testing::GitProject::cargo_library()?;
    let root = project.root();
    let head = crate::command::text(crate::command::run(root, "git", &["rev-parse", "HEAD"])?)?;
    crate::command::run(root, "git", &["switch", "--detach", "HEAD"])?;
    let tested = SourceCommit {
        branch: "master".into(),
        sha: "b".repeat(40),
        origin: "github.event.workflow_run.head_sha",
    };
    let error = attach(root, &tested).unwrap_err().to_string();
    assert!(
        error.contains("check out github.event.workflow_run.head_sha"),
        "{error}"
    );
    attach(
        root,
        &SourceCommit {
            sha: head.clone(),
            ..tested
        },
    )?;
    assert_eq!(
        crate::command::text(crate::command::run(
            root,
            "git",
            &["symbolic-ref", "--short", "HEAD"]
        )?)?,
        "master"
    );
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
fn attestation_input_requires_an_attestation_of_each_kind() -> Result {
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
    let sbom = [
        ("RCR_SBOM_ATTESTATION_ID", "5678"),
        ("RCR_SBOM_ATTESTATION_URL", "https://example.com/5678"),
    ];
    let only = values(&[("RCR_ATTESTATIONS", "sbom"), sbom[0], sbom[1]]);
    assert_eq!(
        read(&only, false)?,
        Some(json!({
            "status":"attested","kinds":["sbom"],
            "sbom":{"id":"5678","url":"https://example.com/5678"},
        }))
    );
    let both = ("RCR_ATTESTATIONS", "build-provenance sbom");
    let provenance = ("RCR_ATTESTATION_ID", "1234");
    let read_both = read(&values(&[both, provenance, sbom[0]]), false)?.unwrap();
    assert_eq!(read_both["kinds"], json!(["build-provenance", "sbom"]));
    assert_eq!(read_both["id"], "1234");
    assert_eq!(read_both["sbom"], json!({"id":"5678","url":null}));
    // One attestation does not stand in for the other.
    for (present, missing) in [(provenance, "sbom"), (sbom[0], "build-provenance")] {
        let error = read(&values(&[both, present]), false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("asks for {missing} but")),
            "{error}"
        );
    }
    for invalid in ["true", "provenance", "build-provenance slsa"] {
        let error = read(&values(&[("RCR_ATTESTATIONS", invalid)]), false).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("attestations accepts build-provenance and sbom, not "),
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
fn sbom_attestations_need_the_configuration_key() {
    let mut config = crate::cli::Configuration::default();
    assert!(require_sbom(&[Attestation::BuildProvenance], &config).is_ok());
    let error = require_sbom(&[Attestation::Sbom], &config).unwrap_err();
    assert!(error.to_string().contains("has no sbom key"), "{error}");
    config.sbom = Some(crate::package::SbomSource::Path(
        "target/release.spdx.json".into(),
    ));
    assert!(require_sbom(&[Attestation::Sbom], &config).is_ok());
}

#[test]
fn attestation_signers_are_the_repository_and_the_reusable_workflow() {
    let signer = regex::Regex::new(&attestation_signer("acme/widget.rs")).unwrap();
    let reusable =
        "https://github.com/dblock/rust-crate-release/.github/workflows/release.yml".to_owned();
    for accepted in [
        "https://github.com/Acme/widget.rs/.github/workflows/publish.yml@refs/heads/main",
        &format!("{reusable}@refs/tags/v0.6.1"),
        &format!("{reusable}@{}", "0a".repeat(20)),
    ] {
        assert!(signer.is_match(accepted), "{accepted}");
    }
    for refused in [
        "https://github.com/acme/widget-rs/.github/workflows/publish.yml@refs/heads/main",
        "https://github.com/acme/widget.rs-fork/.github/workflows/publish.yml@refs/heads/main",
        "https://github.com/dblock/rust-crate-release/.github/workflows/test.yml@refs/heads/master",
        &format!("{reusable}.other.yml@refs/heads/master"),
        &format!("{reusable}@other.yml@refs/heads/master"),
        &format!("https://example.com/{reusable}@refs/heads/master"),
    ] {
        assert!(!signer.is_match(refused), "{refused}");
    }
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
    let provenance = [Attestation::BuildProvenance];
    let checked = RefCell::new(Vec::new());
    let verified = verify_attestations(&artifact, &[], &provenance, "acme/widget", &|file, _| {
        checked.borrow_mut().push(file.to_owned());
        Ok(Vec::new())
    })?;
    assert_eq!(
        checked.into_inner(),
        [directory.join("installer.tar.gz"), inventory.clone()]
    );
    assert_eq!(verified["repository"], "acme/widget");
    assert_eq!(verified["subjects"][0]["name"], "installer.tar.gz");
    assert_eq!(verified["subjects"][0]["sha256"], checksum(asset));
    assert_eq!(verified["subjects"][1]["name"], "product-0.1.0.assets.json");
    assert_eq!(verified["kinds"], json!(["build-provenance"]));
    let error = verify_attestations(&artifact, &[], &provenance, "acme/widget", &|file, _| {
        if file.ends_with("installer.tar.gz") {
            Err(Error::invalid("gh failed"))
        } else {
            Ok(Vec::new())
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

/// What `gh attestation verify --format json` prints for attestations that hold `documents`.
fn attested(documents: &[&str]) -> Vec<u8> {
    let attestations: Vec<_> = documents
        .iter()
        .map(|document| {
            format!(r#"{{"verificationResult":{{"statement":{{"predicate":{document}}}}}}}"#)
        })
        .collect();
    format!("[{}]", attestations.join(",")).into_bytes()
}

#[test]
fn attestation_verification_checks_exactly_the_named_kinds() -> TestResult {
    use std::cell::RefCell;

    let temporary = tempfile::tempdir()?;
    let sbom = br#"{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT"}"#;
    fs::write(temporary.path().join("release.spdx.json"), sbom)?;
    let inventory = temporary.path().join("product-0.1.0.assets.json");
    fs::write(
        &inventory,
        serde_json::to_vec(&json!({
            "name": "product", "version": "0.1.0", "commit": "a".repeat(40),
            "assets": [{"filename": "release.spdx.json", "size": sbom.len(), "checksum": checksum(sbom)}],
        }))?,
    )?;
    let artifact = Artifact::open_assets(&inventory)?;
    let run = |artifact: &Artifact, kinds: &[Attestation], missing: Option<&str>| {
        let types = RefCell::new(Vec::new());
        verify_attestations(artifact, &[], kinds, "acme/widget", &|_, predicate_type| {
            types.borrow_mut().push(predicate_type.map(str::to_owned));
            if missing.is_some() && predicate_type == missing {
                return Err(Error::invalid("gh failed"));
            }
            Ok(attested(&[std::str::from_utf8(sbom).unwrap()]))
        })
        .map(|_| types.into_inner())
    };
    let spdx = "https://spdx.dev/Document/v2.3";
    let error = run(&artifact, &[Attestation::Sbom], None).unwrap_err();
    assert!(error.to_string().contains("has no SBOM"), "{error}");
    let artifact = artifact.with_sbom("release.spdx.json")?;
    assert_eq!(
        run(&artifact, &[Attestation::Sbom], None)?,
        [Some(spdx.to_owned()), Some(spdx.to_owned())]
    );
    assert_eq!(
        run(&artifact, &[Attestation::BuildProvenance], Some(spdx))?,
        [None, None]
    );
    let both = [Attestation::Sbom, Attestation::BuildProvenance];
    assert_eq!(run(&artifact, &both, None)?.len(), 4);
    let error = run(&artifact, &both, Some(spdx)).unwrap_err().to_string();
    assert!(
        error.contains("release.spdx.json has no valid SBOM attestation from acme/widget"),
        "{error}"
    );
    let verify = |documents: &[&str]| {
        verify_attestations(
            &artifact,
            &[],
            &[Attestation::Sbom],
            "acme/widget",
            &|_, _| Ok(attested(documents)),
        )
    };
    let other = r#"{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-OTHER"}"#;
    // An earlier attempt can have signed another SBOM for the same file.
    verify(&[other, std::str::from_utf8(sbom)?])?;
    for documents in [&[other][..], &[]] {
        let error = verify(documents).unwrap_err().to_string();
        assert!(
            error.contains(
                "no SBOM signed for release.spdx.json matches release.spdx.json, the SBOM of this release"
            ),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn image_attestations_need_the_retained_image_at_the_version_tag() -> TestResult {
    use crate::container::archive;
    use std::cell::RefCell;

    let temporary = tempfile::tempdir()?;
    let inventory = temporary.path().join("product-1.2.3.assets.json");
    fs::write(temporary.path().join("a.txt"), "a")?;
    fs::write(
        &inventory,
        serde_json::to_vec(&json!({
            "name": "product", "version": "1.2.3", "commit": "a".repeat(40),
            "assets": [{"filename": "a.txt", "size": 1, "checksum": checksum(b"a")}],
        }))?,
    )?;
    let artifact = Artifact::open_assets(&inventory)?;
    let index = archive::index(&[archive::read(&archive::tests::archive(
        "amd64",
        &[b"layer"],
        true,
    ))?])?;
    let checked = RefCell::new(Vec::new());
    let verify = |held: Option<&str>, attested: bool| {
        let registry = crate::container::tests::Memory::default();
        if let Some(digest) = held {
            let mut manifests = registry.manifests.lock().unwrap();
            manifests.insert("1.2.3".into(), digest.into());
        }
        let image = PublishedImage {
            name: "ghcr.io/acme/widget".into(),
            tag: "1.2.3".into(),
            index: index.clone(),
            registry: Box::new(registry),
        };
        checked.borrow_mut().clear();
        let provenance = [Attestation::BuildProvenance];
        verify_attestations(
            &artifact,
            &[image],
            &provenance,
            "acme/widget",
            &|file, _| {
                let digest = archive::digest(&fs::read(file)?);
                let image = digest == index.digest;
                checked.borrow_mut().push(digest);
                if image && !attested {
                    return Err(Error::invalid("gh failed"));
                }
                Ok(Vec::new())
            },
        )
    };
    let verified = verify(Some(&index.digest), true)?;
    assert_eq!(checked.borrow().len(), 3);
    assert_eq!(checked.borrow().last(), Some(&index.digest));
    assert_eq!(
        verified["subjects"][2],
        json!({"name":"ghcr.io/acme/widget","sha256":index.digest["sha256:".len()..]})
    );
    for (held, attested, message) in [
        (
            Some(&*index.digest),
            false,
            "ghcr.io/acme/widget has no valid build provenance attestation from acme/widget",
        ),
        (None, true, "ghcr.io/acme/widget has no tag 1.2.3"),
        (
            Some("sha256:other"),
            true,
            "ghcr.io/acme/widget:1.2.3 holds sha256:other, not the image",
        ),
    ] {
        let error = verify(held, attested).unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
    }
    Ok(())
}

#[test]
fn subject_checksums_refuse_a_name_with_a_line_break() -> Result {
    let subject = |name: &str| Subject {
        name: name.into(),
        sha256: "ab".into(),
    };
    assert_eq!(
        subject_checksums(&[subject("a b.txt"), subject("ghcr.io/acme/widget")])?,
        "ab  a b.txt\nab  ghcr.io/acme/widget\n"
    );
    assert!(subject_checksums(&[subject("a\nb")]).is_err());
    Ok(())
}

struct UploadExecution;

impl ExecutionProvider for UploadExecution {
    fn metadata(&self) -> crate::execution::RunMetadata {
        crate::execution::RunMetadata {
            platform: "github".into(),
            repository: Some("fixture/project".into()),
            run_id: Some("42".into()),
            attempt: Some("1".into()),
            ..Default::default()
        }
    }

    fn summary(&self, _markdown: &str) -> Result {
        Ok(())
    }
}

const METADATA: &str = "/repos/fixture/project/actions/artifacts/123";
const ZIP: &str = "/repos/fixture/project/actions/artifacts/123/zip";

/// Verifies a source-only upload against a simulator, after `change` alters its answers.
/// Returns the result, the requested targets and the waits, which never sleep.
fn verify_upload(change: impl FnOnce(&mut Value)) -> TestResult<(Result, Vec<String>, Vec<u64>)> {
    let directory = tempfile::tempdir()?;
    let files = ["widget-1.0.0.bundle", "source-inputs.json"]
        .map(|name| (name.to_owned(), name.as_bytes().to_vec()));
    for (name, bytes) in &files {
        std::fs::write(directory.path().join(name), bytes)?;
    }
    let zip = zip_files(&files)?;
    let digest = format!("sha256:{}", checksum(&zip));
    let server = Server::new(zip)?;
    {
        let mut metadata = server.metadata.lock().unwrap();
        metadata["digest"] = digest.into();
        change(&mut metadata);
    }
    let waits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = waits.clone();
    let mut preserver = GitHubArtifacts::for_test_server(123, &server.endpoint)?.source_only();
    preserver.http.wait = std::sync::Arc::new(move |delay: std::time::Duration| {
        recorded.lock().unwrap().push(delay.as_secs());
    });
    let version = semver::Version::new(1, 0, 0);
    let release = Release::new(
        "widget",
        version.clone(),
        version,
        "a".repeat(40),
        "2026/01/01",
    )?;
    let result = preserver.preserve(&release, directory.path(), &UploadExecution);
    let requests = server
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| request.split_whitespace().nth(1).map(str::to_owned))
        .collect();
    let waits = waits.lock().unwrap().clone();
    Ok((result, requests, waits))
}

fn count(requests: &[String], target: &str) -> usize {
    requests.iter().filter(|request| *request == target).count()
}

#[test]
fn upload_verification_waits_for_an_artifact_github_does_not_find_yet() -> TestResult {
    let (result, requests, waits) = verify_upload(|metadata| {
        metadata["failures"] = json!({
            METADATA: ["404 Not Found", 5],
            ZIP: ["404 Not Found", 5],
        });
    })?;
    result?;
    assert_eq!(count(&requests, METADATA), 6);
    assert_eq!(count(&requests, ZIP), 6);
    assert_eq!(waits, [5; 10]);
    Ok(())
}

#[test]
fn upload_verification_gives_up_after_six_tries() -> TestResult {
    for target in [METADATA, ZIP] {
        let (result, requests, waits) = verify_upload(|metadata| {
            metadata["failures"] = json!({ target: ["404 Not Found", 100] });
        })?;
        assert!(result.is_err(), "{target}");
        assert_eq!(count(&requests, target), 6, "{target}");
        assert_eq!(waits, [5; 5], "{target}");
    }
    Ok(())
}

#[test]
fn upload_verification_never_retries_other_failures() -> TestResult {
    for target in [METADATA, ZIP] {
        for status in [
            "401 Unauthorized",
            "403 Forbidden",
            "500 Internal Server Error",
        ] {
            let (result, requests, waits) = verify_upload(|metadata| {
                metadata["failures"] = json!({ target: [status, 100] });
            })?;
            assert!(result.is_err(), "{target} {status}");
            assert_eq!(count(&requests, target), 1, "{target} {status}");
            assert!(waits.is_empty(), "{target} {status}");
        }
    }
    for (field, value) in [
        ("name", json!("rcr-release-43-1")),
        ("name", json!("rcr-release-42-2")),
        ("workflow_run", json!({"id":43})),
        ("digest", json!("sha256:wrong")),
        ("size_in_bytes", json!(1)),
    ] {
        let (result, requests, waits) = verify_upload(|metadata| metadata[field] = value)?;
        assert!(result.is_err(), "{field}");
        assert_eq!(count(&requests, METADATA), 1, "{field}");
        assert!(count(&requests, ZIP) <= 1, "{field}");
        assert!(waits.is_empty(), "{field}");
    }
    Ok(())
}
