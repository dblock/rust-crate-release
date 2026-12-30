use crate::Result;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::fs;
use std::path::Path;
use yaml_rust2::{Yaml, YamlLoader};

fn title(text: &str) -> std::result::Result<(), String> {
    let text = without_expressions(text);
    let words: Vec<_> = text
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != '.'))
        .filter(|word| !word.is_empty())
        .collect();
    for (index, word) in words.iter().enumerate() {
        if matches!(*word, "rust-crate-release" | "crates.io" | "npm" | "rcr") {
            continue;
        }
        let small = matches!(
            word.to_ascii_lowercase().as_str(),
            "a" | "an"
                | "and"
                | "as"
                | "at"
                | "but"
                | "by"
                | "for"
                | "in"
                | "nor"
                | "of"
                | "on"
                | "or"
                | "per"
                | "the"
                | "to"
                | "via"
                | "with"
        );
        if small && index > 0 && index + 1 < words.len() {
            if word.chars().any(char::is_uppercase) {
                return Err(format!("use lowercase for interior title word {word:?}"));
            }
        } else if word.chars().next().is_some_and(char::is_lowercase) {
            return Err(format!("capitalize title word {word:?}"));
        }
    }
    Ok(())
}

fn without_expressions(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${{") {
        result.push_str(&rest[..start]);
        let Some(end) = rest[start + 3..].find("}}") else {
            result.push_str(&rest[start..]);
            return result;
        };
        result.push_str("Expression");
        rest = &rest[start + 3 + end + 2..];
    }
    result.push_str(rest);
    result
}

fn markdown(source: &str) -> std::result::Result<(), String> {
    let mut heading = None;
    for event in Parser::new_ext(source, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Heading { .. }) => heading = Some(String::new()),
            Event::End(TagEnd::Heading(_)) => title(&heading.take().unwrap())?,
            Event::Text(text) => {
                if let Some(heading) = heading.as_mut() {
                    heading.push_str(&text);
                }
            }
            Event::Code(_) => {
                if let Some(heading) = heading.as_mut() {
                    heading.push_str(" Identifier ");
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                return Err("keep each Markdown paragraph on one source line".into());
            }
            _ => {}
        }
    }
    Ok(())
}

fn display_name(node: &Yaml) -> std::result::Result<(), String> {
    match &node["name"] {
        Yaml::BadValue => Ok(()),
        Yaml::String(name) => title(name),
        _ => Err("workflow display names must be strings".into()),
    }
}

fn workflow(source: &str) -> std::result::Result<(), String> {
    let documents = YamlLoader::load_from_str(source).map_err(|error| error.to_string())?;
    if documents.len() != 1 || documents[0].as_hash().is_none() {
        return Err("expected one workflow YAML mapping".into());
    }
    let document = &documents[0];
    display_name(document)?;
    if let Some(steps) = document["runs"]["steps"].as_vec() {
        for step in steps {
            display_name(step)?;
        }
    }
    if let Some(jobs) = document["jobs"].as_hash() {
        for job in jobs.values() {
            display_name(job)?;
            if let Some(steps) = job["steps"].as_vec() {
                for step in steps {
                    display_name(step)?;
                }
            }
        }
    }
    Ok(())
}

pub fn check(root: &Path) -> Result {
    let mut errors = Vec::new();
    check_markdown_directory(root, false, &mut errors)?;
    for directory in ["docs", "examples"] {
        if root.join(directory).is_dir() {
            check_markdown_directory(&root.join(directory), true, &mut errors)?;
        }
    }
    for entry in fs::read_dir(root.join(".github/workflows"))? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "yml" || extension == "yaml")
        {
            workflow(&fs::read_to_string(&path)?)
                .unwrap_or_else(|error| errors.push(format!("{}: {error}", path.display())));
        }
        let action = root.join("action.yml");
        if action.is_file() {
            workflow(&fs::read_to_string(&action)?)
                .unwrap_or_else(|error| errors.push(format!("{}: {error}", action.display())));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}

