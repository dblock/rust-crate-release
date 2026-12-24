//! A repository of one registry that speaks the OCI distribution protocol.
//!
//! [`Registry`] is what publishing needs from a repository, so a test or a registry with its own
//! protocol can stand in. [`HttpRegistry`] is the standard HTTP implementation. It logs in the way
//! every registry's `docker login` does: a request that gets a `401` with a `WWW-Authenticate`
//! challenge fetches a token from the realm the challenge names, with the configured credentials,
//! and repeats the request with it. Registries differ only in their host, repository, and
//! credentials, so one client serves GitHub, Docker Hub, and Azure.
//!
//! Like the other providers, it never retries: a failed request leaves the registry in a state
//! that the next run reconciles by reading it.

use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, LOCATION, WWW_AUTHENTICATE};
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;

use super::archive::{Blob, Document, INDEX_TYPE, MANIFEST_TYPE};
use crate::{Error, Result};

/// A user name and a password or token for a registry.
#[derive(Clone)]
pub struct Credentials {
    username: String,
    password: String,
}

impl Credentials {
    #[must_use]
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Credentials([REDACTED])")
    }
}

/// The HTTPS origin of the registry at `host`, such as `ghcr.io`.
///
/// # Errors
///
/// Returns an error unless `host` is a plain host name with an optional port.
pub fn validate_host(host: &str) -> Result<Url> {
    if host.contains(['/', '?', '#', '@', ' ']) {
        return Err(Error::invalid(format!("{host} is not a registry host")));
    }
    Url::parse(&format!("https://{host}/"))
        .ok()
        .filter(|url| url.host_str().is_some() && url.username().is_empty())
        .filter(|url| url.path() == "/" && url.query().is_none() && url.fragment().is_none())
        .ok_or_else(|| Error::invalid(format!("{host} is not a registry host")))
}

/// Checks a repository name: lowercase letters, digits, and `.`, `_`, `-`, in parts separated by
/// `/`.
///
/// # Errors
///
/// Returns an error naming the repository when it isn't one.
pub fn validate_repository(repository: &str) -> Result {
    let valid = !repository.is_empty()
        && repository.split('/').all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'_' | b'-')
                })
        });
    if valid {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "{repository} is not a repository name: use lowercase letters, digits, and . _ - in parts separated by /"
        )))
    }
}

/// What publishing needs from one repository.
pub trait Registry: Send + Sync {
    /// The repository's tags, empty when it doesn't exist yet.
    fn tags(&self) -> Result<Vec<String>>;
    /// Whether the repository holds the blob with `digest`.
    fn has_blob(&self, digest: &str) -> Result<bool>;
    /// Stores `blob` and checks that the repository then holds it.
    fn put_blob(&self, blob: &Blob) -> Result;
    /// The digest of the manifest or index at `reference`, a tag or a digest, if there is one.
    fn manifest_digest(&self, reference: &str) -> Result<Option<String>>;
    /// Stores `document` at `reference` and checks the digest the repository reports for it.
    fn put_manifest(&self, reference: &str, document: &Document) -> Result;
}

enum Authorization {
    Bearer(String),
    Basic,
}

/// A repository reached over HTTP.
pub struct HttpRegistry {
    origin: Url,
    repository: String,
    credentials: Option<Credentials>,
    client: Client,
    authorization: Mutex<Option<Authorization>>,
    read_only: bool,
    test_server: bool,
}

#[derive(Deserialize)]
struct TokenResponse {
    token: Option<String>,
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct TagList {
    tags: Option<Vec<String>>,
}

impl HttpRegistry {
    /// The repository `repository` of the registry at `host`, such as `ghcr.io`, over HTTPS.
    ///
    /// # Errors
    ///
    /// Returns an error when the host or repository name is invalid or the client can't start.
    pub fn new(host: &str, repository: &str, credentials: Option<Credentials>) -> Result<Self> {
        Self::build(validate_host(host)?, repository, credentials, false)
    }

    /// A repository on a loopback server, for tests.
    ///
    /// # Errors
    ///
    /// Returns an error unless `origin` is a plain loopback origin.
    pub fn for_test_server(
        origin: &str,
        repository: &str,
        credentials: Option<Credentials>,
    ) -> Result<Self> {
        let origin = Url::parse(origin)
            .ok()
            .filter(crate::http::is_loopback_origin)
            .ok_or_else(|| Error::invalid("a test registry must be a loopback origin"))?;
        Self::build(origin, repository, credentials, true)
    }

