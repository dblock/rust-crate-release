use super::*;
use crate::actions::RunArtifacts;
use crate::hosting::GitHubReleaseHost;
use serde_json::json;
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn entry(toml: &str) -> DownloadEntry {
    toml::from_str(toml).unwrap()
}

fn invalid(toml: &str) -> String {
    entry(toml).validate().unwrap_err().to_string()
}

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        if let Some(directory) = name.strip_suffix('/') {
            writer
                .add_directory(directory, zip::write::SimpleFileOptions::default())
                .unwrap();
            continue;
        }
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn entries_name_exactly_one_source_and_a_repository_directory() {
    assert_eq!(
        entry("artifact = \"binary-*\"\ninto = \"target/in\"")
            .validate()
            .unwrap(),
        Download {
            source: Source::Artifact {
                pattern: "binary-*".into()
            },
            into: "target/in".into(),
        }
    );
    assert_eq!(
        entry("release = \"v1.2.3\"\nasset = \"tool-*.tar.gz\"\ninto = \"target/in\"")
            .validate()
            .unwrap()
            .source,
        Source::Release {
            tag: "v1.2.3".into(),
            pattern: "tool-*.tar.gz".into()
        }
    );
    let digest = "AB".repeat(32);
    let Source::Url { url, sha256, name } = entry(&format!(
        "url = \"https://example.com/a/tool.tar.gz?x=1\"\nsha256 = \"{digest}\"\ninto = \"target/in\""
    ))
    .validate()
    .unwrap()
    .source
    else {
        panic!("expected a URL download");
    };
    assert_eq!(url.as_str(), "https://example.com/a/tool.tar.gz?x=1");
    assert_eq!(sha256, "ab".repeat(32));
    assert_eq!(name, "tool.tar.gz");
    let named = entry(&format!(
        "url = \"https://example.com/latest/\"\nsha256 = \"{digest}\"\nname = \"tool\"\ninto = \"t\""
    ));
    assert!(matches!(named.validate().unwrap().source, Source::Url { name, .. } if name == "tool"));

    for (toml, message) in [
        ("into = \"t\"", "exactly one of"),
        (
            "artifact = \"a\"\nrelease = \"v1\"\nasset = \"a\"\ninto = \"t\"",
            "exactly one of",
        ),
        (
            "artifact = \"a\"\nasset = \"a\"\ninto = \"t\"",
            "only artifact and into",
        ),
        ("artifact = \"\"\ninto = \"t\"", "must not be empty"),
        ("artifact = \"[\"\ninto = \"t\"", "not a valid glob"),
        ("artifact = \"a**\"\ninto = \"t\"", "not a valid glob"),
        (
            "release = \"v1\"\nasset = 'a\\*'\ninto = \"t\"",
            "not a valid glob: it has a backslash",
        ),
        (
            "release = \"v1\"\nasset = \"../a\"\ninto = \"t\"",
            "not a valid glob",
        ),
        ("release = \"v1\"\ninto = \"t\"", "requires asset"),
        (
            "release = \"\"\nasset = \"a\"\ninto = \"t\"",
            "must be a tag",
        ),
        (
            "release = \"v1\"\nasset = \"a\"\nname = \"x\"\ninto = \"t\"",
            "only release, asset",
        ),
        ("artifact = \"a\"\ninto = \"\"", "requires into"),
        ("artifact = \"a\"", "requires into"),
        (
            "artifact = \"a\"\ninto = \"/tmp/in\"",
            "repository-relative",
        ),
        (
            "artifact = \"a\"\ninto = \"target/../in\"",
            "repository-relative",
        ),
        ("artifact = \"a\"\ninto = \".git/in\"", "outside .git"),
        (
            "artifact = \"a\"\ninto = \"./target\"",
            "repository-relative",
        ),
    ] {
        assert!(invalid(toml).contains(message), "{toml}: {}", invalid(toml));
    }
    for url in [
        "http://example.com/tool",
        "https://user:secret@example.com/tool",
        "https://example.com/tool#part",
        "file:///tool",
        "not a url",
    ] {
        assert!(
            invalid(&format!(
                "url = \"{url}\"\nsha256 = \"{digest}\"\ninto = \"t\""
            ))
            .contains("HTTPS URL"),
            "{url}"
        );
    }
    for sha256 in ["", "abc", &"g".repeat(64)] {
        assert!(
            invalid(&format!(
                "url = \"https://example.com/t\"\nsha256 = \"{sha256}\"\ninto = \"t\""
            ))
            .contains("hexadecimal sha256")
        );
    }
    assert!(invalid("url = \"https://example.com/t\"\ninto = \"t\"").contains("sha256"));
    assert!(
        invalid(&format!(
            "url = \"https://example.com/\"\nsha256 = \"{digest}\"\ninto = \"t\""
        ))
        .contains("file name")
    );
    assert!(
        invalid(&format!(
            "url = \"https://example.com/t\"\nsha256 = \"{digest}\"\nname = \"a/b\"\ninto = \"t\""
        ))
        .contains("file name")
    );
    assert!(
        invalid(&format!(
            "url = \"https://example.com/t\"\nsha256 = \"{digest}\"\nasset = \"a\"\ninto = \"t\""
        ))
        .contains("only url")
    );
    assert!(
        toml::from_str::<DownloadEntry>("artifact = \"a\"\ninto = \"t\"\nunknown = 1").is_err()
    );
}

