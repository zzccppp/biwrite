use super::*;
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(new_provider_id());
        fs::create_dir_all(dir.join("agy").join("sites")).unwrap();
        fs::create_dir_all(dir.join("agy").join("providers")).unwrap();
        Self(dir)
    }

    fn file(&self, folder: &str, name: &str, value: serde_json::Value) {
        let path = self.0.join("agy").join(folder).join(format!("{name}.json"));
        fs::write(path, format!("\u{feff}{value}\r\n")).unwrap();
    }

    fn source(&self) -> Source {
        Source::Home(self.0.clone())
    }

    fn session(&self) -> Session {
        Session {
            token: new_provider_id(),
            source: self.source(),
            digest: digest(&self.source().load()),
            cancel: watch::channel(false).0,
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const BASE: &str = "https://api.example.com";
const FIRST: &str = "synthetic-first";
const SECOND: &str = "synthetic-second";

#[test]
fn home_and_fixed_links() {
    let dir = Temp::new();
    assert_eq!(source::root(Some(dir.0.clone()), None).unwrap(), dir.0);
    assert_eq!(
        source::root(None, Some(dir.0.clone())).unwrap(),
        dir.0.join(".ccauth")
    );
    assert_eq!(link("download"), Ok(DOWNLOAD));
    assert_eq!(link("repo"), Ok(REPO));
    assert!(link(BASE).is_err());
}

#[tokio::test]
async fn directories_and_export_are_bounded_and_private() {
    let dir = Temp::new();
    dir.file("sites", "main", json!({"url": BASE,"username":"ignored","password":"ignored","user_id":1,"access_token":"ignored"}));
    dir.file("providers", "main", json!({"key":FIRST,"models":["a"]}));
    dir.file(
        "providers",
        "lab",
        json!({"key":SECOND,"url":BASE,"models":["b"]}),
    );
    dir.file("sites", "backup", json!({"key":123}));
    let broken = dir.0.join("agy").join("providers").join("backup.json");
    fs::write(&broken, "{").unwrap();
    let data = dir.source().load();
    assert_eq!((data.rows.len(), data.skipped), (2, 2));
    assert_eq!(data.rows[1].config.base_url, format!("{BASE}/v1"));
    let state = crate::pair_tests::app_state(&dir.0);
    let view = scan(&state, dir.source(), data).unwrap();
    let text = serde_json::to_string(&view).unwrap();
    for word in [
        FIRST,
        SECOND,
        "ignored",
        "password",
        "access_token",
        "username",
        "user_id",
    ] {
        assert!(!text.contains(word));
    }
    assert!(state.request_log.records().is_empty());
    fs::File::create(&broken)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    assert_eq!(dir.source().load().skipped, 2);
    let path = dir.0.join("export.json");
    fs::write(
        &path,
        json!({"ccauth_export_version":1,"stations":[
        {"name":"main","url":BASE,"key":FIRST,"models":["a"]},
        {"name":"lab","url":BASE,"models":["b"]},false]})
        .to_string(),
    )
    .unwrap();
    let data = Source::Export(path).load();
    assert_eq!(data.skipped, 1);
    assert_eq!(data.rows[1].status, "missing");
    assert!(!data.rows[1].enabled());
    assert!(data.rows[0].enabled());
}

#[cfg(unix)]
#[test]
fn ignores_external_links() {
    let dir = Temp::new();
    let other = Temp::new();
    let file = other.0.join("main.json");
    fs::write(
        &file,
        json!({"key":FIRST,"url":BASE,"models":["a"]}).to_string(),
    )
    .unwrap();
    std::os::unix::fs::symlink(file, dir.0.join("agy").join("sites").join("main.json")).unwrap();
    assert!(dir.source().load().rows.is_empty());
}

#[tokio::test]
async fn restricted_and_stale_rows_never_send() {
    let dir = Temp::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    dir.file("sites", "main", json!({"key":FIRST,"url":url}));
    let probe = json!({"results":[
        {"site":"main","model":"a","endpoint":"/v1/responses","available":true,"client":"codex"},
        {"site":"main","model":"b","endpoint":"/v1/messages","available":false,"reason":"仅允许官方 Codex 客户端"},
        {"site":"main","model":"c","endpoint":"/v1beta/models","available":false,"reason":"Requires official Codex client"}],"catalogs":{"main":["a","b","c"]}});
    fs::write(dir.0.join("probe.json"), probe.to_string()).unwrap();
    let state = crate::pair_tests::app_state(&dir.0);
    let session = dir.session();
    let result = run(state.clone(), session.clone(), [0, 1, 2].into(), |_| {})
        .await
        .unwrap();
    assert!(result.iter().all(|r| r.status == "unsupported"));
    dir.file("sites", "main", json!({"key":SECOND,"url":url}));
    assert!(matches!(
        run(state, session, [0].into(), |_| {}).await,
        Err(STALE)
    ));
    assert!(listener.accept().is_err());
}

#[tokio::test]
async fn pool_merge_preserves_settings_and_rolls_back() {
    let dir = Temp::new();
    let state = crate::pair_tests::app_state(&dir.0);
    dir.file(
        "providers",
        "main",
        json!({"url":BASE,"key":FIRST,"models":["a"]}),
    );
    dir.file(
        "providers",
        "lab",
        json!({"url":BASE,"key":SECOND,"models":["a"]}),
    );
    let rows = dir.source().load().rows;
    tokio::task::spawn_blocking(move || {
        let cancel = watch::channel(false).1;
        commit(&state, &rows[..1], &cancel).unwrap();
        let id = state.settings().providers[1].config.id.clone();
        {
            let mut s = state.settings();
            s.assistant_provider = id.clone();
            s.providers[1].config.temperature = 0.2;
            s.providers[1].config.name = "backup".into();
        }
        let before = state.settings().clone();
        let path = &state.paths.settings;
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
        assert!(commit(&state, &rows, &cancel).is_err());
        assert_eq!(*state.settings(), before);
        assert_eq!(
            secrets::read_stored(state.secrets.as_ref(), &id)
                .unwrap()
                .keys(secrets::Vouched::counted(2))
                .len(),
            1
        );
        fs::remove_dir(path).unwrap();
        commit(&state, &rows, &cancel).unwrap();
        commit(&state, &rows, &cancel).unwrap();
        let s = state.settings();
        assert_eq!(s.providers.len(), 2);
        assert_eq!(s.providers[1].config, before.providers[1].config);
        assert_eq!(s.providers[1].key_count, 2);
        assert_eq!(s.providers[1].key_names.len(), 2);
        assert_eq!(s.active_provider, before.active_provider);
        assert_eq!(s.assistant_provider, id);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn local_checks_partial_import_retry_and_cancel() {
    let dir = Temp::new();
    let state = crate::pair_tests::app_state(&dir.0);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for status in [200, 400, 429, 200] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                let mut bytes = [0; 4096];
                let n = stream.read(&mut bytes).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&bytes[..n]);
            }
            let text = String::from_utf8_lossy(&request);
            assert!(text.starts_with("POST /v1/chat/completions "));
            assert!(text.contains(concat!("BiWrite/", env!("CARGO_PKG_VERSION"))));
            let body = match status {
                200 => {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                }
                400 => "unauthorized client",
                _ => "busy",
            };
            write!(stream,"HTTP/1.1 {status} status\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    for (site, key) in [
        ("main", FIRST),
        ("lab", SECOND),
        ("backup", "synthetic-third"),
    ] {
        dir.file(
            "providers",
            site,
            json!({"url":url,"key":key,"models":["a"]}),
        );
    }
    let session = dir.session();
    let result = run(state.clone(), session.clone(), [0, 1, 2].into(), |_| {})
        .await
        .unwrap();
    assert_eq!(
        result.iter().map(|r| r.status).collect::<Vec<_>>(),
        ["imported", "unsupported", "rate"]
    );
    assert_eq!(state.settings().providers[1].key_count, 1);
    let retry = run(state.clone(), session.clone(), [2].into(), |_| {})
        .await
        .unwrap();
    assert_eq!(retry[0].status, "imported");
    server.join().unwrap();
    assert_eq!(state.settings().providers[1].key_count, 2);
    assert!(state.request_log.records().is_empty());
    let before = state.settings().clone();
    session.cancel.send_replace(true);
    assert!(matches!(
        run(state.clone(), session, [1].into(), |_| {}).await,
        Err("cancelled")
    ));
    assert_eq!(*state.settings(), before);
}

#[test]
fn fixed_reasons_do_not_echo_response_bodies() {
    for (status, message, reason) in [
        (401, "invalid api key", "invalid"),
        (403, "only allows codex", "unsupported"),
        (400, "仅支持官方客户端", "unsupported"),
        (400, "该模型仅支持流式请求", "rejected"),
        (401, "Unauthorized", "invalid"),
        (401, "无效的令牌", "invalid"),
        (403, "Forbidden", "rejected"),
        (403, "用户额度不足", "quota"),
        (402, "insufficient balance", "quota"),
        (404, "model not found", "model"),
    ] {
        let error = TranslateError::Rejected {
            status,
            message: format!("{message} {FIRST}"),
        };
        assert_eq!(classify(error.into()), reason);
    }
}

/// The sites `main`, `lab`, `backup` and one that turns BiWrite away, and
/// what ccauth found.
fn checked(dir: &Temp, results: serde_json::Value) -> Vec<(String, String, &'static str)> {
    for (site, url) in [
        ("main", BASE),
        ("lab", BASE),
        ("backup", BASE),
        ("closed", "https://agentrouter.org"),
    ] {
        dir.file("sites", site, json!({"url":url,"key":FIRST}));
    }
    let probe = json!({"results":results,"catalogs":{"main":["gpt-y"]}});
    fs::write(dir.0.join("probe.json"), probe.to_string()).unwrap();
    let data = dir.source().load();
    assert_eq!(data.skipped, 0);
    data.rows
        .into_iter()
        .map(|r| (r.site, r.config.model, r.status))
        .collect()
}

fn row(site: &str, model: &str, status: &'static str) -> (String, String, &'static str) {
    (site.into(), model.into(), status)
}

#[test]
fn only_what_the_last_check_found_available_is_listed() {
    let dir = Temp::new();
    let today = "2027-01-01T00:20:00+08:00";
    let results = json!([
        {"site":"main","model":"a","endpoint":"/v1/responses","available":true,"checked_at":today},
        {"site":"main","model":"b","available":false,"reason":"无可用模型渠道","checked_at":today},
        {"site":"main","model":"c","available":null,"reason":"TLS","checked_at":today},
        // The evening before still counts, an older check does not.
        {"site":"lab","model":"a","available":true,"checked_at":"2026-12-31T23:50:00+08:00"},
        {"site":"lab","model":"b","available":true,"checked_at":"2026-12-30T00:20:00+08:00"},
        {"site":"backup","model":"a","available":true,"checked_at":today},
        {"site":"closed","model":"a","available":true,"checked_at":today}]);
    assert_eq!(
        checked(&dir, results.clone()),
        [
            row("backup", "a", "available"),
            row("lab", "a", "available"),
            row("main", "a", "available"),
        ]
    );
    // One-off requests to this site are off in ccauth.
    dir.file("", "state", json!({"probe_off":["backup"]}));
    assert_eq!(
        checked(&dir, results),
        [row("lab", "a", "available"), row("main", "a", "available"),]
    );
}

#[test]
fn without_an_available_row_every_row_says_why() {
    let dir = Temp::new();
    dir.file("", "state", json!({"probe_off":["lab"]}));
    let results = json!([
        {"site":"main","model":"a","endpoint":"codex exec","available":false,"reason":"仅允许官方 Codex 客户端"},
        {"site":"main","model":"b","endpoint":null,"available":null,"reason":"访问被拒"},
        {"site":"main","model":null,"endpoint":"/v1/models","available":null,"reason":"TLS"},
        {"site":"closed","model":"a","available":true}]);
    let rows = checked(&dir, results);
    assert_eq!(
        rows,
        [
            row("main", "gpt-y", "unknown"),
            row("main", "b", "unavailable"),
            row("backup", "", "untested"),
            row("closed", "a", "unsupported"),
            row("main", "a", "unsupported"),
        ]
    );
}

/// A full site does not keep out a key ccauth got an answer with.
#[tokio::test]
async fn a_busy_site_is_imported_once_ccauth_found_it_available() {
    for (available, outcome) in [(true, "imported"), (false, "rate")] {
        let dir = Temp::new();
        let state = crate::pair_tests::app_state(&dir.0);
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                let mut bytes = [0; 4096];
                let n = stream.read(&mut bytes).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&bytes[..n]);
            }
            write!(
                stream,
                "HTTP/1.1 429 status\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy"
            )
            .unwrap();
        });
        dir.file("sites", "main", json!({"url":url,"key":FIRST}));
        let probe = json!({"results":[{"site":"main","model":"a","available":available}]});
        fs::write(dir.0.join("probe.json"), probe.to_string()).unwrap();
        let result = run(state.clone(), dir.session(), [0].into(), |_| {})
            .await
            .unwrap();
        assert_eq!(result[0].status, outcome);
        server.join().unwrap();
        assert_eq!(state.settings().providers.len(), 1 + usize::from(available));
    }
}

