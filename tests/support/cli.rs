use rust_crate_release::git::{Git, ReleaseRepository};
use rust_crate_release::testing::GitProject;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{RefUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "../../src/actions/test_support.rs"]
mod artifacts;
#[path = "registry.rs"]
mod registry;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Runs without the variables of a surrounding release: rcr's own release runs these tests too, with
/// the inputs and attestations of that release in the environment.
fn process(binary: &Path, root: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .current_dir(root)
        .env_remove("CRATE_ARCHIVE")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_EVENT_PATH")
        .env_remove("GITHUB_STEP_SUMMARY");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("RCR_") {
            command.env_remove(key);
        }
    }
    command
}

fn success(output: Output) -> Result<Value> {
    if !output.status.success() {
        return Err(format!("CLI failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn commit(root: &Path) -> Result {
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "feat: configure real CLI fixture"],
        vec!["push", "origin", "master"],
    ] {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
    }
    Ok(())
}

/// Shared by the source executable and the binary installed from the actual archive.
#[allow(dead_code)]
pub fn check(binary: &Path) -> Result {
    run_scenarios(&scenarios(), 4, |check| check(binary))
}

/// Runs every `count`th scenario from `index` in order, so that a test runner can schedule shards.
#[allow(dead_code)]
pub fn check_shard(binary: &Path, index: usize, count: usize) -> Result {
    let shard: Vec<_> = scenarios().into_iter().skip(index).step_by(count).collect();
    run_scenarios(&shard, 1, |check| check(binary))
}

type Check = fn(&Path) -> Result;

fn scenarios() -> Vec<(&'static str, Check)> {
    let checks: Vec<(&str, Check)> = vec![
        ("Archive Override (Provided)", |binary| {
            check_archive_override(binary, "provided")
        }),
        ("Actions Artifact Verification", check_action),
        ("Archive Override (Unset)", |binary| {
            check_archive_override(binary, "unset")
        }),
        ("Archive Override (Empty)", |binary| {
            check_archive_override(binary, "empty")
        }),
        ("Default Intridea Changelog", |binary| {
            check_without_configuration(
                binary,
                Some("## 0.1.0 (Next)\n\n- Initial fixture.\n- Your contribution here.\n"),
                Some("## 0.1.1 (Next)"),
            )
        }),
        ("Default Keep a Changelog", |binary| {
            check_without_configuration(
                binary,
                Some("## [Unreleased]\n\n- Initial fixture.\n"),
                Some("## [Unreleased]"),
            )
        }),
        ("Default Without Changelog", |binary| {
            check_without_configuration(binary, None, None)
        }),
        ("Semantic Release", check_semantic),
        ("Version References", check_version_references),
        ("Prerelease Version", check_prerelease),
        ("Floating Tags", check_floating_tags),
        ("Setup Commands", check_setup),
        ("Several Crates", check_crate_set),
        ("Pull Request Notes", check_pull_request_notes),
        (
            "Tag-Only Pull Request Notes",
            check_tag_only_pull_request_notes,
        ),
        ("Configuration and Run Binding", check_configuration),
        ("Patch Branch Release", check_patch_branch),
        ("Unknown Changelogs", check_unknown_changelog),
        ("Crate SBOM", check_crate_sbom),
        ("Crate SBOM Actions", check_crate_sbom_actions),
        ("Generated SBOM", check_generated_sbom),
        ("GitHub-Only Lifecycle", check_github),
        ("GitHub-Only Actions", check_github_actions),
        ("Release Through a Pull Request", check_release_pull_request),
        ("GitHub-Only Binary Workspace", check_binary),
        ("GitHub-Only Binary Actions", check_binary_actions),
        ("Renamed Binary Assets", check_renamed_assets),
        ("GitHub-Only Binary Downloads", check_binary_downloads),
        ("GitHub-Only Container Images", check_container_images),
        ("Generated Container SBOM", check_generated_container_sbom),
        ("Missing Container Login", check_missing_container_login),
        ("Missing Container Image", check_missing_container_image),
        ("Prerelease Channel Build", check_channel),
        ("Tag-Only Release", check_tag_only),
        ("Tag-Only Set Version", check_tag_only_set_version),
        ("Tag-Only Container Images", check_tag_only_images),
        ("Tag-Only Placeholder Version", check_tag_only_placeholder),
        ("Tag-Only Channel Jobs", check_tag_only_channel_jobs),
        ("Tag-Only Source Commit", check_tag_only_source),
        ("Release of an Earlier Commit", check_earlier_commit),
        ("Source Commit Images and SBOM", check_source_commit_images),
    ];
    #[cfg(unix)]
    let checks = [
        checks,
        vec![("Notification Hooks", check_notifications as Check)],
    ]
    .concat();
    checks
}

fn binary_project() -> Result<GitProject> {
    let fixture = GitProject::new(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"product\", \"xtask\"]\nresolver = \"3\"\n[workspace.dependencies]\nproduct = { path = \"product\", version = \"=0.1.0\" }\n",
        ),
        (
            "product/Cargo.toml",
            "[package]\nname = \"product\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
        ),
        (
            "product/src/lib.rs",
            "pub fn version() -> &'static str { env!(\"CARGO_PKG_VERSION\") }\n",
        ),
        (
            "product/src/main.rs",
            "fn main() { println!(\"{}\", product::version()); }\n",
        ),
        (
            "xtask/Cargo.toml",
            "[package]\nname = \"xtask\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n[dependencies]\nproduct.workspace = true\nsha2 = \"0.11.1\"\n",
        ),
        (
            "xtask/src/main.rs",
            r#"use std::{env,fs,path::PathBuf,process::Command};
use sha2::{Digest,Sha256};
fn checksum(bytes: &[u8]) -> String { Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect() }
fn main() {
    match env::args().nth(1).unwrap().as_str() {
        "package" => {
            assert_eq!(env::var("RCR_RELEASE_VERSION").unwrap(), product::version());
            assert!(Command::new("cargo").args(["build","--locked","--offline","--package","product"]).status().unwrap().success());
            fs::create_dir_all("target/package").unwrap();
            let exe = format!("product{}", env::consts::EXE_SUFFIX);
            fs::copy(PathBuf::from("target/debug").join(&exe), PathBuf::from("target/package").join("installer.bin")).unwrap();
            assert!(Command::new("tar").args(["-czf","target/package/installer.tar.gz","-C","target/package","installer.bin"]).status().unwrap().success());
            let bytes = fs::read("target/package/installer.tar.gz").unwrap();
            fs::write("target/package/SHA256SUMS", format!("{}  installer.tar.gz\n", checksum(&bytes))).unwrap();
            fs::write("target/package/product.spdx.json", "{\"spdxVersion\":\"SPDX-2.3\",\"SPDXID\":\"SPDXRef-DOCUMENT\"}").unwrap();
        }
        "check" => {
            assert!(env::var_os("RCR_FIXTURE_FAIL_CHECK").is_none(), "expected retained checker failure");
            let directory = PathBuf::from(env::var("RCR_ASSET_DIRECTORY").unwrap());
            assert_eq!(PathBuf::from(env::args().nth(2).unwrap()), directory);
            let bytes = fs::read(directory.join("installer.tar.gz")).unwrap();
            let sums = fs::read_to_string(directory.join("SHA256SUMS")).unwrap();
            assert_eq!(sums, format!("{}  installer.tar.gz\n", checksum(&bytes)));
            let extracted = directory.join("fixture-unpack");
            fs::create_dir(&extracted).unwrap();
            assert!(Command::new("tar").arg("-xzf").arg(directory.join("installer.tar.gz")).arg("-C").arg(&extracted).status().unwrap().success());
            let executable = extracted.join(format!("check-installer{}", env::consts::EXE_SUFFIX));
            fs::rename(extracted.join("installer.bin"), &executable).unwrap();
            #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap(); }
            let output = Command::new(&executable).output().unwrap();
            fs::remove_dir_all(extracted).unwrap();
            assert!(output.status.success());
            let version = env::var("RCR_RELEASE_VERSION").unwrap();
            assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), version);
            assert_eq!(env::args().nth(3).unwrap(), version);
        }
        _ => panic!("unknown fixture operation"),
    }
}
"#,
        ),
        (".gitignore", "/target/\n"),
        (
            "CHANGELOG.md",
            "# Changelog\n\n## [Unreleased]\n\n- Initial binary release.\n",
        ),
        (
            "rcr.toml",
            "destinations = [\"github\"]\nmanifest = \"product/Cargo.toml\"\npackage-command = [\"cargo\", \"run\", \"--locked\", \"--offline\", \"--package\", \"xtask\", \"--\", \"package\"]\nartifact-check-command = [\"cargo\", \"run\", \"--locked\", \"--offline\", \"--package\", \"xtask\", \"--\", \"check\", \"{artifact-directory}\", \"{release-version}\"]\nassets = [\"target/package/installer.tar.gz\", \"target/package/SHA256SUMS\"]\nvalidation = [[\"cargo\", \"check\", \"--locked\", \"--offline\", \"--workspace\"]]\n",
        ),
    ])?;
    let generated = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(fixture.root())
        .output()?;
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    commit(fixture.root())?;
    Ok(fixture)
}

fn binary_command(binary: &Path, fixture: &GitProject) -> Command {
    binary_command_in(binary, fixture, fixture.root())
}

/// Runs in `root`, which can be another checkout of the fixture.
fn binary_command_in(binary: &Path, fixture: &GitProject, root: &Path) -> Command {
    let mut command = process(binary, root);
    command
        .arg("--test-host")
        .arg(fixture.temporary_directory().join("hosting"))
        .env("GITHUB_ACTIONS", "true")
        .env("GITHUB_SERVER_URL", "https://github.com")
        .env("GITHUB_EVENT_NAME", "workflow_dispatch")
        .env("GITHUB_REF", "refs/heads/master")
        .env("GITHUB_REPOSITORY", "fixture/project")
        .env("GITHUB_RUN_ID", "42")
        .env("GITHUB_RUN_ATTEMPT", "1")
        .env(
            "GITHUB_WORKFLOW_REF",
            "fixture/project/.github/workflows/release.yml@refs/heads/master",
        )
        .env("RUNNER_ENVIRONMENT", "github-hosted")
        .env("RCR_DEFAULT_BRANCH", "master")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN");
    command
}

/// Also publishes and attests an SBOM, which an asset glob selects too.
fn check_binary_actions(binary: &Path) -> Result {
    const KINDS: &str = "build-provenance sbom";
    let fixture = binary_project()?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = || {
        let mut command = binary_command(binary, &fixture);
        command.env("GITHUB_OUTPUT", &outputs);
        command
    };
    let guard = || {
        action()
            .env("RCR_ATTESTATIONS", KINDS)
            .args(["actions", "guard"])
            .output()
    };
    let unconfigured = guard()?;
    assert!(!unconfigured.status.success());
    assert!(
        String::from_utf8_lossy(&unconfigured.stderr).contains("rcr.toml has no sbom key"),
        "{}",
        String::from_utf8_lossy(&unconfigured.stderr)
    );
    let config = fs::read_to_string(fixture.root().join("rcr.toml"))?.replace(
        "\"target/package/SHA256SUMS\"]",
        "\"target/package/SHA256SUMS\", \"target/package/*.spdx.json\"]\nsbom = \"target/package/product.spdx.json\"",
    );
    fs::write(fixture.root().join("rcr.toml"), config)?;
    commit(fixture.root())?;
    success(guard()?)?;
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(
        prepared["archive"].as_str().unwrap(),
    ))?;
    assert_eq!(
        artifact
            .asset_bytes()?
            .iter()
            .filter(|(name, _)| name == "product.spdx.json")
            .count(),
        1
    );
    let directory = artifact.path().parent().unwrap();
    let mut files = artifact.asset_bytes()?;
    for name in ["product-0.1.0.bundle", "source-inputs.json"] {
        files.push((name.into(), fs::read(directory.join(name))?));
    }
    let text = fs::read_to_string(&outputs)?;
    assert_eq!(
        text.lines()
            .filter(|line| *line == directory.join("source-inputs.json").to_string_lossy())
            .count(),
        1
    );
    for (name, _) in &files {
        assert!(
            text.contains(directory.join(name).to_str().unwrap()),
            "{text}"
        );
    }
    let sbom = prepared["sbom"].as_str().unwrap();
    assert_eq!(Path::new(sbom), directory.join("product.spdx.json"));
    assert!(text.lines().any(|line| line == format!("sbom={sbom}")));
    // Exactly the published files are attestation subjects: the assets and their inventory.
    let published: Vec<_> = artifact
        .asset_bytes()?
        .into_iter()
        .map(|(name, bytes)| (name, sha256(&bytes)))
        .collect();
    assert_eq!(attestation_subjects(&text)?, published);
    let server = artifacts::Server::new(artifacts::zip_files(&files)?)?;
    let release = || {
        let mut command = action();
        command
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"]);
        command
    };
    let hosted = fixture.temporary_directory().join("hosting/v0.1.0");
    // A missing attestation of either kind stops the release before anything is published.
    for present in ["RCR_ATTESTATION_ID", "RCR_SBOM_ATTESTATION_ID"] {
        let unattested = release()
            .env("RCR_ATTESTATIONS", KINDS)
            .env(present, "1234")
            .output()?;
        assert!(!unattested.status.success());
        assert!(String::from_utf8_lossy(&unattested.stderr).contains("nothing was published"));
        assert!(!hosted.exists());
    }
    let completed = success(
        release()
            .env("RCR_ATTESTATIONS", KINDS)
            .env("RCR_ATTESTATION_ID", "1234")
            .env("RCR_SBOM_ATTESTATION_ID", "5678")
            .env(
                "RCR_ATTESTATION_URL",
                "https://github.com/fixture/project/attestations/1234",
            )
            .output()?,
    )?;
    assert_eq!(completed["verification"]["status"], "verified");
    for (name, bytes) in artifact.asset_bytes()? {
        assert_eq!(fs::read(hosted.join(name))?, bytes);
    }
    let attestation = &completed["attestation"];
    assert_eq!(attestation["status"], "attested");
    assert_eq!(
        attestation["kinds"],
        serde_json::json!(["build-provenance", "sbom"])
    );
    assert_eq!(attestation["id"], "1234");
    assert_eq!(attestation["sbom"]["id"], "5678");
    let subjects: Vec<_> = attestation["subjects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|subject| subject["name"].as_str().unwrap().to_owned())
        .collect();
    let names: Vec<_> = artifact
        .asset_bytes()?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(subjects, names);
    let diagnostics = text
        .lines()
        .find_map(|line| line.strip_prefix("directory="))
        .unwrap();
    let recorded: Value =
        serde_json::from_slice(&fs::read(Path::new(diagnostics).join("attestation.json"))?)?;
    assert_eq!(&recorded, attestation);
    Git::new(fixture.root(), "master", "origin")?.assert_clean()?;
    #[cfg(unix)]
    check_attestation_verification(
        &|| {
            let mut command = binary_command(binary, &fixture);
            command.args(["verify", "--name", "product", "--release-version", "0.1.0"]);
            command
        },
        &fixture,
        artifact.path(),
        &names,
        "fixture/project",
        Some("https://spdx.dev/Document/v2.3"),
    )?;
    Ok(())
}

fn git_text(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").args(args).current_dir(root).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

/// A channel build after a successful CI run, as a `workflow_run` caller of the reusable workflow runs it.
fn check_channel(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(root.join("rcr.toml"), format!("{config}[channels.next]\n"))?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    // A tag whose name only ends like a build is not one, so it neither counts nor fails.
    git_text(
        root,
        &["push", "origin", "HEAD:refs/tags/x/refs/tags/v0.1.0-next.5"],
    )?;
    // A job that builds release files selects and applies the version first.
    let selected = success(process(binary, root).args(["channel", "next"]).output()?)?;
    assert_eq!(selected["version"], "0.1.0-next.1");
    assert_eq!(selected["tag"], "v0.1.0-next.1");
    assert_eq!(selected["existing"], false);
    let applied = success(
        process(binary, root)
            .args(["set-version", "0.1.0-next.1"])
            .output()?,
    )?;
    assert_eq!(applied["applied"], true);
    assert!(
        fs::read_to_string(root.join("product/Cargo.toml"))?.contains("version = \"0.1.0-next.1\"")
    );
    assert!(fs::read_to_string(root.join("Cargo.toml"))?.contains("version = \"=0.1.0-next.1\""));
    git_text(root, &["checkout", "--", "."])?;
    let stale = process(binary, root)
        .args(["set-version", "0.1.0-next.2"])
        .output()?;
    assert!(
        String::from_utf8_lossy(&stale.stderr)
            .contains("the next build on the next channel is 0.1.0-next.1")
    );
    let undeclared = process(binary, root)
        .args(["channel", "nightly"])
        .output()?;
    assert!(String::from_utf8_lossy(&undeclared.stderr).contains("declared channels: next"));

    // actions/checkout leaves the tested commit detached.
    git_text(root, &["switch", "--detach", "HEAD"])?;
    let event = fixture.temporary_directory().join("event.json");
    fs::write(
        &event,
        serde_json::to_vec(&serde_json::json!({"workflow_run": {
            "conclusion": "success", "event": "push", "head_branch": "master", "head_sha": source,
            "head_repository": {"full_name": "fixture/project"},
        }}))?,
    )?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = || {
        let mut command = binary_command(binary, &fixture);
        command
            .env("GITHUB_OUTPUT", &outputs)
            .env("GITHUB_EVENT_NAME", "workflow_run")
            .env("GITHUB_EVENT_PATH", &event)
            .env("RCR_VERSION", "next");
        command
    };
    let release_run = action()
        .env_remove("RCR_VERSION")
        .args(["actions", "guard"])
        .output()?;
    assert!(
        !release_run.status.success(),
        "only a channel build runs from workflow_run"
    );
    success(action().args(["actions", "guard"]).output()?)?;
    assert_eq!(
        git_text(root, &["symbolic-ref", "--short", "HEAD"])?,
        "master"
    );
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    assert_eq!(prepared["version"], "0.1.0-next.1");
    let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(
        prepared["archive"].as_str().unwrap(),
    ))?;
    let directory = artifact.path().parent().unwrap();
    let mut files = artifact.asset_bytes()?;
    for name in ["product-0.1.0-next.1.bundle", "source-inputs.json"] {
        files.push((name.into(), fs::read(directory.join(name))?));
    }
    let server = artifacts::Server::new(artifacts::zip_files(&files)?)?;
    let released = success(
        action()
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"])
            .output()?,
    )?;
    assert_eq!(released["version"], "0.1.0-next.1");
    assert_eq!(released["next_version"], Value::Null);
    let commit = released["commit"].as_str().unwrap();
    // Only the tag reaches the remote: the branch and the changelog stay as they were.
    let remote = Git::new(root, "master", "origin")?;
    assert_eq!(remote.remote_head()?, source);
    assert_eq!(remote.remote_tag("v0.1.0-next.1")?.as_deref(), Some(commit));
    assert_eq!(
        git_text(root, &["rev-parse", &format!("{commit}^")])?,
        source
    );
    assert_eq!(
        git_text(root, &["show", &format!("{commit}:CHANGELOG.md")])? + "\n",
        changelog
    );
    let hosted = fixture.temporary_directory().join("hosting/v0.1.0-next.1");
    let metadata: Value = serde_json::from_slice(&fs::read(hosted.join("release.json"))?)?;
    assert_eq!(metadata["prerelease"], true);
    assert!(
        metadata["notes"]
            .as_str()
            .unwrap()
            .starts_with("Changes since the first commit:"),
        "{metadata}"
    );
    for (name, bytes) in artifact.asset_bytes()? {
        assert_eq!(fs::read(hosted.join(name))?, bytes);
    }
    // The next run of the same commit reconciles the same build instead of numbering another.
    git_text(root, &["reset", "--hard", &source])?;
    let again = success(process(binary, root).args(["channel", "next"]).output()?)?;
    assert_eq!(again["version"], "0.1.0-next.1");
    assert_eq!(again["existing"], true);
    check_crate_channel(binary)
}