#[derive(Debug, Default)]
struct Fake {
    artifacts: Vec<(String, Vec<u8>)>,
    assets: Vec<(String, Vec<u8>)>,
    file: Vec<u8>,
    calls: Mutex<Vec<String>>,
}

impl Fetch for Fake {
    fn artifacts(&self, matches: &dyn Fn(&str) -> bool) -> Result<Vec<Fetched>> {
        self.calls.lock().unwrap().push("artifacts".into());
        Ok(self
            .artifacts
            .iter()
            .filter(|(name, _)| matches(name))
            .map(|(name, bytes)| Fetched {
                name: name.clone(),
                bytes: bytes.clone(),
            })
            .collect())
    }

    fn release_assets(&self, tag: &str, matches: &dyn Fn(&str) -> bool) -> Result<Vec<Fetched>> {
        self.calls.lock().unwrap().push(format!("release {tag}"));
        Ok(self
            .assets
            .iter()
            .filter(|(name, _)| matches(name))
            .map(|(name, bytes)| Fetched {
                name: name.clone(),
                bytes: bytes.clone(),
            })
            .collect())
    }

    fn url(&self, url: &Url) -> Result<Vec<u8>> {
        self.calls.lock().unwrap().push(url.to_string());
        Ok(self.file.clone())
    }
}

fn repository() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    crate::command::run(root.path(), "git", &["init", "--quiet"]).unwrap();
    fs::write(root.path().join(".gitignore"), "/target/\n/built/\n").unwrap();
    root
}

fn download(toml: &str) -> Download {
    entry(toml).validate().unwrap()
}

#[test]
fn artifacts_extract_into_ignored_directories_and_skip_rcr_artifacts() {
    let root = repository();
    let fake = Fake {
        artifacts: vec![
            (
                "binary-linux".into(),
                zip(&[("linux/tool", b"linux"), ("SHA256SUMS.linux", b"sums")]),
            ),
            (
                "binary-macos".into(),
                zip(&[("macos/", b""), ("macos/tool", b"macos"), ("empty/", b"")]),
            ),
            ("rcr-release-1-1".into(), zip(&[("rcr", b"never")])),
            ("rcr-diagnostics-1-1".into(), zip(&[("rcr", b"never")])),
            ("other".into(), zip(&[("other", b"never")])),
        ],
        ..Fake::default()
    };
    let downloads = [
        download("artifact = \"binary-*\"\ninto = \"target/in\""),
        download("artifact = \"*\"\ninto = \"target/all\""),
    ];
    run(root.path(), &downloads, &fake).unwrap();
    let directory = root.path().join("target/in");
    assert_eq!(fs::read(directory.join("linux/tool")).unwrap(), b"linux");
    assert_eq!(fs::read(directory.join("macos/tool")).unwrap(), b"macos");
    assert_eq!(
        fs::read(directory.join("SHA256SUMS.linux")).unwrap(),
        b"sums"
    );
    assert!(directory.join("empty").is_dir());
    assert!(!root.path().join("target/all/rcr").exists());
    assert_eq!(
        fs::read(root.path().join("target/all/other")).unwrap(),
        b"never"
    );
}

