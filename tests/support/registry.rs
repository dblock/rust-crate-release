//! A container registry on a loopback port that holds one or more repositories in memory. Like `ghcr.io`, it answers
//! only requests with a token, and gives a token for the scope that the client asks for.

use rust_crate_release::container::archive::digest;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct State {
    /// Blobs and manifests by `<repository>/<digest or tag>`.
    blobs: BTreeMap<String, Vec<u8>>,
    manifests: BTreeMap<String, Vec<u8>>,
    /// The scopes that clients asked for since the last [`Registry::take_scopes`].
    scopes: Vec<String>,
}

pub struct Registry {
    pub endpoint: String,
    state: Arc<Mutex<State>>,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Registry {
    pub fn new() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let state = Arc::new(Mutex::new(State::default()));
        let stopped = Arc::new(AtomicBool::new(false));
        let (shared, stop) = (state.clone(), stopped.clone());
        let realm = format!("http://{address}/token");
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if let Ok(stream) = stream {
                    // A client that hangs up ends only its own request.
                    let _ = answer(stream, &shared, &realm);
                }
            }
        });
        Ok(Self {
            endpoint: format!("http://{address}/"),
            state,
            stopped,
            thread: Some(thread),
        })
    }

    /// The digest that `<repository>/<reference>` has, if the registry holds it.
    pub fn digest(&self, reference: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state.manifests.get(reference).map(|bytes| digest(bytes))
    }

    /// The scopes that clients asked for since the last call.
    pub fn take_scopes(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().scopes)
    }

    /// Replaces what `<repository>/<reference>` holds, for the tests that need a fake `gh`.
    #[cfg(unix)]
    pub fn replace(&self, reference: &str, manifest: &[u8]) {
        let mut state = self.state.lock().unwrap();
        state.manifests.insert(reference.into(), manifest.into());
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let address = self.endpoint.trim_start_matches("http://");
        let _ = TcpStream::connect(address.trim_end_matches('/'));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn answer(stream: TcpStream, state: &Mutex<State>, realm: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut length = 0;
    let mut token = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            } else if name.eq_ignore_ascii_case("authorization") {
                token = value.trim().trim_start_matches("Bearer ").to_owned();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let mut words = request.split(' ');
    let (method, target) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = path.trim_start_matches("/v2/");
    let mut state = state.lock().unwrap();
    let mut header = String::new();
    let mut content = Vec::new();
    let status = if path == "/token" {
        let scope = query
            .split('&')
            .find_map(|parameter| parameter.strip_prefix("scope="))
            .unwrap_or_default()
            .replace("%3A", ":")
            .replace("%2F", "/")
            .replace("%2C", ",");
        content = serde_json::to_vec(&serde_json::json!({"token":scope}))?;
        state.scopes.push(scope);
        "200 OK"
    } else if !token.starts_with("repository:") {
        header = format!("WWW-Authenticate: Bearer realm=\"{realm}\"\r\n");
        "401 Unauthorized"
    } else if !matches!(method, "GET" | "HEAD") && !token.ends_with(":pull,push") {
        "403 Forbidden"
    } else if let Some(repository) = path.strip_suffix("/tags/list") {
        let prefix = format!("{repository}/");
        let tags: Vec<_> = state
            .manifests
            .keys()
            .filter_map(|key| key.strip_prefix(&prefix))
            .filter(|tag| !tag.starts_with("sha256:"))
            .collect();
        content = serde_json::to_vec(&serde_json::json!({"name":repository,"tags":tags}))?;
        "200 OK"
    } else if method == "POST" {
        header = format!("Location: /v2/{path}1\r\n");
        "202 Accepted"
    } else if let Some((repository, _)) = path.split_once("/blobs/uploads/") {
        let wanted = query.trim_start_matches("digest=").replace("%3A", ":");
        if digest(&body) == wanted {
            state.blobs.insert(format!("{repository}/{wanted}"), body);
            "201 Created"
        } else {
            "400 Bad Request"
        }
    } else if let Some((repository, blob)) = path.split_once("/blobs/") {
        if state.blobs.contains_key(&format!("{repository}/{blob}")) {
            "200 OK"
        } else {
            "404 Not Found"
        }
    } else if let Some((repository, reference)) = path.split_once("/manifests/") {
        let key = format!("{repository}/{reference}");
        let status = if method == "PUT" {
            state.manifests.insert(key.clone(), body);
            "201 Created"
        } else {
            "200 OK"
        };
        match state.manifests.get(&key) {
            Some(manifest) => {
                header = format!("Docker-Content-Digest: {}\r\n", digest(manifest));
                status
            }
            None => "404 Not Found",
        }
    } else {
        "404 Not Found"
    };
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{header}\r\n",
        content.len()
    )?;
    stream.write_all(&content)
}
