#[path = "support/cli.rs"]
mod fixture;

const SHARDS: usize = 6;

macro_rules! shards {
    ($($index:literal $source:ident $runner:ident),*) => {$(
        #[test]
        fn $source() -> Result<(), Box<dyn std::error::Error>> {
            fixture::check_shard(std::path::Path::new(env!("CARGO_BIN_EXE_rcr")), $index, SHARDS)
        }

        #[test]
        fn $runner() -> Result<(), Box<dyn std::error::Error>> {
            let (_project, binary) = project_runner($index)?;
            fixture::check_shard(&binary, $index, SHARDS)
        }
    )*};
}

shards!(
    0 source_executable_shard_1 project_runner_shard_1,
    1 source_executable_shard_2 project_runner_shard_2,
    2 source_executable_shard_3 project_runner_shard_3,
    3 source_executable_shard_4 project_runner_shard_4,
    4 source_executable_shard_5 project_runner_shard_5,
    5 source_executable_shard_6 project_runner_shard_6
);

#[test]
fn consumer_facade_uses_production_configuration_and_isolates_both_destinations()
-> Result<(), Box<dyn std::error::Error>> {
    use rust_crate_release::{
        Result,
        engine::{Analyzed, Edited, Hosted, NextEdited},
        execution::ExecutionContext,
        hooks::LifecycleHook,
        testing::{CopySelection, GitProject, ReleaseTestProject},
    };
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    struct VersionFile(PathBuf);
    impl LifecycleHook<Analyzed, Edited> for VersionFile {
        fn id(&self) -> &str {
            "version-file"
        }
        fn after(&self, output: &Edited, _: &ExecutionContext) -> Result {
            fs::write(&self.0, output.release().version().to_string())?;
            Ok(())
        }
    }
    impl LifecycleHook<Hosted, NextEdited> for VersionFile {
        fn id(&self) -> &str {
            "next-version-file"
        }
        fn after(&self, output: &NextEdited, _: &ExecutionContext) -> Result {
            fs::write(&self.0, output.next_version().unwrap().to_string())?;
            Ok(())
        }
    }
    let source = GitProject::cargo_library()?;
    fs::write(
        source.root().join("rcr.toml"),
        "changelog-format = \"intridea\"\ngithub-repository = \"not-used/project\"\ndefault-branch = \"main\"\nremote = \"upstream\"\npublish-command = [\"must-not-run-a-production-publisher\"]\n",
    )?;
    let copied = || {
        GitProject::from_project(
            source.root(),
            &CopySelection::Paths(
                [
                    "Cargo.toml",
                    "Cargo.lock",
                    "src/lib.rs",
                    "CHANGELOG.md",
                    "rcr.toml",
                ]
                .map(PathBuf::from)
                .to_vec(),
            ),
        )
    };
    let mut fixture = ReleaseTestProject::new(copied()?)?;
    let version = fixture.project.root().join("VERSION");
    fixture.configure_workflow(move |workflow| {
        workflow.hooks.prepare = workflow.hooks.prepare.with(VersionFile(version.clone()));
        workflow.hooks.next = workflow.hooks.next.with(VersionFile(version.clone()));
        Ok(())
    });
    let released = fixture.release(None)?;
    assert_eq!(released["verification"]["status"], "verified");
    assert_eq!(
        fixture.remote_file("v0.1.0", Path::new("VERSION"))?,
        b"0.1.0"
    );
    assert_eq!(fixture.remote_file("main", Path::new("VERSION"))?, b"0.1.1");
    assert!(fixture.remote_file("main", Path::new("../secret")).is_err());
    assert_eq!(fixture.registry.publication_count(), 1);
    assert_eq!(fixture.host.publication_count(), 1);
    assert!(
        fixture
            .remote_file("--help", Path::new("Cargo.toml"))
            .is_err()
    );
    let subprocess = ReleaseTestProject::new(copied()?)?;
    let output = subprocess.process(Path::new(env!("CARGO_BIN_EXE_rcr")), &[], &["release"])?;
    assert_eq!(output["verification"]["status"], "verified");
    assert!(
        subprocess
            .remote_file("v0.1.0", Path::new("Cargo.toml"))?
            .windows(5)
            .any(|window| window == b"0.1.0")
    );
    Ok(())
}