    fn build(
        origin: Url,
        repository: &str,
        credentials: Option<Credentials>,
        test_server: bool,
    ) -> Result<Self> {
        validate_repository(repository)?;
        let client = Client::builder()
            .user_agent("rust-crate-release")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .https_only(!test_server)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(1800))
            .build()
            .map_err(|_| Error::invalid("container registry HTTP client initialization failed"))?;
        Ok(Self {
            origin,
            repository: repository.to_owned(),
            credentials,
            client,
            authorization: Mutex::new(None),
            read_only: false,
            test_server,
        })
    }

    /// Asks only for read access when it logs in.
    ///
    /// A public repository can then be read without credentials. A release always asks for push access too, so that a
    /// registry such as `ghcr.io` refuses a missing login before anything is published.
    #[must_use]
    pub(crate) fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    fn url(&self, path: &str) -> Result<Url> {
        self.origin
            .join(&format!("v2/{}/{path}", self.repository))
            .map_err(|_| Error::invalid("registry URL is invalid"))
    }

    /// Resolves a `Location` or `Link` the registry returned, which must stay on its origin so a
    /// credential never goes elsewhere.
    fn same_origin(&self, location: &str) -> Result<Url> {
        let url = self
            .origin
            .join(location)
            .map_err(|_| Error::invalid("the registry returned an invalid location"))?;
        if url.origin() != self.origin.origin() {
            return Err(Error::invalid(
                "the registry returned a location on another origin",
            ));
        }
        Ok(url)
    }

    fn attach(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        let guard = self
            .authorization
            .lock()
            .map_err(|_| Error::invalid("registry authorization state is unavailable"))?;
        Ok(match (&*guard, &self.credentials) {
            (Some(Authorization::Bearer(token)), _) => {
                let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| Error::invalid("the registry token is invalid"))?;
                header.set_sensitive(true);
                request.header(AUTHORIZATION, header)
            }
            (Some(Authorization::Basic), Some(credentials)) => {
                request.basic_auth(&credentials.username, Some(&credentials.password))
            }
            _ => request,
        })
    }

    fn send(
        &self,
        method: &Method,
        url: &Url,
        content_type: Option<&str>,
        accept: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<Response> {
        let build = || -> Result<RequestBuilder> {
            let mut request = self.attach(self.client.request(method.clone(), url.clone()))?;
            if let Some(content_type) = content_type {
                request = request.header(CONTENT_TYPE, content_type);
            }
            if let Some(accept) = accept {
                request = request.header(reqwest::header::ACCEPT, accept);
            }
            Ok(match body {
                Some(body) => request.body(body.to_vec()),
                None => request,
            })
        };
        let first = send(build()?)?;
        if first.status() != StatusCode::UNAUTHORIZED {
            return Ok(first);
        }
        let challenge = first
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| Error::invalid("the registry refused the request without a challenge"))?
            .to_owned();
        self.authenticate(&challenge)?;
        send(build()?)
    }

    fn authenticate(&self, challenge: &str) -> Result {
        let (scheme, parameters) = challenge.split_once(' ').unwrap_or((challenge, ""));
        let authorization = if scheme.eq_ignore_ascii_case("basic") {
            if self.credentials.is_none() {
                return Err(Error::invalid("the registry requires credentials"));
            }
            Authorization::Basic
        } else if scheme.eq_ignore_ascii_case("bearer") {
            let realm = parameter(parameters, "realm")
                .ok_or_else(|| Error::invalid("the registry's challenge names no realm"))?;
            let mut url = Url::parse(&realm)
                .map_err(|_| Error::invalid("the registry's token realm is invalid"))?;
            if url.scheme() != "https" && !self.test_server {
                return Err(Error::invalid("the registry's token realm isn't HTTPS"));
            }
            {
                let mut query = url.query_pairs_mut();
                if let Some(service) = parameter(parameters, "service") {
                    query.append_pair("service", &service);
                }
                query.append_pair(
                    "scope",
                    &format!(
                        "repository:{}:{}",
                        self.repository,
                        if self.read_only { "pull" } else { "pull,push" }
                    ),
                );
            }
            let mut request = self.client.get(url);
            if let Some(credentials) = &self.credentials {
                request = request.basic_auth(&credentials.username, Some(&credentials.password));
            }
            let response = send(request)?;
            if response.status() != StatusCode::OK {
                return Err(status_error(&response, "registry token request"));
            }
            let token: TokenResponse = response
                .json()
                .map_err(|_| Error::invalid("the registry's token response is invalid"))?;
            let token = token
                .token
                .or(token.access_token)
                .filter(|token| !token.is_empty())
                .ok_or_else(|| Error::invalid("the registry's token response holds no token"))?;
            Authorization::Bearer(token)
        } else {
            return Err(Error::invalid(
                "the registry's challenge is neither Bearer nor Basic",
            ));
        };
        *self
            .authorization
            .lock()
            .map_err(|_| Error::invalid("registry authorization state is unavailable"))? =
            Some(authorization);
        Ok(())
    }
}