/// Two sites are tested at the same time, the rows of one site in turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sites_are_tested_side_by_side() {
    let dir = Temp::new();
    let state = crate::pair_tests::app_state(&dir.0);
    let open = Arc::new(Mutex::new((0, 0)));
    let meet = Arc::new(std::sync::Barrier::new(2));
    let mut servers = Vec::new();
    for (site, host) in [("main", "127.0.0.1"), ("lab", "localhost")] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{host}:{}", listener.local_addr().unwrap().port());
        dir.file(
            "providers",
            site,
            json!({"url":url,"key":FIRST,"models":["a","b"]}),
        );
        let (open, meet) = (open.clone(), meet.clone());
        servers.push(std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                    let mut bytes = [0; 4096];
                    let n = stream.read(&mut bytes).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&bytes[..n]);
                }
                {
                    let mut open = open.lock().unwrap();
                    open.0 += 1;
                    open.1 = open.0.max(open.1);
                }
                // Returns only once the other site has a request open too.
                meet.wait();
                open.lock().unwrap().0 -= 1;
                meet.wait();
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        }));
    }
    let session = dir.session();
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        run(state.clone(), session, (0..4).collect(), |_| {}),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(result.iter().all(|r| r.status == "imported"));
    for server in servers {
        server.join().unwrap();
    }
    assert_eq!(open.lock().unwrap().1, 2);
    assert_eq!(state.settings().providers.len(), 5);
}