#[test]
fn directories_are_checked_before_anything_downloads() {
    let root = repository();
    let fake = Fake {
        artifacts: vec![("a".into(), zip(&[("f", b"x")]))],
        ..Fake::default()
    };
    let attempt = |into: &str| {
        let error = run(
            root.path(),
            &[
                download("artifact = \"a\"\ninto = \"target/ok\""),
                download(&format!("artifact = \"a\"\ninto = \"{into}\"")),
            ],
            &fake,
        )
        .unwrap_err()
        .to_string();
        assert!(fake.calls.lock().unwrap().is_empty(), "{into} fetched");
        assert!(!root.path().join("target/ok").exists());
        error
    };
    assert!(attempt("dist").contains("ignored by Git"));
    fs::create_dir_all(root.path().join("target/full")).unwrap();
    fs::write(root.path().join("target/full/left"), "").unwrap();
    assert!(attempt("target/full").contains("empty or absent"));
    fs::write(root.path().join("target/file"), "").unwrap();
    assert!(attempt("target/file/in").contains("through a file or link"));
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("target/link")).unwrap();
        assert!(attempt("target/link/in").contains("through a file or link"));
    }
    run(
        root.path(),
        &[download("artifact = \"a\"\ninto = \"built\"")],
        &fake,
    )
    .unwrap();
    assert_eq!(fs::read(root.path().join("built/f")).unwrap(), b"x");
    fs::create_dir_all(root.path().join("target/empty")).unwrap();
    run(
        root.path(),
        &[download("artifact = \"a\"\ninto = \"target/empty\"")],
        &fake,
    )
    .unwrap();
    assert_eq!(fs::read(root.path().join("target/empty/f")).unwrap(), b"x");
}