/// The value of `name` in a challenge's `key="value"` list.
fn parameter(parameters: &str, name: &str) -> Option<String> {
    let start = parameters.find(&format!("{name}=\""))? + name.len() + 2;
    let end = parameters[start..].find('"')?;
    Some(parameters[start..start + end].to_owned())
}

fn send(request: RequestBuilder) -> Result<Response> {
    request.send().map_err(|error| {
        let _ = error.without_url();
        Error::invalid(
            "container registry request failed; read the registry's state before retrying",
        )
    })
}

fn status_error(response: &Response, operation: &str) -> Error {
    Error::invalid(format!(
        "{operation} failed with HTTP {}",
        response.status().as_u16()
    ))
}

impl Registry for HttpRegistry {
    fn tags(&self) -> Result<Vec<String>> {
        let mut tags = Vec::new();
        let mut next = Some(self.url("tags/list?n=1000")?);
        for _ in 0..100 {
            let Some(url) = next.take() else { break };
            let response = self.send(&Method::GET, &url, None, None, None)?;
            match response.status() {
                StatusCode::NOT_FOUND => return Ok(tags),
                StatusCode::OK => {}
                _ => return Err(status_error(&response, "registry tag listing")),
            }
            next = response
                .headers()
                .get("link")
                .and_then(|value| value.to_str().ok())
                .and_then(|link| link.split_once('<')?.1.split_once('>'))
                .map(|(location, _)| self.same_origin(location))
                .transpose()?;
            let page: TagList = response
                .json()
                .map_err(|_| Error::invalid("the registry's tag list is invalid"))?;
            tags.extend(page.tags.unwrap_or_default());
        }
        if next.is_some() {
            return Err(Error::invalid("the registry's tag list has too many pages"));
        }
        Ok(tags)
    }

