//! Lists and adds the trusted publishers of a crate on crates.io, so its first release from GitHub
//! Actions needs no web form.
//!
//! The crates.io API needs a token with the `trusted-publishing` scope, which is a
//! different credential from the one a release publishes with. The token never appears in output.

use crate::registry::client;
use crate::{Error, Result};
use reqwest::blocking::{Client, Response};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use std::path::Path;

/// One trusted GitHub Actions publisher of a crate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedPublisher {
    pub id: u64,
    pub repository: String,
    pub workflow: String,
    pub environment: Option<String>,
}

impl TrustedPublisher {
    fn from_json(value: &Value) -> Result<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        let invalid = || Error::invalid("crates.io returned an invalid trusted publisher");
        Ok(Self {
            id: value["id"].as_u64().ok_or_else(invalid)?,
            repository: format!(
                "{}/{}",
                text("repository_owner").ok_or_else(invalid)?,
                text("repository_name").ok_or_else(invalid)?
            ),
            workflow: text("workflow_filename").ok_or_else(invalid)?,
            environment: text("environment"),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "repository": self.repository,
            "workflow": self.workflow,
            "environment": self.environment,
        })
    }
}

/// What `add` did: the publisher that crates.io now holds, and whether this call created it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Added {
    pub publisher: TrustedPublisher,
    pub created: bool,
}

/// The crates.io trusted publishing API.
pub struct TrustedPublishers {
    client: Client,
    endpoint: Url,
    token: HeaderValue,
}

impl TrustedPublishers {
    pub fn new(token: &str) -> Result<Self> {
        Self::build(
            client(false)?,
            Url::parse("https://crates.io")
                .map_err(|_| Error::invalid("invalid built-in registry URL"))?,
            token,
        )
    }

    /// An isolated simulator at a bare loopback address, for tests.
    pub fn with_endpoint(endpoint: &str, token: &str) -> Result<Self> {
        let endpoint =
            Url::parse(endpoint).map_err(|_| Error::invalid("invalid local registry endpoint"))?;
        if !crate::http::is_loopback_origin(&endpoint) {
            return Err(Error::invalid(
                "simulated registries require a bare loopback endpoint",
            ));
        }
        Self::build(client(true)?, endpoint, token)
    }

    fn build(client: Client, endpoint: Url, token: &str) -> Result<Self> {
        let mut token = HeaderValue::from_str(token.trim())
            .map_err(|_| Error::invalid("the crates.io token has an invalid format"))?;
        token.set_sensitive(true);
        Ok(Self {
            client,
            endpoint,
            token,
        })
    }

    fn url(&self) -> Result<Url> {
        self.endpoint
            .join("api/v1/trusted_publishing/github_configs")
            .map_err(|_| Error::invalid("invalid registry URL"))
    }

    /// The crate's trusted GitHub publishers.
    pub fn list(&self, name: &str) -> Result<Vec<TrustedPublisher>> {
        let mut url = self.url()?;
        url.query_pairs_mut().append_pair("crate", name);
        let response = self
            .client
            .get(url)
            .header(AUTHORIZATION, self.token.clone())
            .send()
            .map_err(transport_error)?;
        let body = body(
            response,
            &format!("listing the trusted publishers of {name}"),
        )?;
        body["github_configs"]
            .as_array()
            .ok_or_else(|| Error::invalid("crates.io returned an invalid publisher list"))?
            .iter()
            .map(TrustedPublisher::from_json)
            .collect()
    }