/// A release with `branch-updates = "none"` from preflight to a rerun, on a branch that refuses direct pushes.
fn check_tag_only(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    let remote = Git::new(root, "master", "origin")?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let api = artifacts::Server::new(Vec::new())?;
    {
        let mut metadata = api.metadata.lock().unwrap();
        metadata["reads"]["/repos/fixture/project/branches/master"] =
            serde_json::json!({"protected": false});
        metadata["reads"]["/repos/fixture/project/rules/branches/master"] =
            serde_json::json!([{"type": "pull_request", "ruleset_id": 7}]);
        metadata["reads"]["/repos/fixture/project/rulesets/7"] =
            serde_json::json!({"name": "Main", "current_user_can_bypass": "never"});
    }
    let action = |version: &str| {
        let mut command = binary_command(binary, &fixture);
        command
            .env("GITHUB_OUTPUT", &outputs)
            .env("RCR_VERSION", version);
        command
    };
    let preflight = |version: &str| {
        action(version)
            .arg("--test-github-api")
            .arg(&api.endpoint)
            .args(["actions", "preflight"])
            .output()
    };
    let refused = |output: Output, message: &str| -> Result {
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            !output.status.success() && error.contains(message),
            "{error}"
        );
        Ok(())
    };
    // The error for a protected branch names the setting that needs no push to it.
    refused(
        preflight("")?,
        "to create pull requests in the Actions settings of the repository. A release with branch-updates = \"none\" pushes only its tag",
    )?;

    fs::write(
        root.join("rcr.toml"),
        format!("branch-updates = \"none\"\n{config}"),
    )?;
    commit(root)?;
    refused(preflight("")?, "needs an explicit version")?;
    refused(preflight("0.3.0")?, "has no dated section for 0.3.0")?;
    refused(
        action("").args(["actions", "prepare"]).output()?,
        "needs an explicit version",
    )?;
    refused(
        action("0.3.0").args(["actions", "prepare"]).output()?,
        "has no dated section for 0.3.0",
    )?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.0] - 2026-11-10\n\n- Initial binary release.\n\n## [0.3.0-rc.1] - 2026-11-09\n\n- Candidate.\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let checked = success(preflight("0.3.0")?)?;
    assert_eq!(
        checked["checks"],
        serde_json::json!([
            "Verified the checkout is clean after setup",
            "Verified the dated section for 0.3.0 in CHANGELOG.md",
            "Skipped crates.io trusted publishing: GitHub-only publication",
            "Skipped branch checks: a release with branch-updates = \"none\" pushes only its tag",
            "Verified the source commit is on the remote release branch",
            "Verified 0.3.0 is higher than every release of the branch",
            "Verified push access to tag v0.3.0",
            "Verified no GitHub rule blocks pushing tag v0.3.0",
        ])
    );

    // A dry run needs the version too, and pushes nothing.
    let host = fixture.temporary_directory().join("hosting");
    let prepare = |version: Option<&str>| {
        let mut command = process(binary, root);
        command.arg("--test-host").arg(&host).arg("prepare");
        if let Some(version) = version {
            command.args(["--release-version", version]);
        }
        command.output()
    };
    refused(prepare(None)?, "needs an explicit version")?;
    for increment in ["major", "minor", "patch"] {
        let message = format!("cannot be the increment {increment:?}; give the exact version");
        refused(prepare(Some(increment))?, &message)?;
        refused(preflight(increment)?, &message)?;
        refused(
            process(binary, root)
                .args(["set-version", increment])
                .output()?,
            &message,
        )?;
    }
    refused(
        process(binary, root)
            .args(["set-version", "0.3.0+build.1"])
            .output()?,
        "build-metadata versions are unsupported",
    )?;
    assert_eq!(git_text(root, &["status", "--porcelain"])?, "");
    assert_eq!(git_text(root, &["rev-parse", "HEAD"])?, source);
    let dry = success(prepare(Some("0.3.0-rc.1"))?)?;
    assert_eq!(dry["version"], "0.3.0-rc.1");
    assert_eq!(remote.remote_tag("v0.3.0-rc.1")?, None);
    assert_eq!(remote.remote_head()?, source);
    git_text(root, &["reset", "--hard", &source])?;
    git_text(root, &["tag", "--delete", "v0.3.0-rc.1"])?;

    let release = |version: &str| -> Result<Value> {
        // Every run starts on a new runner, without the files of another one.
        fs::remove_dir_all(root.join(".git/rcr"))?;
        let prepared = success(action(version).args(["actions", "prepare"]).output()?)?;
        assert_eq!(prepared["version"], version);
        let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(
            prepared["archive"].as_str().unwrap(),
        ))?;
        let directory = artifact.path().parent().unwrap();
        let mut files = artifact.asset_bytes()?;
        for name in [
            format!("product-{version}.bundle"),
            "source-inputs.json".into(),
        ] {
            files.push((name.clone(), fs::read(directory.join(name))?));
        }
        // A pull request is merged while the release runs.
        let head = remote.remote_head()?;
        let merged = git_text(
            root,
            &[
                "commit-tree",
                &format!("{head}^{{tree}}"),
                "-p",
                &head,
                "-m",
                "Merged",
            ],
        )?;
        git_text(
            root,
            &["push", "origin", &format!("{merged}:refs/heads/master")],
        )?;
        let server = artifacts::Server::new(artifacts::zip_files(&files)?)?;
        success(
            action(version)
                .arg("--test-artifact-api")
                .arg(&server.endpoint)
                .env("RCR_ARTIFACT_ID", "123")
                .args(["actions", "release"])
                .output()?,
        )
    };
    // Both versions are released from one source commit, although the manifest has another version.
    for version in ["0.3.0-rc.1", "0.3.0"] {
        let released = release(version)?;
        let tag = format!("v{version}");
        let tagged = released["commit"].as_str().unwrap();
        assert_eq!(released["next_version"], Value::Null);
        assert_eq!(remote.remote_tag(&tag)?.as_deref(), Some(tagged));
        assert_eq!(
            git_text(root, &["rev-parse", &format!("{tagged}^")])?,
            source
        );
        assert!(
            git_text(root, &["show", "-s", "--format=%B", tagged])?
                .ends_with("\nBranch-Updates: none")
        );
        let head = remote.remote_head()?;
        assert!(
            git_text(root, &["show", &format!("{head}:product/Cargo.toml")])?
                .contains("version = \"0.1.0\"")
        );
        assert!(host.join(&tag).join("release.json").is_file());
        git_text(root, &["reset", "--hard", &source])?;
    }

    // A rerun from the source commit finds the same release, although the branch moved.
    let tagged = remote.remote_tag("v0.3.0")?;
    git_text(root, &["tag", "--delete", "v0.3.0"])?;
    let references = git_text(root, &["for-each-ref"])?;
    let checked = success(preflight("0.3.0")?)?;
    assert_eq!(
        checked["checks"][5],
        "Reusing the existing release v0.3.0 of this commit"
    );
    // Preflight fetches no tag.
    assert_eq!(git_text(root, &["for-each-ref"])?, references);
    let again = success(prepare(Some("0.3.0"))?)?;
    assert_eq!(again["commit"].as_str(), tagged.as_deref());

    // From another commit the version is taken, and a lower one is refused.
    git_text(root, &["reset", "--hard", &remote.remote_head()?])?;
    refused(
        preflight("0.3.0")?,
        "v0.3.0 is already released from another commit",
    )?;
    refused(prepare(Some("0.2.0"))?, "0.2.0 is not higher than v0.3.0")?;
    // Preflight refuses it too, and a commit that is only local.
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [0.4.0] - 2026-11-11\n\n- More.\n\n## [0.2.0] - 2026-11-01\n\n- Older.\n",
    )?;
    git_text(root, &["commit", "--all", "-m", "Date versions"])?;
    refused(preflight("0.4.0")?, "must be on the remote release branch")?;
    git_text(root, &["push", "origin", "HEAD:refs/heads/master"])?;
    // Preflight fetches the missing commit of the higher release, without a tag or another reference.
    git_text(root, &["tag", "--delete", "v0.3.0"])?;
    git_text(root, &["reflog", "expire", "--expire=now", "--all"])?;
    git_text(root, &["gc", "--quiet", "--prune=now"])?;
    let missing = tagged.as_deref().unwrap();
    let present = || git_text(root, &["cat-file", "-e", missing]).is_ok();
    assert!(!present());
    let references = git_text(root, &["for-each-ref"])?;
    refused(preflight("0.2.0")?, "0.2.0 is not higher than v0.3.0")?;
    assert!(present());
    assert_eq!(git_text(root, &["for-each-ref"])?, references);
    git_text(root, &["tag", "v0.4.0", &source])?;
    refused(preflight("0.4.0")?, "tag v0.4.0 is only in this checkout")?;
    git_text(root, &["tag", "--delete", "v0.4.0"])?;

    // Rules for the tag still apply, and a semantic release has no version to give.
    api.metadata.lock().unwrap()["reads"]["/repos/fixture/project/rulesets"] =
        serde_json::json!([{"id": 8, "target": "tag"}]);
    api.metadata.lock().unwrap()["reads"]["/repos/fixture/project/rulesets/8"] = serde_json::json!({
        "name": "Tags", "enforcement": "active", "current_user_can_bypass": "never",
        "conditions": {"ref_name": {"include": ["~ALL"], "exclude": []}},
        "rules": [{"type": "creation"}],
    });
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [0.4.0] - 2026-11-11\n\n- More.\n",
    )?;
    commit(root)?;
    refused(preflight("0.4.0")?, "ruleset \"Tags\" requires creation")?;
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(
        root.join("rcr.toml"),
        format!("workflow = \"semantic\"\n{config}"),
    )?;
    commit(root)?;
    let checked = success(preflight("")?)?;
    assert!(
        checked["checks"]
            .as_array()
            .unwrap()
            .contains(&"Verified push access to release tags".into()),
        "{checked}"
    );
    Ok(())
}

/// Jobs that build release files apply the version that a tag-only release is given.
fn check_tag_only_set_version(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    let set_version = |version: &str| {
        process(binary, root)
            .args(["set-version", version])
            .output()
    };
    let refused = set_version("0.3.0")?;
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(
        !refused.status.success(),
        "a pushed release sets its own version"
    );
    assert!(error.contains("0.3.0"), "{error}");
    fs::create_dir_all(root.join(".github/workflows"))?;
    fs::write(root.join(".github/workflows/use.yml"), "product@v0.3.0\n")?;
    fs::write(root.join("README.md"), "product 0.1.0\n")?;
    fs::write(root.join("version.txt"), "0.1.0\n")?;
    fs::write(
        root.join("rcr.toml"),
        format!(
            "branch-updates = \"none\"\n{config}[channels.next]\n[[version-references]]\nfile = \"version.txt\"\npattern = \"^(.+)$\"\n[[release-references]]\nfile = \"README.md\"\npattern = \"product (.+)\"\n[[release-references]]\nfile = \".github/workflows/use.yml\"\npattern = \"product@v(.+)\"\n"
        ),
    )?;
    commit(root)?;
    let applied = success(set_version("0.3.0")?)?;
    assert_eq!(applied["operation"], "set-version");
    assert_eq!(applied["version"], "0.3.0");
    assert_eq!(applied["tag"], "v0.3.0");
    assert_eq!(applied["applied"], true);
    let read = |file: &str| fs::read_to_string(root.join(file));
    assert!(read("product/Cargo.toml")?.contains("version = \"0.3.0\""));
    assert!(read("Cargo.lock")?.contains("version = \"0.3.0\""));
    assert_eq!(read("version.txt")?, "0.3.0\n");
    assert_eq!(read("README.md")?, "product 0.3.0\n");
    git_text(root, &["checkout", "--", "."])?;
    // A prerelease leaves the release references alone, as its release does.
    success(set_version("0.3.0-rc.1")?)?;
    assert_eq!(read("version.txt")?, "0.3.0-rc.1\n");
    assert_eq!(read("README.md")?, "product 0.1.0\n");
    git_text(root, &["checkout", "--", "."])?;
    // Channel builds are selected as before.
    assert_eq!(
        success(set_version("0.1.0-next.1")?)?["version"],
        "0.1.0-next.1"
    );
    git_text(root, &["checkout", "--", "."])?;
    // The release cannot change a workflow file, so the branch must have the version already.
    for version in ["0.4.0", "0.3.0+build"] {
        assert!(!set_version(version)?.status.success(), "{version}");
        git_text(root, &["checkout", "--", "."])?;
    }
    Ok(())
}

/// Removes the built programs of the fixture. On Windows, Cargo gives the programs of every version the same
/// path and can keep a newer one.
fn clean_programs(root: &Path) -> Result {
    let cleaned = Command::new("cargo")
        .args(["clean", "--offline", "--package", "product"])
        .args(["--package", "xtask"])
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(root)
        .output()?;
    assert!(
        cleaned.status.success(),
        "{}",
        String::from_utf8_lossy(&cleaned.stderr)
    );
    Ok(())
}

/// The manifest on the branch never has a version, which Cargo reads as 0.0.0. One job sets the version and
/// builds files from that commit, and another job releases the same version, with the same files.
fn check_tag_only_placeholder(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(
        root.join("rcr.toml"),
        format!(
            "branch-updates = \"none\"\n{config}[channels.next]\n[[version-references]]\nfile = \"install.md\"\npattern = \"product (.+)\"\n[[release-references]]\nfile = \"stable.md\"\npattern = \"product (.+)\"\n"
        ),
    )?;
    for file in ["Cargo.toml", "product/Cargo.toml", "Cargo.lock"] {
        let path = root.join(file);
        fs::write(&path, fs::read_to_string(&path)?.replace("0.1.0", "0.0.0"))?;
    }
    let manifest = root.join("product/Cargo.toml");
    let text = fs::read_to_string(&manifest)?;
    assert!(text.contains("version = \"0.0.0\"\n"));
    fs::write(&manifest, text.replace("version = \"0.0.0\"\n", ""))?;
    for file in ["install.md", "stable.md"] {
        fs::write(root.join(file), "product 0.0.0\n")?;
    }
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [0.4.0] - 2026-11-11\n\n- More.\n\n## [0.3.0] - 2026-11-10\n\n- Initial binary release.\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let remote = Git::new(root, "master", "origin")?;
    let host = fixture.temporary_directory().join("hosting");
    // Every job starts at the source commit, without the files of another one.
    let start = |commit: &str| -> Result {
        git_text(root, &["reset", "--hard", commit])?;
        if root.join(".git/rcr").exists() {
            fs::remove_dir_all(root.join(".git/rcr"))?;
        }
        clean_programs(root)
    };
    // The files of a commit or tree. The project runner has a hook that adds PROJECT_VERSION to a release, and
    // `set-version` runs no hooks.
    let tree = |object: &str| -> Result<String> {
        Ok(git_text(root, &["ls-tree", "-r", object])?
            .lines()
            .filter(|line| !line.ends_with("\tPROJECT_VERSION"))
            .collect::<Vec<_>>()
            .join("\n"))
    };
    // The version and the files that the first job builds from.
    let set_version = |commit: &str, version: &str| -> Result<(String, String)> {
        start(commit)?;
        let applied = success(
            process(binary, root)
                .args(["set-version", version])
                .output()?,
        )?;
        git_text(root, &["add", "--all"])?;
        let built = tree(&git_text(root, &["write-tree"])?)?;
        Ok((applied["version"].as_str().unwrap().into(), built))
    };
    let release = |commit: &str, version: &str| -> Result<String> {
        start(commit)?;
        let released = success(
            process(binary, root)
                .arg("--test-host")
                .arg(&host)
                .args(["release", "--release-version", version])
                .output()?,
        )?;
        assert_eq!(released["version"], version);
        Ok(released["commit"].as_str().unwrap().into())
    };

    // Before the first stable release, a build has the version of the branch.
    let (version, built) = set_version(&source, "next")?;
    assert_eq!(version, "0.0.0-next.1");
    // The first stable release appears between the two jobs.
    let (stable, stable_tree) = set_version(&source, "0.3.0")?;
    let tagged = release(&source, &stable)?;
    assert_eq!(tree(&tagged)?, stable_tree);
    for file in ["install.md", "stable.md"] {
        assert_eq!(
            git_text(root, &["show", &format!("{tagged}:{file}")])?,
            "product 0.3.0"
        );
    }
    let first = release(&source, &version)?;
    assert_eq!(tree(&first)?, built);
    assert_eq!(
        git_text(root, &["show", &format!("{first}:install.md")])?,
        "product 0.0.0-next.1"
    );
    assert_eq!(
        git_text(root, &["show", &format!("{first}:stable.md")])?,
        "product 0.0.0"
    );

    // The next commit builds on the patch after the release, also when another release appears.
    start(&source)?;
    fs::write(root.join("more.txt"), "more\n")?;
    commit(root)?;
    let later = git_text(root, &["rev-parse", "HEAD"])?;
    let (version, built) = set_version(&later, "next")?;
    assert_eq!(version, "0.3.1-next.1");
    release(&later, "0.4.0")?;
    // Another job may check the version again before it builds.
    assert_eq!(
        set_version(&later, &version)?,
        (version.clone(), built.clone())
    );
    let second = release(&later, &version)?;
    assert_eq!(tree(&second)?, built);

    // Running both jobs again finds the same build.
    let again = set_version(&later, "next")?;
    assert_eq!(again, (version.clone(), built));
    // The archive of this fixture has file times, so only its preparation can be repeated without its files.
    start(&later)?;
    let prepared = success(
        process(binary, root)
            .arg("--test-host")
            .arg(&host)
            .args(["prepare", "--release-version", "next"])
            .output()?,
    )?;
    assert_eq!(prepared["version"], version);
    assert_eq!(prepared["commit"], second);
    assert_eq!(remote.remote_head()?, later);
    assert_eq!(
        git_text(root, &["show", &format!("{later}:install.md")])?,
        "product 0.0.0"
    );
    Ok(())
}

/// A project with a stable release and channel builds changes to `branch-updates = "none"` and a placeholder
/// version. One job then selects the next build and commits it, and another job releases that exact version
/// from its own checkout.
fn check_tag_only_channel_jobs(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    let config = format!(
        "{config}[channels.next]\nkeep = 2\n[[version-references]]\nfile = \"install.md\"\npattern = 'product (\\d+\\.\\d+\\.\\d+(?:-next\\.\\d+)?)'\n"
    );
    fs::write(root.join("rcr.toml"), &config)?;
    fs::write(root.join("install.md"), "product 0.1.0\n")?;
    commit(root)?;
    let stable = success(
        process(binary, root)
            .arg("--test-host")
            .arg(fixture.temporary_directory().join("hosting"))
            .arg("release")
            .output()?,
    )?;
    assert_eq!(stable["version"], "0.1.0");
    assert_eq!(stable["next_version"], "0.1.1");
    let remote = Git::new(root, "master", "origin")?;
    // The branch had the version 0.1.1 when these builds were made.
    for (number, parent) in [(9, "HEAD~1"), (174, "HEAD~1"), (175, "HEAD")] {
        let message = format!("Build 0.1.1-next.{number}");
        let build = git_text(
            root,
            &["commit-tree", "HEAD^{tree}", "-p", parent, "-m", &message],
        )?;
        let tag = format!("{build}:refs/tags/v0.1.1-next.{number}");
        git_text(root, &["push", "origin", &tag])?;
        let hosted = fixture
            .temporary_directory()
            .join(format!("hosting/v0.1.1-next.{number}"));
        fs::create_dir(&hosted)?;
        fs::write(hosted.join("release.json"), "{\"prerelease\":true}")?;
    }

    fs::write(
        root.join("rcr.toml"),
        format!("branch-updates = \"none\"\n{config}"),
    )?;
    for file in ["Cargo.toml", "product/Cargo.toml", "install.md"] {
        let path = root.join(file);
        let text = fs::read_to_string(&path)?;
        assert!(text.contains("0.1.1"), "{file}");
        fs::write(&path, text.replace("0.1.1", "0.0.0"))?;
    }
    let locked = Command::new("cargo")
        .args(["update", "--workspace", "--offline"])
        .current_dir(root)
        .output()?;
    assert!(
        locked.status.success(),
        "{}",
        String::from_utf8_lossy(&locked.stderr)
    );
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;

    let event = fixture.temporary_directory().join("event.json");
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    // Every job has its own clone, at the tested commit and without a branch.
    let checkout = |name: &str, commit: &str| -> Result<PathBuf> {
        fs::write(
            &event,
            serde_json::to_vec(&serde_json::json!({"workflow_run": {
                "conclusion": "success", "event": "push", "head_branch": "master", "head_sha": commit,
                "head_repository": {"full_name": "fixture/project"},
            }}))?,
        )?;
        let clone = fixture.temporary_directory().join(name);
        git_text(
            fixture.temporary_directory(),
            &[
                "clone",
                "--quiet",
                "--config",
                "core.autocrlf=false",
                fixture.remote().to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        )?;
        for (key, value) in [
            ("user.name", "Release Fixture"),
            ("user.email", "fixture@example.invalid"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git_text(&clone, &["config", key, value])?;
        }
        git_text(&clone, &["checkout", "--quiet", "--detach", commit])?;
        Ok(clone)
    };
    let action = |clone: &Path| {
        let mut command = binary_command_in(binary, &fixture, clone);
        command
            .env("GITHUB_OUTPUT", &outputs)
            .env("GITHUB_EVENT_NAME", "workflow_run")
            .env("GITHUB_EVENT_PATH", &event);
        command
    };

    let first = checkout("first-job", &source)?;
    let selected = success(action(&first).args(["set-version", "next"]).output()?)?;
    assert_eq!(selected["version"], "0.1.1-next.176");
    git_text(&first, &["commit", "--all", "-m", "Set the version"])?;
    // The hook of the project runner adds PROJECT_VERSION to a release, and `set-version` runs no hooks.
    let files = |clone: &Path, commit: &str| -> Result<Vec<String>> {
        Ok(git_text(clone, &["ls-tree", "-r", commit])?
            .lines()
            .filter(|line| !line.ends_with("\tPROJECT_VERSION"))
            .map(str::to_owned)
            .collect())
    };
    let built = files(&first, "HEAD")?;

    let second = checkout("second-job", &source)?;
    let release = || {
        let mut command = action(&second);
        command.env("RCR_VERSION", "0.1.1-next.176");
        command
    };
    success(release().args(["actions", "guard"]).output()?)?;
    let prepared = success(release().args(["actions", "prepare"]).output()?)?;
    assert_eq!(prepared["version"], "0.1.1-next.176");
    let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(
        prepared["archive"].as_str().unwrap(),
    ))?;
    let directory = artifact.path().parent().unwrap();
    let mut retained = artifact.asset_bytes()?;
    for name in ["product-0.1.1-next.176.bundle", "source-inputs.json"] {
        retained.push((name.into(), fs::read(directory.join(name))?));
    }
    let server = artifacts::Server::new(artifacts::zip_files(&retained)?)?;
    let released = success(
        release()
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"])
            .output()?,
    )?;
    assert_eq!(released["version"], "0.1.1-next.176");
    assert_eq!(released["next_version"], Value::Null);
    assert_eq!(
        released["removed"],
        serde_json::json!(["v0.1.1-next.174", "v0.1.1-next.9"])
    );
    let commit_id = released["commit"].as_str().unwrap();
    assert_eq!(files(&second, commit_id)?, built);
    assert_eq!(
        git_text(&second, &["show", &format!("{commit_id}:install.md")])?,
        "product 0.1.1-next.176"
    );
    assert_eq!(
        git_text(&second, &["rev-parse", &format!("{commit_id}^")])?,
        source
    );
    assert_eq!(
        remote.remote_tag("v0.1.1-next.176")?.as_deref(),
        Some(commit_id)
    );
    assert_eq!(remote.remote_head()?, source);

    // Both jobs of a rerun find the same build, and the next commit gets the next number.
    let again = checkout("rerun", &source)?;
    let found = success(action(&again).args(["channel", "next"]).output()?)?;
    assert_eq!(found["version"], "0.1.1-next.176");
    assert_eq!(found["existing"], true);
    fs::write(root.join("more.txt"), "more\n")?;
    commit(root)?;
    let later = checkout("later", &git_text(root, &["rev-parse", "HEAD"])?)?;
    let next = success(action(&later).args(["set-version", "next"]).output()?)?;
    assert_eq!(next["version"], "0.1.1-next.177");

    // After a release from a newer commit, that one gets no new build, and the rerun still finds its own.
    fs::write(root.join("released.txt"), "released\n")?;
    commit(root)?;
    git_text(root, &["push", "origin", "HEAD:refs/tags/v0.2.0"])?;
    for command in ["channel", "set-version"] {
        let output = action(&later).args([command, "next"]).output()?;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("does not have the code of v0.2.0"),
            "{error}"
        );
    }
    let found = success(action(&again).args(["channel", "next"]).output()?)?;
    assert_eq!(found["version"], "0.1.1-next.176");
    Ok(())
}

/// The product reports the version of a tag-only release, which its manifest does not have.
fn report_release_version(root: &Path) -> Result {
    fs::write(
        root.join("product/src/lib.rs"),
        "pub fn version() -> &'static str { match option_env!(\"RCR_RELEASE_VERSION\") { Some(version) if !version.is_empty() => version, _ => env!(\"CARGO_PKG_VERSION\") } }\n",
    )?;
    Ok(())
}

/// Prepares and releases `version` as the steps of the action do, in the checkout as it is.
fn release_in_actions(
    binary: &Path,
    fixture: &GitProject,
    outputs: &Path,
    version: &str,
) -> Result<Value> {
    let root = fixture.root();
    // Every run starts on a new runner, without the files of another one.
    let retained = root.join(".git/rcr");
    if retained.exists() {
        fs::remove_dir_all(&retained)?;
    }
    let action = || {
        let mut command = binary_command(binary, fixture);
        command
            .env("GITHUB_OUTPUT", outputs)
            .env("RCR_VERSION", version);
        command
    };
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    let version = prepared["version"].as_str().unwrap().to_owned();
    let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(
        prepared["archive"].as_str().unwrap(),
    ))?;
    let directory = artifact.path().parent().unwrap();
    let mut files = artifact.asset_bytes()?;
    for name in [
        format!("product-{version}.bundle"),
        "source-inputs.json".into(),
    ] {
        files.push((name.clone(), fs::read(directory.join(name))?));
    }
    let server = artifacts::Server::new(artifacts::zip_files(&files)?)?;
    success(
        action()
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"])
            .output()?,
    )
}

/// The `commit` input of Actions releases a commit behind its branch.
fn check_earlier_commit(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(root.join(".gitignore"), "/target/\n/PROJECT_VERSION\n")?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.0] - 2026-11-10\n\n- Initial binary release.\n",
    )?;
    report_release_version(root)?;
    commit(root)?;
    let pushing = git_text(root, &["rev-parse", "HEAD"])?;
    fs::write(
        root.join("rcr.toml"),
        format!("branch-updates = \"none\"\ntag-updates = \"none\"\n{config}[channels.next]\n"),
    )?;
    commit(root)?;
    let rehearsed = git_text(root, &["rev-parse", "HEAD"])?;
    fs::write(root.join("more.txt"), "more\n")?;
    commit(root)?;
    let head = git_text(root, &["rev-parse", "HEAD"])?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = |mode: &str| {
        let mut command = binary_command(binary, &fixture);
        command
            .env("GITHUB_OUTPUT", &outputs)
            .env("RCR_VERSION", "0.3.0")
            .args(["actions", mode]);
        command
    };
    let refused = |commit: &str, problem: &str| -> Result {
        let output = action("guard").env("RCR_COMMIT", commit).output()?;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains(problem),
            "{error}"
        );
        Ok(())
    };
    refused("master", "full 40-character commit SHA")?;
    refused(&rehearsed, "check out the commit input")?;
    git_text(root, &["switch", "--detach", &pushing])?;
    refused(&pushing, "starts at the head of its branch")?;

    // A channel build and a release both tag the given commit, and leave the branch alone.
    for (requested, version) in [("next", "0.1.0-next.1"), ("0.3.0", "0.3.0")] {
        git_text(root, &["switch", "--detach", &rehearsed])?;
        success(
            action("guard")
                .env("RCR_VERSION", requested)
                .env("RCR_COMMIT", &rehearsed)
                .output()?,
        )?;
        assert_eq!(
            git_text(root, &["symbolic-ref", "--short", "HEAD"])?,
            "master"
        );
        // The later steps get no commit, and read the checkout that the guard left.
        let released = release_in_actions(binary, &fixture, &outputs, requested)?;
        assert_eq!(released["version"], version);
        assert_eq!(released["commit"], rehearsed.as_str());
        let remote = Git::new(root, "master", "origin")?;
        assert_eq!(
            remote.remote_tag(&format!("v{version}"))?.as_deref(),
            Some(rehearsed.as_str())
        );
        assert_eq!(remote.remote_head()?, head);
    }
    Ok(())
}

