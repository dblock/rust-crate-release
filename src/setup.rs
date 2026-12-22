//! First-time setup of a new crate: reserve its name on crates.io, then trust the release workflow.
//!
//! crates.io accepts a trusted publisher only for a crate that exists, and only an API token can
//! create one. [`Reserver`] publishes an empty, yanked `0.0.0` placeholder, so that the release
//! workflow can publish the real first version with Trusted Publishing. Cargo publishes the
//! placeholder because it is not a release: there is no retained archive to upload.

use crate::registry::client;
use crate::{Error, Result};
use reqwest::{StatusCode, Url};
use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub use crate::trust::{Added, TrustedPublisher, TrustedPublishers, read_token};

/// The version that reserves a name.
pub const PLACEHOLDER_VERSION: &str = "0.0.0";
/// The description of the placeholder.
pub const PLACEHOLDER_DESCRIPTION: &str = "Placeholder reserving this name. Use a later version.";
const TEST_REGISTRY: &str = "rcr-test";

/// The empty crate that reserves a name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Placeholder {
    name: String,
    license: String,
    repository: Option<String>,
}

#[derive(Serialize)]
struct Manifest<'a> {
    package: ManifestPackage<'a>,
    workspace: toml::Table,
}

#[derive(Serialize)]
struct ManifestPackage<'a> {
    name: &'a str,
    version: &'a str,
    edition: &'a str,
    description: &'a str,
    license: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository: Option<&'a str>,
}