#[test]
fn artifact_failures_never_overwrite_or_escape() {
    let root = repository();
    let fails = |artifacts: Vec<(&str, Vec<u8>)>, into: &str| {
        let fake = Fake {
            artifacts: artifacts
                .into_iter()
                .map(|(name, bytes)| (name.into(), bytes))
                .collect(),
            ..Fake::default()
        };
        run(
            root.path(),
            &[download(&format!("artifact = \"a*\"\ninto = \"{into}\""))],
            &fake,
        )
        .unwrap_err()
        .to_string()
    };
    assert!(fails(vec![], "target/none").contains("no artifact of this run matches a*"));
    assert!(
        fails(
            vec![("rcr-release-1-1", zip(&[("f", b"")]))],
            "target/reserved"
        )
        .contains("no artifact")
    );
    assert!(
        fails(
            vec![
                ("a1", zip(&[("same", b"1")])),
                ("a2", zip(&[("same", b"2")]))
            ],
            "target/collide"
        )
        .contains("collide")
    );
    assert_eq!(
        fs::read(root.path().join("target/collide/same")).unwrap(),
        b"1"
    );
    assert!(fails(vec![("a", b"not a zip".to_vec())], "target/bad").contains("not a valid ZIP"));
    assert!(
        fails(vec![("a", zip(&[("../escape", b"x")]))], "target/escape")
            .contains("unsafe file path")
    );
    assert!(
        fs::read_dir(root.path().join("target/escape"))
            .unwrap()
            .next()
            .is_none()
    );
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_symlink(
            "link",
            "/etc/passwd",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    let link = writer.finish().unwrap().into_inner();
    assert!(fails(vec![("a", link)], "target/link").contains("isn't a regular file"));
}

#[test]
fn release_assets_and_pinned_urls_are_written_by_name() {
    let root = repository();
    let digest = checksum(b"pinned");
    let fake = Fake {
        assets: vec![
            ("tool-1.tar.gz".into(), b"tool".to_vec()),
            ("notes.txt".into(), b"notes".to_vec()),
        ],
        file: b"pinned".to_vec(),
        ..Fake::default()
    };
    run(
        root.path(),
        &[
            download("release = \"v1\"\nasset = \"tool-*\"\ninto = \"target/in\""),
            download(&format!(
                "url = \"https://example.com/x/pinned.bin\"\nsha256 = \"{digest}\"\ninto = \"target/in\""
            )),
        ],
        &fake,
    )
    .unwrap();
    assert_eq!(
        fs::read(root.path().join("target/in/tool-1.tar.gz")).unwrap(),
        b"tool"
    );
    assert_eq!(
        fs::read(root.path().join("target/in/pinned.bin")).unwrap(),
        b"pinned"
    );
    assert!(!root.path().join("target/in/notes.txt").exists());
    assert_eq!(
        *fake.calls.lock().unwrap(),
        ["release v1", "https://example.com/x/pinned.bin"]
    );

    let error = |toml: &str, fake: &Fake| {
        run(root.path(), &[download(toml)], fake)
            .unwrap_err()
            .to_string()
    };
    assert!(
        error(
            "release = \"v1\"\nasset = \"none\"\ninto = \"target/r1\"",
            &fake
        )
        .contains("no asset of release v1 matches none")
    );
    let unsafe_name = Fake {
        assets: vec![("a:x".into(), b"x".to_vec())],
        ..Fake::default()
    };
    assert!(
        error(
            "release = \"v1\"\nasset = \"*\"\ninto = \"target/r2\"",
            &unsafe_name
        )
        .contains("unsafe name")
    );
    assert!(
        error(
            &format!(
                "url = \"https://example.com/p\"\nsha256 = \"{}\"\ninto = \"target/u\"",
                "0".repeat(64)
            ),
            &fake
        )
        .contains("different SHA-256")
    );
    assert!(!root.path().join("target/u/p").exists());
}

/// A response status line, extra headers, and body, by request target.
type Table = Arc<Mutex<BTreeMap<String, (String, String, Vec<u8>)>>>;

/// Serves fixed responses by request target and records every request.
struct Routes {
    endpoint: String,
    routes: Table,
    requests: Arc<Mutex<Vec<String>>>,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Routes {
    fn new() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let routes: Table = Arc::default();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let stopped = Arc::new(AtomicBool::new(false));
        let (served, seen, stop) = (routes.clone(), requests.clone(), stopped.clone());
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") && request.len() < 16384 {
                    let mut byte = [0];
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    request.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                seen.lock().unwrap().push(request.clone());
                let target = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                let (status, headers, body) = served
                    .lock()
                    .unwrap()
                    .get(&target)
                    .cloned()
                    .unwrap_or_else(|| {
                        (
                            "404 Not Found".into(),
                            String::new(),
                            b"{\"message\":\"Not Found\"}".to_vec(),
                        )
                    });
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        Ok(Self {
            endpoint,
            routes,
            requests,
            stopped,
            thread: Some(thread),
        })
    }

    fn json(&self, target: &str, value: serde_json::Value) {
        self.routes.lock().unwrap().insert(
            target.into(),
            (
                "200 OK".into(),
                "Content-Type: application/json\r\n".into(),
                serde_json::to_vec(&value).unwrap(),
            ),
        );
    }

    fn bytes(&self, target: &str, bytes: &[u8]) {
        self.routes.lock().unwrap().insert(
            target.into(),
            ("200 OK".into(), String::new(), bytes.to_vec()),
        );
    }

    fn redirect(&self, target: &str, location: &str) {
        self.routes.lock().unwrap().insert(
            target.into(),
            (
                "302 Found".into(),
                format!("Location: {location}\r\n"),
                Vec::new(),
            ),
        );
    }

    fn request(&self, target: &str) -> String {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.split_whitespace().nth(1) == Some(target))
            .unwrap_or_else(|| panic!("no request for {target}"))
            .to_ascii_lowercase()
    }
}