/// With `tag-updates = "none"`, a release and a channel build tag the source commit, whose manifest has another
/// version. The files still have the released version, which the package command gets from rcr.
fn check_tag_only_source(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(
        root.join("rcr.toml"),
        format!("branch-updates = \"none\"\ntag-updates = \"none\"\n{config}[channels.next]\n"),
    )?;
    // The hook of the project runner writes this file, and a tracked one would need a release commit.
    fs::write(root.join(".gitignore"), "/target/\n/PROJECT_VERSION\n")?;
    report_release_version(root)?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.0] - 2026-11-10\n\n- Initial binary release.\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let remote = Git::new(root, "master", "origin")?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    for version in ["next", "0.3.0"] {
        let output = process(binary, root)
            .args(["set-version", version])
            .output()?;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("never writes a version"),
            "{error}"
        );
    }
    let selected = success(process(binary, root).args(["channel", "next"]).output()?)?;
    assert_eq!(selected["version"], "0.1.0-next.1");
    for (requested, version) in [("next", "0.1.0-next.1"), ("0.3.0", "0.3.0")] {
        let released = release_in_actions(binary, &fixture, &outputs, requested)?;
        assert_eq!(released["version"], version);
        assert_eq!(released["commit"], source.as_str());
        assert_eq!(released["next_version"], Value::Null);
        assert_eq!(
            remote.remote_tag(&format!("v{version}"))?.as_deref(),
            Some(source.as_str())
        );
        assert_eq!(git_text(root, &["status", "--porcelain"])?, "");
        assert_eq!(git_text(root, &["rev-parse", "HEAD"])?, source);
    }
    assert_eq!(remote.remote_head()?, source);

    // A rerun finds the build. The next commit has a build above the release.
    let again = success(process(binary, root).args(["channel", "next"]).output()?)?;
    assert_eq!(again["version"], "0.1.0-next.1");
    assert_eq!(again["existing"], true);
    fs::write(root.join("more.txt"), "more\n")?;
    commit(root)?;
    let later = success(process(binary, root).args(["channel", "next"]).output()?)?;
    assert_eq!(later["version"], "0.3.1-next.1");
    Ok(())
}

/// A channel build of a crates.io project publishes only a GitHub prerelease of its source.
fn check_crate_channel(binary: &Path) -> Result {
    let fixture = GitProject::cargo_library()?;
    let root = fixture.root();
    fs::write(
        root.join("rcr.toml"),
        "validation = [[\"cargo\", \"check\", \"--locked\", \"--offline\"]]\n[channels.next]\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let host = fixture.temporary_directory().join("host");
    let released = success(
        process(binary, root)
            .arg("--test-host")
            .arg(&host)
            .args(["release", "--release-version", "next"])
            .output()?,
    )?;
    let version = released["version"].as_str().unwrap();
    assert!(version.ends_with("-next.1"), "{released}");
    assert_eq!(released["next_version"], Value::Null);
    let remote = Git::new(root, "master", "origin")?;
    assert_eq!(remote.remote_head()?, source);
    let metadata: Value = serde_json::from_slice(&fs::read(
        host.join(format!("v{version}")).join("release.json"),
    )?)?;
    assert_eq!(metadata["prerelease"], true);
    // No crate archive is built or published, and no files are attached.
    let attached: Vec<_> = fs::read_dir(host.join(format!("v{version}")))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<_>>()?;
    assert_eq!(attached, ["release.json"]);

    // A channel that also publishes to crates.io uploads the build's crate and still pushes only its tag.
    git_text(root, &["reset", "--hard", &source])?;
    fs::write(
        root.join("rcr.toml"),
        "validation = [[\"cargo\", \"check\", \"--locked\", \"--offline\"]]\n[channels.next]\ndestinations = [\"crates-io\", \"github\"]\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let registry = fixture.temporary_directory().join("registry");
    let published = success(
        process(binary, root)
            .arg("--test-registry")
            .arg(&registry)
            .args(["release", "--release-version", "next"])
            .output()?,
    )?;
    let version = published["version"].as_str().unwrap();
    // The GitHub-only build above took next.1 of the same base.
    assert!(version.ends_with("-next.2"), "{published}");
    let crates: Vec<_> = fs::read_dir(&registry)?
        .map(|entry| entry.map(|entry| entry.file_name().into_string().unwrap()))
        .collect::<std::io::Result<_>>()?;
    assert!(
        crates
            .iter()
            .any(|name| name.ends_with(&format!("-{version}.crate"))),
        "{crates:?}"
    );
    assert_eq!(remote.remote_head()?, source);
    assert!(remote.remote_tag(&format!("v{version}"))?.is_some());
    check_crate_source_commit(binary)?;
    check_channel_retention(binary)
}

/// With `tag-updates = "none"`, a crates.io project releases the version of its manifest, and a channel that publishes
/// no crate builds any version.
fn check_crate_source_commit(binary: &Path) -> Result {
    let fixture = GitProject::cargo_library()?;
    let root = fixture.root();
    let config = "branch-updates = \"none\"\ntag-updates = \"none\"\nvalidation = [[\"cargo\", \"check\", \"--locked\", \"--offline\"]]\n[channels.next]\n";
    fs::write(root.join("rcr.toml"), config)?;
    fs::write(root.join(".gitignore"), "/target/\n/PROJECT_VERSION\n")?;
    fs::write(root.join("README.md"), "Install 0.0.9.\n")?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.2.0 (2026/11/11)\n\n- More.\n\n## 0.1.0 (2026/11/10)\n\n- Initial fixture.\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let host = fixture.temporary_directory().join("host");
    let registry = fixture.temporary_directory().join("registry");
    let release = |version: &str| {
        process(binary, root)
            .arg("--test-host")
            .arg(&host)
            .arg("--test-registry")
            .arg(&registry)
            .args(["release", "--release-version", version])
            .output()
    };
    let built = success(release("next")?)?;
    assert_eq!(built["version"], "0.1.0-next.1");
    assert_eq!(built["commit"], source.as_str());
    let attached: Vec<_> = fs::read_dir(host.join("v0.1.0-next.1"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<_>>()?;
    assert_eq!(attached, ["release.json"]);

    let refused = |version: &str, message: &str| -> Result {
        let failed = release(version)?;
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !failed.status.success() && error.contains(message),
            "{error}"
        );
        let tag = format!("v{version}");
        assert_eq!(
            git_text(root, &["ls-remote", "--tags", "origin", &tag])?,
            ""
        );
        Ok(())
    };
    refused("0.2.0", "does not write 0.2.0 into it")?;
    let released = success(release("0.1.0")?)?;
    assert_eq!(released["commit"], source.as_str());
    assert!(registry.join("release-fixture-0.1.0.crate").is_file());
    assert_eq!(git_text(root, &["status", "--porcelain"])?, "");

    // A reference that the release would change is named.
    let references = "version-references = [{ file = \"README.md\", pattern = 'Install (\\d+\\.\\d+\\.\\d+)' }]\n";
    fs::write(
        root.join("rcr.toml"),
        format!("destinations = [\"github\"]\n{references}{config}"),
    )?;
    commit(root)?;
    refused("0.2.0", "preparing the release changed README.md")
}

/// With keep, a new build deletes the older builds' GitHub prereleases and tags, and nothing else.
fn check_channel_retention(binary: &Path) -> Result {
    let fixture = GitProject::cargo_library()?;
    let root = fixture.root();
    fs::write(
        root.join("rcr.toml"),
        "validation = [[\"cargo\", \"check\", \"--locked\", \"--offline\"]]\n[channels.next]\nkeep = 1\n",
    )?;
    commit(root)?;
    let host = fixture.temporary_directory().join("host");
    let remote = Git::new(root, "master", "origin")?;
    // Another channel's build and a stable-looking tag must survive.
    git_text(root, &["push", "origin", "HEAD:refs/tags/v0.0.9"])?;
    let build = || -> Result<Value> {
        success(
            process(binary, root)
                .arg("--test-host")
                .arg(&host)
                .args(["release", "--release-version", "next"])
                .output()?,
        )
    };
    let first = build()?;
    let first_tag = format!("v{}", first["version"].as_str().unwrap());
    assert_eq!(first["removed"], serde_json::json!([]));
    let head = remote.remote_head()?;
    git_text(root, &["reset", "--hard", &head])?;
    fs::write(root.join("CHANGES.txt"), "second\n")?;
    commit(root)?;
    let second = build()?;
    let second_tag = format!("v{}", second["version"].as_str().unwrap());
    assert_eq!(second["removed"], serde_json::json!([first_tag]));
    assert!(!host.join(&first_tag).exists());
    assert!(host.join(&second_tag).join("release.json").is_file());
    assert_eq!(remote.remote_tag(&first_tag)?, None);
    assert!(remote.remote_tag(&second_tag)?.is_some());
    assert!(remote.remote_tag("v0.0.9")?.is_some());
    Ok(())
}

/// The names and SHA-256 digests in the file of the `attestation-subjects` output of `actions prepare`.
fn attestation_subjects(outputs: &str) -> Result<Vec<(String, String)>> {
    let path = outputs
        .lines()
        .find_map(|line| line.strip_prefix("attestation-subjects="))
        .unwrap();
    Ok(fs::read_to_string(path)?
        .lines()
        .map(|line| {
            let (digest, name) = line.split_once("  ").unwrap();
            (name.to_owned(), digest.to_owned())
        })
        .collect())
}

fn sha256(bytes: &[u8]) -> String {
    let digest = rust_crate_release::container::archive::digest(bytes);
    digest.strip_prefix("sha256:").unwrap().to_owned()
}

/// A `docker save` file of a one-layer image for `architecture`.
fn image_file(architecture: &str) -> Result<Vec<u8>> {
    let mut layer = tar::Builder::new(Vec::new());
    for (path, contents) in [
        (
            "usr/lib/os-release",
            "ID=alpine\nVERSION_ID=3.25.1\n".to_owned(),
        ),
        (
            "lib/apk/db/installed",
            format!("P:musl\nV:1.2.6-r2\nA:{architecture}\nL:MIT\no:musl\n\n"),
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        layer.append_data(&mut header, path, contents.as_bytes())?;
    }
    let layer = layer.into_inner()?;
    let config = serde_json::to_vec(&serde_json::json!({
        "architecture": architecture, "os": "linux",
        "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{}", sha256(&layer))]},
    }))?;
    let manifest = serde_json::to_vec(&serde_json::json!([{
        "Config": "config.json", "RepoTags": ["localhost/widget:0.1.0"], "Layers": ["layer.tar"],
    }]))?;
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in [
        ("manifest.json", &manifest),
        ("config.json", &config),
        ("layer.tar", &layer),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes.as_slice())?;
    }
    Ok(builder.into_inner()?)
}

/// A project that publishes a container image, and the digest of its index.
fn container_project() -> Result<(GitProject, String)> {
    use rust_crate_release::container::archive;

    let fixture = binary_project()?;
    let root = fixture.root();
    fs::create_dir(root.join("images"))?;
    let mut images = Vec::new();
    for architecture in ["amd64", "arm64"] {
        let file = image_file(architecture)?;
        images.push(archive::read(&file)?);
        fs::write(
            root.join(format!("images/widget-linux-{architecture}.tar")),
            file,
        )?;
    }
    let digest = archive::index(&images)?.digest;
    let config = fs::read_to_string(root.join("rcr.toml"))?
        .replace(
            "destinations = [\"github\"]",
            "destinations = [\"github\", \"container\"]",
        )
        .replace("assets = [", "assets = [\"images/*.tar\", ");
    fs::write(
        root.join("rcr.toml"),
        format!(
            "sbom = \"target/package/product.spdx.json\"\n{config}[[containers]]\nregistry = \"registry.example\"\nrepository = \"fixture/widget\"\nimages = [\"widget-linux-*.tar\"]\nauth = \"variables\"\nusername-variable = \"FIXTURE_USER\"\ntoken-variable = \"FIXTURE_TOKEN\"\n"
        ),
    )?;
    commit(root)?;
    Ok((fixture, digest))
}

/// A registry can let anyone read it and still refuse the push, after the GitHub Release is published.
fn check_missing_container_login(binary: &Path) -> Result {
    let (fixture, _) = container_project()?;
    let registry = registry::Registry::new()?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let output = binary_command(binary, &fixture)
        .arg("--test-container-registry")
        .arg(&registry.endpoint)
        .env_remove("FIXTURE_USER")
        .env("FIXTURE_TOKEN", "")
        .env("GITHUB_OUTPUT", &outputs)
        .args(["actions", "prepare"])
        .output()?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(
            "registry.example/fixture/widget: set FIXTURE_USER and FIXTURE_TOKEN to log in"
        ),
        "{error}"
    );
    assert_eq!(git_text(fixture.root(), &["tag", "--list"])?, "");
    Ok(())
}

/// A pattern without a file would publish an index that lacks a platform, under a permanent tag.
fn check_missing_container_image(binary: &Path) -> Result {
    let (fixture, _) = container_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(
        root.join("rcr.toml"),
        config.replace(
            "\"widget-linux-*.tar\"",
            "\"widget-linux-amd64.tar\", \"widget-linux-riscv64.tar\"",
        ),
    )?;
    commit(root)?;
    let registry = registry::Registry::new()?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let output = binary_command(binary, &fixture)
        .arg("--test-container-registry")
        .arg(&registry.endpoint)
        .env("FIXTURE_USER", "user")
        .env("FIXTURE_TOKEN", "token")
        .env("GITHUB_OUTPUT", &outputs)
        .args(["actions", "prepare"])
        .output()?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(
            "container registry.example/fixture/widget image pattern widget-linux-riscv64.tar matches no release asset"
        ),
        "{error}"
    );
    assert_eq!(git_text(root, &["tag", "--list"])?, "");
    Ok(())
}

/// Assets and images are checked before the tag is pushed. An earlier release is finished with the patterns of its
/// own commit, after the branch got another platform and a higher release.
fn check_tag_only_images(binary: &Path) -> Result {
    let (fixture, _) = container_project()?;
    let root = fixture.root();
    let config = format!(
        "branch-updates = \"none\"\n{}",
        fs::read_to_string(root.join("rcr.toml"))?
    );
    fs::write(root.join("rcr.toml"), &config)?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [0.3.0] - 2026-11-11\n\n- More.\n\n## [0.2.0] - 2026-11-10\n\n- Initial binary release.\n",
    )?;
    commit(root)?;
    let earlier = git_text(root, &["rev-parse", "HEAD"])?;
    let registry = registry::Registry::new()?;
    let host = fixture.temporary_directory().join("hosting");
    let run = |command: &str, commit: &str, version: &str| -> Result<Output> {
        git_text(root, &["reset", "--hard", commit])?;
        if root.join(".git/rcr").exists() {
            fs::remove_dir_all(root.join(".git/rcr"))?;
        }
        clean_programs(root)?;
        Ok(process(binary, root)
            .arg("--test-host")
            .arg(&host)
            .arg("--test-container-registry")
            .arg(&registry.endpoint)
            .env("FIXTURE_USER", "user")
            .env("FIXTURE_TOKEN", "token")
            .args([command, "--release-version", version])
            .output()?)
    };

    // The first release stops after its tag was pushed.
    let prepared = success(run("prepare", &earlier, "0.2.0")?)?;
    git_text(root, &["push", "origin", "refs/tags/v0.2.0"])?;

    git_text(root, &["reset", "--hard", &earlier])?;
    let patterns = config.replace(
        "\"widget-linux-*.tar\"",
        "\"widget-linux-a*.tar\", \"widget-linux-riscv64.tar\"",
    );
    assert_ne!(patterns, config);
    fs::write(root.join("rcr.toml"), patterns)?;
    commit(root)?;
    let incomplete = git_text(root, &["rev-parse", "HEAD"])?;
    fs::write(
        root.join("images/widget-linux-riscv64.tar"),
        image_file("riscv64")?,
    )?;
    commit(root)?;
    let later = git_text(root, &["rev-parse", "HEAD"])?;
    fs::write(root.join("images/My Image.tar"), "image")?;
    commit(root)?;
    let renamed = git_text(root, &["rev-parse", "HEAD"])?;
    for (source, message) in [
        (
            &incomplete,
            "image pattern widget-linux-riscv64.tar matches no release asset",
        ),
        (
            &renamed,
            "GitHub would change the release asset name \"My Image.tar\"",
        ),
    ] {
        let failed = run("release", source, "0.3.0")?;
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !failed.status.success() && error.contains(message),
            "{error}"
        );
        assert_eq!(
            git_text(root, &["ls-remote", "--tags", "origin", "v0.3.0"])?,
            ""
        );
        assert!(!host.join("v0.3.0").exists());
        // A version that is tagged only in this checkout belongs to the commit it was made from.
        if !git_text(root, &["tag", "--list", "v0.3.0"])?.is_empty() {
            git_text(root, &["tag", "--delete", "v0.3.0"])?;
        }
    }

    success(run("release", &later, "0.3.0")?)?;
    let latest = registry.digest("fixture/widget/0.3.0");
    assert!(latest.is_some());
    assert_eq!(registry.digest("fixture/widget/0.2.0"), None);
    let finished = success(run("release", &earlier, "0.2.0")?)?;
    assert_eq!(finished["commit"], prepared["commit"]);
    assert!(host.join("v0.2.0").join("release.json").is_file());
    let image = registry.digest("fixture/widget/0.2.0");
    assert!(image.is_some() && image != latest);
    assert_eq!(registry.digest("fixture/widget/latest"), latest);
    Ok(())
}

/// Attests container images by the digest that the registry then holds, and verifies them by it.
fn check_container_images(binary: &Path) -> Result {
    let (fixture, digest) = container_project()?;
    let registry = registry::Registry::new()?;
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = || {
        let mut command = binary_command(binary, &fixture);
        command
            .arg("--test-container-registry")
            .arg(&registry.endpoint)
            .env("FIXTURE_USER", "user")
            .env("FIXTURE_TOKEN", "token")
            .env("GITHUB_OUTPUT", &outputs);
        command
    };
    success(action().args(["actions", "guard"]).output()?)?;
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    let archive = Path::new(prepared["archive"].as_str().unwrap()).to_owned();
    let artifact = rust_crate_release::package::Artifact::open_assets(&archive)?;
    let image = (
        "registry.example/fixture/widget".to_owned(),
        digest.strip_prefix("sha256:").unwrap().to_owned(),
    );
    let mut expected: Vec<_> = artifact
        .asset_bytes()?
        .into_iter()
        .map(|(name, bytes)| (name, sha256(&bytes)))
        .collect();
    expected.push(image.clone());
    assert_eq!(
        attestation_subjects(&fs::read_to_string(&outputs)?)?,
        expected
    );
    assert_eq!(registry.digest("fixture/widget/0.1.0"), None);

    let directory = archive.parent().unwrap();
    let mut files = artifact.asset_bytes()?;
    for name in ["product-0.1.0.bundle", "source-inputs.json"] {
        files.push((name.into(), fs::read(directory.join(name))?));
    }
    let server = artifacts::Server::new(artifacts::zip_files(&files)?)?;
    let release = || {
        let mut command = action();
        command
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .env("RCR_ATTESTATIONS", "build-provenance sbom")
            .env("RCR_SBOM_ATTESTATION_ID", "5678")
            .args(["actions", "release"]);
        command
    };
    // A failed attestation step pushes no image.
    let unattested = release().output()?;
    assert!(!unattested.status.success());
    assert!(String::from_utf8_lossy(&unattested.stderr).contains("nothing was published"));
    assert_eq!(registry.digest("fixture/widget/0.1.0"), None);
    let released = success(release().env("RCR_ATTESTATION_ID", "1234").output()?)?;
    assert_eq!(
        released["attestation"]["subjects"]
            .as_array()
            .unwrap()
            .last(),
        Some(&serde_json::json!({"name":image.0,"sha256":image.1}))
    );
    for tag in ["0.1.0", "0.1", "latest"] {
        assert_eq!(
            registry.digest(&format!("fixture/widget/{tag}")).as_ref(),
            Some(&digest)
        );
    }
    let scopes = registry.take_scopes();
    assert!(!scopes.is_empty());
    for scope in scopes {
        assert_eq!(scope, "repository:fixture/widget:pull,push");
    }

    #[cfg(unix)]
    {
        let (path, log) = fake_gh(&fixture, Some(&directory.join("product.spdx.json")))?;
        let verify = |unattested: &str, other_sbom: &str| {
            action()
                // Verification only reads, so it needs no login for a public image.
                .env_remove("FIXTURE_USER")
                .env_remove("FIXTURE_TOKEN")
                .env("PATH", &path)
                .env("RCR_FIXTURE_UNATTESTED", unattested)
                .env("RCR_FIXTURE_OTHER_SBOM", other_sbom)
                .args(["verify", "--name", "product", "--release-version", "0.1.0"])
                .args(["--attestations", "build-provenance,sbom", "--archive"])
                .arg(&archive)
                .output()
        };
        let verified = success(verify("", "")?)?;
        assert_eq!(registry.take_scopes(), ["repository:fixture/widget:pull"]);
        assert_eq!(
            verified["attestations"]["subjects"]
                .as_array()
                .unwrap()
                .len(),
            expected.len()
        );
        let calls = fs::read_to_string(log)?;
        assert_eq!(calls.lines().count(), 2 * expected.len());
        let image = calls.lines().filter(|call| call.contains("/0.json "));
        assert_eq!(
            image
                .map(|call| call.ends_with(
                    "--predicate-type https://spdx.dev/Document/v2.3 --limit 1000 --format json"
                ))
                .collect::<Vec<_>>(),
            [false, true]
        );
        let failure = |output: Output| {
            assert!(!output.status.success());
            String::from_utf8_lossy(&output.stderr).into_owned()
        };
        // `gh` gets the image's index as a file, whose digest is the image's.
        let error = failure(verify("/0.json", "")?);
        assert!(
            error.contains(
                "registry.example/fixture/widget has no valid build provenance attestation from fixture/project"
            ),
            "{error}"
        );
        let error = failure(verify("", "/0.json")?);
        assert!(
            error.contains(
                "no SBOM signed for registry.example/fixture/widget matches product.spdx.json"
            ),
            "{error}"
        );
        // A pattern that is newer than the release is ignored, unless no other one matches.
        let config = fs::read_to_string(fixture.root().join("rcr.toml"))?;
        let images = |patterns: &str| {
            fs::write(
                fixture.root().join("rcr.toml"),
                config.replace("\"widget-linux-*.tar\"", patterns),
            )
        };
        images("\"widget-linux-*.tar\", \"widget-windows-*.tar\"")?;
        success(verify("", "")?)?;
        images("\"widget-windows-*.tar\"")?;
        let error = failure(verify("", "")?);
        assert!(
            error.contains("image pattern widget-windows-*.tar matches no release asset"),
            "{error}"
        );
        images("\"widget-linux-amd64.tar\", \"widget-windows-*.tar\"")?;
        let error = failure(verify("", "")?);
        assert!(
            error.contains("registry.example/fixture/widget:0.1.0 holds sha256:"),
            "{error}"
        );
        fs::write(fixture.root().join("rcr.toml"), &config)?;
        registry.replace("fixture/widget/0.1.0", b"{}");
        let error = failure(verify("", "")?);
        assert!(
            error.contains("registry.example/fixture/widget:0.1.0 holds sha256:"),
            "{error}"
        );
    }
    Ok(())
}