fn check_markdown_directory(root: &Path, recursive: bool, errors: &mut Vec<String>) -> Result {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "md") {
            markdown(&fs::read_to_string(&path)?)
                .unwrap_or_else(|error| errors.push(format!("{}: {error}", path.display())));
        } else if recursive && path.is_dir() {
            check_markdown_directory(&path, true, errors)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composite_step(name: &str) -> Yaml {
        let documents = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        documents[0]["runs"]["steps"]
            .as_vec()
            .unwrap()
            .iter()
            .find(|step| step["name"].as_str() == Some(name))
            .unwrap()
            .clone()
    }

    #[test]
    fn composite_action_installs_validation_components() {
        let step = composite_step("Set Up Rust");
        let components: Vec<_> = step["with"]["components"]
            .as_str()
            .expect("release validation requires Rust components")
            .split(',')
            .map(str::trim)
            .collect();
        assert!(components.contains(&"rustfmt"));
        assert!(components.contains(&"clippy"));
    }

    #[test]
    fn ci_installs_components_for_nested_release_validation() -> Result {
        for source in [
            include_str!("../../.github/workflows/test.yml"),
            include_str!("../../.github/workflows/lint.yml"),
            include_str!("../../.github/workflows/package.yml"),
        ] {
            let workflow = YamlLoader::load_from_str(source)?;
            for (id, job) in workflow[0]["jobs"].as_hash().unwrap() {
                let setup = job["steps"]
                    .as_vec()
                    .unwrap()
                    .iter()
                    .find(|step| step["name"].as_str() == Some("Set Up Rust"))
                    .unwrap();
                let components: Vec<_> = setup["with"]["components"]
                    .as_str()
                    .unwrap_or_default()
                    .split(',')
                    .map(str::trim)
                    .collect();
                for component in ["rustfmt", "clippy"] {
                    assert!(
                        components.contains(&component),
                        "{} needs {component} for fixture release validation",
                        id.as_str().unwrap()
                    );
                }
                if id.as_str() == Some("coverage") {
                    assert!(components.contains(&"llvm-tools-preview"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn release_caches_both_cargo_workspaces_before_installation() {
        let action = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        let steps = action[0]["runs"]["steps"].as_vec().unwrap();
        let index = |name| {
            steps
                .iter()
                .position(|step| step["name"].as_str() == Some(name))
                .unwrap()
        };
        assert!(index("Set Up Rust") < index("Cache Rust Dependencies"));
        assert!(index("Cache Rust Dependencies") < index("Install Release Tool"));
        let cache = composite_step("Cache Rust Dependencies");
        assert_eq!(
            cache["with"]["workspaces"]
                .as_str()
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "${{ github.action_path }} -> target",
                "${{ inputs.root }} -> target",
            ]
        );
    }

    #[test]
    fn superseded_validation_cancels_without_cancelling_releases() -> Result {
        for source in [
            include_str!("../../.github/workflows/test.yml"),
            include_str!("../../.github/workflows/lint.yml"),
            include_str!("../../.github/workflows/package.yml"),
        ] {
            let workflow = YamlLoader::load_from_str(source)?;
            assert_eq!(
                workflow[0]["concurrency"]["group"].as_str(),
                Some("${{ github.workflow }}-${{ github.ref }}")
            );
            assert_eq!(
                workflow[0]["concurrency"]["cancel-in-progress"].as_bool(),
                Some(true)
            );
        }
        let release =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml"))?;
        assert_eq!(
            release[0]["concurrency"]["cancel-in-progress"].as_bool(),
            Some(false)
        );
        assert!(
            release[0]["concurrency"]["group"]
                .as_str()
                .is_some_and(|group| group.starts_with("rcr-${{ github.repository }}${{"))
        );
        Ok(())
    }

    #[test]
    fn matrix_toolchain_applies_to_cache_and_child_cargo_commands() -> Result {
        let workflow = YamlLoader::load_from_str(include_str!("../../.github/workflows/test.yml"))?;
        let job = &workflow[0]["jobs"]["test"];
        assert_eq!(
            job["env"]["RUSTUP_TOOLCHAIN"].as_str(),
            Some("${{ matrix.entry.rust }}")
        );
        let steps = job["steps"].as_vec().unwrap();
        let setup = steps
            .iter()
            .find(|step| step["name"].as_str() == Some("Set Up Rust"))
            .unwrap();
        assert_eq!(setup["with"]["toolchain"], job["env"]["RUSTUP_TOOLCHAIN"]);
        for step in steps {
            assert!(
                step["env"]["RUSTUP_TOOLCHAIN"].is_badvalue(),
                "step overrides must not select another toolchain"
            );
        }
        Ok(())
    }

    #[test]
    fn setup_command_is_optional_forwarded_and_runs_before_preparation() {
        let action = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        let action = &action[0];
        assert_eq!(
            action["inputs"]["setup-command"]["default"].as_str(),
            Some("")
        );
        let steps = action["runs"]["steps"].as_vec().unwrap();
        let index = |name| {
            steps
                .iter()
                .position(|step| step["name"].as_str() == Some(name))
                .unwrap()
        };
        assert!(index("Set Up Rust") < index("Set Up Project"));
        assert!(index("Install Release Tool") < index("Set Up Project"));
        assert!(index("Guard Release and Locate Diagnostics") < index("Set Up Project"));
        assert!(index("Set Up Project") < index("Check Release Prerequisites"));
        assert!(index("Check Release Prerequisites") < index("Prepare Release"));
        let preflight = composite_step("Check Release Prerequisites");
        assert!(
            preflight["if"].is_badvalue(),
            "every run checks prerequisites"
        );
        assert!(
            preflight["run"]
                .as_str()
                .unwrap()
                .ends_with("actions preflight")
        );
        for (name, value) in [
            ("RCR_VERSION", "${{ inputs.version }}"),
            ("RCR_PUBLISH_COMMAND", "${{ inputs.publish-command }}"),
            ("RCR_DRY_RUN", "${{ inputs.dry-run }}"),
            ("GITHUB_TOKEN", "${{ github.token }}"),
        ] {
            assert_eq!(preflight["env"][name].as_str(), Some(value));
        }
        let setup = composite_step("Set Up Project");
        assert_eq!(setup["if"].as_str(), Some("inputs.setup-command != ''"));
        assert_eq!(
            setup["env"]["RCR_SETUP_COMMAND"].as_str(),
            Some("${{ inputs.setup-command }}")
        );
        assert!(setup["run"].as_str().unwrap().ends_with("actions setup"));
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        assert_eq!(
            workflow[0]["on"]["workflow_call"]["inputs"]["setup-command"]["default"].as_str(),
            Some("")
        );
        let release = workflow[0]["jobs"]["release"]["steps"]
            .as_vec()
            .unwrap()
            .iter()
            .find(|step| step["id"].as_str() == Some("release"))
            .unwrap();
        assert_eq!(
            release["with"]["setup-command"].as_str(),
            Some("${{ inputs.setup-command }}")
        );
    }

    #[test]
    fn release_job_runs_on_the_selected_runner_and_container() {
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        let inputs = &workflow[0]["on"]["workflow_call"]["inputs"];
        assert_eq!(inputs["runs-on"]["default"].as_str(), Some("ubuntu-latest"));
        for name in ["container", "system-setup-command"] {
            assert_eq!(inputs[name]["default"].as_str(), Some(""));
        }
        assert_eq!(inputs["dry-run"]["default"].as_bool(), Some(false));
        let job = &workflow[0]["jobs"]["release"];
        assert_eq!(job["runs-on"].as_str(), Some("${{ inputs.runs-on }}"));
        assert_eq!(job["container"].as_str(), Some("${{ inputs.container }}"));
        let steps = job["steps"].as_vec().unwrap();
        let names: Vec<_> = steps
            .iter()
            .map(|step| step["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names[..3],
            [
                "Keep Container Search Path",
                "Set Up System",
                "Check Out Consumer"
            ]
        );
        assert_eq!(steps[0]["if"].as_str(), Some("inputs.container != ''"));
        assert_eq!(
            steps[1]["if"].as_str(),
            Some("inputs.system-setup-command != ''")
        );
        assert_eq!(
            steps[1]["env"]["RCR_SYSTEM_SETUP_COMMAND"].as_str(),
            Some("${{ inputs.system-setup-command }}")
        );
        let release = steps
            .iter()
            .find(|step| step["id"].as_str() == Some("release"))
            .unwrap();
        assert_eq!(
            release["with"]["dry-run"].as_str(),
            Some("${{ inputs.dry-run }}")
        );
        let action = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        assert_eq!(
            action[0]["inputs"]["dry-run"]["default"].as_str(),
            Some("false")
        );
        assert_eq!(
            composite_step("Verify Preservation and Run Release")["if"].as_str(),
            Some("inputs.dry-run != 'true'")
        );
        assert_eq!(
            composite_step("Notify Release Result")["if"].as_str(),
            Some(
                "always() && inputs.dry-run != 'true' && (inputs.commit == '' || steps.commit.outcome == 'success')"
            )
        );
        for step in [
            "Check Release Prerequisites",
            "Prepare Release",
            "Preserve Exact Release",
        ] {
            assert!(
                composite_step(step)["if"].is_badvalue(),
                "{step} always runs"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn composite_dry_run_accepts_only_true_or_false() {
        use std::process::Command;

        let action = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        let steps = action[0]["runs"]["steps"].as_vec().unwrap();
        assert_eq!(steps[0]["name"].as_str(), Some("Check Dry Run Input"));
        assert_eq!(
            steps[0]["env"]["RCR_DRY_RUN"].as_str(),
            Some("${{ inputs.dry-run }}")
        );
        let script = steps[0]["run"].as_str().unwrap();
        for (value, accepted) in [
            ("true", true),
            ("false", true),
            ("True", false),
            ("yes", false),
            ("", false),
        ] {
            let output = Command::new("bash")
                .args([
                    "--noprofile",
                    "--norc",
                    "-e",
                    "-o",
                    "pipefail",
                    "-c",
                    script,
                ])
                .env("RCR_DRY_RUN", value)
                .output()
                .unwrap();
            assert_eq!(output.status.success(), accepted, "dry-run={value:?}");
            if !accepted {
                assert_eq!(
                    String::from_utf8_lossy(&output.stderr),
                    "dry-run must be true or false.\n"
                );
            }
        }
    }

    #[test]
    fn composite_attests_published_files_before_publication_only_when_asked() {
        let action = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        assert_eq!(
            action[0]["inputs"]["attestations"]["default"].as_str(),
            Some("")
        );
        let steps = action[0]["runs"]["steps"].as_vec().unwrap();
        let index = |name| {
            steps
                .iter()
                .position(|step| step["name"].as_str() == Some(name))
                .unwrap()
        };
        assert_eq!(index("Check Attestations Input"), 1);
        assert!(index("Preserve Exact Release") < index("Attest Build Provenance"));
        assert!(index("Attest Build Provenance") < index("Verify Preservation and Run Release"));
        let attest = composite_step("Attest Build Provenance");
        assert_eq!(attest["id"].as_str(), Some("attest"));
        assert_eq!(
            attest["if"].as_str(),
            Some(
                "steps.attestations.outputs.build-provenance == 'true' && inputs.dry-run != 'true' && steps.prepare.outputs.attestation-subjects != ''"
            )
        );
        assert!(
            attest["uses"]
                .as_str()
                .unwrap()
                .starts_with("actions/attest@")
        );
        assert_eq!(
            attest["with"]["subject-checksums"].as_str(),
            Some("${{ steps.prepare.outputs.attestation-subjects }}")
        );
        assert!(attest["with"]["sbom-path"].is_badvalue());
        assert!(index("Attest Build Provenance") < index("Attest SBOM"));
        assert!(index("Attest SBOM") < index("Verify Preservation and Run Release"));
        let sbom = composite_step("Attest SBOM");
        assert_eq!(sbom["id"].as_str(), Some("attest-sbom"));
        assert_eq!(
            sbom["if"].as_str(),
            Some(
                "steps.attestations.outputs.sbom == 'true' && inputs.dry-run != 'true' && steps.prepare.outputs.attestation-subjects != ''"
            )
        );
        assert_eq!(sbom["uses"], attest["uses"]);
        assert_eq!(
            sbom["with"]["subject-checksums"],
            attest["with"]["subject-checksums"]
        );
        assert_eq!(
            sbom["with"]["sbom-path"].as_str(),
            Some("${{ steps.prepare.outputs.sbom }}")
        );
        // The guard refuses `sbom` without the configuration key before anything runs.
        let guard = composite_step("Guard Release and Locate Diagnostics");
        assert_eq!(
            guard["env"]["RCR_ATTESTATIONS"].as_str(),
            Some("${{ inputs.attestations }}")
        );
        let release = composite_step("Verify Preservation and Run Release");
        for (name, value) in [
            ("RCR_ATTESTATIONS", "${{ inputs.attestations }}"),
            (
                "RCR_ATTESTATION_ID",
                "${{ steps.attest.outputs.attestation-id }}",
            ),
            (
                "RCR_ATTESTATION_URL",
                "${{ steps.attest.outputs.attestation-url }}",
            ),
            (
                "RCR_SBOM_ATTESTATION_ID",
                "${{ steps.attest-sbom.outputs.attestation-id }}",
            ),
            (
                "RCR_SBOM_ATTESTATION_URL",
                "${{ steps.attest-sbom.outputs.attestation-url }}",
            ),
        ] {
            assert_eq!(release["env"][name].as_str(), Some(value));
        }
        // GitHub checks a reusable workflow's permissions against every caller before any job
        // starts, so the workflow declares none and uses what the caller grants.
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        assert_eq!(
            workflow[0]["on"]["workflow_call"]["inputs"]["attestations"]["default"].as_str(),
            Some("")
        );
        assert!(workflow[0]["permissions"].is_badvalue());
        assert!(workflow[0]["jobs"]["release"]["permissions"].is_badvalue());
        let release = workflow[0]["jobs"]["release"]["steps"]
            .as_vec()
            .unwrap()
            .iter()
            .find(|step| step["id"].as_str() == Some("release"))
            .unwrap();
        assert_eq!(
            release["with"]["attestations"].as_str(),
            Some("${{ inputs.attestations }}")
        );
    }

    #[test]
    fn release_job_runs_in_the_selected_environment_and_never_in_none() {
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        let input = &workflow[0]["on"]["workflow_call"]["inputs"]["environment"];
        assert_eq!(input["type"].as_str(), Some("string"));
        assert_eq!(input["required"].as_bool(), Some(false));
        assert_eq!(input["default"].as_str(), Some("release"));
        // An empty name must not skip the environment and its required reviewers.
        assert_eq!(
            workflow[0]["jobs"]["release"]["environment"].as_str(),
            Some("${{ inputs.environment || 'release' }}")
        );
    }

    #[test]
    fn channel_builds_run_only_for_successful_pushes_of_this_repository() {
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        let job = &workflow[0]["jobs"]["release"];
        let condition = job["if"].as_str().unwrap();
        for check in [
            "github.event_name == 'workflow_run' && inputs.version != ''",
            "github.event.workflow_run.conclusion == 'success'",
            "github.event.workflow_run.event == 'push'",
            "github.event.workflow_run.head_repository.full_name == github.repository",
        ] {
            assert!(condition.contains(check), "{check}");
        }
        let checkout = job["steps"]
            .as_vec()
            .unwrap()
            .iter()
            .find(|step| step["name"].as_str() == Some("Check Out Consumer"))
            .unwrap();
        assert_eq!(
            checkout["with"]["ref"].as_str(),
            Some(
                "${{ inputs.commit || github.event_name == 'workflow_run' && github.event.workflow_run.head_sha || '' }}"
            )
        );
        assert!(
            workflow[0]["concurrency"]["group"]
                .as_str()
                .unwrap()
                .contains("github.event_name == 'workflow_run' && '-workflow-run'")
        );
    }

    #[test]
    fn a_given_commit_is_checked_before_a_step_reads_the_project() {
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        assert_eq!(
            workflow[0]["on"]["workflow_call"]["inputs"]["commit"]["default"].as_str(),
            Some("")
        );
        let release = workflow[0]["jobs"]["release"]["steps"]
            .as_vec()
            .unwrap()
            .iter()
            .find(|step| step["uses"].as_str() == Some("./tool"))
            .unwrap();
        assert_eq!(
            release["with"]["commit"].as_str(),
            Some("${{ inputs.commit }}")
        );
        let action = YamlLoader::load_from_str(include_str!("../../action.yml")).unwrap();
        let position = |name: &str| {
            action[0]["runs"]["steps"]
                .as_vec()
                .unwrap()
                .iter()
                .position(|step| step["name"].as_str() == Some(name))
                .unwrap()
        };
        assert!(position("Check Commit Input") < position("Set Up Rust"));
        assert!(position("Check Commit Input") < position("Cache Rust Dependencies"));
        for name in ["Check Commit Input", "Guard Release and Locate Diagnostics"] {
            assert_eq!(
                composite_step(name)["env"]["RCR_COMMIT"].as_str(),
                Some("${{ inputs.commit }}"),
                "{name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_given_commit_must_be_checked_out_and_in_the_dispatched_branch() {
        use std::process::Command;

        let step = composite_step("Check Commit Input");
        assert_eq!(step["id"].as_str(), Some("commit"));
        assert_eq!(step["if"].as_str(), Some("inputs.commit != ''"));
        let script = step["run"].as_str().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let commit = |message: &str| {
            git(&["commit", "--quiet", "--allow-empty", "--message", message]);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "--quiet", "--initial-branch", "main"]);
        let earlier = commit("earlier");
        let dispatched = commit("dispatched");
        let later = commit("later");
        git(&["switch", "--quiet", "--create", "topic", &earlier]);
        let topic = commit("topic");
        let missing = "f".repeat(40);
        let check = |checkout: &str, commit: &str, event: &str, sha: &str| {
            git(&["checkout", "--quiet", "--detach", checkout]);
            let output = Command::new("bash")
                .args([
                    "--noprofile",
                    "--norc",
                    "-e",
                    "-o",
                    "pipefail",
                    "-c",
                    script,
                ])
                .env("RCR_ROOT", root)
                .env("RCR_COMMIT", commit)
                .env("GITHUB_EVENT_NAME", event)
                .env("GITHUB_REF_NAME", "main")
                .env("GITHUB_SHA", sha)
                .output()
                .unwrap();
            (
                output.status.success(),
                String::from_utf8(output.stderr).unwrap(),
            )
        };
        for commit in [&earlier, &dispatched] {
            let (passed, error) = check(commit, commit, "workflow_dispatch", &dispatched);
            assert!(passed, "{error}");
        }
        for (checkout, commit, event, sha, problem) in [
            (
                &earlier,
                earlier.as_str(),
                "workflow_run",
                &dispatched,
                "commit needs a manual dispatch",
            ),
            (
                &earlier,
                "main",
                "workflow_dispatch",
                &dispatched,
                "full 40-character commit SHA",
            ),
            (
                &earlier,
                &earlier[..12],
                "workflow_dispatch",
                &dispatched,
                "full 40-character commit SHA",
            ),
            (
                &dispatched,
                earlier.as_str(),
                "workflow_dispatch",
                &dispatched,
                "Check out the commit first",
            ),
            // Neither another branch, nor a commit after the dispatch, is in the dispatched history.
            (
                &topic,
                topic.as_str(),
                "workflow_dispatch",
                &dispatched,
                "is not in the history of main",
            ),
            (
                &later,
                later.as_str(),
                "workflow_dispatch",
                &dispatched,
                "is not in the history of main",
            ),
            (
                &earlier,
                earlier.as_str(),
                "workflow_dispatch",
                &missing,
                "is not in the history of main",
            ),
        ] {
            let (passed, error) = check(checkout, commit, event, sha);
            assert!(!passed && error.contains(problem), "{problem}: {error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_in_the_files_of_a_given_commit_cannot_vouch_for_it() {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let step = composite_step("Check Commit Input");
        let script = step["run"].as_str().unwrap();
        // Git takes a directory with HEAD, objects and refs as a repository. The shell drops the line
        // break of the last two names, so they look like the real one.
        for (planted, problem) in [
            ("package", "which is not in a .git directory"),
            (".git\n", "is not in the history of main"),
            ("nested/.git\n", "not a git repository"),
        ] {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path();
            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                        "-c",
                        "commit.gpgsign=false",
                    ])
                    .args(args)
                    .current_dir(root)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{args:?}");
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            git(&["init", "--quiet", "--initial-branch", "main"]);
            git(&["commit", "--quiet", "--allow-empty", "--message", "main"]);
            let dispatched = git(&["rev-parse", "HEAD"]);
            git(&["switch", "--quiet", "--create", "topic"]);
            // Its references are the ones that actions/checkout fetched, so a branch named
            // replace/<commit> replaces that commit.
            let up = "../".repeat(planted.split('/').count());
            let directory = root.join(planted);
            std::fs::create_dir_all(directory.join("below")).unwrap();
            std::fs::write(directory.join("below/file"), "").unwrap();
            std::fs::write(directory.join("HEAD"), "ref: refs/topic\n").unwrap();
            symlink(format!("{up}.git/objects"), directory.join("objects")).unwrap();
            symlink(
                format!("{up}.git/refs/remotes/origin"),
                directory.join("refs"),
            )
            .unwrap();
            symlink(planted, root.join("link")).unwrap();
            git(&["add", "--all"]);
            git(&["commit", "--quiet", "--message", "topic"]);
            let topic = git(&["rev-parse", "HEAD"]);
            let tree = format!("{topic}^{{tree}}");
            let replacement = git(&["commit-tree", "-p", &topic, "-m", "replacement", &tree]);
            git(&["update-ref", "refs/remotes/origin/topic", &topic]);
            let replace = format!("refs/remotes/origin/replace/{dispatched}");
            git(&["update-ref", &replace, &replacement]);
            git(&["checkout", "--quiet", "--detach", &topic]);
            for (directory, problem) in [
                (".", "is not in the history of main"),
                ("link", problem),
                ("link/below", problem),
            ] {
                // The planted repository would vouch for the commit.
                let vouches = Command::new("git")
                    .args(["merge-base", "--is-ancestor", &topic, &dispatched])
                    .current_dir(root.join(directory))
                    .status()
                    .unwrap();
                assert_eq!(vouches.success(), directory != ".", "{planted:?}");
                let output = Command::new("bash")
                    .args([
                        "--noprofile",
                        "--norc",
                        "-e",
                        "-o",
                        "pipefail",
                        "-c",
                        script,
                    ])
                    .current_dir(root)
                    .env("RCR_ROOT", directory)
                    .env("RCR_COMMIT", &topic)
                    .env("GITHUB_EVENT_NAME", "workflow_dispatch")
                    .env("GITHUB_REF_NAME", "main")
                    .env("GITHUB_SHA", &dispatched)
                    .output()
                    .unwrap();
                let error = String::from_utf8(output.stderr).unwrap();
                assert!(
                    !output.status.success() && error.contains(problem),
                    "{planted:?} {directory}: {error}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn composite_attestations_accept_only_known_kinds() {
        use std::process::Command;

        let step = composite_step("Check Attestations Input");
        assert_eq!(step["id"].as_str(), Some("attestations"));
        assert_eq!(
            step["env"]["RCR_ATTESTATIONS"].as_str(),
            Some("${{ inputs.attestations }}")
        );
        let script = step["run"].as_str().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        for (value, expected) in [
            ("", Some((false, false))),
            (" , ", Some((false, false))),
            ("build-provenance", Some((true, false))),
            ("build-provenance, build-provenance", Some((true, false))),
            ("sbom", Some((false, true))),
            ("build-provenance\nsbom", Some((true, true))),
            ("true", None),
            ("build-provenance *", None),
            ("build-provenance\nslsa", None),
        ] {
            let outputs = temporary.path().join("outputs");
            fs::write(&outputs, "").unwrap();
            let output = Command::new("bash")
                .args([
                    "--noprofile",
                    "--norc",
                    "-e",
                    "-o",
                    "pipefail",
                    "-c",
                    script,
                ])
                .current_dir(temporary.path())
                .env("RCR_ATTESTATIONS", value)
                .env("GITHUB_OUTPUT", &outputs)
                .output()
                .unwrap();
            assert_eq!(
                output.status.success(),
                expected.is_some(),
                "attestations={value:?}"
            );
            match expected {
                Some((provenance, sbom)) => assert_eq!(
                    fs::read_to_string(&outputs).unwrap(),
                    format!("build-provenance={provenance}\nsbom={sbom}\n")
                ),
                None => assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .starts_with("attestations accepts build-provenance and sbom, not ")
                ),
            }
        }
    }

    #[test]
    fn self_release_and_lint_share_rust_setup() -> Result {
        let workflow =
            YamlLoader::load_from_str(include_str!("../../.github/workflows/publish.yml"))?;
        let command = workflow[0]["jobs"]["release"]["with"]["setup-command"]
            .as_str()
            .unwrap();
        let argv: Vec<String> = serde_json::from_str(command)?;
        assert_eq!(argv, ["cargo", "xtask", "setup"]);
        let lint = YamlLoader::load_from_str(include_str!("../../.github/workflows/lint.yml"))?;
        let steps = lint[0]["jobs"]["lint"]["steps"].as_vec().unwrap();
        let setup = steps
            .iter()
            .position(|step| step["run"].as_str() == Some("cargo xtask setup"))
            .unwrap();
        let validation = steps
            .iter()
            .position(|step| step["run"].as_str() == Some("cargo xtask lint"))
            .unwrap();
        assert!(
            setup < validation,
            "validation tools must be installed before lint"
        );
        Ok(())
    }

    #[test]
    fn composite_action_uses_engine_selected_recovery_paths_and_private_diagnostics() {
        for (name, selector) in [
            (
                "Preserve Exact Release",
                "${{ steps.prepare.outputs.preservation-paths }}",
            ),
            (
                "Retain Final Diagnostics",
                "${{ steps.paths.outputs.directory }}/*",
            ),
        ] {
            let step = composite_step(name);
            assert_eq!(
                step["with"]["path"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .map(str::trim)
                    .collect::<Vec<_>>(),
                [selector],
                "{name} must use the exact engine-selected files or private diagnostic directory"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn composite_action_notification_preserves_status_without_executing_inputs() -> Result {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let root = tempfile::tempdir()?;
        let diagnostics = root.path().join("diagnostics");
        fs::create_dir(&diagnostics)?;
        let inputs = diagnostics.join("source-inputs.json");
        fs::write(&inputs, "{}")?;
        fs::set_permissions(&inputs, fs::Permissions::from_mode(0o600))?;
        let tool = root.path().join("rcr-tool/bin/rcr");
        fs::create_dir_all(tool.parent().unwrap())?;
        fs::write(
            &tool,
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > \"$RUNNER_TEMP/notified\"\nexit \"$RCR_TEST_EXIT\"\n",
        )?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))?;
        let step = composite_step("Notify Release Result");
        let script = step["run"].as_str().unwrap().replace(
            "${{ steps.paths.outputs.directory }}",
            diagnostics.to_str().unwrap(),
        );
        for code in [0, 23] {
            let output = Command::new("bash")
                .args([
                    "--noprofile",
                    "--norc",
                    "-e",
                    "-o",
                    "pipefail",
                    "-c",
                    &script,
                ])
                .env("RUNNER_TEMP", root.path())
                .env("RCR_ROOT", root.path())
                .env("RCR_STATUS", "failure")
                .env("RCR_FAILURE_COMMAND", "")
                .env("RCR_STEPS", "{}")
                .env("RCR_TEST_EXIT", code.to_string())
                .output()?;
            assert_eq!(
                output.status.code(),
                Some(code),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fs::read_to_string(root.path().join("notified"))?,
                format!("--root\n{}\nactions\nnotify\n", root.path().display())
            );
        }
        Ok(())
    }

    #[test]
    fn markdown_checks_titles_without_mistaking_code_for_prose() {
        assert!(markdown("# Working on rust-crate-release\n\n## Setup and Validation\n\n## `rcr prepare` and GitHub Actions\n\n```md\n# not a heading\n```\n").is_ok());
        assert!(markdown("## Setup and validation\n").is_err());
        assert!(markdown("## Setup And Validation\n").is_err());
        assert!(markdown("Setup and validation\n---\n").is_err());
    }

    #[test]
    fn markdown_rejects_wrapped_prose_but_allows_independent_blocks() {
        assert!(markdown("A paragraph\ncontinued here.\n").is_err());
        assert!(markdown("A paragraph  \ncontinued here.\n").is_err());
        assert!(markdown("- An item\n  continued here.\n").is_err());
        assert!(markdown("A paragraph.\n\nAnother paragraph.\n\n- One item.\n- Another item.\n\n```rs\nlet a = 1;\nlet b = 2;\n```\n").is_ok());
        assert!(
            markdown("| Area | Requirement |\n| --- | --- |\n| Cargo | Exact Bytes |\n").is_ok()
        );
    }

    #[test]
    fn yaml_checks_only_workflow_job_and_step_display_names() {
        assert!(workflow("name: Rust Crate Release\nruns:\n  using: composite\n  steps:\n    - name: Run Release\n      run: rcr release\n").is_ok());
        assert!(workflow("name: Test\non: push\njobs:\n  unit_tests:\n    name: Rust ${{ matrix.entry.rust }} on ${{ matrix.entry.os }}\n    runs-on: ubuntu-latest\n    steps:\n      - name: Run Tests\n        run: cargo test\n      - uses: example/action@v1\n        with:\n          name: lowercase artifact name\n").is_ok());
        for source in [
            "name: run tests\njobs: {}\n",
            "jobs:\n  test:\n    name: run Tests\n",
            "jobs:\n  test:\n    steps:\n      - name: Run tests\n",
            "name: 42\n",
            "runs:\n  using: composite\n  steps:\n    - name: Run release\n",
        ] {
            assert!(workflow(source).is_err(), "{source}");
        }
    }

    #[test]
    fn yaml_rejects_invalid_syntax_and_multiple_documents() {
        assert!(workflow("name: [\n").is_err());
        assert!(workflow("name: Test\n---\nname: Lint\n").is_err());
        assert!(workflow("- Not a mapping\n").is_err());
        assert!(workflow("jobs:\n  build:\n    steps:\n      - run: echo ok\n").is_ok());
    }

    #[test]
    fn titles_preserve_proper_names_acronyms_and_expressions() {
        for name in [
            "Build the Cargo Archive",
            "Run GitHub Actions",
            "Upload LCOV to Coveralls",
            "${{ matrix.entry.name }}",
            "Rust ${{ matrix.entry.rust }} on Windows",
        ] {
            assert!(title(name).is_ok(), "{name}");
        }
        assert_eq!(
            without_expressions("Rust ${{ matrix.entry.rust }} Tests"),
            "Rust Expression Tests"
        );
        assert_eq!(
            without_expressions("Rust ${{ unfinished"),
            "Rust ${{ unfinished"
        );
    }
}