    /// Trusts `repository`'s `workflow` and `environment` to publish the crate, unless it already does.
    pub fn add(
        &self,
        name: &str,
        repository: &str,
        workflow: &str,
        environment: &str,
    ) -> Result<Added> {
        validate(repository, workflow, environment)?;
        let (owner, project) = repository
            .split_once('/')
            .ok_or_else(|| Error::invalid("the repository must be owner/name"))?;
        if let Some(existing) = self.list(name)?.into_iter().find(|publisher| {
            publisher.repository == repository
                && publisher.workflow == workflow
                && publisher.environment.as_deref() == Some(environment)
        }) {
            return Ok(Added {
                publisher: existing,
                created: false,
            });
        }
        let response = self
            .client
            .post(self.url()?)
            .header(AUTHORIZATION, self.token.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(
                json!({"github_config": {
                    "crate": name,
                    "repository_owner": owner,
                    "repository_name": project,
                    "workflow_filename": workflow,
                    "environment": environment,
                }})
                .to_string(),
            )
            .send()
            .map_err(transport_error)?;
        body(response, &format!("adding the trusted publisher of {name}"))?;
        // The listing is the record, so the answer doesn't depend on the shape of the reply to the POST.
        let publisher = self
            .list(name)?
            .into_iter()
            .find(|publisher| {
                publisher.repository == repository
                    && publisher.workflow == workflow
                    && publisher.environment.as_deref() == Some(environment)
            })
            .ok_or_else(|| {
                Error::invalid(format!(
                    "crates.io accepted the trusted publisher of {name} but does not list it."
                ))
            })?;
        Ok(Added {
            publisher,
            created: true,
        })
    }
}

/// Checks a publisher before crates.io is contacted: owner/name, a workflow filename and an environment name.
pub(crate) fn validate(repository: &str, workflow: &str, environment: &str) -> Result {
    crate::hosting::validate_repository(repository)?;
    let plain = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    };
    if !plain(workflow) || !(workflow.ends_with(".yml") || workflow.ends_with(".yaml")) {
        return Err(Error::invalid(
            "expected a workflow filename such as release.yml.",
        ));
    }
    if !plain(environment) {
        return Err(Error::invalid("expected a GitHub environment name."));
    }
    Ok(())
}

/// The JSON body of a successful response, or an error that carries crates.io's own explanation.
fn body(response: Response, operation: &str) -> Result<Value> {
    let status = response.status();
    let value: Option<Value> = response.json().ok();
    if status.is_success() {
        return value.ok_or_else(|| Error::invalid(format!("{operation} returned invalid JSON")));
    }
    let details = value
        .as_ref()
        .and_then(|value| value["errors"].as_array())
        .map(|errors| {
            errors
                .iter()
                .filter_map(|error| error["detail"].as_str())
                .collect::<Vec<_>>()
                .join("; ")
        })
        .filter(|details| !details.is_empty());
    let hint = match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            " The token needs the trusted-publishing scope."
        }
        StatusCode::NOT_FOUND => " The crate must exist, so reserve its name with rcr reserve.",
        _ => "",
    };
    Err(Error::invalid(match details {
        Some(details) => format!("{operation} failed with HTTP {status}: {details}.{hint}"),
        None => format!("{operation} failed with HTTP {status}.{hint}"),
    }))
}

fn transport_error(error: reqwest::Error) -> Error {
    Error::from(std::io::Error::other(error.without_url())).context("crates.io request failed")
}

/// The token from `file`, or from `CRATES_IO_TOKEN`, or from `~/.config/crates-io/token`.
pub fn read_token(file: Option<&Path>, env: &impl Fn(&str) -> Option<String>) -> Result<String> {
    let default;
    let path = match file {
        Some(path) => Some(path),
        None => {
            if let Some(token) = env("CRATES_IO_TOKEN").filter(|token| !token.trim().is_empty()) {
                return Ok(token.trim().to_owned());
            }
            default = env("HOME")
                .or_else(|| env("USERPROFILE"))
                .filter(|home| !home.is_empty())
                .map(|home| Path::new(&home).join(".config/crates-io/token"));
            default.as_deref()
        }
    };
    let missing = || {
        Error::invalid(
            "no crates.io token: set CRATES_IO_TOKEN, or pass --token-file, or save one in ~/.config/crates-io/token. Create it with the trusted-publishing scope at https://crates.io/settings/tokens/new.",
        )
    };
    let path = path.ok_or_else(missing)?;
    match std::fs::read_to_string(path) {
        Ok(token) if !token.trim().is_empty() => Ok(token.trim().to_owned()),
        Ok(_) => Err(Error::invalid(format!(
            "the crates.io token file {} is empty",
            path.display()
        ))),
        Err(error) if file.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
            Err(missing())
        }
        Err(error) => Err(Error::from(error).context(format!(
            "cannot read the crates.io token file {}",
            path.display()
        ))),
    }
}

