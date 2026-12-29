//! Read only the selected API accounts. Never serialize a station or a response body.
mod source;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use biwrite_engine::TranslateError;
use biwrite_providers::{
    DefaultPrompts, HttpProvider, NoObserver, ProviderConfig, key_fingerprint, key_tail,
    light_config,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

use crate::error::CommandError;
use crate::secrets::{self, MAX_KEYS};
use crate::settings::{AppSettings, ProviderEntry};
use crate::settings_commands::{ask_test, new_provider_id};
use crate::state::Doc;
use source::{Candidate, Data, Source};

const REPO: &str = "https://github.com/qzkinhit/ccauth";
const DOWNLOAD: &str = "https://github.com/qzkinhit/ccauth/releases/latest";
/// Sites tested at the same time. The rows of one site are tested in turn.
const SITES_AT_ONCE: usize = 6;
const FAILED: &str = "failed";
const STALE: &str = "stale";
type Result<T> = std::result::Result<T, &'static str>;

fn link(kind: &str) -> Result<&'static str> {
    match kind {
        "repo" => Ok(REPO),
        "download" => Ok(DOWNLOAD),
        _ => Err(FAILED),
    }
}

#[tauri::command]
pub fn ccauth_link(kind: String) -> Result<()> {
    crate::files::open_url(link(&kind)?).map_err(|_| FAILED)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: usize,
    site: String,
    host: String,
    model: String,
    kind: &'static str,
    status: &'static str,
    reason: &'static str,
    key_tail: String,
    imported: bool,
}

#[derive(Serialize)]
pub struct Scan {
    token: String,
    rows: Vec<Row>,
    skipped: usize,
    found: bool,
}

#[derive(Clone)]
struct Session {
    token: String,
    source: Source,
    digest: [u8; 32],
    cancel: watch::Sender<bool>,
}

static SESSIONS: LazyLock<Mutex<BTreeMap<String, Session>>> = LazyLock::new(Mutex::default);
static IMPORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn digest(data: &Data) -> [u8; 32] {
    let mut hash = Sha256::new();
    for row in &data.rows {
        for value in [
            &row.site,
            &row.config.base_url,
            row.config.wire_label(),
            &row.config.model,
            &row.key,
            row.status,
        ] {
            hash.update(value.len().to_le_bytes());
            hash.update(value);
        }
    }
    hash.finalize().into()
}

fn matches(a: &ProviderConfig, b: &ProviderConfig) -> bool {
    a.base_url.trim_end_matches('/') == b.base_url.trim_end_matches('/')
        && a.wire_label() == b.wire_label()
        && a.model == b.model
}

fn scan(state: &Doc, source: Source, data: Data) -> Result<Scan> {
    let token = new_provider_id();
    let session = Session {
        token: token.clone(),
        source,
        digest: digest(&data),
        cancel: watch::channel(false).0,
    };
    let settings = state.settings().clone();
    let mut pools = BTreeMap::new();
    let mut rows = Vec::new();
    for (id, row) in data.rows.into_iter().enumerate() {
        let mut imported = false;
        if let Some(p) = settings
            .providers
            .iter()
            .find(|p| matches(&p.config, &row.config))
        {
            let pool = pools.entry(&p.config.id).or_insert_with(|| {
                secrets::get_keys(state.secrets.as_ref(), &p.config.id, p.vouched())
            });
            imported = pool.as_ref().map_err(|_| FAILED)?.contains(&row.key);
        }
        rows.push(Row {
            id,
            site: row.site,
            host: row.host,
            model: row.config.model.clone(),
            kind: row.config.wire_label(),
            status: row.status,
            reason: row.status,
            key_tail: if row.key.len() > 4 {
                key_tail(&row.key)
            } else {
                String::new()
            },
            imported,
        });
    }
    if let Some(old) = SESSIONS
        .lock()
        .map_err(|_| FAILED)?
        .insert(state.label.clone(), session)
    {
        old.cancel.send_replace(true);
    }
    Ok(Scan {
        token,
        rows,
        skipped: data.skipped,
        found: data.found,
    })
}

#[tauri::command]
pub async fn ccauth_scan(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: Doc,
    export: bool,
) -> Result<Option<Scan>> {
    let source = if export {
        let Some(path) = crate::files::pick_open_kind(&app, &window, "JSON", &["json"]).await
        else {
            return Ok(None);
        };
        Source::Export(path)
    } else {
        Source::Home(
            source::root(
                std::env::var_os("CCAUTH_HOME").map(Into::into),
                std::env::home_dir(),
            )
            .ok_or(FAILED)?,
        )
    };
    tokio::task::spawn_blocking(move || {
        let data = source.load();
        let _guard = state.keys_lock.blocking_lock();
        scan(&state, source, data).map(Some)
    })
    .await
    .map_err(|_| FAILED)?
}