#[test]
fn reference_globs_leave_out_files_that_hooks_delete() -> Result<(), Box<dyn std::error::Error>> {
    use rust_crate_release::{
        Result,
        engine::{Analyzed, Edited, Hosted, NextEdited},
        execution::ExecutionContext,
        hooks::LifecycleHook,
        testing::{CopySelection, GitProject, ReleaseTestProject},
    };
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    struct Delete(PathBuf);
    impl LifecycleHook<Analyzed, Edited> for Delete {
        fn id(&self) -> &str {
            "delete-before-prepare"
        }
        fn before(&self, _: &Analyzed, _: &ExecutionContext) -> Result {
            Ok(fs::remove_file(self.0.join("docs/prepare.md"))?)
        }
    }
    impl LifecycleHook<Hosted, NextEdited> for Delete {
        fn id(&self) -> &str {
            "delete-before-next"
        }
        fn before(&self, _: &Hosted, _: &ExecutionContext) -> Result {
            Ok(fs::remove_file(self.0.join("docs/next.md"))?)
        }
    }
    let source = GitProject::cargo_library()?;
    let root = source.root();
    fs::write(
        root.join("rcr.toml"),
        "changelog-format = \"intridea\"\n[[version-references]]\nfile = \"docs/*.md\"\npattern = '([0-9.]+)'\n",
    )?;
    fs::create_dir(root.join("docs"))?;
    for file in ["prepare", "next", "kept"] {
        fs::write(root.join(format!("docs/{file}.md")), "0.0.1\n")?;
    }
    let files = [
        "Cargo.toml",
        "Cargo.lock",
        "CHANGELOG.md",
        "rcr.toml",
        "src/lib.rs",
        "docs/prepare.md",
        "docs/next.md",
        "docs/kept.md",
    ];
    let project = GitProject::from_project(
        root,
        &CopySelection::Paths(files.map(PathBuf::from).to_vec()),
    )?;
    let mut fixture = ReleaseTestProject::new(project)?;
    let hooks = fixture.project.root().to_owned();
    fixture.configure_workflow(move |workflow| {
        workflow.hooks.prepare = workflow.hooks.prepare.with(Delete(hooks.clone()));
        workflow.hooks.next = workflow.hooks.next.with(Delete(hooks.clone()));
        Ok(())
    });
    let released = fixture.release(None)?;
    assert_eq!(released["verification"]["status"], "verified");
    let file = |reference: &str, name: &str| {
        fixture.remote_file(reference, Path::new(&format!("docs/{name}.md")))
    };
    assert!(file("v0.1.0", "prepare").is_err());
    assert_eq!(file("v0.1.0", "next")?, b"0.1.0\n");
    assert_eq!(file("v0.1.0", "kept")?, b"0.1.0\n");
    assert!(file("HEAD", "next").is_err());
    assert_eq!(file("HEAD", "kept")?, b"0.1.1\n");
    Ok(())
}

/// Builds a runner with its own package name, so that concurrent tests can share the target.
fn project_runner(
    number: usize,
) -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    use std::{fs, path::Path, process::Command};

    let project = tempfile::tempdir()?;
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::create_dir(project.path().join("src"))?;
    fs::write(
        project.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"project-release-runner-{number}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[workspace]\n[dependencies]\nrust-crate-release = {{ path = {:?} }}\n",
            sdk
        ),
    )?;
    fs::write(
        project.path().join("src/main.rs"),
        r#"
use rust_crate_release::{Result, cli, engine::{Analyzed, Edited}, execution::ExecutionContext, hooks::LifecycleHook};
struct Hook(std::path::PathBuf);
impl LifecycleHook<Analyzed, Edited> for Hook {
    fn id(&self) -> &str { "project-version" }
    fn after(&self, output: &Edited, _: &ExecutionContext) -> Result {
        std::fs::write(self.0.join("PROJECT_VERSION"), output.release().version().to_string())?;
        Ok(())
    }
}
fn main() -> std::process::ExitCode {
    cli::main_with(|workflow| {
        workflow.hooks.prepare = workflow.hooks.prepare.with(Hook(workflow.components.package.root().into()));
        Ok(())
    })
}
"#,
    )?;
    let target = sdk.join("target/project-runner");
    let build = Command::new("cargo")
        .args(["build", "--offline", "--quiet", "--manifest-path"])
        .arg(project.path().join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .output()?;
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let binary = target.join("debug").join(format!(
        "project-release-runner-{number}{}",
        std::env::consts::EXE_SUFFIX
    ));
    Ok((project, binary))
}

#[test]
fn configured_project_runner_keeps_hooks_through_cli_and_actions()
-> Result<(), Box<dyn std::error::Error>> {
    use rust_crate_release::testing::GitProject;
    use std::{fs, path::Path, process::Command};

    let (_project, binary) = project_runner(SHARDS)?;
    let fixture_project = GitProject::cargo_library()?;
    fs::write(
        fixture_project.root().join("rcr.toml"),
        format!(
            "changelog-format = \"intridea\"\nrunner = [{}]\n",
            serde_json::to_string(binary.to_str().unwrap())?,
        ),
    )?;
    for args in [
        vec!["add", "--all"],
        vec!["commit", "-m", "Configure runner"],
        vec!["push", "origin", "master"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(fixture_project.root())
                .status()?
                .success()
        );
    }
    let result = Command::new(env!("CARGO_BIN_EXE_rcr"))
        .current_dir(fixture_project.root())
        .env_remove("RCR_RUNNER")
        .env_remove("RCR_RUNNER_ACTIVE")
        .env_remove("RCR_CONFIG")
        .env_remove("GITHUB_ACTIONS")
        .args(["prepare", "--save-inputs", ".git/project-inputs.json"])
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(fixture_project.root().join("PROJECT_VERSION"))?,
        "0.1.0"
    );
    let result: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert!(
        result["archive"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_file())
    );
    Ok(())
}