/// The `CRATES_IO_TOKEN` variable or the saved token file, or `None` when there is neither. A saved
/// file that is empty or unreadable is an error rather than a reason to use another login.
pub(crate) fn saved_token(env: &impl Fn(&str) -> Option<String>) -> Result<Option<String>> {
    let variable = env("CRATES_IO_TOKEN").is_some_and(|token| !token.trim().is_empty());
    let file = env("HOME")
        .or_else(|| env("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(|home| Path::new(&home).join(".config/crates-io/token"));
    let saved = match file {
        Some(file) => file.try_exists()?,
        None => false,
    };
    if variable || saved {
        read_token(None, env).map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    struct Request {
        method: String,
        path: String,
        headers: BTreeMap<String, String>,
        body: String,
    }

    /// A loopback crates.io that answers each request with the next scripted reply.
    struct Server {
        endpoint: String,
        worker: JoinHandle<Vec<Request>>,
    }

    impl Server {
        fn start(replies: Vec<(u16, Value)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let worker = thread::spawn(move || {
                let mut requests = Vec::new();
                for (status, body) in replies {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(_) => {
                                assert!(Instant::now() < deadline, "simulator timed out");
                                thread::sleep(Duration::from_millis(5));
                            }
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    requests.push(read_request(&mut stream));
                    let body = serde_json::to_vec(&body).unwrap();
                    write!(
                        stream,
                        "HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(&body).unwrap();
                }
                requests
            });
            Self { endpoint, worker }
        }

        fn finish(self) -> Vec<Request> {
            self.worker.join().unwrap()
        }
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Request {
        let mut bytes = Vec::new();
        let header_end = loop {
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
            let mut chunk = [0; 4096];
            let read = stream.read(&mut chunk).unwrap();
            assert_ne!(read, 0, "unexpected end of HTTP request");
            bytes.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap().split_whitespace();
        let method = first.next().unwrap().to_owned();
        let path = first.next().unwrap().to_owned();
        let headers: BTreeMap<String, String> = lines
            .filter_map(|line| {
                line.split_once(':')
                    .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect();
        let length: usize = headers
            .get("content-length")
            .map_or(0, |length| length.parse().unwrap());
        while bytes.len() < header_end + length {
            let mut chunk = [0; 4096];
            let read = stream.read(&mut chunk).unwrap();
            assert_ne!(read, 0, "unexpected end of HTTP body");
            bytes.extend_from_slice(&chunk[..read]);
        }
        Request {
            method,
            path,
            headers,
            body: String::from_utf8(bytes[header_end..header_end + length].to_vec()).unwrap(),
        }
    }

    fn configuration(id: u64, workflow: &str, environment: Option<&str>) -> Value {
        json!({
            "id": id, "crate": "widget", "repository_owner": "dblock",
            "repository_name": "widget", "workflow_filename": workflow, "environment": environment,
        })
    }

    #[test]
    fn list_reads_the_crates_publishers_with_the_token() -> Result {
        let server = Server::start(vec![(
            200,
            json!({"github_configs": [configuration(7, "release.yml", Some("release")), configuration(8, "ci.yml", None)]}),
        )]);
        let publishers = TrustedPublishers::with_endpoint(&server.endpoint, "secret-token")?;
        let found = publishers.list("widget")?;
        assert_eq!(
            found,
            [
                TrustedPublisher {
                    id: 7,
                    repository: "dblock/widget".into(),
                    workflow: "release.yml".into(),
                    environment: Some("release".into()),
                },
                TrustedPublisher {
                    id: 8,
                    repository: "dblock/widget".into(),
                    workflow: "ci.yml".into(),
                    environment: None,
                },
            ]
        );
        let requests = server.finish();
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].path,
            "/api/v1/trusted_publishing/github_configs?crate=widget"
        );
        assert_eq!(requests[0].headers["authorization"], "secret-token");
        Ok(())
    }

    #[test]
    fn add_creates_the_publisher_once_and_reuses_an_existing_one() -> Result {
        let server = Server::start(vec![
            (200, json!({"github_configs": []})),
            (201, json!({})),
            (
                200,
                json!({"github_configs": [configuration(9, "release.yml", Some("release"))]}),
            ),
            (
                200,
                json!({"github_configs": [configuration(9, "release.yml", Some("release"))]}),
            ),
        ]);
        let publishers = TrustedPublishers::with_endpoint(&server.endpoint, "secret-token")?;
        let first = publishers.add("widget", "dblock/widget", "release.yml", "release")?;
        assert!(first.created);
        assert_eq!(first.publisher.id, 9);
        let second = publishers.add("widget", "dblock/widget", "release.yml", "release")?;
        assert!(!second.created);
        assert_eq!(second.publisher.id, 9);
        let requests = server.finish();
        assert_eq!(requests.len(), 4, "the second add lists and posts nothing");
        assert_eq!(requests[1].method, "POST");
        let sent: Value = serde_json::from_str(&requests[1].body).unwrap();
        assert_eq!(
            sent,
            json!({"github_config": {
                "crate": "widget", "repository_owner": "dblock", "repository_name": "widget",
                "workflow_filename": "release.yml", "environment": "release",
            }})
        );
        Ok(())
    }

    #[test]
    fn a_publisher_for_another_workflow_or_environment_is_not_the_requested_one() -> Result {
        let server = Server::start(vec![
            (
                200,
                json!({"github_configs": [configuration(1, "ci.yml", Some("release")), configuration(2, "release.yml", None)]}),
            ),
            (201, json!({})),
            (
                200,
                json!({"github_configs": [configuration(3, "release.yml", Some("release"))]}),
            ),
        ]);
        let publishers = TrustedPublishers::with_endpoint(&server.endpoint, "secret-token")?;
        let added = publishers.add("widget", "dblock/widget", "release.yml", "release")?;
        assert!(added.created);
        assert_eq!(server.finish().len(), 3);
        Ok(())
    }

    #[test]
    fn failures_carry_crates_ios_reason_and_what_to_do_without_the_token() -> Result {
        let server = Server::start(vec![
            (
                403,
                json!({"errors": [{"detail": "this token does not have the trusted-publishing scope"}]}),
            ),
            (404, json!({"errors": [{"detail": "crate not found"}]})),
            (500, json!({})),
        ]);
        let publishers = TrustedPublishers::with_endpoint(&server.endpoint, "secret-token")?;
        let message = publishers.list("widget").unwrap_err().to_string();
        assert!(message.contains("HTTP 403"), "{message}");
        assert!(message.contains("trusted-publishing scope"), "{message}");
        assert!(message.contains("trusted-publishing scope"), "{message}");
        assert!(!message.contains("secret-token"));
        let message = publishers.list("widget").unwrap_err().to_string();
        assert!(message.contains("crate not found"), "{message}");
        assert!(message.contains("rcr reserve"), "{message}");
        let message = publishers.list("widget").unwrap_err().to_string();
        assert!(message.contains("HTTP 500"), "{message}");
        server.finish();
        Ok(())
    }

    #[test]
    fn only_a_bare_loopback_endpoint_and_a_valid_token_are_accepted() {
        assert!(TrustedPublishers::with_endpoint("https://crates.io", "token").is_err());
        assert!(TrustedPublishers::with_endpoint("http://127.0.0.1:1/path", "token").is_err());
        assert!(TrustedPublishers::with_endpoint("http://127.0.0.1:1", "bad\ntoken").is_err());
    }

    #[test]
    fn the_token_comes_from_a_file_then_the_environment_then_the_home_file() -> Result {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("token");
        std::fs::write(&file, "from-file\n")?;
        let none = |_: &str| None;
        assert_eq!(read_token(Some(&file), &none)?, "from-file");
        let environment = |key: &str| (key == "CRATES_IO_TOKEN").then(|| " from-env ".to_owned());
        assert_eq!(read_token(None, &environment)?, "from-env");
        assert_eq!(read_token(Some(&file), &environment)?, "from-file");
        let home = directory.path().join("home");
        std::fs::create_dir_all(home.join(".config/crates-io"))?;
        std::fs::write(home.join(".config/crates-io/token"), "from-home\n")?;
        let home = home.to_string_lossy().into_owned();
        let at_home = |key: &str| (key == "HOME").then(|| home.clone());
        assert_eq!(read_token(None, &at_home)?, "from-home");
        let message = read_token(None, &none).unwrap_err().to_string();
        assert!(message.contains("CRATES_IO_TOKEN"), "{message}");
        let empty = directory.path().join("empty");
        std::fs::write(&empty, "\n")?;
        assert!(
            read_token(Some(&empty), &none)
                .unwrap_err()
                .to_string()
                .contains("empty")
        );
        assert!(read_token(Some(&directory.path().join("missing")), &none).is_err());
        Ok(())
    }

    #[test]
    fn the_command_defaults_to_the_manifests_crate_and_the_remotes_repository() -> Result {
        use clap::Parser;
        let project = crate::testing::GitProject::cargo_library()?;
        let root = project.root();
        crate::command::run(
            root,
            "git",
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:dblock/widget.git",
            ],
        )?;
        let token = project.temporary_directory().join("token");
        std::fs::write(&token, "secret-token\n")?;
        let created = configuration(5, "release.yml", Some("release"));
        let server = Server::start(vec![
            (200, json!({"github_configs": []})),
            (201, json!({})),
            (200, json!({"github_configs": [created.clone()]})),
            (200, json!({"github_configs": [created]})),
        ]);
        // A fixed environment, so that the repository comes from the remote and not from the Actions
        // run that executes this test.
        let none = |_: &str| None;
        let configuration = crate::cli::Configuration::load(root, None)?;
        let run = |action: &str| -> Result<Value> {
            let cli = crate::cli::Cli::try_parse_from([
                "rcr",
                "trust",
                action,
                "--token-file",
                &token.to_string_lossy(),
            ])
            .unwrap();
            let crate::cli::Command::Trust { action, args } = &cli.command else {
                unreachable!()
            };
            crate::cli::trust_command(
                root,
                &configuration,
                action.as_ref(),
                args,
                Some(&server.endpoint),
                &none,
            )
        };
        let added = run("add")?;
        assert_eq!(added["created"], true);
        assert_eq!(added["publisher"]["repository"], "dblock/widget");
        assert_eq!(added["publisher"]["environment"], "release");
        let listed = run("list")?;
        assert_eq!(listed["publishers"].as_array().unwrap().len(), 1);
        assert!(!added.to_string().contains("secret-token"));
        let requests = server.finish();
        let name = added["crate"].as_str().unwrap();
        assert!(
            requests[0].path.ends_with(&format!("crate={name}")),
            "{}",
            requests[0].path
        );
        assert_eq!(requests[1].method, "POST");
        assert_eq!(requests[3].method, "GET");
        Ok(())
    }

    #[test]
    fn an_added_publisher_that_the_listing_lacks_is_an_error() -> Result {
        let server = Server::start(vec![
            (200, json!({"github_configs": []})),
            (201, json!({})),
            (200, json!({"github_configs": []})),
        ]);
        let publishers = TrustedPublishers::with_endpoint(&server.endpoint, "secret-token")?;
        let message = publishers
            .add("widget", "dblock/widget", "release.yml", "release")
            .unwrap_err()
            .to_string();
        assert!(message.contains("does not list it"), "{message}");
        server.finish();
        Ok(())
    }

    #[test]
    fn the_home_file_is_found_through_the_windows_profile_variable() -> Result {
        let directory = tempfile::tempdir()?;
        std::fs::create_dir_all(directory.path().join(".config/crates-io"))?;
        std::fs::write(
            directory.path().join(".config/crates-io/token"),
            "from-profile\n",
        )?;
        let profile = directory.path().to_string_lossy().into_owned();
        let environment = |key: &str| (key == "USERPROFILE").then(|| profile.clone());
        assert_eq!(read_token(None, &environment)?, "from-profile");
        Ok(())
    }

    #[test]
    fn only_a_missing_token_leaves_cargo_to_its_own_login() -> Result {
        let home = tempfile::tempdir()?;
        let root = home.path().to_str().unwrap().to_owned();
        let env = |variable: &'static str| {
            let root = root.clone();
            move |key: &str| match key {
                "HOME" => Some(root.clone()),
                "CRATES_IO_TOKEN" => Some(variable.to_owned()),
                _ => None,
            }
        };
        assert_eq!(saved_token(&env(""))?, None);
        assert_eq!(saved_token(&env("variable"))?.as_deref(), Some("variable"));
        std::fs::create_dir_all(home.path().join(".config/crates-io"))?;
        std::fs::write(home.path().join(".config/crates-io/token"), "\n")?;
        assert!(saved_token(&env("")).is_err());
        std::fs::write(home.path().join(".config/crates-io/token"), "saved\n")?;
        assert_eq!(saved_token(&env(""))?.as_deref(), Some("saved"));
        Ok(())
    }
}