#[tauri::command]
pub fn ccauth_cancel(state: Doc, token: String) {
    if let Ok(mut sessions) = SESSIONS.lock()
        && sessions.get(&state.label).is_some_and(|s| s.token == token)
        && let Some(session) = sessions.remove(&state.label)
    {
        session.cancel.send_replace(true);
    }
}

fn classify(error: CommandError) -> &'static str {
    match error {
        CommandError::Provider(TranslateError::RateLimited { .. }) => "rate",
        CommandError::Provider(TranslateError::Server { .. }) => "server",
        CommandError::Provider(TranslateError::Network(_)) => "network",
        CommandError::Settings(_) => "timeout",
        CommandError::Provider(TranslateError::Rejected { status, message }) => {
            let lower = message.to_lowercase();
            let has = |terms: &[&str]| terms.iter().any(|s| lower.contains(s));
            let client_only = has(&[
                "unauthorized client",
                "unsupported client",
                "client not allowed",
                "only allows codex",
                "official codex",
                "official client",
            ]) || has(&["仅支持", "仅允许", "只支持", "只允许"])
                && has(&["客户端", "codex", "claude code"]);
            if matches!(status, 400 | 401 | 403) && client_only {
                "unsupported"
            } else if status == 402 || has(&["quota", "balance", "credit", "余额", "额度"]) {
                "quota"
            } else if status == 404
                || has(&[
                    "model_not_found",
                    "model not found",
                    "does not exist",
                    "模型不存在",
                ])
            {
                "model"
            } else if status == 401
                || has(&[
                    "invalid api",
                    "invalid key",
                    "invalid_api_key",
                    "incorrect api",
                    "密钥无效",
                    "无效的令牌",
                ])
            {
                "invalid"
            } else {
                "rejected"
            }
        }
        _ => "rejected",
    }
}

async fn check(row: &Candidate) -> &'static str {
    if !row.enabled() {
        return row.status;
    }
    let key = row.key.clone();
    let Ok(model) = HttpProvider::new(
        light_config(&row.config),
        Arc::new(move || Ok(vec![key.clone()])),
        Arc::new(DefaultPrompts),
        Arc::new(NoObserver),
    ) else {
        return "rejected";
    };
    match ask_test(&model.single_attempt(), Duration::from_secs(90)).await {
        Ok(answer) if !answer.answer.is_empty() => "passed",
        Ok(_) => "rejected",
        Err(error) => match classify(error) {
            // ccauth got an answer with this key: the site is only full now.
            "rate" if row.status == "available" => "passed",
            reason => reason,
        },
    }
}

fn append(settings: &mut AppSettings, row: &Candidate) -> usize {
    if let Some(index) = settings
        .providers
        .iter()
        .position(|p| matches(&p.config, &row.config))
    {
        return index;
    }
    let mut config = row.config.clone();
    config.id = new_provider_id();
    settings.providers.push(ProviderEntry {
        config,
        has_key: false,
        key_count: 0,
        key_names: Default::default(),
        key_through: Default::default(),
        key_parts: 0,
        key_ignored: Default::default(),
    });
    settings.providers.len() - 1
}