/// One configuration line also describes the images of a release, with the packages of their operating system.
fn check_generated_container_sbom(binary: &Path) -> Result {
    let (fixture, digest) = container_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?.replace(
        "sbom = \"target/package/product.spdx.json\"",
        "github-repository = \"fixture/project\"\nsbom = { generate = \"cyclonedx\", include = [\"sbom/portal.cdx.json\"] }",
    );
    fs::create_dir(root.join("sbom"))?;
    fs::write(
        root.join("sbom/portal.cdx.json"),
        r#"{"bomFormat":"CycloneDX","specVersion":"1.5","metadata":{"component":{"type":"library","name":"portal","version":"1.0.0"}}}"#,
    )?;
    // A second repository gets one of the files too.
    let mirror = config[config.find("[[containers]]").unwrap()..]
        .replace("fixture/widget", "fixture/mirror")
        .replace("widget-linux-*.tar", "widget-linux-amd64.tar");
    fs::write(root.join("rcr.toml"), format!("{config}{mirror}"))?;
    commit(root)?;
    let registry = registry::Registry::new()?;
    let run = || {
        let mut command = binary_command(binary, &fixture);
        command
            .arg("--test-container-registry")
            .arg(&registry.endpoint)
            .env("FIXTURE_USER", "user")
            .env("FIXTURE_TOKEN", "token")
            .env_remove("GITHUB_ACTIONS");
        command
    };
    let inputs = ["--inputs", ".git/rcr/source-inputs.json"];
    let prepared = success(
        run()
            .args(["prepare", "--save-inputs", inputs[1]])
            .output()?,
    )?;
    let archive = Path::new(prepared["archive"].as_str().unwrap()).to_owned();
    let retained = archive.with_file_name("sbom.cdx.json");
    let bytes = fs::read(&retained)?;
    let document: Value = serde_json::from_slice(&bytes)?;
    let component = &document["metadata"]["component"];
    assert_eq!(component["bom-ref"], "product@0.1.0");
    assert_eq!(component.get("purl"), None);
    let mut components: Vec<_> = document["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|component| {
            (
                component["type"].as_str().unwrap(),
                component["name"].as_str().unwrap(),
                component["version"].as_str().unwrap(),
            )
        })
        .collect();
    components.sort_unstable();
    let mirror = ("container", "registry.example/fixture/mirror", "0.1.0");
    let image = ("container", "registry.example/fixture/widget", "0.1.0");
    let musl = ("library", "musl", "1.2.6-r2");
    assert_eq!(
        components,
        [
            mirror,
            image,
            image,
            musl,
            musl,
            ("library", "portal", "1.0.0"),
            ("operating-system", "alpine", "3.25.1")
        ]
    );
    assert_eq!(git_text(root, &["status", "--porcelain"])?, "");

    success(run().arg("release").args(inputs).output()?)?;
    let hosted = fixture
        .temporary_directory()
        .join("hosting/v0.1.0/sbom.cdx.json");
    assert_eq!(fs::read(hosted)?, bytes);
    assert_eq!(registry.digest("fixture/widget/0.1.0"), Some(digest));

    #[cfg(unix)]
    {
        let (path, log) = fake_gh(&fixture, Some(&retained))?;
        success(
            run()
                .env("PATH", &path)
                .args(["verify", "--name", "product", "--release-version", "0.1.0"])
                .args(["--attestations", "sbom", "--archive"])
                .arg(&archive)
                .output()?,
        )?;
        let calls = fs::read_to_string(log)?;
        assert!(calls.contains("/0.json "), "{calls}");
        assert!(
            calls
                .lines()
                .all(|call| call.contains("--predicate-type https://cyclonedx.org/bom ")),
            "{calls}"
        );
    }
    Ok(())
}

/// The images and the generated SBOM have the released version, while the manifest at the tag has another one.
fn check_source_commit_images(binary: &Path) -> Result {
    let (fixture, digest) = container_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?.replace(
        "sbom = \"target/package/product.spdx.json\"",
        "branch-updates = \"none\"\ntag-updates = \"none\"\ngithub-repository = \"fixture/project\"\nsbom = { generate = \"cyclonedx\" }",
    );
    fs::write(root.join("rcr.toml"), config)?;
    fs::write(root.join(".gitignore"), "/target/\n/PROJECT_VERSION\n")?;
    fs::write(
        root.join("product/src/lib.rs"),
        "pub fn version() -> &'static str { option_env!(\"RCR_RELEASE_VERSION\").unwrap_or(env!(\"CARGO_PKG_VERSION\")) }\n",
    )?;
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [0.3.0] - 2026-11-10\n\n- Initial binary release.\n",
    )?;
    commit(root)?;
    let source = git_text(root, &["rev-parse", "HEAD"])?;
    let registry = registry::Registry::new()?;
    let released = success(
        binary_command(binary, &fixture)
            .arg("--test-container-registry")
            .arg(&registry.endpoint)
            .env("FIXTURE_USER", "user")
            .env("FIXTURE_TOKEN", "token")
            .env_remove("GITHUB_ACTIONS")
            .args(["release", "--release-version", "0.3.0"])
            .output()?,
    )?;
    assert_eq!(released["commit"], source.as_str());
    assert_eq!(registry.digest("fixture/widget/0.3.0"), Some(digest));
    let hosted = fixture
        .temporary_directory()
        .join("hosting/v0.3.0/sbom.cdx.json");
    let document: Value = serde_json::from_slice(&fs::read(hosted)?)?;
    assert_eq!(
        document["metadata"]["component"]["bom-ref"],
        "product@0.3.0"
    );
    let images: Vec<_> = document["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|component| component["type"] == "container")
        .collect();
    assert_eq!(images.len(), 2);
    assert!(images.iter().all(|image| image["version"] == "0.3.0"));
    assert_eq!(git_text(root, &["status", "--porcelain"])?, "");
    Ok(())
}

/// A `gh` that logs its arguments, and fails for a file whose path ends with `RCR_FIXTURE_UNATTESTED`.
///
/// It prints `sbom` as the signed SBOM of every file, except one whose path ends with `RCR_FIXTURE_OTHER_SBOM`.
/// Like the real one, it prints colors when the environment forces them.
///
/// Returns the `PATH` that finds it and its log.
#[cfg(unix)]
fn fake_gh(fixture: &GitProject, sbom: Option<&Path>) -> Result<(String, std::path::PathBuf)> {
    use std::os::unix::fs::PermissionsExt;

    let bin = fixture.temporary_directory().join("fake-gh");
    fs::create_dir_all(&bin)?;
    let log = bin.join("calls");
    let gh = bin.join("gh");
    fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{}'
matches() {{ [ -n "$2" ] && case "$1" in *"$2") true;; *) false;; esac; }}
matches "$3" "$RCR_FIXTURE_UNATTESTED" && exit 1
[ -z "$CLICOLOR_FORCE$GH_FORCE_TTY" ] || printf '\033[1;37m'
case "$*" in *' --format json') ;; *) exit 0;; esac
printf '[{{"verificationResult":{{"statement":{{"predicate":'
if matches "$3" "$RCR_FIXTURE_OTHER_SBOM"; then printf '{{}}'; else cat '{}'; fi
printf '}}}}}}]\n'
"#,
            log.display(),
            sbom.unwrap_or(Path::new("/dev/null")).display()
        ),
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))?;
    Ok((format!("{}:{}", bin.display(), std::env::var("PATH")?), log))
}

/// `verify --attestations` checks each of `files` beside `archive` with `gh attestation verify`.
///
/// With the predicate type of an `sbom`, it checks both kinds.
#[cfg(unix)]
fn check_attestation_verification(
    verify: &dyn Fn() -> Command,
    fixture: &GitProject,
    archive: &Path,
    files: &[String],
    repository: &str,
    sbom: Option<&str>,
) -> Result {
    let directory = fs::canonicalize(archive.parent().unwrap())?;
    let document = files
        .iter()
        .find(|name| name.ends_with(".spdx.json") || name.ends_with(".cdx.json"))
        .map(|name| directory.join(name));
    let (path, log) = fake_gh(fixture, document.as_deref())?;
    let run = || {
        let mut command = verify();
        command
            .env("PATH", &path)
            .env_remove("RCR_FIXTURE_UNATTESTED")
            .env("CLICOLOR_FORCE", "1")
            .env("GH_FORCE_TTY", "1")
            .arg("--archive")
            .arg(archive)
            .args(["--attestations", "build-provenance"]);
        if sbom.is_some() {
            command.args(["--attestations", "sbom"]);
        }
        command
    };
    // Without a kind, verify checks no attestations.
    let mut plain = verify();
    plain.env("PATH", &path).arg("--archive").arg(archive);
    assert!(success(plain.output()?)?.get("attestations").is_none());
    assert!(!log.exists());
    let unknown = run().args(["--attestations", "slsa"]).output()?;
    assert!(!unknown.status.success());
    let verified = success(run().output()?)?;
    assert_eq!(verified["verification"]["status"], "verified");
    assert_eq!(verified["attestations"]["repository"], repository);
    let signer = format!(
        r"(?i)^https://github\.com/({}/|dblock/rust-crate-release/\.github/workflows/release\.yml@(refs/.*|[0-9a-f]+)$)",
        regex::escape(repository)
    );
    let expected: String = files
        .iter()
        .map(|name| {
            let call = format!(
                "attestation verify {} --repo {repository} --cert-identity-regex {signer}",
                directory.join(name).display()
            );
            match sbom {
                Some(sbom) => {
                    format!("{call}\n{call} --predicate-type {sbom} --limit 1000 --format json\n")
                }
                None => format!("{call}\n"),
            }
        })
        .collect();
    assert_eq!(fs::read_to_string(&log)?, expected);
    let failed = run().env("RCR_FIXTURE_UNATTESTED", &files[0]).output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains(&format!(
        "{} has no valid build provenance attestation from {repository}",
        files[0]
    )));
    if sbom.is_some() {
        let failed = run().env("RCR_FIXTURE_OTHER_SBOM", &files[0]).output()?;
        assert!(!failed.status.success());
        assert!(
            String::from_utf8_lossy(&failed.stderr)
                .contains(&format!("no SBOM signed for {} matches ", files[0]))
        );
    }
    Ok(())
}

/// Releases files that an earlier job built, downloaded from this run's artifacts with no package command.
fn check_binary_downloads(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let built = Command::new("cargo")
        .args([
            "run",
            "--locked",
            "--offline",
            "--package",
            "xtask",
            "--",
            "package",
        ])
        .env("RCR_RELEASE_VERSION", "0.1.0")
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(fixture.root())
        .output()?;
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let files: Vec<(String, Vec<u8>)> = ["installer.tar.gz", "SHA256SUMS"]
        .into_iter()
        .map(|name| {
            Ok((
                name.to_owned(),
                fs::read(fixture.root().join("target/package").join(name))?,
            ))
        })
        .collect::<Result<_>>()?;
    fs::remove_dir_all(fixture.root().join("target/package"))?;
    let configuration = fixture.root().join("rcr.toml");
    let source = fs::read_to_string(&configuration)?;
    let source = source
        .lines()
        .filter(|line| !line.starts_with("package-command"))
        .map(|line| {
            if line.starts_with("assets") {
                "assets = [\"target/release-assets/*\"]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        &configuration,
        format!(
            "{source}\n\n[[download]]\nartifact = \"binary-*\"\ninto = \"target/release-assets\"\n"
        ),
    )?;
    commit(fixture.root())?;
    let zip = artifacts::zip_files(&files)?;
    let server = artifacts::Server::new(zip.clone())?;
    server.metadata.lock().unwrap()["run_artifacts"] = serde_json::json!({"artifacts": [
        {"id": 5, "name": "binary-linux", "expired": false, "size_in_bytes": zip.len(), "workflow_run": {"id": 42}},
        {"id": 123, "name": "rcr-release-42-1", "expired": false, "size_in_bytes": zip.len(), "workflow_run": {"id": 42}},
    ]});
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = || {
        let mut command = binary_command(binary, &fixture);
        command
            .env("GITHUB_OUTPUT", &outputs)
            .arg("--test-artifact-api")
            .arg(&server.endpoint);
        command
    };
    success(action().args(["actions", "guard"]).output()?)?;
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(
        prepared["archive"].as_str().unwrap(),
    ))?;
    let mut retained = artifact.asset_bytes()?;
    retained.retain(|(name, _)| !name.ends_with(".assets.json"));
    retained.sort();
    let mut expected = files.clone();
    expected.sort();
    assert_eq!(retained, expected);
    let requests = server.requests.lock().unwrap().clone();
    let listing: Vec<_> = requests
        .iter()
        .filter(|request| request.contains("/actions/runs/42/artifacts?"))
        .collect();
    assert_eq!(listing.len(), 1);
    assert!(
        listing[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer rcr-loopback-test-token")
    );
    let downloads: Vec<_> = requests
        .iter()
        .filter(|request| request.starts_with("GET /download?"))
        .collect();
    assert_eq!(
        downloads.len(),
        1,
        "only binary-linux downloads: {requests:?}"
    );
    assert!(!downloads[0].to_ascii_lowercase().contains("authorization"));
    assert!(
        requests
            .iter()
            .any(|request| request
                .starts_with("GET /repos/fixture/project/actions/artifacts/5/zip "))
    );
    Git::new(fixture.root(), "master", "origin")?.assert_clean()?;
    Ok(())
}

fn check_binary(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let host = fixture.temporary_directory().join("hosting");
    let inputs = fixture.root().join(".git/rcr/source-inputs.json");
    let binary_process = || binary_command(binary, &fixture);
    let failed = binary_process()
        .args(["prepare", "--save-inputs"])
        .arg(&inputs)
        .env("RCR_FIXTURE_FAIL_CHECK", "true")
        .output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("expected retained checker failure"));
    let repository = Git::new(fixture.root(), "master", "origin")?;
    assert!(repository.local_tag("v0.1.0")?.is_none());
    assert!(repository.remote_tag("v0.1.0")?.is_none());
    assert!(!host.join("v0.1.0").exists());
    let prepared = success(
        binary_process()
            .args(["prepare", "--inputs"])
            .arg(&inputs)
            .output()?,
    )?;
    let archive = prepared["archive"].as_str().unwrap();
    assert!(archive.ends_with(".assets.json"));
    let artifact = rust_crate_release::package::Artifact::open_assets(Path::new(archive))?;
    assert_eq!(
        artifact.vcs_commit()?.as_deref(),
        prepared["commit"].as_str()
    );
    assert!(!host.join("v0.1.0").exists());
    let directory = Path::new(archive).parent().unwrap();
    let mut files = artifact.asset_bytes()?;
    for name in ["product-0.1.0.bundle", "source-inputs.json"] {
        files.push((name.into(), fs::read(directory.join(name))?));
    }
    let snapshot = artifacts::zip_files(&files)?;
    let server = artifacts::Server::new(snapshot.clone())?;
    let release = || {
        let mut command = binary_process();
        command
            .arg("--github-artifact-id")
            .arg("123")
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .args(["release", "--inputs"])
            .arg(&inputs);
        command
    };
    let mut changed = files.clone();
    changed[0].1[0] ^= 1;
    let changed = artifacts::zip_files(&changed)?;
    *server.bytes.lock().unwrap() = changed.clone();
    server.metadata.lock().unwrap()["size_in_bytes"] = changed.len().into();
    let failure = release().output()?;
    assert!(!failure.status.success());
    assert!(
        String::from_utf8_lossy(&failure.stderr)
            .contains("preserved artifact file differs from retained bytes")
    );
    assert!(repository.remote_tag("v0.1.0")?.is_none());
    assert!(!host.join("v0.1.0").exists());
    *server.bytes.lock().unwrap() = snapshot.clone();
    server.metadata.lock().unwrap()["size_in_bytes"] = snapshot.len().into();
    let released = success(release().output()?)?;
    assert_eq!(released["verification"]["status"], "verified");
    for (name, bytes) in artifact.asset_bytes()? {
        assert_eq!(fs::read(host.join("v0.1.0").join(name))?, bytes);
    }
    let manifest = fs::read_to_string(fixture.root().join("product/Cargo.toml"))?;
    assert!(manifest.contains("version = \"0.1.1\""));
    let workspace = fs::read_to_string(fixture.root().join("Cargo.toml"))?;
    assert!(workspace.contains("version = \"=0.1.1\""));
    assert!(fs::read_to_string(fixture.root().join("Cargo.lock"))?.contains("version = \"0.1.1\""));
    repository.assert_clean()?;
    let head = repository.inspect()?.head;
    success(release().output()?)?;
    assert_eq!(repository.inspect()?.head, head);
    let verified = success(
        process(binary, fixture.root())
            .arg("--test-host")
            .arg(&host)
            .args([
                "verify",
                "--name",
                "product",
                "--release-version",
                "0.1.0",
                "--archive",
                archive,
            ])
            .output()?,
    )?;
    assert_eq!(verified["verification"]["status"], "verified");
    fs::write(
        host.join("v0.1.0/installer.tar.gz"),
        "conflicting published bytes",
    )?;
    let conflict = release().output()?;
    assert!(!conflict.status.success());
    assert_eq!(
        fs::read(host.join("v0.1.0/installer.tar.gz"))?,
        b"conflicting published bytes"
    );
    repository.assert_clean()?;
    Ok(())
}

/// GitHub renames some assets during the upload, so their names stop the release before it publishes anything.
fn check_renamed_assets(binary: &Path) -> Result {
    let fixture = binary_project()?;
    let root = fixture.root();
    let config = fs::read_to_string(root.join("rcr.toml"))?;
    fs::write(
        root.join("rcr.toml"),
        config.replace("assets = [", "assets = [\"extra/*\", "),
    )?;
    fs::create_dir(root.join("extra"))?;
    fs::write(root.join("extra/My App.zip"), "app")?;
    commit(root)?;
    let release = || {
        binary_command(binary, &fixture)
            .args(["release", "--save-inputs"])
            .arg(root.join(".git/rcr/source-inputs.json"))
            .output()
    };
    let failed = release()?;
    assert!(!failed.status.success());
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(
        error.contains("GitHub would change the release asset name \"My App.zip\""),
        "{error}"
    );
    assert_eq!(git_text(root, &["tag", "--list"])?, "");
    assert_eq!(git_text(root, &["ls-remote", "--tags", "origin"])?, "");
    assert!(
        !fixture
            .temporary_directory()
            .join("hosting/v0.1.0")
            .exists()
    );
    Ok(())
}

fn run_scenarios<T: Sync + RefUnwindSafe>(
    scenarios: &[(&str, T)],
    workers: usize,
    check: impl Fn(&T) -> Result + Sync + RefUnwindSafe,
) -> Result {
    let pending = Mutex::new(scenarios.iter());
    let failures = Mutex::new(Vec::new());
    let started = Instant::now();
    eprintln!(
        "Running {} CLI fixture scenarios with up to {workers} workers",
        scenarios.len()
    );
    std::thread::scope(|scope| {
        for _ in 0..workers.min(scenarios.len()) {
            scope.spawn(|| {
                loop {
                    let Some((name, input)) = pending.lock().unwrap().next() else {
                        break;
                    };
                    let started = Instant::now();
                    eprintln!("CLI fixture starting: {name}");
                    let failure = match catch_unwind(|| check(input)) {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(panic) => Some(format!(
                            "panicked: {}",
                            panic
                                .downcast_ref::<String>()
                                .map(String::as_str)
                                .or_else(|| panic.downcast_ref::<&str>().copied())
                                .unwrap_or("non-string panic")
                        )),
                    };
                    eprintln!(
                        "CLI fixture {}: {name} ({:.2}s)",
                        if failure.is_some() {
                            "failed"
                        } else {
                            "passed"
                        },
                        started.elapsed().as_secs_f64()
                    );
                    if let Some(failure) = failure {
                        failures.lock().unwrap().push(format!("{name}: {failure}"));
                    }
                }
            });
        }
    });
    eprintln!(
        "CLI fixtures completed in {:.2}s",
        started.elapsed().as_secs_f64()
    );
    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n").into())
    }
}