    fn has_blob(&self, digest: &str) -> Result<bool> {
        let url = self.url(&format!("blobs/{digest}"))?;
        let response = self.send(&Method::HEAD, &url, None, None, None)?;
        match response.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(status_error(&response, "registry blob lookup")),
        }
    }

    fn put_blob(&self, blob: &Blob) -> Result {
        let start = self.url("blobs/uploads/")?;
        let response = self.send(&Method::POST, &start, None, None, None)?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(status_error(&response, "registry blob upload start"));
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| Error::invalid("the registry's upload response has no location"))?;
        let mut upload = self.same_origin(location)?;
        upload.query_pairs_mut().append_pair("digest", &blob.digest);
        let response = self.send(
            &Method::PUT,
            &upload,
            Some("application/octet-stream"),
            None,
            Some(&blob.bytes),
        )?;
        if response.status() != StatusCode::CREATED {
            return Err(status_error(&response, "registry blob upload"));
        }
        if !self.has_blob(&blob.digest)? {
            return Err(Error::invalid(
                "the registry doesn't hold a blob it accepted; read its state before retrying",
            ));
        }
        Ok(())
    }

    fn manifest_digest(&self, reference: &str) -> Result<Option<String>> {
        let url = self.url(&format!("manifests/{reference}"))?;
        // Registries answer a lookup only for the types the client accepts, and a tag may hold a
        // Docker manifest that an earlier release or another tool pushed.
        let accept = format!(
            "{MANIFEST_TYPE}, {INDEX_TYPE}, \
             application/vnd.docker.distribution.manifest.v2+json, \
             application/vnd.docker.distribution.manifest.list.v2+json"
        );
        let response = self.send(&Method::HEAD, &url, None, Some(&accept), None)?;
        match response.status() {
            StatusCode::OK => response
                .headers()
                .get("docker-content-digest")
                .and_then(|value| value.to_str().ok())
                .map(|digest| Some(digest.to_owned()))
                .ok_or_else(|| Error::invalid("the registry reports no manifest digest")),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(status_error(&response, "registry manifest lookup")),
        }
    }

    fn put_manifest(&self, reference: &str, document: &Document) -> Result {
        let url = self.url(&format!("manifests/{reference}"))?;
        let response = self.send(
            &Method::PUT,
            &url,
            Some(document.media_type),
            None,
            Some(&document.bytes),
        )?;
        if response.status() != StatusCode::CREATED {
            return Err(status_error(&response, "registry manifest upload"));
        }
        if let Some(reported) = response
            .headers()
            .get("docker-content-digest")
            .and_then(|value| value.to_str().ok())
            && reported != document.digest
        {
            return Err(Error::invalid(format!(
                "the registry stored {reference} as {reported}, not {}",
                document.digest
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    use semver::Version;

    use super::*;
    use crate::container::archive::{digest, read};
    use crate::container::{Action, publish};

    #[derive(Default)]
    struct State {
        blobs: BTreeMap<String, Vec<u8>>,
        manifests: BTreeMap<String, (String, String)>,
        log: Vec<String>,
        token_authorization: Vec<Option<String>>,
        require_token: bool,
        foreign_location: bool,
        wrong_digest: bool,
        /// The token the server accepts and issues.
        token: String,
        /// Answers a challenge with Basic instead of Bearer.
        basic: bool,
        /// Gives each page of a tag listing one tag, linked to the next.
        paginate: bool,
        fail_tags: bool,
        location_query: bool,
        /// The Authorization of every request that wasn't for a token, by path.
        authorizations: Vec<(String, Option<String>)>,
    }

    struct Server {
        endpoint: String,
        state: Arc<Mutex<State>>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl Server {
        fn new(configure: impl FnOnce(&mut State)) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
            let endpoint = format!("http://{}", listener.local_addr().expect("address"));
            let mut state = State {
                token: "secret".to_owned(),
                ..State::default()
            };
            configure(&mut state);
            let state = Arc::new(Mutex::new(state));
            let stop = Arc::new(AtomicBool::new(false));
            let (worker_state, worker_stop, base) =
                (Arc::clone(&state), Arc::clone(&stop), endpoint.clone());
            let worker = thread::spawn(move || {
                for stream in listener.incoming() {
                    if worker_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(mut stream) = stream {
                        handle(&mut stream, &worker_state, &base);
                    }
                }
            });
            Self {
                endpoint,
                state,
                stop,
                worker: Some(worker),
            }
        }

        fn registry(&self, credentials: Option<Credentials>) -> HttpRegistry {
            HttpRegistry::for_test_server(
                &format!("{}/", self.endpoint),
                "owner/image",
                credentials,
            )
            .expect("a test registry")
        }

        fn log(&self) -> Vec<String> {
            self.state.lock().expect("lock").log.clone()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.endpoint.trim_start_matches("http://"));
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    fn handle(stream: &mut TcpStream, state: &Mutex<State>, base: &str) {
        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 8192];
        let end = loop {
            let Ok(read) = stream.read(&mut chunk) else {
                return;
            };
            if read == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
        let mut lines = head.lines();
        let mut request = lines.next().unwrap_or_default().split(' ');
        let (method, target) = (
            request.next().unwrap_or_default().to_owned(),
            request.next().unwrap_or_default().to_owned(),
        );
        let header = |name: &str| {
            lines.clone().find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case(name).then(|| value.to_owned())
            })
        };
        let length: usize = header("content-length")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        while buffer.len() < end + length {
            let Ok(read) = stream.read(&mut chunk) else {
                return;
            };
            if read == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body = buffer[end..end + length].to_vec();
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let mut state = state.lock().expect("lock");
        state.log.push(format!("{method} {path}"));
        let authorization = header("authorization");
        let reply = |status: &str, headers: &[(&str, String)], body: &[u8]| {
            let mut text = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n",
                body.len()
            );
            for (name, value) in headers {
                text.push_str(&format!("{name}: {value}\r\n"));
            }
            text.push_str("\r\n");
            let mut bytes = text.into_bytes();
            if method != "HEAD" {
                bytes.extend_from_slice(body);
            }
            bytes
        };
        let response = if path == "/token" {
            state.token_authorization.push(authorization);
            state.log.push(format!(
                "scope {}",
                query
                    .split('&')
                    .find(|pair| pair.starts_with("scope="))
                    .unwrap_or("")
            ));
            reply(
                "200 OK",
                &[],
                format!("{{\"token\":\"{}\"}}", state.token).as_bytes(),
            )
        } else if state.require_token && {
            let accepted = if state.basic {
                authorization
                    .as_deref()
                    .is_some_and(|value| value.starts_with("Basic "))
            } else {
                authorization.as_deref() == Some(&format!("Bearer {}", state.token))
            };
            state
                .authorizations
                .push((path.to_owned(), authorization.clone()));
            !accepted
        } {
            let challenge = if state.basic {
                "Basic realm=\"fake\"".to_owned()
            } else {
                format!("Bearer realm=\"{base}/token\",service=\"fake\"")
            };
            reply("401 Unauthorized", &[("WWW-Authenticate", challenge)], b"")
        } else if path == "/v2/owner/image/tags/list" && state.fail_tags {
            reply("500 Internal Server Error", &[], b"")
        } else if path == "/v2/owner/image/tags/list" && state.paginate {
            let tags: Vec<&String> = state
                .manifests
                .keys()
                .filter(|key| !key.starts_with("sha256:"))
                .collect();
            let last = query.split('&').find_map(|pair| pair.strip_prefix("last="));
            let position = last.map_or(0, |last| {
                tags.iter()
                    .position(|tag| tag.as_str() == last)
                    .map_or(0, |at| at + 1)
            });
            let link = tags.get(position + 1).map(|_| {
                (
                    "Link",
                    format!(
                        "</v2/owner/image/tags/list?n=1000&last={}>; rel=\"next\"",
                        tags[position]
                    ),
                )
            });
            let headers: Vec<(&str, String)> = link.into_iter().collect();
            reply(
                "200 OK",
                &headers,
                serde_json::json!({"name": "owner/image", "tags": tags.get(position).into_iter().collect::<Vec<_>>()})
                    .to_string()
                    .as_bytes(),
            )
        } else if path == "/v2/owner/image/tags/list" {
            let tags: Vec<&String> = state
                .manifests
                .keys()
                .filter(|key| !key.starts_with("sha256:"))
                .collect();
            if tags.is_empty() {
                reply("404 Not Found", &[], b"")
            } else {
                reply(
                    "200 OK",
                    &[],
                    serde_json::json!({"name": "owner/image", "tags": tags})
                        .to_string()
                        .as_bytes(),
                )
            }
        } else if let Some(digest) = path.strip_prefix("/v2/owner/image/blobs/sha256:") {
            let known = state.blobs.contains_key(&format!("sha256:{digest}"));
            reply(if known { "200 OK" } else { "404 Not Found" }, &[], b"")
        } else if path == "/v2/owner/image/blobs/uploads/" {
            let location = if state.foreign_location {
                "http://127.0.0.2:1/elsewhere".to_owned()
            } else if state.location_query {
                "/v2/owner/image/blobs/uploads/1?_state=abc".to_owned()
            } else {
                "/v2/owner/image/blobs/uploads/1".to_owned()
            };
            reply("202 Accepted", &[("Location", location)], b"")
        } else if path == "/v2/owner/image/blobs/uploads/1" {
            let wanted = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("digest="))
                .unwrap_or("")
                .replace("%3A", ":");
            if digest(&body) == wanted {
                state.blobs.insert(wanted, body);
                reply("201 Created", &[], b"")
            } else {
                reply("400 Bad Request", &[], b"")
            }
        } else if let Some(reference) = path.strip_prefix("/v2/owner/image/manifests/") {
            if method == "PUT" {
                let stored = digest(&body);
                let media = header("content-type").unwrap_or_default();
                state
                    .manifests
                    .insert(reference.to_owned(), (stored.clone(), media));
                state
                    .manifests
                    .insert(stored.clone(), (stored.clone(), String::new()));
                let reported = if state.wrong_digest {
                    "sha256:wrong".to_owned()
                } else {
                    stored
                };
                reply("201 Created", &[("Docker-Content-Digest", reported)], b"")
            } else if let Some((stored, _)) = state.manifests.get(reference) {
                reply("200 OK", &[("Docker-Content-Digest", stored.clone())], b"")
            } else {
                reply("404 Not Found", &[], b"")
            }
        } else {
            reply("404 Not Found", &[], b"")
        };
        let _ = stream.write_all(&response);
    }

    fn images() -> Vec<crate::container::archive::Image> {
        ["amd64", "arm64"]
            .map(|arch| {
                read(&crate::container::archive::tests::archive(
                    arch,
                    &[b"shared", arch.as_bytes()],
                    true,
                ))
                .expect("reads")
            })
            .to_vec()
    }

    fn version(text: &str) -> Version {
        Version::parse(text).expect("a version")
    }

    #[test]
    fn a_release_publishes_through_a_token_login_that_sends_credentials_only_to_the_realm() {
        let server = Server::new(|state| state.require_token = true);
        let registry = server.registry(Some(Credentials::new("actor", "secret-password")));
        let published = publish(&registry, &images(), &version("1.2.3"))
            .expect("publishes")
            .expect("tags");
        assert!(
            published
                .tags
                .iter()
                .all(|(_, action)| *action == Action::Pushed)
        );
        let state = server.state.lock().expect("lock");
        assert_eq!(
            state.token_authorization.len(),
            1,
            "one login for the whole run"
        );
        assert!(
            state.token_authorization[0]
                .as_deref()
                .is_some_and(|value| value.starts_with("Basic "))
        );
        assert_eq!(state.blobs.len(), 5);
        assert!(
            ["1.2.3", "1.2", "latest"]
                .iter()
                .all(|tag| state.manifests[*tag].0 == published.digest)
        );
        assert_eq!(
            state.manifests["latest"].1,
            "application/vnd.oci.image.index.v1+json"
        );
        assert!(
            state
                .log
                .iter()
                .any(|line| line.contains("scope=repository%3Aowner%2Fimage%3Apull%2Cpush")),
            "{:?}",
            state.log
        );
    }

    #[test]
    fn a_read_only_login_asks_only_for_pull() {
        for credentials in [None, Some(Credentials::new("octocat", "secret"))] {
            let server = Server::new(|state| state.require_token = true);
            let registry = server.registry(credentials).read_only();
            assert_eq!(registry.manifest_digest("1.2.3").expect("a lookup"), None);
            let log = server.log();
            assert!(
                log.iter()
                    .any(|line| line == "scope scope=repository%3Aowner%2Fimage%3Apull"),
                "{log:?}"
            );
        }
    }

    #[test]
    fn an_anonymous_login_asks_for_a_token_without_credentials() {
        let server = Server::new(|state| state.require_token = true);
        let registry = server.registry(None);
        assert_eq!(registry.tags().expect("tags"), Vec::<String>::new());
        assert_eq!(
            server.state.lock().expect("lock").token_authorization,
            [None]
        );
    }

    #[test]
    fn a_rerun_only_reads_the_registry() {
        let server = Server::new(|_| {});
        let registry = server.registry(None);
        publish(&registry, &images(), &version("1.2.3")).expect("publishes");
        let before = server.log().len();
        let again = publish(&registry, &images(), &version("1.2.3"))
            .expect("publishes")
            .expect("tags");
        assert!(
            again
                .tags
                .iter()
                .all(|(_, action)| *action == Action::Reused)
        );
        let log = server.log();
        assert!(
            log[before..]
                .iter()
                .all(|line| !line.starts_with("PUT") && !line.starts_with("POST")),
            "{log:?}"
        );
    }

    #[test]
    fn an_upload_location_on_another_origin_is_refused() {
        let server = Server::new(|state| state.foreign_location = true);
        let registry = server.registry(None);
        let blob = &images()[0].config;
        let error = registry.put_blob(blob).expect_err("a foreign location");
        assert!(error.to_string().contains("another origin"), "{error}");
    }

    #[test]
    fn a_registry_that_reports_another_digest_fails_the_manifest_upload() {
        let server = Server::new(|state| state.wrong_digest = true);
        let registry = server.registry(None);
        let manifest = images()[0].manifest().expect("manifest");
        let error = registry
            .put_manifest("1.0.0", &manifest)
            .expect_err("a wrong digest");
        assert!(
            error.to_string().contains("stored 1.0.0 as sha256:wrong"),
            "{error}"
        );
    }

    #[test]
    fn a_registry_and_a_repository_must_be_named_properly() {
        assert!(HttpRegistry::new("ghcr.io", "azure/double", None).is_ok());
        for host in ["", "a b", "user@host", "host/path"] {
            assert!(
                HttpRegistry::new(host, "azure/double", None).is_err(),
                "{host}"
            );
        }
        for repository in [
            "",
            "Azure/double",
            "azure//double",
            "/azure",
            "azure/dou ble",
        ] {
            assert!(
                HttpRegistry::new("ghcr.io", repository, None).is_err(),
                "{repository}"
            );
        }
        assert!(HttpRegistry::for_test_server("http://example.com/", "a/b", None).is_err());
        assert_eq!(
            format!("{:?}", Credentials::new("u", "p")),
            "Credentials([REDACTED])"
        );
    }

    #[test]
    fn only_the_token_request_carries_the_credentials() {
        let server = Server::new(|state| state.require_token = true);
        let registry = server.registry(Some(Credentials::new("actor", "secret-password")));
        publish(&registry, &images(), &version("1.2.3")).expect("publishes");
        let state = server.state.lock().expect("lock");
        assert!(
            state
                .token_authorization
                .iter()
                .all(|value| value.as_deref().is_some_and(|v| v.starts_with("Basic ")))
        );
        let after_login: Vec<_> = state.authorizations.iter().skip(1).collect();
        assert!(after_login.len() > 10);
        assert!(
            after_login
                .iter()
                .all(|(_, value)| value.as_deref() == Some("Bearer secret")),
            "{after_login:?}"
        );
    }

    #[test]
    fn a_token_that_stops_working_is_fetched_again_once() {
        let server = Server::new(|state| state.require_token = true);
        let registry = server.registry(Some(Credentials::new("actor", "pw")));
        registry.tags().expect("tags");
        server.state.lock().expect("lock").token = "fresh".to_owned();
        registry.tags().expect("tags after the token changed");
        assert_eq!(
            server.state.lock().expect("lock").token_authorization.len(),
            2
        );
    }

    #[test]
    fn a_basic_challenge_is_answered_with_the_credentials_and_needs_them() {
        let server = Server::new(|state| {
            state.require_token = true;
            state.basic = true;
        });
        server
            .registry(Some(Credentials::new("actor", "pw")))
            .tags()
            .expect("tags");
        let error = server.registry(None).tags().expect_err("no credentials");
        assert!(
            error.to_string().contains("requires credentials"),
            "{error}"
        );
    }

    #[test]
    fn a_tag_listing_follows_its_links_and_fails_on_a_server_error() {
        let server = Server::new(|state| state.paginate = true);
        let registry = server.registry(None);
        let images = images();
        publish(&registry, &images, &version("1.2.3")).expect("publishes");
        let mut tags = registry.tags().expect("tags");
        tags.sort();
        assert_eq!(tags, ["1.2", "1.2.3", "latest"]);
        let failing = Server::new(|state| state.fail_tags = true);
        let error = failing.registry(None).tags().expect_err("a server error");
        assert!(error.to_string().contains("HTTP 500"), "{error}");
    }

    #[test]
    fn an_upload_location_that_has_a_query_keeps_it_and_gains_the_digest() {
        let server = Server::new(|state| state.location_query = true);
        let blob = &images()[0].config;
        server.registry(None).put_blob(blob).expect("uploads");
        assert!(
            server
                .state
                .lock()
                .expect("lock")
                .blobs
                .contains_key(&blob.digest)
        );
    }
}