fn commit(state: &Doc, rows: &[Candidate], cancel: &watch::Receiver<bool>) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let _guard = state.keys_lock.blocking_lock();
    state.settings_writable().map_err(|_| FAILED)?;
    let store = state.secrets.as_ref();
    let original = state.settings().clone();
    let mut settings = original.clone();
    let mut groups = BTreeMap::<usize, Vec<&Candidate>>::new();
    for row in rows {
        groups
            .entry(append(&mut settings, row))
            .or_default()
            .push(row);
    }
    let mut undo = Vec::new();
    let result = (|| {
        for (index, group) in groups {
            if *cancel.borrow() {
                return Err("cancelled");
            }
            let p = &mut settings.providers[index];
            let id = p.config.id.clone();
            let before = secrets::read_stored(store, &id).map_err(|_| FAILED)?;
            let mut keys = before.keys(p.vouched());
            let count = keys.len();
            if count < p.key_count {
                return Err(FAILED);
            }
            for row in group {
                if !keys.contains(&row.key) {
                    keys.push(row.key.clone());
                    p.key_names
                        .insert(key_fingerprint(&row.key), row.site.clone());
                }
            }
            if keys.len() == count {
                continue;
            }
            if keys.len() > MAX_KEYS {
                return Err("limit");
            }
            let parts = secrets::set_keys(store, &id, &keys, Some(&before)).map_err(|_| FAILED)?;
            settings.set_key_count(&id, keys.len(), parts);
            undo.push((id, before, parts));
        }
        let mut current = state.settings();
        let mut next = current.clone();
        for (id, _, _) in &undo {
            let entry = settings.provider(id).ok_or(FAILED)?;
            if let Some(old) = next.provider_mut(id) {
                old.key_names.clone_from(&entry.key_names);
                next.set_key_count(id, entry.key_count, entry.key_parts);
            } else {
                next.providers.push(entry.clone());
            }
        }
        let cancelled = cancel.borrow();
        if *cancelled {
            return Err("cancelled");
        }
        if !undo.is_empty() {
            state.persist(&next).map_err(|_| FAILED)?;
            *current = next;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut failure = error;
        for (id, before, parts) in undo.into_iter().rev() {
            if secrets::write_stored(store, &id, &before, parts).is_err() {
                failure = "rollback";
            }
        }
        return Err(failure);
    }
    for (id, _, _) in &undo {
        if state.reload_keys(id).is_err() {
            let mut failure = FAILED;
            for (account, before, parts) in undo.iter().rev() {
                if secrets::write_stored(store, account, before, *parts).is_err() {
                    failure = "rollback";
                }
            }
            let mut current = state.settings();
            current.providers = original.providers;
            if state.persist(&current).is_err() {
                failure = "rollback";
            }
            drop(current);
            for (account, _, _) in &undo {
                let _ = state.reload_keys(account);
            }
            return Err(failure);
        }
    }
    for (id, _, _) in undo {
        state.squeeze.keys_changed(&id);
    }
    Ok(())
}

#[derive(Clone, Serialize)]
pub struct Progress {
    id: usize,
    status: &'static str,
}

/// Test the rows `ids` of one site in turn, and send each outcome.
async fn check_site(
    rows: Arc<[Candidate]>,
    ids: Vec<usize>,
    slots: Arc<Semaphore>,
    events: mpsc::UnboundedSender<Progress>,
) {
    let Ok(_slot) = slots.acquire().await else {
        return;
    };
    let mut tested = BTreeMap::new();
    for id in ids {
        let row = &rows[id];
        let identity = (
            &row.config.base_url,
            row.config.wire_label(),
            &row.config.model,
            &row.key,
        );
        let status = if !row.enabled() {
            row.status
        } else if let Some(&previous) = tested.get(&identity) {
            previous
        } else {
            let _ = events.send(Progress {
                id,
                status: "testing",
            });
            let status = check(row).await;
            tested.insert(identity, status);
            status
        };
        let _ = events.send(Progress { id, status });
    }
}

async fn run(
    state: Doc,
    session: Session,
    ids: BTreeSet<usize>,
    report: impl Fn(Progress),
) -> Result<Vec<Progress>> {
    let _guard = IMPORT.lock().await;
    let mut cancel = session.cancel.subscribe();
    let data = tokio::task::spawn_blocking(move || session.source.load())
        .await
        .map_err(|_| FAILED)?;
    if digest(&data) != session.digest || ids.iter().any(|&id| id >= data.rows.len()) {
        return Err(STALE);
    }
    if *cancel.borrow() {
        return Err("cancelled");
    }
    let rows: Arc<[Candidate]> = data.rows.into();
    let mut hosts = BTreeMap::<&str, Vec<usize>>::new();
    for &id in &ids {
        hosts.entry(&rows[id].host).or_default().push(id);
    }
    let (send, mut events) = mpsc::unbounded_channel();
    let slots = Arc::new(Semaphore::new(SITES_AT_ONCE));
    // Dropped on return, which ends the requests still open.
    let mut tasks = JoinSet::new();
    for ids in hosts.into_values() {
        tasks.spawn(check_site(rows.clone(), ids, slots.clone(), send.clone()));
    }
    drop(send);
    let mut statuses = BTreeMap::new();
    loop {
        let event: Progress = tokio::select! {
            _ = cancel.changed() => return Err("cancelled"),
            event = events.recv() => match event {
                Some(event) => event,
                None => break,
            },
        };
        if event.status != "testing" {
            statuses.insert(event.id, event.status);
        }
        report(event);
    }
    if statuses.len() != ids.len() {
        return Err(FAILED);
    }
    let passed = statuses
        .iter()
        .filter(|(_, status)| **status == "passed")
        .map(|(&id, _)| rows[id].clone())
        .collect::<Vec<_>>();
    let outcomes = statuses
        .into_iter()
        .map(|(id, status)| Progress {
            id,
            status: if status == "passed" {
                "imported"
            } else {
                status
            },
        })
        .collect();
    tokio::task::spawn_blocking(move || commit(&state, &passed, &cancel))
        .await
        .map_err(|_| FAILED)??;
    Ok(outcomes)
}

#[tauri::command]
pub async fn ccauth_import(
    state: Doc,
    token: String,
    ids: BTreeSet<usize>,
    progress: tauri::ipc::Channel<Progress>,
) -> Result<Vec<Progress>> {
    let session = SESSIONS
        .lock()
        .map_err(|_| FAILED)?
        .get(&state.label)
        .filter(|s| s.token == token)
        .cloned()
        .ok_or(STALE)?;
    run(state, session, ids, |event| {
        let _ = progress.send(event);
    })
    .await
}