#[cfg(unix)]
fn check_notifications(binary: &Path) -> Result {
    let fixture = GitProject::cargo_library()?;
    for status in ["success", "failure"] {
        let output = process(binary, fixture.root()).args(["actions", "notify"])
                .env("RCR_STATUS", status)
                .env("RCR_STEPS", r#"{"test":{"outcome":"failure","conclusion":"success","outputs":{"secret":"must-not-appear"}}}"#)
                .env(if status == "success" { "RCR_SUCCESS_COMMAND" } else { "RCR_FAILURE_COMMAND" },
                    r#"["sh","-c","printf '%s' \"$RCR_EXECUTION_CONTEXT\" > .git/callback.json"]"#)
                .output()?;
        success(output)?;
        let context: Value =
            serde_json::from_slice(&fs::read(fixture.root().join(".git/callback.json"))?)?;
        assert_eq!(context["run"]["external_steps"][0]["outcome"], "failure");
        assert_eq!(context["run"]["external_steps"][0]["conclusion"], "success");
        assert!(!context.to_string().contains("must-not-appear"));
    }
    let notification = success(
        process(binary, fixture.root())
            .args(["actions", "notify"])
            .env("RCR_STATUS", "success")
            .env(
                "RCR_STEPS",
                r#"{"setup":{"outcome":"failure","conclusion":"failure"}}"#,
            )
            .env("RCR_SUCCESS_COMMAND", r#"["must-not-report-success"]"#)
            .env(
                "RCR_FAILURE_COMMAND",
                r#"["sh","-c","printf '%s' \"$RCR_STATUS\" > .git/setup-failure"]"#,
            )
            .output()?,
    )?;
    assert_eq!(notification["success"], false);
    assert_eq!(
        fs::read_to_string(fixture.root().join(".git/setup-failure"))?,
        "failure"
    );
    Ok(())
}

fn check_archive_override(binary: &Path, override_mode: &str) -> Result {
    let (released, next) = if override_mode == "provided" {
        ("0.2.0", "0.2.1")
    } else {
        ("0.1.0", "0.1.1")
    };
    let storage = if override_mode == "provided" {
        ".git/cli-rcr"
    } else {
        ".git/rcr"
    };
    let fixture = GitProject::cargo_library()?;
    let root = fixture.root();
    let git = Git::new(root, "master", "origin")?;
    let format = match override_mode {
        "empty" => {
            fs::write(
                root.join("CHANGELOG.md"),
                "A custom changelog without version headings.\n",
            )?;
            "disabled"
        }
        "provided" => {
            fs::write(
                root.join("CHANGELOG.md"),
                "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- Initial fixture.\n",
            )?;
            "keep-a-changelog"
        }
        _ => "automatic",
    };
    fs::write(
        root.join("rcr.toml"),
        format!(
            "changelog-format = \"{format}\"\nverification-delay-seconds = 0\nartifact-directory = \".git/configured-rcr\"\n"
        ),
    )?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn answer() -> u8 {\n    42\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn development_does_not_inherit_the_released_archive() {\n        if env!(\"CARGO_PKG_VERSION\").ends_with(\".1\") {\n            assert!(std::env::var_os(\"CRATE_ARCHIVE\").is_none());\n        }\n        assert_eq!(super::answer(), 42);\n    }\n}\n",
    )?;
    commit(root)?;
    let registry = fixture.temporary_directory().join("registry");
    let mut prepare = process(binary, root);
    prepare.args(["--artifact-directory", storage]);
    prepare.args(["prepare", "--save-inputs", ".git/rcr/source-inputs.json"]);
    if override_mode == "provided" {
        prepare.args(["--release-version", released]);
        #[cfg(unix)]
        prepare.env(
            "RCR_PREPARE_COMMAND",
            r#"["sh","-c","printf '%s' \"$RCR_RELEASE_VERSION\" > PHASE_RELEASE"]"#,
        );
    }
    let prepared = success(prepare.output()?)?;
    let archive = prepared["archive"]
        .as_str()
        .ok_or("missing archive output")?;
    assert!(Path::new(archive).parent().unwrap().ends_with(storage));
    let bytes = fs::read(archive)?;
    assert_eq!(prepared["verification"]["status"], "pending");
    assert_eq!(prepared["operation"], "prepare");
    assert!(!registry.exists());
    let inputs = root.join(".git/rcr/source-inputs.json");
    let original_inputs = fs::read(&inputs)?;
    #[cfg(unix)]
    if override_mode == "provided" {
        let remote = git.remote_head()?;
        let destination = registry.join(format!("release-fixture-{released}.crate"));
        for script in ["true", "printf invalid > \"$1\""] {
            let failed = process(binary, root)
                .args(["--artifact-directory", storage])
                .arg("--test-registry")
                .arg(&registry)
                .args(["release", "--inputs", ".git/rcr/source-inputs.json"])
                .env(
                    "RCR_PREPARE_COMMAND",
                    r#"["sh","-c","printf '%s' \"$RCR_RELEASE_VERSION\" > PHASE_RELEASE"]"#,
                )
                .env(
                    "RCR_PUBLISH_COMMAND",
                    serde_json::to_string(&[
                        "sh",
                        "-c",
                        script,
                        "publish",
                        destination.to_str().unwrap(),
                    ])?,
                )
                .output()?;
            assert!(!failed.status.success(), "unproven publisher must fail");
            assert_eq!(git.remote_head()?, remote);
            assert!(git.remote_tag(&format!("v{released}"))?.is_none());
            if destination.exists() {
                fs::remove_file(&destination)?;
            }
        }
    }
    let mut release = process(binary, root);
    release.args(["--artifact-directory", storage]);
    release.arg("--test-registry").arg(&registry).args([
        "release",
        "--inputs",
        ".git/rcr/source-inputs.json",
    ]);
    match override_mode {
        "empty" => {
            release.env("CRATE_ARCHIVE", "");
            release.args(["--archive", ""]);
        }
        "provided" => {
            release.env("CRATE_ARCHIVE", archive);
        }
        _ => {}
    }
    #[cfg(unix)]
    if override_mode == "provided" {
        release
            .env(
                "RCR_PREPARE_COMMAND",
                r#"["sh","-c","printf '%s' \"$RCR_RELEASE_VERSION\" > PHASE_RELEASE"]"#,
            )
            .env(
                "RCR_BUMP_COMMAND",
                r#"["sh","-c","printf '%s' \"$RCR_NEXT_VERSION\" > PHASE_NEXT"]"#,
            )
            .env("RCR_TEST_COMMAND", r#"["sh","-c","test -f PHASE_RELEASE"]"#)
            .env(
                "RCR_PUBLISH_COMMAND",
                serde_json::to_string(&[
                    "sh",
                    "-c",
                    "cp \"$CRATE_ARCHIVE\" \"$1\"",
                    "publish",
                    registry
                        .join(format!("release-fixture-{released}.crate"))
                        .to_str()
                        .unwrap(),
                ])?,
            );
    }
    let completed = success(release.output()?)?;
    assert_eq!(completed["version"], released);
    assert_eq!(completed["next_version"], next);
    assert_eq!(completed["verification"]["status"], "verified");
    #[cfg(unix)]
    if override_mode == "provided" {
        assert_eq!(fs::read_to_string(root.join("PHASE_RELEASE"))?, released);
        assert_eq!(fs::read_to_string(root.join("PHASE_NEXT"))?, next);
    }
    if override_mode == "empty" {
        assert_eq!(
            fs::read_to_string(root.join("CHANGELOG.md"))?,
            "A custom changelog without version headings.\n"
        );
    } else if override_mode == "provided" {
        let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
        assert!(changelog.contains("## [Unreleased]"));
        assert!(changelog.contains(&format!("## [{released}] - ")));
        assert!(changelog.contains("- Initial fixture."));
    }
    assert_eq!(fs::read(archive)?, bytes);
    assert_eq!(fs::read(&inputs)?, original_inputs);
    assert_eq!(
        fs::read(registry.join(format!("release-fixture-{released}.crate")))?,
        bytes
    );
    assert!(fs::read_to_string(root.join("Cargo.toml"))?.contains(next));
    git.assert_clean()?;
    let head = git.inspect()?.head;
    let receipt_path = root.join(storage).join("release.json");
    let receipt = fs::read(&receipt_path)?;
    let verified = success(
        process(binary, root)
            .arg("--test-registry")
            .arg(&registry)
            .args([
                "verify",
                "--name",
                "release-fixture",
                "--release-version",
                released,
                "--archive",
                archive,
            ])
            .output()?,
    )?;
    assert_eq!(verified["verification"]["status"], "verified");
    assert_eq!(git.inspect()?.head, head);
    assert_eq!(fs::read(&receipt_path)?, receipt);
    let wrong_identity = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .args([
            "verify",
            "--name",
            "release-fixture",
            "--release-version",
            next,
            "--archive",
            archive,
        ])
        .output()?;
    assert!(!wrong_identity.status.success());
    assert!(wrong_identity.stdout.is_empty());
    let retry = success(
        process(binary, root)
            .args(["--artifact-directory", storage])
            .arg("--test-registry")
            .arg(&registry)
            .args(["release", "--inputs", ".git/rcr/source-inputs.json"])
            .output()?,
    )?;
    assert_eq!(retry["checksum"], completed["checksum"]);
    assert_eq!(git.inspect()?.head, head);
    Ok(())
}

fn github_project() -> Result<GitProject> {
    let fixture = GitProject::cargo_library()?;
    let root = fixture.root();
    fs::remove_dir_all(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"product\", \"consumer\"]\nresolver = \"3\"\n[workspace.dependencies]\nrelease-fixture = { path = \"product\", version = \"=0.1.0\" }\n",
    )?;
    for (directory, manifest, source) in [
        (
            "product",
            "[package]\nname = \"release-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
            "pub fn answer() -> u32 { 42 }\n",
        ),
        (
            "consumer",
            "[package]\nname = \"consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n[dependencies]\nrelease-fixture.workspace = true\n",
            "pub fn answer() -> u32 { release_fixture::answer() }\n",
        ),
    ] {
        fs::create_dir_all(root.join(directory).join("src"))?;
        fs::write(root.join(directory).join("Cargo.toml"), manifest)?;
        fs::write(root.join(directory).join("src/lib.rs"), source)?;
    }
    fs::write(
        root.join("rcr.toml"),
        "destinations = [\"github\"]\nmanifest = \"product/Cargo.toml\"\nvalidation = [[\"cargo\", \"check\", \"--locked\", \"--offline\", \"--workspace\"]]\n",
    )?;
    let lock = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(root)
        .output()?;
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    commit(root)?;
    Ok(fixture)
}

fn check_github(binary: &Path) -> Result {
    let fixture = github_project()?;
    let root = fixture.root();
    let git = Git::new(root, "master", "origin")?;
    let host = fixture.temporary_directory().join("host");
    let invoke = || {
        let mut command = process(binary, root);
        command.arg("--test-host").arg(&host);
        command
    };
    assert!(
        !invoke()
            .args(["prepare", "--archive", "must-not-build.crate"])
            .output()?
            .status
            .success()
    );
    git.assert_clean()?;
    assert!(
        !invoke()
            .env("RCR_PUBLISH_COMMAND", "[\"must-not-run\"]")
            .arg("prepare")
            .output()?
            .status
            .success()
    );
    git.assert_clean()?;
    assert!(
        !invoke()
            .env("CRATE_ARCHIVE", "must-not-build.crate")
            .arg("prepare")
            .output()?
            .status
            .success()
    );
    git.assert_clean()?;
    let prepared = success(
        invoke()
            .args([
                "prepare",
                "--release-version",
                "0.2.0",
                "--save-inputs",
                ".git/rcr/source-inputs.json",
            ])
            .output()?,
    )?;
    assert!(prepared["archive"].is_null());
    assert!(prepared["checksum"].is_null());
    assert!(git.remote_tag("v0.2.0")?.is_none());
    let directory = Path::new(prepared["bundle"].as_str().unwrap())
        .parent()
        .unwrap();
    let bundle = fs::read(directory.join("release-fixture-0.2.0.bundle"))?;
    let inputs = fs::read(directory.join("source-inputs.json"))?;
    assert!(!fs::read_dir(directory)?.any(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "crate")
    }));
    let hosted = host.join("v0.2.0").join("release.json");
    fs::create_dir_all(hosted.parent().unwrap())?;
    fs::write(&hosted, "conflicting metadata")?;
    let release = || {
        let mut command = invoke();
        command.args(["release", "--inputs", ".git/rcr/source-inputs.json"]);
        command
    };
    assert!(!release().output()?.status.success());
    assert_eq!(fs::read_to_string(&hosted)?, "conflicting metadata");
    assert!(fs::read_to_string(root.join("product/Cargo.toml"))?.contains("0.2.0"));
    assert_eq!(
        git.remote_tag("v0.2.0")?.as_deref(),
        prepared["commit"].as_str()
    );
    fs::remove_file(&hosted)?;
    let completed = success(release().output()?)?;
    assert_eq!(completed["verification"]["status"], "hosted");
    assert_eq!(completed["verification"]["commit"], prepared["commit"]);
    assert_eq!(completed["next_version"], "0.2.1");
    assert!(completed["archive"].is_null());
    assert!(fs::read_to_string(root.join("Cargo.toml"))?.contains("=0.2.1"));
    assert!(fs::read_to_string(root.join("Cargo.lock"))?.contains("0.2.1"));
    assert!(fs::read_to_string(root.join("CHANGELOG.md"))?.contains("0.2.0"));
    let metadata: Value = serde_json::from_slice(&fs::read(&hosted)?)?;
    assert_eq!(metadata["commit"], prepared["commit"]);
    assert_eq!(fs::read_dir(hosted.parent().unwrap())?.count(), 1);
    git.assert_clean()?;
    let head = git.inspect()?.head;
    let retry = success(release().output()?)?;
    assert_eq!(retry["commit"], completed["commit"]);
    assert_eq!(git.inspect()?.head, head);
    assert_eq!(fs::read(directory.join("source-inputs.json"))?, inputs);
    assert_eq!(
        fs::read(directory.join("release-fixture-0.2.0.bundle"))?,
        bundle
    );
    // A rerun keeps the notes that a person edited.
    let edited = fs::read_to_string(&hosted)?.replace(
        &metadata["notes"].to_string(),
        &Value::from("Edited notes.").to_string(),
    );
    assert!(edited.contains("Edited notes."));
    fs::write(&hosted, &edited)?;
    success(release().output()?)?;
    assert_eq!(fs::read_to_string(&hosted)?, edited);
    fs::write(&hosted, "changed after publication")?;
    assert!(!release().output()?.status.success());
    assert_eq!(git.inspect()?.head, head);
    assert_eq!(fs::read_to_string(hosted)?, "changed after publication");
    git.assert_clean()?;
    Ok(())
}

fn check_github_actions(binary: &Path) -> Result {
    let fixture = github_project()?;
    let root = fixture.root();
    let git = Git::new(root, "master", "origin")?;
    let temporary = fixture.temporary_directory();
    let output = temporary.join("action-output");
    fs::write(&output, "")?;
    let invoke = || {
        let mut command = process(binary, root);
        command
            .arg("--test-host")
            .arg(temporary.join("host"))
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_EVENT_NAME", "workflow_dispatch")
            .env("GITHUB_REF", "refs/heads/master")
            .env("GITHUB_REPOSITORY", "fixture/project")
            .env("GITHUB_RUN_ID", "42")
            .env("GITHUB_RUN_ATTEMPT", "1")
            .env("RUNNER_ENVIRONMENT", "github-hosted")
            .env("RCR_DEFAULT_BRANCH", "master")
            .env(
                "GITHUB_WORKFLOW_REF",
                "fixture/project/.github/workflows/release.yml@refs/heads/master",
            )
            .env("GITHUB_OUTPUT", &output)
            .env("GITHUB_STEP_SUMMARY", temporary.join("summary"))
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN");
        command
    };
    let api = artifacts::Server::new(Vec::new())?;
    api.metadata.lock().unwrap()["reads"] = serde_json::json!({
        "/repos/fixture/project/branches/master": {"protected": true},
    });
    let checked = success(
        invoke()
            .arg("--test-github-api")
            .arg(&api.endpoint)
            .args(["actions", "preflight"])
            .output()?,
    )?;
    assert_eq!(
        checked["checks"],
        serde_json::json!([
            "Verified the checkout is clean after setup",
            "Skipped crates.io trusted publishing: GitHub-only publication",
            "Verified push access to master",
            "Verified no GitHub rule blocks pushing master and tag v0.1.0",
            "Warning: master has branch protection, which needs admin access to read; confirm the release token may push to it, since a dry run cannot and a refused push fails after publication. If it requires pull requests or status checks, set branch-updates = \"pull-request\" in rcr.toml, grant pull-requests: write to the release job, and allow GitHub Actions to create pull requests in the Actions settings of the repository. A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch",
        ])
    );
    let invalid = invoke()
        .arg("--test-github-api")
        .arg(&api.endpoint)
        .env("RCR_VERSION", "v0.1.0")
        .args(["actions", "preflight"])
        .output()?;
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr)
            .contains("the version input must be a SemVer version")
    );
    let prepared = success(invoke().args(["actions", "prepare"]).output()?)?;
    let directory = Path::new(prepared["bundle"].as_str().unwrap())
        .parent()
        .unwrap();
    let files = [
        "release-fixture-0.1.0.bundle",
        "source-inputs.json",
        "release.json",
        "execution.json",
    ]
    .into_iter()
    .map(|name| Ok((name.into(), fs::read(directory.join(name))?)))
    .collect::<Result<Vec<(String, Vec<u8>)>>>()?;
    let snapshot = artifacts::zip_files(&files)?;
    let server = artifacts::Server::new(snapshot.clone())?;
    let release = || {
        let mut command = invoke();
        command
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"]);
        command
    };
    let mut changed = files;
    changed[0].1[0] ^= 1;
    let changed = artifacts::zip_files(&changed)?;
    *server.bytes.lock().unwrap() = changed.clone();
    server.metadata.lock().unwrap()["size_in_bytes"] = changed.len().into();
    assert!(!release().output()?.status.success());
    assert!(git.remote_tag("v0.1.0")?.is_none());
    *server.bytes.lock().unwrap() = snapshot.clone();
    server.metadata.lock().unwrap()["size_in_bytes"] = snapshot.len().into();
    let completed = success(release().output()?)?;
    assert_eq!(completed["verification"]["status"], "hosted");
    assert_eq!(completed["commit"], prepared["commit"]);
    assert!(completed["archive"].is_null());
    let outputs = fs::read_to_string(output)?;
    assert!(outputs.contains("archive=\n"));
    assert!(outputs.contains("checksum=\n"));
    assert!(outputs.contains("bundle="));
    git.assert_clean()?;
    Ok(())
}

fn check_release_pull_request(binary: &Path) -> Result {
    let fixture = github_project()?;
    let root = fixture.root();
    let git = Git::new(root, "master", "origin")?;
    let temporary = fixture.temporary_directory();
    let config = root.join("rcr.toml");
    let settings = fs::read_to_string(&config)?;
    // Without a GitHub repository there is nowhere to open a pull request.
    fs::write(
        &config,
        format!(
            "{}branch-updates = \"pull-request\"\n",
            settings.replace("[\"github\"]", "[\"crates-io\"]")
        ),
    )?;
    let refused = process(binary, root).arg("prepare").output()?;
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("branch-updates = \"pull-request\" requires github-repository"),
        "{stderr}"
    );
    fs::write(
        &config,
        format!(
            "{settings}branch-updates = \"pull-request\"\ngithub-repository = \"fixture/project\"\n"
        ),
    )?;
    commit(root)?;
    let source = git.inspect()?.head;
    let refused = process(binary, root)
        .arg("--test-host")
        .arg(temporary.join("host"))
        .arg("prepare")
        .output()?;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("requires a loopback GitHub API for pull requests"),
        "{stderr}"
    );

    let output = temporary.join("action-output");
    fs::write(&output, "")?;
    let api = artifacts::Server::new(Vec::new())?;
    let pulls = "/repos/fixture/project/pulls";
    api.metadata.lock().unwrap()["reads"] = serde_json::json!({
        "/repos/fixture/project/branches/master": {"protected": true},
        "/repos/fixture/project/rules/branches/master": [{"type": "pull_request", "ruleset_id": 7}],
        "/repos/fixture/project/rulesets/7": {"name": "Main", "current_user_can_bypass": "never"},
        pulls: [],
    });
    let invoke = |mode: &str| {
        let mut command = process(binary, root);
        command
            .arg("--test-host")
            .arg(temporary.join("host"))
            .arg("--test-github-api")
            .arg(&api.endpoint)
            .args(["actions", mode])
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_EVENT_NAME", "workflow_dispatch")
            .env("GITHUB_REF", "refs/heads/master")
            .env("GITHUB_REPOSITORY", "fixture/project")
            .env("GITHUB_RUN_ID", "42")
            .env("GITHUB_RUN_ATTEMPT", "1")
            .env("RUNNER_ENVIRONMENT", "github-hosted")
            .env("RCR_DEFAULT_BRANCH", "master")
            .env(
                "GITHUB_WORKFLOW_REF",
                "fixture/project/.github/workflows/release.yml@refs/heads/master",
            )
            .env("GITHUB_OUTPUT", &output)
            .env("GITHUB_STEP_SUMMARY", temporary.join("summary"))
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN");
        command
    };
    // The rule of the branch does not matter, since nothing pushes to it.
    let checked = success(invoke("preflight").output()?)?;
    let verified = [
        "Verified the checkout is clean after setup",
        "Skipped crates.io trusted publishing: GitHub-only publication",
        "Skipped push access to master: the release updates it through a pull request",
        "Verified the source commit is on the remote release branch",
        "Verified no pull request of an earlier release waits for its merge",
        "Verified 0.1.0 is higher than every release of the branch",
        "Verified push access to tag v0.1.0",
        "Verified no GitHub rule blocks pushing tag v0.1.0",
        "Verified push access to release/v0.1.0",
        "Verified no GitHub rule blocks pushing release/v0.1.0",
    ];
    let checks = checked["checks"].as_array().unwrap();
    assert_eq!(checks[..10], verified.map(Value::from), "{checks:?}");
    assert!(
        checks[10]
            .as_str()
            .unwrap()
            .starts_with("Warning: the token cannot read whether GitHub Actions may create"),
        "{checks:?}"
    );
    assert!(
        checks[10].as_str().unwrap().ends_with(
            "A release with branch-updates = \"none\" pushes only its tag and needs no push to the branch"
        ),
        "{checks:?}"
    );
    assert_eq!(checks.len(), 11);
    // The release needs to look for its pull request, also when no earlier one matters.
    let read = api.metadata.lock().unwrap()["reads"]
        .as_object_mut()
        .unwrap()
        .remove(pulls)
        .unwrap();
    let refused = invoke("preflight").output()?;
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("GitHub pull request lookup"), "{stderr}");
    api.metadata.lock().unwrap()["reads"][pulls] = read;
    let permissions = "/repos/fixture/project/actions/permissions/workflow";
    api.metadata.lock().unwrap()["reads"][permissions] =
        serde_json::json!({"can_approve_pull_request_reviews": false});
    let refused = invoke("preflight").output()?;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("GitHub Actions may not create pull requests in this repository"),
        "{stderr}"
    );
    api.metadata.lock().unwrap()["reads"]
        .as_object_mut()
        .unwrap()
        .remove(permissions);
    let requests = std::mem::take(&mut *api.requests.lock().unwrap());
    assert!(requests.iter().all(|request| request.starts_with("GET ")));

    let prepared = success(invoke("prepare").output()?)?;
    let directory = Path::new(prepared["bundle"].as_str().unwrap())
        .parent()
        .unwrap();
    let files = [
        "release-fixture-0.1.0.bundle",
        "source-inputs.json",
        "release.json",
        "execution.json",
    ]
    .into_iter()
    .map(|name| Ok((name.into(), fs::read(directory.join(name))?)))
    .collect::<Result<Vec<(String, Vec<u8>)>>>()?;
    let server = artifacts::Server::new(artifacts::zip_files(&files)?)?;
    let release = || -> Result<Value> {
        fs::write(&output, "")?;
        success(
            invoke("release")
                .arg("--test-artifact-api")
                .arg(&server.endpoint)
                .env("RCR_ARTIFACT_ID", "123")
                .output()?,
        )
    };
    let completed = release()?;
    assert_eq!(completed["commit"], prepared["commit"]);
    let url = "https://github.com/fixture/project/pull/7";
    assert_eq!(completed["pull_request"], url);
    let tag = git.remote_tag("v0.1.0")?;
    assert_eq!(tag.as_deref(), completed["commit"].as_str());
    assert_eq!(git.remote_head()?, source);
    let outputs = fs::read_to_string(&output)?;
    assert!(
        outputs.contains(&format!("pull-request={url}\n")),
        "{outputs}"
    );
    assert!(
        fs::read_to_string(temporary.join("summary"))?.contains(&format!("Pull request: {url}"))
    );
    let created = || {
        std::mem::take(&mut *api.requests.lock().unwrap())
            .into_iter()
            .filter(|request| !request.starts_with("GET "))
            .collect::<Vec<_>>()
    };
    let requests = created();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let proposal: Value = serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1)?;
    assert_eq!(proposal["title"], "Release 0.1.0");
    assert_eq!(proposal["head"], "release/v0.1.0");
    assert_eq!(proposal["base"], "master");

    // A rerun of the release finds the pull request, and opens no other.
    let completed = release()?;
    assert_eq!(completed["pull_request"], url);
    assert!(created().is_empty());
    let outputs = fs::read_to_string(&output)?;
    assert!(outputs.contains(&format!("pull-request={url}\n")));

    // So does its preflight, which leaves the checkout alone.
    let head = git.inspect()?.head;
    let checked = success(invoke("preflight").output()?)?;
    let checks = checked["checks"].to_string();
    assert!(
        checks.contains("Reusing the existing release v0.1.0 of this commit"),
        "{checks}"
    );
    assert_eq!(git.inspect()?.head, head);

    // The next release waits for it, before anything is prepared, also without a version.
    commit_empty(root, "Next")?;
    let refused = invoke("preflight").output()?;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("the last release 0.1.0 is still open: {url}")),
        "{stderr}"
    );
    let refused = invoke("preflight").env("RCR_VERSION", "0.2.0").output()?;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("the last release 0.1.0 is still open: {url}")),
        "{stderr}"
    );
    Ok(())
}

fn commit_empty(root: &Path, message: &str) -> Result {
    for args in [
        vec!["commit", "--allow-empty", "-m", message],
        vec!["push", "origin", "master"],
    ] {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        assert!(output.status.success());
    }
    Ok(())
}

fn check_configuration(binary: &Path) -> Result {
    let fixture = GitProject::cargo_library()?;
    let git = Git::new(fixture.root(), "master", "origin")?;
    assert!(
        !process(binary, fixture.root())
            .arg("--test-host")
            .arg(fixture.temporary_directory().join("host"))
            .arg("prepare")
            .output()?
            .status
            .success()
    );
    git.assert_clean()?;
    for config in [
        "unknown-option = true\n",
        "workflow = \"semantic\"\nchangelog-format = \"intridea\"\n",
        "changelog-format = \"disabled\"\nplaceholder = \"- Your contribution here.\"\n",
        "sections = [\"Added\"]\n",
        "validation = []\n",
        "verification-attempts = 0\n",
        "timezone = \"not-a-zone\"\n",
        "branches = [\"\"]\n",
        "workflow = \"semantic\"\nbranches = [\"master\"]\n",
        "release-notes = \"pull-requests\"\n",
        "workflow = \"semantic\"\nchangelog-format = \"github-release-notes\"\n",
        "changelog-format = \"github-release-notes\"\nsections = [\"Added\"]\n",
        "changelog-format = \"github-release-notes\"\nplaceholder = \"- Your contribution here.\"\n",
        "changelog-format = \"generated\"\n",
    ] {
        let path = fixture.temporary_directory().join("invalid.toml");
        fs::write(&path, config)?;
        let output = process(binary, fixture.root())
            .arg("--config")
            .arg(path)
            .arg("prepare")
            .output()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        git.assert_clean()?;
    }
    for (config, test_registry, message) in [
        (
            "changelog-format = \"github-release-notes\"\n",
            false,
            "GitHub release notes require a GitHub repository",
        ),
        (
            "changelog-format = \"github-release-notes\"\ngithub-repository = \"owner/repository\"\n",
            true,
            "simulated publication requires a loopback GitHub notes API",
        ),
        (
            "generated-files = [\"/src/lib.rs\"]\n",
            true,
            "generated-files entries must be relative glob patterns",
        ),
        (
            "destinations = [\"github\"]\ngenerated-files = [\"src/lib.rs\"]\n",
            true,
            "generated-files applies to crate archives",
        ),
        (
            "publication = [\"github\"]\n",
            true,
            "unknown field `publication`",
        ),
        (
            "github-release = false\n",
            true,
            "unknown field `github-release`",
        ),
        ("success = [\"notify\"]\n", true, "unknown field `success`"),
        ("failure = [\"notify\"]\n", true, "unknown field `failure`"),
        ("[[container]]\n", true, "unknown field `container`"),
        (
            "[channels.next]\npublication = [\"github\"]\n",
            true,
            "unknown field `publication`",
        ),
        (
            "destinations = []\n",
            true,
            "destinations lists each destination once",
        ),
        (
            "destinations = [\"github\", \"github\"]\n",
            true,
            "destinations lists each destination once",
        ),
        (
            "destinations = [\"npm\"]\n",
            true,
            "invalid rcr configuration",
        ),
        (
            "destinations = [\"github\"]\npublish-command = [\"must-not-run\"]\n",
            true,
            "destinations = [\"github\"] publishes no crate archive, so it forbids publish-command",
        ),
    ] {
        let path = fixture.temporary_directory().join("github-notes.toml");
        fs::write(&path, config)?;
        let mut command = process(binary, fixture.root());
        if test_registry {
            command
                .arg("--test-registry")
                .arg(fixture.temporary_directory().join("github-notes-registry"));
        }
        let output = command.arg("--config").arg(path).arg("prepare").output()?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        git.assert_clean()?;
    }
    let flags = process(binary, fixture.root())
        .args(["verify", "--save-inputs", "invalid"])
        .output()?;
    assert_eq!(flags.status.code(), Some(2));
    let version = process(binary, fixture.root()).arg("--version").output()?;
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("rcr "));
    let binding_config = fixture.temporary_directory().join("binding.toml");
    fs::write(&binding_config, "changelog-format = \"intridea\"\n")?;
    let github_process = |attempt: &str| {
        let mut command = process(binary, fixture.root());
        command
            .arg("--config")
            .arg(&binding_config)
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_EVENT_NAME", "workflow_dispatch")
            .env("GITHUB_REF", "refs/heads/master")
            .env("GITHUB_REPOSITORY", "fixture/project")
            .env("GITHUB_RUN_ID", "42")
            .env("GITHUB_RUN_ATTEMPT", attempt)
            .env(
                "GITHUB_WORKFLOW_REF",
                "fixture/project/.github/workflows/release.yml@refs/heads/master",
            )
            .env(
                "GITHUB_STEP_SUMMARY",
                fixture.temporary_directory().join("summary"),
            );
        command
    };
    success(
        github_process("1")
            .args([
                "prepare",
                "--save-inputs",
                ".git/rcr/github-source-inputs.json",
            ])
            .output()?,
    )?;
    let wrong_attempt = github_process("2")
        .args(["prepare", "--inputs", ".git/rcr/github-source-inputs.json"])
        .output()?;
    assert!(!wrong_attempt.status.success());
    assert!(
        String::from_utf8_lossy(&wrong_attempt.stderr).contains("another GitHub run or attempt")
    );
    Ok(())
}