impl Drop for Routes {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

const LISTING: &str = "/repos/owner/repo/actions/runs/42/artifacts?per_page=100&page=1";

fn listed(id: u64, name: &str, bytes: &[u8], digest: bool) -> serde_json::Value {
    let mut artifact = json!({"id": id, "name": name, "expired": false, "size_in_bytes": bytes.len(), "workflow_run": {"id": 42}});
    if digest {
        artifact["digest"] = json!(format!("sha256:{}", checksum(bytes)));
    }
    artifact
}

#[test]
fn run_artifacts_download_through_signed_locations_without_the_token() -> TestResult {
    let server = Routes::new()?;
    let (linux, macos) = (zip(&[("linux", b"l")]), zip(&[("macos", b"m")]));
    server.json(
        LISTING,
        json!({"artifacts": [
            listed(1, "binary-linux", &linux, true),
            listed(2, "binary-macos", &macos, false),
            listed(3, "rcr-release-42-1", &linux, true),
        ]}),
    );
    for (id, bytes) in [(1, &linux), (2, &macos)] {
        server.redirect(
            &format!("/repos/owner/repo/actions/artifacts/{id}/zip"),
            &format!("{}/storage/{id}", server.endpoint),
        );
        server.bytes(&format!("/storage/{id}"), bytes);
    }
    let artifacts = RunArtifacts::for_test_server(&server.endpoint, "owner/repo", 42)?;
    let fetched = artifacts.download(&|name| name.starts_with("binary-"))?;
    assert_eq!(
        fetched
            .iter()
            .map(|file| (file.name.as_str(), file.bytes.clone()))
            .collect::<Vec<_>>(),
        [
            ("binary-linux", linux.clone()),
            ("binary-macos", macos.clone())
        ]
    );
    assert!(
        server
            .request(LISTING)
            .contains("authorization: bearer rcr-loopback-test-token")
    );
    assert!(
        server
            .request("/repos/owner/repo/actions/artifacts/1/zip")
            .contains("authorization: bearer")
    );
    assert!(!server.request("/storage/1").contains("authorization"));
    assert!(
        !server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("/artifacts/3/zip"))
    );