impl Placeholder {
    /// A placeholder for the crate `name` under the SPDX `license` expression, which crates.io
    /// requires, with the optional `repository` URL.
    pub fn new(name: &str, license: &str, repository: Option<&str>) -> Result<Self> {
        crate::package::validate_name(name)?;
        if license.trim().is_empty() {
            return Err(Error::invalid("the license must not be empty."));
        }
        Ok(Self {
            name: name.into(),
            license: license.into(),
            repository: repository.map(Into::into),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The `Cargo.toml` of the placeholder, which has an empty library.
    pub fn manifest(&self) -> Result<String> {
        toml::to_string(&Manifest {
            package: ManifestPackage {
                name: &self.name,
                version: PLACEHOLDER_VERSION,
                edition: "2021",
                description: PLACEHOLDER_DESCRIPTION,
                license: &self.license,
                repository: self.repository.as_deref(),
            },
            // Keeps a workspace above the temporary directory from claiming the placeholder.
            workspace: toml::Table::new(),
        })
        .map_err(|error| Error::invalid(format!("cannot write the placeholder manifest: {error}")))
    }
}

/// What [`Reserver::reserve`] left on crates.io. The placeholder is published either way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reservation {
    /// The placeholder is yanked.
    Yanked,
    /// Yanking failed, so the placeholder is still selectable.
    NotYanked,
}

/// Publishes placeholders with `cargo publish` and `cargo yank`.
///
/// Cargo runs attached to the terminal and finds its own credentials, unless [`Reserver::token`]
/// gives it one.
pub struct Reserver {
    api: Url,
    registry: &'static str,
    token: Option<String>,
}

impl Reserver {
    /// Reserves names on crates.io.
    pub fn new() -> Result<Self> {
        Ok(Self {
            api: Url::parse("https://crates.io")
                .map_err(|_| Error::invalid("invalid built-in registry URL"))?,
            registry: "crates-io",
            token: None,
        })
    }

    /// An isolated simulator at a bare loopback address, for tests. It serves the crates.io API and
    /// a sparse index under `/index/`.
    pub fn with_endpoint(endpoint: &str) -> Result<Self> {
        let api =
            Url::parse(endpoint).map_err(|_| Error::invalid("invalid local registry endpoint"))?;
        if !crate::http::is_loopback_origin(&api) {
            return Err(Error::invalid(
                "simulated registries require a bare loopback endpoint",
            ));
        }
        Ok(Self {
            api,
            registry: TEST_REGISTRY,
            token: None,
        })
    }

    /// Passes `token` to Cargo instead of its stored credentials. It needs the `publish-new` and
    /// `yank` scopes.
    #[must_use]
    pub fn token(mut self, token: &str) -> Self {
        self.token = Some(token.trim().into());
        self
    }

    /// The Cargo commands that publish and yank the placeholder.
    pub fn commands(&self, placeholder: &Placeholder) -> [Vec<String>; 2] {
        let command = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect();
        [
            command(&["publish", "--no-verify", "--registry", self.registry]),
            command(&[
                "yank",
                "--registry",
                self.registry,
                "--version",
                PLACEHOLDER_VERSION,
                &placeholder.name,
            ]),
        ]
    }

    /// Publishes the placeholder of a name that crates.io does not have, then yanks it.
    pub fn reserve(&self, placeholder: &Placeholder) -> Result<Reservation> {
        let name = &placeholder.name;
        self.require_unpublished(name)?;
        let directory = scratch_directory()?;
        fs::write(directory.path().join("Cargo.toml"), placeholder.manifest()?)?;
        fs::create_dir(directory.path().join("src"))?;
        fs::write(directory.path().join("src/lib.rs"), "")?;
        let [publish, yank] = self.commands(placeholder);
        if let Err(error) = self.cargo(directory.path(), &publish) {
            // Cargo can fail after the upload, such as while it waits for the index.
            if self.require_unpublished(name).is_ok() {
                return Err(error);
            }
            return Err(Error::invalid(format!(
                "{error} {name} now exists on crates.io. If this upload created it, run cargo {} and then rcr trust --name {name}.",
                yank.join(" ")
            )));
        }
        eprintln!("rcr: published placeholder {name}@{PLACEHOLDER_VERSION}");
        match self.cargo(directory.path(), &yank) {
            Ok(()) => {
                eprintln!("rcr: yanked placeholder {name}@{PLACEHOLDER_VERSION}");
                Ok(Reservation::Yanked)
            }
            Err(error) => {
                eprintln!(
                    "rcr: the name is reserved, but yanking failed: {error} Run cargo {} later.",
                    yank.join(" ")
                );
                Ok(Reservation::NotYanked)
            }
        }
    }

    fn require_unpublished(&self, name: &str) -> Result {
        let url = self
            .api
            .join(&format!("api/v1/crates/{name}"))
            .map_err(|_| Error::invalid("invalid registry URL"))?;
        let status = client(self.registry == TEST_REGISTRY)?
            .get(url)
            .send()
            .map_err(|error| {
                Error::from(std::io::Error::other(error.without_url()))
                    .context("crates.io request failed")
            })?
            .status();
        match status {
            StatusCode::NOT_FOUND => Ok(()),
            StatusCode::OK => Err(Error::invalid(format!(
                "{name} already exists on crates.io; reserve only unpublished names."
            ))),
            status => Err(Error::invalid(format!(
                "checking whether {name} exists failed with HTTP {status}."
            ))),
        }
    }

    fn cargo(&self, directory: &std::path::Path, args: &[String]) -> Result {
        let mut command = Command::new("cargo");
        command.args(args).current_dir(directory);
        if self.registry == TEST_REGISTRY {
            let index = format!("sparse+{}index/", self.api);
            command.env("CARGO_REGISTRIES_RCR_TEST_INDEX", index);
            if let Some(token) = &self.token {
                command.env("CARGO_REGISTRIES_RCR_TEST_TOKEN", token);
            }
        } else if let Some(token) = &self.token {
            command.env("CARGO_REGISTRY_TOKEN", token);
        }
        // Standard output carries rcr's JSON result, so Cargo's goes to standard error.
        command.stdout(std::io::stderr());
        let status = command
            .status()
            .map_err(|error| Error::from(error).context("cannot run cargo"))?;
        if !status.success() {
            return Err(Error::invalid(format!(
                "cargo {} failed ({status}).",
                args[0]
            )));
        }
        Ok(())
    }
}

/// A directory under Cargo's home. Cargo reads configuration from the parents of the directory
/// that it publishes, and other users may be able to write above a shared temporary directory.
fn scratch_directory() -> Result<tempfile::TempDir> {
    let variable = |key: &str| std::env::var_os(key).filter(|value| !value.is_empty());
    let home = variable("CARGO_HOME").map(PathBuf::from).or_else(|| {
        variable("HOME")
            .or_else(|| variable("USERPROFILE"))
            .map(|home| PathBuf::from(home).join(".cargo"))
    });
    let mut builder = tempfile::Builder::new();
    builder.prefix("rcr-reserve-");
    Ok(match home {
        Some(home) => {
            fs::create_dir_all(&home)?;
            builder.tempdir_in(home)?
        }
        None => builder.tempdir()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_placeholder_manifest_has_what_crates_io_requires_and_nothing_else() -> Result {
        let placeholder = Placeholder::new(
            "widget",
            "MIT OR Apache-2.0",
            Some("https://github.com/dblock/widget"),
        )?;
        let manifest: toml::Table = toml::from_str(&placeholder.manifest()?).unwrap();
        assert_eq!(
            manifest["package"],
            toml::Value::Table(
                toml::from_str(
                    r#"
name = "widget"
version = "0.0.0"
edition = "2021"
description = "Placeholder reserving this name. Use a later version."
license = "MIT OR Apache-2.0"
repository = "https://github.com/dblock/widget"
"#
                )
                .unwrap()
            )
        );
        assert!(manifest.contains_key("workspace"));
        let bare = Placeholder::new("widget", "MIT", None)?.manifest()?;
        assert!(!bare.contains("repository"), "{bare}");
        Ok(())
    }

    #[test]
    fn names_licenses_and_endpoints_are_checked() -> Result {
        assert!(Placeholder::new("1widget", "MIT", None).is_err());
        assert!(Placeholder::new("wid get", "MIT", None).is_err());
        assert!(Placeholder::new("widget", " ", None).is_err());
        assert!(Reserver::with_endpoint("https://crates.io").is_err());
        let placeholder = Placeholder::new("widget", "MIT", None)?;
        let commands = Reserver::new()?.commands(&placeholder);
        assert_eq!(
            commands.map(|command| command.join(" ")),
            [
                "publish --no-verify --registry crates-io",
                "yank --registry crates-io --version 0.0.0 widget"
            ]
        );
        Ok(())
    }
}