fn check_patch_branch(binary: &Path) -> Result {
    let fixture = GitProject::cargo_library()?;
    let root = fixture.root();
    let temporary = fixture.temporary_directory();
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    fs::write(
        root.join("rcr.toml"),
        "branches = [\"master\", \"0-1-stable\"]\nverification-delay-seconds = 0\n",
    )?;
    commit(root)?;
    let master = git(&["rev-parse", "HEAD"])?;
    let registry = temporary.join("registry");
    let host = temporary.join("host");
    let release = || {
        let mut command = process(binary, root);
        command
            .arg("--test-registry")
            .arg(&registry)
            .arg("--test-host")
            .arg(&host)
            .arg("release");
        command
    };

    // A branch that is not listed is refused before any edit or publication.
    git(&["switch", "--create", "topic"])?;
    git(&["push", "--set-upstream", "origin", "topic"])?;
    let unlisted = release().output()?;
    assert!(!unlisted.status.success());
    assert!(unlisted.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&unlisted.stderr)
            .contains("release requires a branch listed in branches")
    );
    assert_eq!(git(&["status", "--porcelain"])?, "");
    assert_eq!(git(&["rev-parse", "HEAD"])?, master);
    assert!(!registry.exists() && !host.exists());

    // Actions guards compare the dispatched ref with the same exact names.
    let outputs = temporary.join("action-output");
    fs::write(&outputs, "")?;
    let guard = |reference: &str| {
        let mut command = process(binary, root);
        command
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_EVENT_NAME", "workflow_dispatch")
            .env("GITHUB_REF", reference)
            .env("RUNNER_ENVIRONMENT", "github-hosted")
            .env("RCR_DEFAULT_BRANCH", "master")
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env("GITHUB_OUTPUT", &outputs)
            .args(["actions", "guard"]);
        command
    };
    let refused = guard("refs/heads/topic").output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("listed in branches"));
    success(guard("refs/heads/0-1-stable").output()?)?;
    success(guard("refs/heads/master").output()?)?;

    // A listed maintenance branch receives the release, the tag, and the next version.
    git(&["switch", "--create", "0-1-stable", "master"])?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn answer() -> u8 {\n    43\n}\n",
    )?;
    git(&["commit", "--all", "--message", "Fix the answer"])?;
    git(&["push", "--set-upstream", "origin", "0-1-stable"])?;
    let completed = success(release().output()?)?;
    assert_eq!(completed["version"], "0.1.0");
    assert_eq!(completed["next_version"], "0.1.1");
    assert_eq!(completed["verification"]["status"], "verified");
    let released = completed["commit"].as_str().unwrap();
    let development = completed["development_commit"].as_str().unwrap();
    let remote = |reference: &str| -> Result<String> {
        Ok(git(&["ls-remote", "origin", reference])?
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned())
    };
    assert_eq!(remote("refs/heads/0-1-stable")?, development);
    assert_eq!(remote("refs/tags/v0.1.0")?, released);
    assert_eq!(remote("refs/heads/master")?, master);
    assert_eq!(remote("refs/heads/topic")?, master);
    assert_eq!(git(&["rev-parse", "master"])?, master);
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"])?, "0-1-stable");
    assert_eq!(git(&["rev-parse", "HEAD"])?, development);
    assert_eq!(git(&["status", "--porcelain"])?, "");
    assert!(fs::read_to_string(root.join("Cargo.toml"))?.contains("version = \"0.1.1\""));
    assert!(
        git(&["show", "master:Cargo.toml"])?.contains("version = \"0.1.0\""),
        "the default branch must keep its own version"
    );
    assert_eq!(
        fs::read(registry.join("release-fixture-0.1.0.crate"))?,
        fs::read(completed["archive"].as_str().unwrap())?
    );
    let hosted: Value =
        serde_json::from_slice(&fs::read(host.join("v0.1.0").join("release.json"))?)?;
    assert_eq!(hosted["commit"], released);
    Ok(())
}

fn check_pull_request_notes(binary: &Path) -> Result {
    let fixture = github_project()?;
    let root = fixture.root();
    let git = Git::new(root, "master", "origin")?;
    let previous = git.inspect()?.head;
    git.ensure_tag("v0.0.1", &previous)?;
    let config = root.join("rcr.toml");
    fs::write(
        &config,
        format!(
            "{}\ngithub-repository = \"owner/repository\"\nchangelog-format = \"github-release-notes\"\n",
            fs::read_to_string(&config)?,
        ),
    )?;
    fs::remove_file(root.join("CHANGELOG.md"))?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Internal implementation detail"],
        vec!["push", "origin", "master"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(root)
                .args(args)
                .status()?
                .success()
        );
    }
    let merged = git.inspect()?.head;
    let api = artifacts::Server::new(Vec::new())?;
    let expected_notes = "## What's Changed\n\n* Support isolated sessions by @dev in https://github.com/owner/repository/pull/42\n";
    api.metadata.lock().unwrap()["generated_notes"] = serde_json::json!({"body":expected_notes});
    let host = fixture
        .temporary_directory()
        .join("pull-request-notes-host");
    let invoke = || {
        let mut command = process(binary, root);
        command
            .arg("--test-host")
            .arg(&host)
            .arg("--test-github-api")
            .arg(&api.endpoint);
        command
    };
    let prepared = success(
        invoke()
            .args(["prepare", "--save-inputs", ".git/rcr/pr-notes.json"])
            .output()?,
    )?;
    assert_eq!(prepared["version"], "0.1.0");
    {
        let requests = api.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("POST /repos/owner/repository/releases/generate-notes "));
        let parameters: Value =
            serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1)?;
        assert_eq!(parameters["tag_name"], "v0.1.0");
        assert_eq!(parameters["target_commitish"], merged);
        assert_eq!(parameters["previous_tag_name"], "v0.0.1");
    }
    api.metadata.lock().unwrap()["generated_notes"] =
        serde_json::json!({"body":"Different notes after preparation."});
    let release = || {
        let mut command = invoke();
        command.args(["release", "--inputs", ".git/rcr/pr-notes.json"]);
        command
    };
    let completed = success(release().output()?)?;
    assert_eq!(completed["version"], "0.1.0");
    assert_eq!(completed["next_version"], "0.1.1");
    let hosted: Value = serde_json::from_slice(&fs::read(host.join("v0.1.0/release.json"))?)?;
    let notes = hosted["notes"].as_str().unwrap();
    assert_eq!(notes, expected_notes);
    let tag = Command::new("git")
        .current_dir(root)
        .args(["cat-file", "tag", "refs/tags/v0.1.0"])
        .output()?;
    assert!(tag.status.success());
    assert!(
        String::from_utf8(tag.stdout)?
            .ends_with(&format!("\n\nRelease 0.1.0.\n\n{expected_notes}\n"))
    );
    assert!(!root.join("CHANGELOG.md").exists());
    assert_eq!(
        completed["captured"]["release_notes"],
        prepared["captured"]["release_notes"]
    );
    assert_eq!(success(release().output()?)?["commit"], completed["commit"]);
    assert_eq!(api.requests.lock().unwrap().len(), 1);
    git.assert_clean()?;
    Ok(())
}

/// GitHub release notes of releases that push only their tag, from one source commit.
fn check_tag_only_pull_request_notes(binary: &Path) -> Result {
    for tag_updates in ["commit", "none"] {
        check_notes_from_one_source(binary, tag_updates)?;
    }
    Ok(())
}

fn check_notes_from_one_source(binary: &Path, tag_updates: &str) -> Result {
    let fixture = github_project()?;
    let root = fixture.root();
    let git = Git::new(root, "master", "origin")?;
    git.ensure_tag("v0.0.1", &git.inspect()?.head)?;
    let config = root.join("rcr.toml");
    fs::write(
        &config,
        format!(
            "branch-updates = \"none\"\ntag-updates = \"{tag_updates}\"\n{}\ngithub-repository = \"owner/repository\"\nchangelog-format = \"github-release-notes\"\n",
            fs::read_to_string(&config)?,
        ),
    )?;
    fs::remove_file(root.join("CHANGELOG.md"))?;
    fs::write(root.join(".gitignore"), "/target/\nPROJECT_VERSION\n")?;
    commit(root)?;
    let source = git.inspect()?.head;
    let api = artifacts::Server::new(Vec::new())?;
    let host = fixture.temporary_directory().join("tag-only-notes-host");
    let release = |version: &str| -> Result<Value> {
        success(
            process(binary, root)
                .arg("--test-host")
                .arg(&host)
                .arg("--test-github-api")
                .arg(&api.endpoint)
                .args(["release", "--release-version", version])
                .output()?,
        )
    };
    for version in ["0.1.0", "0.2.0"] {
        let notes = format!("## What's Changed\n\n* Changes of {version}\n");
        api.metadata.lock().unwrap()["generated_notes"] = serde_json::json!({"body":notes});
        let released = release(version)?;
        assert_eq!(released["version"], version);
        // The manifest already has 0.1.0, so nothing changes in the first release.
        assert_eq!(
            released["commit"] == source.as_str(),
            tag_updates == "none" || version == "0.1.0"
        );
        {
            let requests = api.requests.lock().unwrap();
            let request = requests.last().unwrap();
            let parameters: Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1)?;
            assert_eq!(parameters["tag_name"], format!("v{version}"));
            assert_eq!(parameters["target_commitish"], source);
            assert_eq!(parameters["previous_tag_name"], "v0.0.1");
        }
        // A rerun from a fresh checkout keeps the notes of the tag.
        git_text(root, &["reset", "--hard", &source])?;
        git_text(root, &["tag", "--delete", &format!("v{version}")])?;
        let requests = api.requests.lock().unwrap().len();
        assert_eq!(release(version)?["commit"], released["commit"]);
        assert_eq!(api.requests.lock().unwrap().len(), requests);
        let hosted: Value =
            serde_json::from_slice(&fs::read(host.join(format!("v{version}/release.json")))?)?;
        assert_eq!(hosted["notes"], notes);
        git_text(root, &["reset", "--hard", &source])?;
    }
    assert_eq!(git.remote_head()?, source);
    Ok(())
}

fn check_semantic(binary: &Path) -> Result {
    let semantic = GitProject::cargo_library()?;
    fs::remove_file(semantic.root().join("CHANGELOG.md"))?;
    fs::write(
        semantic.root().join("rcr.toml"),
        "workflow = \"semantic\"\nverification-delay-seconds = 0\n",
    )?;
    commit(semantic.root())?;
    let prepared = success(
        process(binary, semantic.root())
            .args(["prepare", "--save-inputs", ".git/rcr/source-inputs.json"])
            .output()?,
    )?;
    assert_eq!(prepared["version"], "1.0.0");
    let completed = success(
        process(binary, semantic.root())
            .arg("--test-registry")
            .arg(semantic.temporary_directory().join("registry"))
            .args(["release", "--inputs", ".git/rcr/source-inputs.json"])
            .output()?,
    )?;
    assert_eq!(completed["version"], "1.0.0");
    assert!(completed["next_version"].is_null());
    assert!(fs::read_to_string(semantic.root().join("CHANGELOG.md"))?.contains("## 1.0.0 ("));
    assert_eq!(
        completed["captured"]["semantic"],
        prepared["captured"]["semantic"]
    );
    Ok(())
}

fn check_action(binary: &Path) -> Result {
    let fixture = project_without_configuration(None)?;
    let git = Git::new(fixture.root(), "main", "origin")?;
    let temporary = fixture.temporary_directory();
    let registry = temporary.join("action-registry");
    let output_path = temporary.join("action-output");
    fs::write(&output_path, "")?;
    let action_process = || {
        let mut command = process(binary, fixture.root());
        command
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_EVENT_NAME", "workflow_dispatch")
            .env("GITHUB_REF", "refs/heads/main")
            .env("GITHUB_REPOSITORY", "fixture/project")
            .env("GITHUB_RUN_ID", "42")
            .env("GITHUB_RUN_ATTEMPT", "1")
            .env(
                "GITHUB_WORKFLOW_REF",
                "fixture/project/.github/workflows/release.yml@refs/heads/main",
            )
            .env("RUNNER_ENVIRONMENT", "github-hosted")
            .env("RCR_DEFAULT_BRANCH", "main")
            .env_remove("RCR_CONFIG")
            .env_remove("RCR_VERSION")
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env("GITHUB_OUTPUT", &output_path)
            .env("GITHUB_STEP_SUMMARY", temporary.join("summary"));
        command
    };
    success(action_process().args(["actions", "guard"]).output()?)?;
    let setup = || {
        let mut command = action_process();
        command.args(["actions", "setup"]);
        command
    };
    assert_eq!(success(setup().output()?)?["skipped"], true);
    for invalid in ["not JSON", "[]", r#"[""]"#] {
        assert!(
            !setup()
                .env("RCR_SETUP_COMMAND", invalid)
                .output()?
                .status
                .success()
        );
    }
    let configured = success(
        setup()
            .env("RCR_RUNNER", r#"["must-not-run-before-setup"]"#)
            .env(
                "RCR_SETUP_COMMAND",
                r#"["git","config","--local","rcr.setup","ready with spaces"]"#,
            )
            .output()?,
    )?;
    assert_eq!(configured["skipped"], false);
    let value = Command::new("git")
        .args(["config", "--local", "rcr.setup"])
        .current_dir(fixture.root())
        .output()?;
    assert!(value.status.success());
    assert_eq!(String::from_utf8(value.stdout)?.trim(), "ready with spaces");
    let dirty_setup = setup()
        .env(
            "RCR_SETUP_COMMAND",
            r#"["git","clone","--quiet","--no-checkout",".git","vendor/copy"]"#,
        )
        .output()?;
    assert!(!dirty_setup.status.success());
    assert!(
        String::from_utf8_lossy(&dirty_setup.stderr)
            .contains("Add these lines to .gitignore, or remove the files in setup:\n  /vendor/"),
        "{}",
        String::from_utf8_lossy(&dirty_setup.stderr)
    );
    let blocked_preflight = action_process()
        .arg("--test-registry")
        .arg(&registry)
        .args(["actions", "preflight"])
        .output()?;
    assert!(!blocked_preflight.status.success());
    assert!(String::from_utf8_lossy(&blocked_preflight.stderr).contains("  /vendor/"));
    fs::remove_dir_all(fixture.root().join("vendor"))?;
    let failed_setup = setup()
        .env(
            "RCR_SETUP_COMMAND",
            r#"["git","rcr-missing-setup-command"]"#,
        )
        .output()?;
    assert!(!failed_setup.status.success());
    assert!(failed_setup.stdout.is_empty());
    assert!(!fixture.root().join(".git/rcr/source-inputs.json").exists());
    git.assert_clean()?;
    let api = artifacts::Server::new(Vec::new())?;
    api.metadata.lock().unwrap()["reads"] = serde_json::json!({
        "/repos/fixture/project/branches/main": {"protected": false},
    });
    let preflight = || {
        let mut command = action_process();
        command
            .arg("--test-registry")
            .arg(&registry)
            .arg("--test-github-api")
            .arg(&api.endpoint)
            .args(["actions", "preflight"]);
        command
    };
    let checked = success(preflight().output()?)?;
    assert_eq!(
        checked["checks"],
        serde_json::json!([
            "Verified the checkout is clean after setup",
            "Skipped crates.io trusted publishing: isolated test publication",
            "Verified push access to main",
            "Verified no GitHub rule blocks pushing main and tag v0.1.0",
        ])
    );
    let checked = success(
        preflight()
            .env("RCR_PUBLISH_COMMAND", r#"["publish"]"#)
            .env("RCR_VERSION", "0.2.0")
            .output()?,
    )?;
    assert_eq!(
        checked["checks"][1],
        "Skipped crates.io trusted publishing: publish-command owns authentication"
    );
    assert_eq!(
        checked["checks"][3],
        "Verified no GitHub rule blocks pushing main and tag v0.2.0"
    );
    {
        let mut metadata = api.metadata.lock().unwrap();
        metadata["reads"]["/repos/fixture/project/rules/branches/main"] =
            serde_json::json!([{"type": "pull_request", "ruleset_id": 7}]);
        metadata["reads"]["/repos/fixture/project/rulesets/7"] =
            serde_json::json!({"name": "Main", "current_user_can_bypass": "never"});
    }
    let blocked = preflight().output()?;
    assert!(!blocked.status.success());
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        stderr.contains("branch main: ruleset \"Main\" requires pull_request"),
        "{stderr}"
    );
    assert!(
        stderr.contains("A pull request satisfies the rules of main: set branch-updates = \"pull-request\" in rcr.toml"),
        "{stderr}"
    );
    assert!(
        api.requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.starts_with("GET "))
    );
    git.assert_clean()?;
    assert!(!fixture.root().join(".git/rcr/source-inputs.json").exists());
    let unsafe_caller = action_process()
        .env("GITHUB_EVENT_NAME", "push")
        .args(["actions", "prepare"])
        .output()?;
    assert!(!unsafe_caller.status.success());
    git.assert_clean()?;
    let prepared = success(action_process().args(["actions", "prepare"]).output()?)?;
    let directory = fixture.root().join(".git/rcr");
    let paths = fs::read_to_string(&output_path)?;
    // A crates.io release attests only the crate archive it publishes.
    assert_eq!(
        attestation_subjects(&paths)?,
        [(
            "release-fixture-0.1.0.crate".to_owned(),
            prepared["checksum"].as_str().unwrap().to_owned()
        )]
    );
    let source_inputs = Path::new(prepared["archive"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("source-inputs.json");
    assert_eq!(
        paths
            .lines()
            .filter(|line| *line == source_inputs.to_string_lossy())
            .count(),
        1
    );
    let files = [
        "release-fixture-0.1.0.crate",
        "release-fixture-0.1.0.bundle",
        "source-inputs.json",
        "release.json",
        "execution.json",
    ]
    .into_iter()
    .map(|name| Ok((name.into(), fs::read(directory.join(name))?)))
    .collect::<Result<Vec<(String, Vec<u8>)>>>()?;
    let snapshot = artifacts::zip_files(&files)?;
    let server = artifacts::Server::new(snapshot.clone())?;
    let release = || {
        let mut command = action_process();
        command
            .arg("--test-registry")
            .arg(&registry)
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"]);
        command
    };
    let mut changed = files.clone();
    changed[0].1[0] ^= 1;
    let changed = artifacts::zip_files(&changed)?;
    *server.bytes.lock().unwrap() = changed.clone();
    server.metadata.lock().unwrap()["size_in_bytes"] = changed.len().into();
    let failure = release().output()?;
    assert!(!failure.status.success());
    assert!(failure.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&failure.stderr);
    assert!(
        stderr.contains("preserved artifact file differs from retained bytes"),
        "{stderr}"
    );
    assert!(!stderr.contains("private-location"));
    assert_eq!(fs::read_dir(&registry)?.count(), 0);
    *server.bytes.lock().unwrap() = snapshot.clone();
    server.metadata.lock().unwrap()["size_in_bytes"] = snapshot.len().into();
    let completed = success(release().output()?)?;
    assert_eq!(prepared["checksum"], completed["checksum"]);
    assert_eq!(completed["verification"]["status"], "verified");
    let outputs = fs::read_to_string(&output_path)?;
    assert!(outputs.contains("version=0.1.0\n"));
    assert!(outputs.contains("\"status\":\"verified\""));
    assert_eq!(server.requests.lock().unwrap().len(), 6);
    assert_eq!(
        fs::read(registry.join("release-fixture-0.1.0.crate"))?,
        fs::read(fixture.root().join(".git/rcr/release-fixture-0.1.0.crate"))?
    );
    git.assert_clean()?;
    assert!(!fixture.root().join("CHANGELOG.md").exists());
    // The attestation repository doesn't depend on GitHub Releases.
    #[cfg(unix)]
    {
        fs::write(
            fixture.root().join("rcr.toml"),
            "destinations = [\"crates-io\"]\ngithub-repository = \"fixture/attested\"\n",
        )?;
        check_attestation_verification(
            &|| {
                let mut command = action_process();
                command.arg("--test-registry").arg(&registry).args([
                    "verify",
                    "--name",
                    "release-fixture",
                    "--release-version",
                    "0.1.0",
                ]);
                command
            },
            &fixture,
            &directory.join("release-fixture-0.1.0.crate"),
            &["release-fixture-0.1.0.crate".to_owned()],
            "fixture/attested",
            None,
        )?;
    }
    Ok(())
}

fn project_without_configuration(changelog: Option<&str>) -> Result<GitProject> {
    let fixture = GitProject::cargo_library()?;
    if let Some(source) = changelog {
        fs::write(fixture.root().join("CHANGELOG.md"), source)?;
    } else {
        fs::remove_file(fixture.root().join("CHANGELOG.md"))?;
    }
    for args in [
        vec!["branch", "-m", "main"],
        vec!["add", "--all"],
        vec!["commit", "-m", "Prepare configuration-free project"],
        vec!["push", "-u", "origin", "main"],
        vec![
            "--git-dir",
            fixture.remote().to_str().unwrap(),
            "symbolic-ref",
            "HEAD",
            "refs/heads/main",
        ],
    ] {
        let output = Command::new("git")
            .args(args)
            .current_dir(fixture.root())
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(!fixture.root().join("rcr.toml").exists());
    assert_eq!(
        fixture.root().join("CHANGELOG.md").exists(),
        changelog.is_some()
    );
    Ok(fixture)
}

fn check_without_configuration(
    binary: &Path,
    source: Option<&str>,
    pending: Option<&str>,
) -> Result {
    let fixture = project_without_configuration(source)?;
    let registry = fixture.temporary_directory().join("registry");
    let completed = success(
        process(binary, fixture.root())
            .arg("--test-registry")
            .arg(&registry)
            .arg("release")
            .output()?,
    )?;
    assert_eq!(completed["version"], "0.1.0");
    assert_eq!(completed["next_version"], "0.1.1");
    assert_eq!(completed["verification"]["status"], "verified");
    assert_eq!(
        fs::read(registry.join("release-fixture-0.1.0.crate"))?,
        fs::read(completed["archive"].as_str().unwrap())?
    );
    let git = Git::new(fixture.root(), "main", "origin")?;
    assert_eq!(
        git.remote_tag("v0.1.0")?,
        Some(completed["commit"].as_str().unwrap().into())
    );
    assert_eq!(
        git.remote_head()?,
        completed["development_commit"].as_str().unwrap()
    );
    git.assert_clean()?;
    assert!(!fixture.root().join("rcr.toml").exists());
    if let Some(pending) = pending {
        assert!(fs::read_to_string(fixture.root().join("CHANGELOG.md"))?.contains(pending));
    } else {
        assert!(!fixture.root().join("CHANGELOG.md").exists());
    }
    let verified = success(
        process(binary, fixture.temporary_directory())
            .arg("--test-registry")
            .arg(&registry)
            .args([
                "verify",
                "--name",
                "release-fixture",
                "--release-version",
                "0.1.0",
                "--archive",
                completed["archive"].as_str().unwrap(),
            ])
            .output()?,
    )?;
    assert_eq!(verified["verification"]["status"], "verified");
    Ok(())
}

/// Publishes a crate on crates.io and attaches the project's SBOM to its GitHub Release.
fn check_crate_sbom(binary: &Path) -> Result {
    const INPUTS: &str = ".git/rcr/source-inputs.json";
    const DOCUMENT: &str =
        r#"{"bomFormat":"CycloneDX","serialNumber":"urn:uuid:1","specVersion":"1.6"}"#;
    let fixture = project_without_configuration(Some(
        "## 0.1.0 (Next)\n\n- Initial fixture.\n- Your contribution here.\n",
    ))?;
    let root = fixture.root();
    let git = Git::new(root, "main", "origin")?;
    // The hook that builds an SBOM gets the time to write into it.
    let hook = if cfg!(unix) {
        "prepare-command = [\"sh\", \"-c\", \"echo $SOURCE_DATE_EPOCH >> target/epochs\"]\n"
    } else {
        ""
    };
    fs::write(
        root.join("rcr.toml"),
        format!(
            "destinations = [\"crates-io\", \"github\"]\ngithub-repository = \"fixture/project\"\nsbom = \"target/widget.cdx.json\"\n{hook}"
        ),
    )?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Publish an SBOM"],
        vec!["push", "origin", "main"],
    ] {
        git_text(root, &args)?;
    }
    let registry = fixture.temporary_directory().join("registry");
    let hosting = fixture.temporary_directory().join("hosting");
    let run = |arguments: &[&str]| {
        process(binary, root)
            .arg("--test-registry")
            .arg(&registry)
            .arg("--test-host")
            .arg(&hosting)
            .args(arguments)
            .output()
    };
    let source = root.join("target/widget.cdx.json");
    fs::create_dir_all(source.parent().unwrap())?;
    // A missing or unknown document stops the release before the tag.
    for (document, message) in [
        (None, "reading the SBOM"),
        (Some("{}"), "an SBOM must be SPDX 2 JSON"),
    ] {
        if let Some(document) = document {
            fs::write(&source, document)?;
        }
        let refused = run(&["release"])?;
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(git.remote_tag("v0.1.0")?.is_none());
        assert!(!hosting.join("v0.1.0").exists());
        // Packaging follows the local release commit, which a new release must not find.
        git_text(root, &["reset", "--hard", "origin/main"])?;
    }
    fs::write(&source, DOCUMENT)?;
    let prepared = success(run(&["prepare", "--save-inputs", INPUTS])?)?;
    let retained = Path::new(prepared["sbom"].as_str().unwrap()).to_owned();
    assert_eq!(fs::read_to_string(&retained)?, DOCUMENT);
    assert_eq!(
        retained.parent(),
        Path::new(prepared["archive"].as_str().unwrap()).parent()
    );
    // The release publishes the document it retained, not a later build.
    fs::write(&source, "{}")?;
    let released = success(run(&["release", "--inputs", INPUTS])?)?;
    assert_eq!(released["verification"]["status"], "verified");
    let hosted = hosting.join("v0.1.0/widget.cdx.json");
    assert_eq!(fs::read_to_string(&hosted)?, DOCUMENT);
    #[cfg(unix)]
    check_attestation_verification(
        &|| {
            let mut command = process(binary, root);
            command.arg("--test-registry").arg(&registry).args([
                "verify",
                "--name",
                "release-fixture",
                "--release-version",
                "0.1.0",
            ]);
            command
        },
        &fixture,
        Path::new(released["archive"].as_str().unwrap()),
        &[
            "widget.cdx.json".to_owned(),
            "release-fixture-0.1.0.crate".to_owned(),
        ],
        "fixture/project",
        Some("https://cyclonedx.org/bom"),
    )?;

    // The branch has advanced, so the project would build the SBOM of the next version. The provided archive
    // brings its own.
    let retained_archive = Path::new(released["archive"].as_str().unwrap()).to_owned();
    let provided = fixture.temporary_directory().join("provided");
    fs::create_dir(&provided)?;
    let archive = provided.join(retained_archive.file_name().unwrap());
    fs::rename(&retained_archive, &archive)?;
    fs::remove_file(&retained)?;
    fs::remove_file(&hosted)?;
    let next = DOCUMENT.replace("urn:uuid:1", "urn:uuid:2");
    fs::write(&source, &next)?;
    let archive = archive.to_str().unwrap();
    let recover = || run(&["release", "--inputs", INPUTS, "--archive", archive]);
    let refused = recover()?;
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("a provided archive needs its SBOM in the same directory"),
        "{stderr}"
    );
    assert!(!hosted.exists());
    fs::write(provided.join("widget.cdx.json"), DOCUMENT)?;
    success(recover()?)?;
    assert_eq!(fs::read_to_string(&hosted)?, DOCUMENT);
    #[cfg(unix)]
    {
        let source_commit = git_text(root, &["rev-parse", "v0.1.0^"])?;
        let time = git_text(root, &["log", "-1", "--format=%ct", source_commit.trim()])?;
        let epochs = fs::read_to_string(root.join("target/epochs"))?;
        assert!(epochs.lines().count() > 3, "{epochs}");
        assert!(epochs.lines().all(|epoch| epoch == time.trim()), "{epochs}");
    }

    // The next release from this checkout has its own SBOM.
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    fs::write(
        root.join("CHANGELOG.md"),
        changelog.replacen(
            "- Your contribution here.",
            "- Second fixture.\n- Your contribution here.",
            1,
        ),
    )?;
    git_text(
        root,
        &["commit", "--all", "-m", "Describe the next release"],
    )?;
    git_text(root, &["push", "origin", "main"])?;
    success(run(&["release"])?)?;
    assert_eq!(
        fs::read_to_string(hosting.join("v0.1.1/widget.cdx.json"))?,
        next
    );
    assert_eq!(fs::read_to_string(&hosted)?, DOCUMENT);
    Ok(())
}

/// One configuration line publishes an SBOM of the released crates, with the version of each release.
fn check_generated_sbom(binary: &Path) -> Result {
    const LINKED: &str = r#"{"bomFormat":"CycloneDX","specVersion":"1.6","components":[{"type":"library","name":"zlib","version":"1.3.1","bom-ref":"zlib"}]}"#;
    const INPUTS: &str = ".git/rcr/source-inputs.json";
    let fixture = GitProject::new(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"widget\"]\nresolver = \"3\"\n",
        ),
        (
            "core/Cargo.toml",
            "[package]\nname = \"set-fixture-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Isolated release fixture core\"\n",
        ),
        ("core/src/lib.rs", "pub fn answer() -> u8 {\n    42\n}\n"),
        (
            "widget/Cargo.toml",
            "[package]\nname = \"set-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Isolated release fixture\"\n\n[dependencies]\nset-fixture-core = { path = \"../core\", version = \"0.1.0\" }\n",
        ),
        (
            "widget/src/lib.rs",
            "pub fn answer() -> u8 {\n    set_fixture_core::answer()\n}\n",
        ),
        (
            "Cargo.lock",
            "version = 4\n\n[[package]]\nname = \"set-fixture\"\nversion = \"0.1.0\"\ndependencies = [\n \"set-fixture-core\",\n]\n\n[[package]]\nname = \"set-fixture-core\"\nversion = \"0.1.0\"\n",
        ),
        (".gitignore", "/target/\n"),
        (
            "CHANGELOG.md",
            "# Changelog\n\n## [Unreleased]\n\n- Initial crates.\n",
        ),
        (
            "rcr.toml",
            "manifest = \"widget/Cargo.toml\"\ncrates = [\"set-fixture-core\"]\ngithub-repository = \"fixture/project\"\nverification-delay-seconds = 0\nvalidation = [[\"cargo\", \"check\", \"--locked\", \"--offline\", \"--workspace\"]]\nsbom = { generate = \"cyclonedx\", include = [\"sbom/linked.cdx.json\"] }\n",
        ),
        ("sbom/linked.cdx.json", LINKED),
    ])?;
    let root = fixture.root();
    let hosting = fixture.temporary_directory().join("hosting");
    let run = |arguments: &[&str]| {
        process(binary, root)
            .arg("--test-registry")
            .arg(fixture.temporary_directory().join("registry"))
            .arg("--test-host")
            .arg(&hosting)
            .args(arguments)
            .output()
    };
    let document = |path: &Path| -> Result<Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
    let source_time = String::from_utf8(
        Command::new("git")
            .args([
                "log",
                "-1",
                "--date=format-local:%Y-%m-%dT%H:%M:%SZ",
                "--format=%cd",
            ])
            .env("TZ", "UTC")
            .current_dir(root)
            .output()?
            .stdout,
    )?;

    let prepared = success(run(&["prepare", "--save-inputs", INPUTS])?)?;
    let retained = Path::new(prepared["sbom"].as_str().unwrap()).to_owned();
    assert_eq!(retained.file_name().unwrap(), "sbom.cdx.json");
    assert_eq!(git_text(root, &["status", "--porcelain"])?, "");
    let first = document(&retained)?;
    assert_eq!(
        first["metadata"]["component"]["purl"],
        "pkg:cargo/set-fixture@0.1.0"
    );
    assert_eq!(
        first["components"][1]["purl"],
        "pkg:cargo/set-fixture-core@0.1.0"
    );
    assert_eq!(first["components"][0]["bom-ref"], "linked.cdx.json#zlib");
    assert_eq!(
        first["metadata"]["timestamp"].as_str(),
        Some(source_time.trim())
    );
    let bytes = fs::read(&retained)?;
    success(run(&["release", "--inputs", INPUTS])?)?;
    assert_eq!(fs::read(hosting.join("v0.1.0/sbom.cdx.json"))?, bytes);

    // The next release describes its own version.
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    fs::write(
        root.join("CHANGELOG.md"),
        changelog.replacen(
            "## [Unreleased]\n",
            "## [Unreleased]\n\n- Second fixture.\n",
            1,
        ),
    )?;
    git_text(
        root,
        &["commit", "--all", "-m", "Describe the next release"],
    )?;
    git_text(root, &["push", "origin", "master"])?;
    success(run(&["release"])?)?;
    let second = document(&hosting.join("v0.1.1/sbom.cdx.json"))?;
    assert_eq!(second["metadata"]["component"]["version"], "0.1.1");
    assert_eq!(second["components"][1]["version"], "0.1.1");
    assert_ne!(second["serialNumber"], first["serialNumber"]);
    Ok(())
}