    let failure = |artifacts: serde_json::Value| {
        server.json(LISTING, json!({"artifacts": artifacts}));
        RunArtifacts::for_test_server(&server.endpoint, "owner/repo", 42)
            .unwrap()
            .download(&|name| name.starts_with("binary-"))
            .unwrap_err()
            .to_string()
    };
    let mut changed = listed(1, "binary-linux", &linux, false);
    changed["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
    assert!(failure(json!([changed])).contains("differs from its digest"));
    let mut expired = listed(1, "binary-linux", &linux, true);
    expired["expired"] = json!(true);
    assert!(failure(json!([expired])).contains("has expired"));
    let mut other_run = listed(1, "binary-linux", &linux, true);
    other_run["workflow_run"]["id"] = json!(7);
    assert!(failure(json!([other_run])).contains("another run"));
    assert!(
        failure(json!([
            listed(1, "binary-linux", &linux, true),
            listed(2, "binary-linux", &linux, true)
        ]))
        .contains("more than one artifact named binary-linux")
    );
    assert!(failure(json!([listed(1, "binary-linux", b"", true)])).contains("empty or too large"));
    server.json(LISTING, json!({"unexpected": []}));
    assert!(
        artifacts
            .download(&|_| true)
            .unwrap_err()
            .to_string()
            .contains("invalid GitHub artifact listing")
    );

    let page: Vec<_> = (1..=100)
        .map(|id| listed(id, &format!("x{id}"), &linux, true))
        .collect();
    server.json(LISTING, json!({"artifacts": page}));
    server.json(
        "/repos/owner/repo/actions/runs/42/artifacts?per_page=100&page=2",
        json!({"artifacts": [listed(101, "binary-late", &linux, true)]}),
    );
    server.redirect(
        "/repos/owner/repo/actions/artifacts/101/zip",
        &format!("{}/storage/1", server.endpoint),
    );
    let late = artifacts.download(&|name| name == "binary-late")?;
    assert_eq!(late.len(), 1);

    assert!(RunArtifacts::for_test_server("https://example.com", "owner/repo", 42).is_err());
    assert!(RunArtifacts::for_test_server(&server.endpoint, "owner/repo", 0).is_err());
    assert!(RunArtifacts::for_test_server(&server.endpoint, "../repo", 42).is_err());
    Ok(())
}

#[test]
fn release_assets_come_from_one_published_tag_and_match_digests() -> TestResult {
    let server = Routes::new()?;
    let release = |id: u64, tag: &str, draft: bool| json!({"id": id, "tag_name": tag, "target_commitish": "main", "name": tag, "body": "", "draft": draft, "prerelease": false});
    server.json(
        "/repos/owner/repo/releases/tags/v1.0.0",
        release(7, "v1.0.0", false),
    );
    let asset = |id: u64, name: &str, bytes: &[u8], digest: Option<String>| json!({"id": id, "name": name, "size": bytes.len(), "state": "uploaded", "digest": digest});
    server.json(
        "/repos/owner/repo/releases/7/assets?per_page=100&page=1",
        json!([
            asset(
                11,
                "tool.tar.gz",
                b"tool",
                Some(format!("sha256:{}", checksum(b"tool")))
            ),
            asset(12, "other.txt", b"other", None),
        ]),
    );
    server.redirect(
        "/repos/owner/repo/releases/assets/11",
        &format!("{}/signed/11", server.endpoint),
    );
    server.bytes("/signed/11", b"tool");
    let host = GitHubReleaseHost::for_test_server("owner/repo", &server.endpoint)?;
    let fetched = host.download_assets("v1.0.0", &|name| name.ends_with(".tar.gz"))?;
    assert_eq!(fetched.len(), 1);
    assert_eq!(
        (fetched[0].name.as_str(), fetched[0].bytes.as_slice()),
        ("tool.tar.gz", &b"tool"[..])
    );
    assert!(
        server
            .request("/repos/owner/repo/releases/assets/11")
            .contains("authorization: bearer")
    );
    assert!(!server.request("/signed/11").contains("authorization"));

    server.json(
        "/repos/owner/repo/releases/tags/team%2Fv2",
        release(8, "team/v2", false),
    );
    server.json(
        "/repos/owner/repo/releases/8/assets?per_page=100&page=1",
        json!([]),
    );
    assert!(host.download_assets("team/v2", &|_| true)?.is_empty());

    let error = |tag: &str| {
        host.download_assets(tag, &|_| true)
            .unwrap_err()
            .to_string()
    };
    assert!(error("v9").contains("no published release v9"));
    server.json("/repos/owner/repo/releases/tags/v3", release(9, "v3", true));
    assert!(error("v3").contains("other than the published v3"));
    server.json(
        "/repos/owner/repo/releases/tags/v4",
        release(10, "v5", false),
    );
    assert!(error("v4").contains("other than the published v4"));
    server.bytes("/signed/11", b"TOOL");
    assert!(error("v1.0.0").contains("differs from its size or digest"));
    server.json(
        "/repos/owner/repo/releases/7/assets?per_page=100&page=1",
        json!([{"id": 11, "name": "tool.tar.gz", "size": 4, "state": "starter"}]),
    );
    assert!(error("v1.0.0").contains("incomplete or too large"));
    Ok(())
}

#[test]
fn web_downloads_follow_redirects_without_credentials() -> TestResult {
    let server = Routes::new()?;
    server.redirect("/file", "/moved");
    server.redirect("/moved", &format!("{}/final", server.endpoint));
    server.bytes("/final", b"file");
    let web = Web::for_test_server()?;
    assert_eq!(
        web.get(&Url::parse(&format!("{}/file", server.endpoint))?)?,
        b"file"
    );
    assert!(!server.request("/final").contains("authorization"));
    for hop in 0..6 {
        server.redirect(&format!("/loop{hop}"), &format!("/loop{}", hop + 1));
    }
    assert!(
        web.get(&Url::parse(&format!("{}/loop0", server.endpoint))?)
            .unwrap_err()
            .to_string()
            .contains("redirect limit")
    );
    assert!(
        web.get(&Url::parse(&format!("{}/missing", server.endpoint))?)
            .unwrap_err()
            .to_string()
            .contains("HTTP 404")
    );
    server.redirect("/away", "https://example.com/file");
    assert!(
        web.get(&Url::parse(&format!("{}/away", server.endpoint))?)
            .unwrap_err()
            .to_string()
            .contains("not an allowed")
    );
    let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    assert!(
        web.get(&Url::parse(&format!("http://{closed}/file"))?)
            .unwrap_err()
            .to_string()
            .contains("couldn't connect")
    );
    let before = server.requests.lock().unwrap().len();
    assert!(
        Web::new()?
            .get(&Url::parse(&format!("{}/final", server.endpoint))?)
            .is_err()
    );
    assert_eq!(server.requests.lock().unwrap().len(), before);
    Ok(())
}

#[test]
fn configured_sources_serve_their_entries() -> TestResult {
    let server = Routes::new()?;
    server.json(
        "/repos/owner/repo/releases/tags/v1",
        json!({"id": 7, "tag_name": "v1", "target_commitish": "main", "name": "v1", "body": "", "draft": false, "prerelease": false}),
    );
    server.json(
        "/repos/owner/repo/releases/7/assets?per_page=100&page=1",
        json!([{"id": 11, "name": "tool", "size": 4, "state": "uploaded"}]),
    );
    server.bytes("/repos/owner/repo/releases/assets/11", b"tool");
    server.bytes("/pinned", b"pinned");
    let fetch = GitHubFetch {
        artifacts: Ok(RunArtifacts::for_test_server(
            &server.endpoint,
            "owner/repo",
            42,
        )?),
        releases: Some(GitHubReleaseHost::for_test_server(
            "owner/repo",
            &server.endpoint,
        )?),
        web: Web::for_test_server()?,
    };
    let assets = fetch.release_assets("v1", &|_| true)?;
    assert_eq!(format!("{assets:?}"), "[Fetched(tool, 4 bytes)]");
    assert_eq!(
        fetch.url(&Url::parse(&format!("{}/pinned", server.endpoint))?)?,
        b"pinned"
    );
    server.json(LISTING, json!({"artifacts": []}));
    assert!(fetch.artifacts(&|_| true)?.is_empty());
    Ok(())
}

#[test]
fn unconfigured_sources_fail_when_an_entry_needs_them() {
    let fetch = GitHubFetch {
        artifacts: Err("not in Actions".into()),
        releases: None,
        web: Web::new().unwrap(),
    };
    assert!(
        fetch
            .artifacts(&|_| true)
            .unwrap_err()
            .to_string()
            .contains("GitHub Actions run: not in Actions")
    );
    assert!(
        fetch
            .release_assets("v1", &|_| true)
            .unwrap_err()
            .to_string()
            .contains("GitHub repository")
    );
    assert_eq!(format!("{fetch:?}"), "GitHubFetch");
}

#[test]
fn an_entry_that_equals_a_name_downloads_only_that_file() {
    let root = repository();
    let fake = Fake {
        artifacts: vec![
            ("[ab]".into(), zip(&[("named", b"named")])),
            ("a".into(), zip(&[("matched", b"matched")])),
        ],
        assets: vec![
            ("[ab].txt".into(), b"named".to_vec()),
            ("a.txt".into(), b"matched".to_vec()),
        ],
        ..Fake::default()
    };
    run(
        root.path(),
        &[
            download("artifact = \"[ab]\"\ninto = \"target/artifact\""),
            download("release = \"v1\"\nasset = \"[ab].txt\"\ninto = \"target/release\""),
        ],
        &fake,
    )
    .unwrap();
    assert!(root.path().join("target/artifact/named").exists());
    assert!(!root.path().join("target/artifact/matched").exists());
    assert!(root.path().join("target/release/[ab].txt").exists());
    assert!(!root.path().join("target/release/a.txt").exists());
}