/// The upload preserves the SBOM of a crate, and a release refuses an upload without it.
fn check_crate_sbom_actions(binary: &Path) -> Result {
    const KINDS: &str = "build-provenance sbom";
    const CRATE: &str = "release-fixture-0.1.0.crate";
    const SBOM: &str = "widget.cdx.json";
    const DOCUMENT: &str =
        r#"{"bomFormat":"CycloneDX","serialNumber":"urn:uuid:1","specVersion":"1.6"}"#;
    let fixture = project_without_configuration(Some(
        "## 0.1.0 (Next)\n\n- Initial fixture.\n- Your contribution here.\n",
    ))?;
    let root = fixture.root();
    fs::write(
        root.join("rcr.toml"),
        format!(
            "destinations = [\"crates-io\", \"github\"]\ngithub-repository = \"fixture/project\"\nsbom = \"target/{SBOM}\"\n"
        ),
    )?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Publish an SBOM"],
        vec!["push", "origin", "main"],
    ] {
        git_text(root, &args)?;
    }
    fs::create_dir_all(root.join("target"))?;
    fs::write(root.join("target").join(SBOM), DOCUMENT)?;
    let registry = fixture.temporary_directory().join("registry");
    let hosted = fixture.temporary_directory().join("hosting/v0.1.0");
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = || {
        let mut command = binary_command(binary, &fixture);
        command
            .arg("--test-registry")
            .arg(&registry)
            .env("GITHUB_REF", "refs/heads/main")
            .env(
                "GITHUB_WORKFLOW_REF",
                "fixture/project/.github/workflows/release.yml@refs/heads/main",
            )
            .env("RCR_DEFAULT_BRANCH", "main")
            .env("RCR_ATTESTATIONS", KINDS)
            .env("GITHUB_OUTPUT", &outputs);
        command
    };
    success(action().args(["actions", "guard"]).output()?)?;
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    let archive = Path::new(prepared["archive"].as_str().unwrap());
    let directory = archive.parent().unwrap();
    let retained = directory.join(SBOM);
    let text = fs::read_to_string(&outputs)?;
    assert!(
        text.lines()
            .any(|line| line == format!("sbom={}", retained.display())),
        "{text}"
    );
    // The upload lists one path on each line.
    assert!(
        text.lines().any(|line| line == retained.to_string_lossy()),
        "{text}"
    );
    let mut subjects = attestation_subjects(&text)?;
    subjects.sort();
    assert_eq!(
        subjects,
        [
            (
                CRATE.to_owned(),
                prepared["checksum"].as_str().unwrap().to_owned()
            ),
            (SBOM.to_owned(), sha256(DOCUMENT.as_bytes())),
        ]
    );
    let files = [
        CRATE,
        "release-fixture-0.1.0.bundle",
        "source-inputs.json",
        SBOM,
    ]
    .into_iter()
    .map(|name| Ok((name.to_owned(), fs::read(directory.join(name))?)))
    .collect::<Result<Vec<_>>>()?;
    let server = artifacts::Server::new(artifacts::zip_files(&files[..3])?)?;
    let release = || {
        action()
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .env("RCR_ATTESTATION_ID", "1234")
            .env("RCR_SBOM_ATTESTATION_ID", "5678")
            .args(["actions", "release"])
            .output()
    };
    let incomplete = release()?;
    assert!(!incomplete.status.success());
    let stderr = String::from_utf8_lossy(&incomplete.stderr);
    assert!(
        stderr.contains("preserved artifact is missing required recovery files"),
        "{stderr}"
    );
    assert!(!registry.join(CRATE).exists());
    assert!(!hosted.exists());
    let zip = artifacts::zip_files(&files)?;
    server.metadata.lock().unwrap()["size_in_bytes"] = zip.len().into();
    *server.bytes.lock().unwrap() = zip;
    let completed = success(release()?)?;
    assert_eq!(completed["verification"]["status"], "verified");
    assert_eq!(completed["attestation"]["sbom"]["id"], "5678");
    assert_eq!(fs::read(registry.join(CRATE))?, files[0].1);
    assert_eq!(fs::read_to_string(hosted.join(SBOM))?, DOCUMENT);
    Ok(())
}

/// Releases two workspace crates with one version, one tag, and the dependency published first.
fn check_crate_set(binary: &Path) -> Result {
    let fixture = GitProject::new(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"widget\"]\nresolver = \"3\"\n",
        ),
        (
            "core/Cargo.toml",
            "[package]\nname = \"set-fixture-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Isolated release fixture core\"\n",
        ),
        ("core/src/lib.rs", "pub fn answer() -> u8 {\n    42\n}\n"),
        (
            "widget/Cargo.toml",
            "[package]\nname = \"set-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Isolated release fixture\"\n\n[dependencies]\nset-fixture-core = { path = \"../core\", version = \"0.1.0\" }\n",
        ),
        (
            "widget/src/lib.rs",
            "pub fn answer() -> u8 {\n    set_fixture_core::answer()\n}\n",
        ),
        (
            "Cargo.lock",
            "version = 4\n\n[[package]]\nname = \"set-fixture\"\nversion = \"0.1.0\"\ndependencies = [\n \"set-fixture-core\",\n]\n\n[[package]]\nname = \"set-fixture-core\"\nversion = \"0.1.0\"\n",
        ),
        (".gitignore", "/target/\n"),
        (
            "CHANGELOG.md",
            "# Changelog\n\n## [Unreleased]\n\n- Initial crates.\n",
        ),
        (
            "rcr.toml",
            "manifest = \"widget/Cargo.toml\"\ncrates = [\"set-fixture-core\"]\nverification-delay-seconds = 0\nvalidation = [[\"cargo\", \"check\", \"--locked\", \"--offline\", \"--workspace\"]]\n",
        ),
    ])?;
    let root = fixture.root();
    let registry = fixture.temporary_directory().join("registry");
    let outputs = fixture.temporary_directory().join("action-output");
    fs::write(&outputs, "")?;
    let action = || {
        let mut command = process(binary, root);
        command
            .arg("--test-registry")
            .arg(&registry)
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_EVENT_NAME", "workflow_dispatch")
            .env("GITHUB_REF", "refs/heads/master")
            .env("GITHUB_REPOSITORY", "fixture/project")
            .env("GITHUB_RUN_ID", "42")
            .env("GITHUB_RUN_ATTEMPT", "1")
            .env(
                "GITHUB_WORKFLOW_REF",
                "fixture/project/.github/workflows/release.yml@refs/heads/master",
            )
            .env("RUNNER_ENVIRONMENT", "github-hosted")
            .env("RCR_DEFAULT_BRANCH", "master")
            .env("GITHUB_OUTPUT", &outputs)
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("RCR_VERSION");
        command
    };
    success(action().args(["actions", "guard"]).output()?)?;
    let prepared = success(action().args(["actions", "prepare"]).output()?)?;
    let directory = Path::new(prepared["archive"].as_str().unwrap())
        .parent()
        .unwrap()
        .to_owned();
    let core = directory.join("set-fixture-core-0.1.0.crate");
    assert_eq!(
        prepared["crates"],
        serde_json::json!([core.to_string_lossy()])
    );
    // The upload preserves, and attestation covers, every crate archive.
    let text = fs::read_to_string(&outputs)?;
    assert_eq!(
        attestation_subjects(&text)?,
        [
            (
                "set-fixture-0.1.0.crate".to_owned(),
                prepared["checksum"].as_str().unwrap().to_owned()
            ),
            (
                "set-fixture-core-0.1.0.crate".to_owned(),
                sha256(&fs::read(&core)?)
            )
        ]
    );
    assert!(text.contains(&format!("\n{}\n", core.display())), "{text}");
    let files = [
        "set-fixture-0.1.0.crate",
        "set-fixture-core-0.1.0.crate",
        "set-fixture-0.1.0.bundle",
        "source-inputs.json",
    ]
    .into_iter()
    .map(|name| Ok((name.to_owned(), fs::read(directory.join(name))?)))
    .collect::<Result<Vec<_>>>()?;
    let without_core: Vec<_> = files
        .iter()
        .filter(|(name, _)| name != "set-fixture-core-0.1.0.crate")
        .cloned()
        .collect();
    let server = artifacts::Server::new(artifacts::zip_files(&without_core)?)?;
    let release = || {
        let mut command = action();
        command
            .arg("--test-artifact-api")
            .arg(&server.endpoint)
            .env("RCR_ARTIFACT_ID", "123")
            .args(["actions", "release"]);
        command
    };
    // An upload without the other crate's archive publishes nothing.
    let incomplete = release().output()?;
    assert!(!incomplete.status.success());
    assert!(
        String::from_utf8_lossy(&incomplete.stderr)
            .contains("preserved artifact is missing required recovery files")
    );
    assert!(!registry.exists() || fs::read_dir(&registry)?.next().is_none());
    let zip = artifacts::zip_files(&files)?;
    server.metadata.lock().unwrap()["size_in_bytes"] = zip.len().into();
    *server.bytes.lock().unwrap() = zip;
    // A retry that finds the manifest archive but not the other one packages both again.
    fs::remove_file(&core)?;
    // A retry reuses a crate that an earlier attempt already published.
    fs::create_dir_all(&registry)?;
    fs::write(registry.join("set-fixture-core-0.1.0.crate"), &files[1].1)?;
    let completed = success(release().output()?)?;
    assert_eq!(completed["version"], "0.1.0");
    assert_eq!(completed["next_version"], "0.1.1");
    assert_eq!(completed["verification"]["status"], "verified");
    for name in ["set-fixture-0.1.0.crate", "set-fixture-core-0.1.0.crate"] {
        assert_eq!(
            fs::read(registry.join(name))?,
            fs::read(directory.join(name))?,
            "{name}"
        );
    }
    let git = Git::new(root, "master", "origin")?;
    assert_eq!(
        git.remote_tag("v0.1.0")?,
        Some(completed["commit"].as_str().unwrap().into())
    );
    assert!(git.remote_tag("set-fixture-core-v0.1.0")?.is_none());
    // Both crates and the requirement between them advance to the next development version.
    let core_manifest = fs::read_to_string(root.join("core/Cargo.toml"))?;
    assert!(
        core_manifest.contains("version = \"0.1.1\""),
        "{core_manifest}"
    );
    let widget_manifest = fs::read_to_string(root.join("widget/Cargo.toml"))?;
    assert!(
        widget_manifest.contains("version = \"0.1.1\"\nedition"),
        "{widget_manifest}"
    );
    assert!(
        widget_manifest.contains("set-fixture-core = { path = \"../core\", version = \"0.1.1\" }"),
        "{widget_manifest}"
    );
    let lock = fs::read_to_string(root.join("Cargo.lock"))?;
    assert_eq!(lock.matches("version = \"0.1.1\"").count(), 2, "{lock}");
    git.assert_clean()?;
    for (key, value, message) in [
        (
            "CRATE_ARCHIVE",
            "other.crate",
            "does not accept an archive override",
        ),
        (
            "RCR_PUBLISH_COMMAND",
            r#"["publish"]"#,
            "does not accept publish-command",
        ),
    ] {
        let rejected = process(binary, root)
            .arg("--test-registry")
            .arg(&registry)
            .arg("prepare")
            .env(key, value)
            .output()?;
        assert!(!rejected.status.success());
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains(message),
            "{}",
            String::from_utf8_lossy(&rejected.stderr)
        );
    }
    Ok(())
}

/// A prerelease gets its own tag and changelog heading, the next prerelease follows, and the final release completes it.
fn check_prerelease(binary: &Path) -> Result {
    let fixture = project_without_configuration(Some("## [Unreleased]\n\n- Candidate.\n"))?;
    let root = fixture.root();
    let registry = fixture.temporary_directory().join("registry");
    let git = Git::new(root, "main", "origin")?;
    let release = |version: &str| -> Result<Value> {
        success(
            process(binary, root)
                .arg("--test-registry")
                .arg(&registry)
                .args(["release", "--release-version", version])
                .output()?,
        )
    };
    fs::write(
        root.join("rcr.toml"),
        "[[release-references]]\nfile = \"README.md\"\npattern = 'release-fixture = \"([^\"]+)\"'\n",
    )?;
    fs::write(root.join("README.md"), "release-fixture = \"0.1.0\"\n")?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Add a release reference"],
        vec!["push", "origin", "main"],
    ] {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let candidate = release("0.2.0-rc.1")?;
    assert_eq!(candidate["version"], "0.2.0-rc.1");
    assert_eq!(candidate["next_version"], "0.2.0-rc.2");
    assert_eq!(candidate["verification"]["status"], "verified");
    assert!(registry.join("release-fixture-0.2.0-rc.1.crate").is_file());
    assert_eq!(
        git.remote_tag("v0.2.0-rc.1")?,
        Some(candidate["commit"].as_str().unwrap().into())
    );
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    assert!(manifest.contains("version = \"0.2.0-rc.2\""), "{manifest}");
    assert_eq!(
        fs::read_to_string(root.join("README.md"))?,
        "release-fixture = \"0.1.0\"\n"
    );
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    assert!(
        changelog.starts_with("## [Unreleased]\n\n## [0.2.0-rc.1] - "),
        "{changelog}"
    );
    // Setting the version to the final release completes the prerelease.
    fs::write(
        root.join("CHANGELOG.md"),
        changelog.replacen("## [Unreleased]\n", "## [Unreleased]\n\n- Final.\n", 1),
    )?;
    for args in [
        vec!["commit", "-am", "Add final release notes"],
        vec!["push", "origin", "main"],
    ] {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let complete = release("0.2.0")?;
    assert_eq!(complete["version"], "0.2.0");
    assert_eq!(complete["next_version"], "0.2.1");
    assert_eq!(
        fs::read_to_string(root.join("README.md"))?,
        "release-fixture = \"0.2.0\"\n"
    );
    assert!(git.remote_tag("v0.2.0")?.is_some());
    let changelog = fs::read_to_string(root.join("CHANGELOG.md"))?;
    assert!(changelog.contains("## [0.2.0] - "), "{changelog}");
    assert!(changelog.contains("## [0.2.0-rc.1] - "), "{changelog}");
    git.assert_clean()?;
    // Build metadata is not a release version.
    let failed = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .args(["release", "--release-version", "0.3.0+build.1"])
        .output()?;
    assert!(!failed.status.success());
    Ok(())
}

fn check_floating_tags(binary: &Path) -> Result {
    let fixture = project_without_configuration(None)?;
    let root = fixture.root();
    let registry = fixture.temporary_directory().join("registry");
    let git = Git::new(root, "main", "origin")?;
    fs::write(
        root.join("rcr.toml"),
        "floating-tags = [\"major\", \"minor\"]\n",
    )?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Move floating tags"],
        vec!["push", "origin", "main"],
    ] {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let release = |version: &str| -> Result<Value> {
        success(
            process(binary, root)
                .arg("--test-registry")
                .arg(&registry)
                .args(["release", "--release-version", version])
                .output()?,
        )
    };
    let commit = |value: &Value| Some(value["commit"].as_str().unwrap().to_owned());

    let run = |args: &[&str]| -> Result<String> {
        let output = Command::new("git").args(args).current_dir(root).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };

    // A hand-made tag that rcr would not move fails the release before anything is published.
    run(&["push", "origin", "HEAD:refs/tags/v0"])?;
    let refused = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .args(["release", "--release-version", "0.2.0"])
        .output()?;
    assert!(!refused.status.success());
    let message = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(
        message.contains("Floating tag v0 points at a commit without"),
        "{message}"
    );
    assert_eq!(git.remote_tag("v0.2.0")?, None);
    run(&["push", "origin", ":refs/tags/v0"])?;

    let first = release("0.2.0")?;
    assert_eq!(first["floating_tags"], serde_json::json!(["v0", "v0.2"]));
    assert_eq!(git.remote_tag("v0")?, commit(&first));
    assert_eq!(git.remote_tag("v0.2")?, commit(&first));

    let candidate = release("0.3.0-rc.1")?;
    assert_eq!(candidate["floating_tags"], serde_json::json!([]));
    assert_eq!(git.remote_tag("v0")?, commit(&first));
    assert_eq!(git.remote_tag("v0.3")?, None);

    let second = release("0.3.0")?;
    assert_eq!(second["floating_tags"], serde_json::json!(["v0", "v0.3"]));
    assert_eq!(git.remote_tag("v0")?, commit(&second));
    assert_eq!(git.remote_tag("v0.2")?, commit(&first));
    assert_eq!(git.remote_tag("v0.3")?, commit(&second));

    // A rejected floating tag push leaves next development unprepared, and a rerun completes it.
    // Fixtures point every hooks path at an empty directory.
    let remote = run(&["remote", "get-url", "origin"])?;
    let hooks = run(&["--git-dir", remote.trim(), "config", "core.hooksPath"])?;
    let hook = Path::new(hooks.trim()).join("update");
    fs::write(&hook, "#!/bin/sh\ntest \"$1\" != refs/tags/v0\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }
    let failed = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .args(["release", "--release-version", "0.4.0"])
        .output()?;
    assert!(!failed.status.success());
    let released = git
        .remote_tag("v0.4.0")?
        .expect("the release tag is pushed");
    assert_eq!(git.remote_head()?, released);
    assert_eq!(git.remote_tag("v0")?, commit(&second));
    assert_eq!(git.remote_tag("v0.4")?, None);
    fs::remove_file(&hook)?;
    let retried = release("0.4.0")?;
    assert_eq!(retried["floating_tags"], serde_json::json!(["v0", "v0.4"]));
    assert_eq!(git.remote_tag("v0")?, Some(released.clone()));
    assert_eq!(git.remote_tag("v0.4")?, Some(released));
    git.assert_clean()?;
    Ok(())
}

fn check_version_references(binary: &Path) -> Result {
    let fixture = project_without_configuration(None)?;
    let root = fixture.root();
    let commit = |root: &Path| -> Result {
        for args in [
            vec!["add", "--all"],
            vec!["commit", "-m", "Configure references"],
            vec!["push", "origin", "main"],
        ] {
            let output = Command::new("git").args(args).current_dir(root).output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    };
    fs::write(
        root.join("rcr.toml"),
        "[[version-references]]\nfile = \"src/version.txt\"\npattern = \"^version: (.+)$\"\n\n[[version-references]]\nfile = \"**/package.json\"\npattern = '\"version\": \"([^\"]+)\"'\n\n[[release-references]]\nfile = \"docs/*.md\"\npattern = 'release-fixture = \"([^\"]+)\"'\n\n[[release-references]]\nfile = \"README.md\"\npattern = 'release-fixture = \"([^\"]+)\"'\n",
    )?;
    fs::write(root.join("src/version.txt"), "version: 0.1.0\n")?;
    fs::write(root.join("README.md"), "release-fixture = \"0.0.1\"\n")?;
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("web/private"))?;
    fs::write(
        root.join("docs/install.md"),
        "release-fixture = \"0.0.1\"\n",
    )?;
    fs::write(root.join("web/package.json"), "{\"version\": \"0.1.0\"}\n")?;
    fs::write(
        root.join("web/private/package.json"),
        "{\"private\": true}\n",
    )?;
    commit(root)?;
    let registry = fixture.temporary_directory().join("registry");
    let output = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .arg("release")
        .output()?;
    let messages = String::from_utf8_lossy(&output.stderr).into_owned();
    let completed = success(output)?;
    for message in [
        "rcr: **/package.json sets 0.1.0 in web/package.json.",
        "rcr: **/package.json skips files that the pattern does not match: web/private/package.json.",
        "rcr: docs/*.md sets 0.1.0 in docs/install.md.",
        "rcr: **/package.json sets 0.1.1 in web/package.json.",
    ] {
        assert!(messages.contains(message), "{messages}");
    }
    assert_eq!(completed["next_version"], "0.1.1");
    let show = |reference: &str| -> Result<String> {
        let output = Command::new("git")
            .current_dir(root)
            .args(["show", reference])
            .output()?;
        assert!(output.status.success());
        Ok(String::from_utf8(output.stdout)?)
    };
    assert_eq!(show("v0.1.0:src/version.txt")?, "version: 0.1.0\n");
    assert_eq!(show("v0.1.0:README.md")?, "release-fixture = \"0.1.0\"\n");
    assert_eq!(show("origin/main:src/version.txt")?, "version: 0.1.1\n");
    assert_eq!(
        show("origin/main:README.md")?,
        "release-fixture = \"0.1.0\"\n"
    );
    assert_eq!(
        show("v0.1.0:docs/install.md")?,
        "release-fixture = \"0.1.0\"\n"
    );
    assert_eq!(
        show("origin/main:web/package.json")?,
        "{\"version\": \"0.1.1\"}\n"
    );
    assert_eq!(
        show("origin/main:docs/install.md")?,
        "release-fixture = \"0.1.0\"\n"
    );
    // The next release starts from the development version and moves both kinds of references on.
    let next = success(
        process(binary, root)
            .arg("--test-registry")
            .arg(&registry)
            .arg("release")
            .output()?,
    )?;
    assert_eq!(next["version"], "0.1.1");
    assert_eq!(show("v0.1.1:src/version.txt")?, "version: 0.1.1\n");
    assert_eq!(show("v0.1.1:README.md")?, "release-fixture = \"0.1.1\"\n");
    assert_eq!(show("origin/main:src/version.txt")?, "version: 0.1.2\n");
    fs::write(root.join("README.md"), "No pinned version.\n")?;
    commit(root)?;
    let failed = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .arg("release")
        .output()?;
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr)
            .contains("the pattern for README.md does not match"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    // A reference to a workflow stops before anything is published.
    fs::write(root.join("README.md"), "release-fixture = \"0.1.1\"\n")?;
    fs::create_dir_all(root.join(".github/workflows"))?;
    fs::write(
        root.join(".github/workflows/install.yml"),
        "version: 0.1.2\n",
    )?;
    let mut configuration = fs::read_to_string(root.join("rcr.toml"))?;
    configuration.push_str("\n[[version-references]]\nfile = \".github/workflows/install.yml\"\npattern = \"^version: (.+)$\"\n");
    fs::write(root.join("rcr.toml"), configuration)?;
    commit(root)?;
    let remote_refs = || -> Result<Vec<u8>> {
        let output = Command::new("git")
            .current_dir(root)
            .args(["ls-remote", "origin"])
            .output()?;
        assert!(output.status.success());
        Ok(output.stdout)
    };
    let refs = remote_refs()?;
    let failed = process(binary, root)
        .arg("--test-registry")
        .arg(&registry)
        .arg("release")
        .output()?;
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr)
            .contains("reference file .github/workflows/install.yml is a workflow"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    assert_eq!(remote_refs()?, refs);
    assert!(registry.join("release-fixture-0.1.1.crate").is_file());
    assert!(!registry.join("release-fixture-0.1.2.crate").exists());
    Ok(())
}

fn check_unknown_changelog(binary: &Path) -> Result {
    for source in [
        "",
        "# Custom notes\n\n- Initial fixture.\n",
        "## [Unreleased]\n\n- Initial fixture.\n\n## 0.1.0 (Next)\n\n- Your contribution here.\n",
    ] {
        let fixture = project_without_configuration(Some(source))?;
        let git = Git::new(fixture.root(), "main", "origin")?;
        let head = git.inspect()?.head;
        let registry = fixture.temporary_directory().join("registry");
        let output = process(binary, fixture.root())
            .arg("--test-registry")
            .arg(&registry)
            .args(["release", "--release-version", "0.2.0"])
            .output()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("changelog-format"));
        assert_eq!(
            fs::read_to_string(fixture.root().join("CHANGELOG.md"))?,
            source
        );
        assert!(
            fs::read_to_string(fixture.root().join("Cargo.toml"))?.contains("version = \"0.1.0\"")
        );
        assert_eq!(git.inspect()?.head, head);
        assert_eq!(git.remote_head()?, head);
        assert!(git.remote_tag("v0.2.0")?.is_none());
        assert_eq!(fs::read_dir(registry)?.count(), 0);
        git.assert_clean()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn scenarios_overlap_without_exceeding_four_workers() -> Result {
        let scenarios = [
            ("one", 0),
            ("two", 1),
            ("three", 2),
            ("four", 3),
            ("five", 4),
            ("six", 5),
        ];
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let visited = Mutex::new(Vec::new());
        let (started, starts) = mpsc::channel();
        let (release, releases) = mpsc::channel();
        let releases = Mutex::new(releases);
        std::thread::scope(|scope| -> Result {
            let worker = scope.spawn(|| {
                run_scenarios(&scenarios, 4, |input| {
                    let running = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(running, Ordering::SeqCst);
                    started.send(())?;
                    releases
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))?;
                    visited.lock().unwrap().push(*input);
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .map_err(|error| error.to_string())
            });
            for _ in 0..4 {
                starts.recv_timeout(Duration::from_secs(5))?;
            }
            assert_eq!(active.load(Ordering::SeqCst), 4);
            assert!(matches!(starts.try_recv(), Err(mpsc::TryRecvError::Empty)));
            for _ in &scenarios {
                release.send(())?;
            }
            worker.join().unwrap()?;
            Ok(())
        })?;
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        let mut visited = visited.into_inner().unwrap();
        visited.sort();
        assert_eq!(visited, [0, 1, 2, 3, 4, 5]);
        Ok(())
    }

    #[test]
    fn errors_and_panics_fail_the_run_without_skipping_other_scenarios() {
        let scenarios = [
            ("error", 0),
            ("panic", 1),
            ("remaining", 2),
            ("fourth", 3),
            ("fifth", 4),
        ];
        let visited = Mutex::new(Vec::new());
        let error = run_scenarios(&scenarios, 4, |input| {
            visited.lock().unwrap().push(*input);
            match input {
                0 => Err("expected fixture failure".into()),
                1 => panic!("expected fixture panic"),
                _ => Ok(()),
            }
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("error: expected fixture failure"), "{error}");
        assert!(
            error.contains("panic: panicked: expected fixture panic"),
            "{error}"
        );
        let mut visited = visited.into_inner().unwrap();
        visited.sort();
        assert_eq!(visited, [0, 1, 2, 3, 4]);
    }
}

/// `reserve`, `trust` and `bootstrap` run the real Cargo against a simulated crates.io.
fn check_setup(binary: &Path) -> Result {
    let fixture = project_without_configuration(None)?;
    let root = fixture.root();
    let token = fixture.temporary_directory().join("token");
    fs::write(&token, "setup-token\n")?;
    let cargo_home = fixture.temporary_directory().join("cargo-home");
    fs::create_dir(&cargo_home)?;
    let server = SimulatedCratesIo::start()?;
    let run = |args: &[&str]| -> Result<Output> {
        Ok(process(binary, root)
            .env("CARGO_HOME", &cargo_home)
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("CRATES_IO_TOKEN")
            .arg("--test-crates-api")
            .arg(&server.endpoint)
            .args(args)
            .arg("--token-file")
            .arg(&token)
            .output()?)
    };
    let failure = |args: &[&str]| -> Result<String> {
        let output = run(args)?;
        assert!(!output.status.success(), "{args:?} succeeded");
        Ok(String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let repo = ["--repo", "dblock/release-fixture"];

    // Without a manifest the options describe the crate, and crates.io requires a license.
    let empty = fixture.temporary_directory().join("empty");
    fs::create_dir(&empty)?;
    let message = failure(&[
        "reserve",
        "--name",
        "bare",
        "--root",
        empty.to_str().unwrap(),
    ])?;
    assert!(message.contains("pass --license"), "{message}");
    let planned = run(&[
        "bootstrap",
        "--license",
        "MIT",
        repo[0],
        repo[1],
        "--dry-run",
    ])?;
    let log = String::from_utf8_lossy(&planned.stderr).into_owned();
    let planned = success(planned)?;
    let name = planned["crate"].as_str().unwrap().to_owned();
    assert_eq!(planned["publisher"]["workflow"], "release.yml");
    assert!(
        log.contains("would run: cargo publish --no-verify"),
        "{log}"
    );
    assert!(log.contains("version = \"0.0.0\""), "{log}");
    let message = failure(&["bootstrap", "--license", "MIT", "--file", "x"])?;
    assert!(
        message.contains("GitHub repository") || message.contains("workflow filename"),
        "{message}"
    );
    assert_eq!(server.requests(), Vec::<String>::new());

    let done = success(run(&["bootstrap", "--license", "MIT", repo[0], repo[1]])?)?;
    assert_eq!(done["reserve"]["yanked"], true);
    assert_eq!(done["created"], true);
    assert_eq!(done["publisher"]["repository"], "dblock/release-fixture");
    let uploaded = server.uploaded();
    assert_eq!(uploaded.len(), 1);
    assert_eq!(uploaded[0]["name"], name.as_str());
    assert_eq!(uploaded[0]["vers"], "0.0.0");
    assert_eq!(uploaded[0]["license"], "MIT");
    let requests = server.requests();
    let position = |request: &str| requests.iter().position(|seen| seen == request);
    let yank = position(&format!("DELETE /api/v1/crates/{name}/0.0.0/yank"));
    let trust = position("POST /api/v1/trusted_publishing/github_configs");
    assert!(yank.is_some() && yank < trust, "{requests:?}");

    let message = failure(&["reserve", "--license", "MIT"])?;
    assert!(message.contains("already exists on crates.io"), "{message}");
    let trusted = success(run(&["trust", repo[0], repo[1]])?)?;
    assert_eq!(trusted["created"], false);
    assert_eq!(trusted["publishers"].as_array().unwrap().len(), 1);

    check_branch_updates_advice(binary, root, &server.endpoint, &token)?;

    let sticky = success(run(&["reserve", "--name", "sticky", "--license", "MIT"])?)?;
    assert_eq!(sticky["yanked"], false);
    let message = failure(&[
        "bootstrap",
        "--name",
        "refused",
        "--license",
        "MIT",
        repo[0],
        repo[1],
    ])?;
    assert!(
        message.contains(
            "Reserved refused@0.0.0, but Trusted Publishing setup failed; rerun rcr trust --name refused --repo dblock/release-fixture "
        ),
        "{message}"
    );
    assert!(!message.contains("setup-token"), "{message}");
    assert!(
        server.tokens().iter().all(|seen| seen == "setup-token"),
        "another token was sent"
    );

    // The upload can succeed and Cargo still fail.
    let message = failure(&["reserve", "--name", "lost", "--license", "MIT"])?;
    assert!(
        message.contains("lost now exists on crates.io") && message.contains("cargo yank"),
        "{message}"
    );

    let listed = success(run(&["trust", "list", "--dry-run"])?)?;
    assert_eq!(listed["dry_run"], true);
    assert!(listed.get("publishers").is_none(), "{listed}");
    let message = failure(&["trust", "--repo", "dblock/other", "add"])?;
    assert!(message.contains("after list or add"), "{message}");
    success(run(&[
        "trust",
        "--root",
        ".",
        "add",
        repo[0],
        repo[1],
        "--dry-run",
    ])?)?;

    // The manifest's repository comes before the remote, as in npr.
    let workspace = fixture.temporary_directory().join("virtual");
    fs::create_dir(&workspace)?;
    fs::write(workspace.join("Cargo.toml"), "[workspace]\nmembers = []\n")?;
    let at = workspace.to_str().unwrap();
    success(run(&[
        "reserve",
        "--name",
        "bare",
        "--license",
        "MIT",
        "--root",
        at,
        "--dry-run",
    ])?)?;
    fs::create_dir(workspace.join("src"))?;
    fs::write(workspace.join("src/lib.rs"), "")?;
    let manifest = "[package]\nname = \"private\"\nversion = \"0.1.0\"\nedition = \"2021\"\nlicense = \"MIT\"\nrepository = \"https://github.com/dblock/from-manifest\"\n";
    fs::write(workspace.join("Cargo.toml"), manifest)?;
    let planned = success(run(&["trust", "--root", at, "--dry-run"])?)?;
    assert_eq!(planned["publisher"]["repository"], "dblock/from-manifest");
    fs::write(
        workspace.join("Cargo.toml"),
        format!("{manifest}publish = false\n"),
    )?;
    let message = failure(&["reserve", "--root", at, "--dry-run"])?;
    assert!(message.contains("exclude crates.io"), "{message}");
    fixture_is_unchanged(root)
}

/// Setting up trusted publishing recommends a pull request when the rules ask for one, and never fails on them.
fn check_branch_updates_advice(binary: &Path, root: &Path, crates: &str, token: &Path) -> Result {
    let api = artifacts::Server::new(Vec::new())?;
    let config = token.with_file_name("branch-updates.toml");
    let run = |args: &[&str], setting: &str| -> Result<String> {
        fs::write(&config, format!("branch-updates = \"{setting}\"\n"))?;
        let output = process(binary, root)
            .arg("--config")
            .arg(&config)
            .args(["--test-crates-api", crates])
            .args(["--test-github-api", &api.endpoint])
            .args(args)
            .arg("--token-file")
            .arg(token)
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        success(output)?;
        Ok(stderr)
    };
    let add = [
        "trust",
        "add",
        "--name",
        "advised",
        "--repo",
        "dblock/advised",
    ];
    let unread =
        "rcr: could not read whether the rules of dblock/advised let a release update its branch";
    let stderr = run(&add, "push")?;
    assert!(stderr.contains(unread), "{stderr}");
    api.metadata.lock().unwrap()["reads"] = serde_json::json!({
        "/repos/dblock/advised": {"default_branch": "main"},
        "/repos/dblock/advised/branches/main": {"protected": false},
        "/repos/dblock/advised/rules/branches/main": [{"type": "pull_request", "ruleset_id": 7}],
    });
    let advice = "rcr: main requires pull_request. Unless the release token bypasses that, set branch-updates = \"pull-request\" in rcr.toml";
    let bootstrap = [
        "bootstrap",
        "--name",
        "advised-too",
        "--license",
        "MIT",
        "--repo",
        "dblock/advised",
    ];
    for command in [&add[..], &bootstrap] {
        let stderr = run(command, "push")?;
        assert!(stderr.contains(advice), "{stderr}");
        assert!(
            stderr.contains(
                "The first dry run confirms it. A release with branch-updates = \"none\" pushes only its tag"
            ),
            "{stderr}"
        );
    }
    // A pull request satisfies this rule.
    let stderr = run(&add, "pull-request")?;
    assert!(!stderr.contains("rcr: "), "{stderr}");
    // Nothing to say, so nothing to ask GitHub.
    let asked = api.requests.lock().unwrap().len();
    let dry_run = [&add[..], &["--dry-run"]].concat();
    let list = ["trust", "list", "--name", "advised"];
    for (command, setting) in [(&add[..], "none"), (&dry_run, "push"), (&list, "push")] {
        let stderr = run(command, setting)?;
        assert!(!stderr.contains("branch-updates"), "{stderr}");
    }
    let requests = api.requests.lock().unwrap();
    assert_eq!(requests.len(), asked, "{requests:?}");
    assert!(requests.iter().all(|request| request.starts_with("GET ")));
    Ok(())
}

fn fixture_is_unchanged(root: &Path) -> Result {
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()?;
    assert_eq!(String::from_utf8_lossy(&status.stdout), "");
    Ok(())
}

#[derive(Default)]
struct CratesState {
    requests: Vec<String>,
    uploaded: Vec<Value>,
    publishers: Vec<Value>,
    /// The `Authorization` of each request that changes something.
    tokens: Vec<String>,
}

/// The parts of the crates.io API and its sparse index that setup commands and Cargo use. The crate
/// `sticky` cannot be yanked, and `refused` cannot be trusted.
struct SimulatedCratesIo {
    endpoint: String,
    state: Arc<Mutex<CratesState>>,
    stopped: Arc<AtomicBool>,
}

impl SimulatedCratesIo {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let state = Arc::new(Mutex::new(CratesState::default()));
        let stopped = Arc::new(AtomicBool::new(false));
        let (seen, stop, origin) = (state.clone(), stopped.clone(), endpoint.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let (seen, origin) = (seen.clone(), origin.clone());
                thread::spawn(move || {
                    let _ = answer(stream, &seen, &origin);
                });
            }
        });
        Ok(Self {
            endpoint,
            state,
            stopped,
        })
    }

    /// The API requests so far, without the index requests of Cargo.
    fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    fn tokens(&self) -> Vec<String> {
        self.state.lock().unwrap().tokens.clone()
    }

    fn uploaded(&self) -> Vec<Value> {
        self.state.lock().unwrap().uploaded.clone()
    }
}

impl Drop for SimulatedCratesIo {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

fn answer(stream: TcpStream, state: &Mutex<CratesState>, origin: &str) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or_default().to_owned();
    let path = words.next().unwrap_or_default().to_owned();
    let (mut length, mut continues, mut token) = (0, false, String::new());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
        {
            token = value.trim().trim_start_matches("Bearer ").to_owned();
        }
        let header = header.to_ascii_lowercase();
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        continues |= header.starts_with("expect: 100-continue");
    }
    let mut stream = stream;
    if continues {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    if method != "GET" {
        state.lock().unwrap().tokens.push(token);
    }
    let (status, reply) = route(&method, &path, &body, state, origin);
    write!(
        stream,
        "HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
}

fn route(
    method: &str,
    path: &str,
    body: &[u8],
    state: &Mutex<CratesState>,
    origin: &str,
) -> (u16, String) {
    let mut state = state.lock().unwrap();
    let ok = || (200, serde_json::json!({"ok": true}).to_string());
    let missing = || {
        (
            404,
            serde_json::json!({"errors": [{"detail": "not found"}]}).to_string(),
        )
    };
    if path == "/index/config.json" {
        let config = serde_json::json!({"dl": format!("{origin}/api/v1/crates"), "api": origin});
        return (200, config.to_string());
    }
    if let Some(entry) = path.strip_prefix("/index/") {
        let name = entry.rsplit('/').next().unwrap_or_default();
        return match state.uploaded.iter().find(|upload| upload["name"] == name) {
            Some(_) => (
                200,
                serde_json::json!({
                    "name": name, "vers": "0.0.0", "deps": [], "cksum": "0".repeat(64),
                    "features": {}, "yanked": false,
                })
                .to_string(),
            ),
            None => missing(),
        };
    }
    state.requests.push(format!("{method} {path}"));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    match (method, path) {
        ("PUT", "/api/v1/crates/new") => {
            // The body is the length of the JSON metadata, the metadata, then the archive.
            let length = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
            let metadata = serde_json::from_slice(&body[4..4 + length]).unwrap();
            let metadata: Value = metadata;
            let lost = metadata["name"] == "lost";
            state.uploaded.push(metadata);
            if lost {
                return missing();
            }
            (200, serde_json::json!({}).to_string())
        }
        ("DELETE", "/api/v1/crates/sticky/0.0.0/yank") => (
            500,
            serde_json::json!({"errors": [{"detail": "cannot yank"}]}).to_string(),
        ),
        ("DELETE", _) => ok(),
        ("GET", "/api/v1/trusted_publishing/github_configs") => {
            let configs: Vec<_> = state
                .publishers
                .iter()
                .filter(|config| query.strip_prefix("crate=") == config["crate"].as_str())
                .collect();
            (
                200,
                serde_json::json!({"github_configs": configs}).to_string(),
            )
        }
        ("POST", "/api/v1/trusted_publishing/github_configs") => {
            let sent: Value = serde_json::from_slice(body).unwrap();
            let mut config = sent["github_config"].clone();
            if config["crate"] == "refused" {
                return (
                    403,
                    serde_json::json!({"errors": [{"detail": "refused"}]}).to_string(),
                );
            }
            config["id"] = (state.publishers.len() + 1).into();
            state.publishers.push(config);
            ok()
        }
        ("GET", path) => {
            let name = path.strip_prefix("/api/v1/crates/").unwrap_or_default();
            if state.uploaded.iter().any(|upload| upload["name"] == name) {
                ok()
            } else {
                missing()
            }
        }
        _ => missing(),
    }
}
