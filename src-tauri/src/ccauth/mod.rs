//! Import API accounts from ccauth, by what its own checks found. Nothing is
//! sent to a site here. Never serialize a station.
mod source;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, Mutex};

use biwrite_providers::{ProviderConfig, key_fingerprint, key_tail};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::secrets::{self, MAX_KEYS};
use crate::settings::{AppSettings, ProviderEntry};
use crate::settings_commands::new_provider_id;
use crate::state::Doc;
use source::{Candidate, Data, Source};

const REPO: &str = "https://github.com/qzkinhit/ccauth";
const DOWNLOAD: &str = "https://github.com/qzkinhit/ccauth/releases/latest";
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
    Ok(())
}

/// What became of a selected row: imported, or why it cannot be.
#[derive(Clone, Serialize)]
pub struct Outcome {
    id: usize,
    status: &'static str,
}

/// Save the rows `ids` as they are listed. No request goes out: whether a
/// key works is for ccauth to check, or for the author with the test button.
async fn import(state: Doc, session: Session, ids: BTreeSet<usize>) -> Result<Vec<Outcome>> {
    let _guard = IMPORT.lock().await;
    let cancel = session.cancel.subscribe();
    tokio::task::spawn_blocking(move || {
        let data = session.source.load();
        if digest(&data) != session.digest || ids.iter().any(|&id| id >= data.rows.len()) {
            return Err(STALE);
        }
        if *cancel.borrow() {
            return Err("cancelled");
        }
        let chosen = ids
            .iter()
            .map(|&id| &data.rows[id])
            .filter(|row| row.enabled())
            .cloned()
            .collect::<Vec<_>>();
        commit(&state, &chosen, &cancel)?;
        Ok(ids
            .into_iter()
            .map(|id| Outcome {
                id,
                status: match &data.rows[id] {
                    row if row.enabled() => "imported",
                    row => row.status,
                },
            })
            .collect())
    })
    .await
    .map_err(|_| FAILED)?
}

#[tauri::command]
pub async fn ccauth_import(
    state: Doc,
    token: String,
    ids: BTreeSet<usize>,
) -> Result<Vec<Outcome>> {
    let session = SESSIONS
        .lock()
        .map_err(|_| FAILED)?
        .get(&state.label)
        .filter(|s| s.token == token)
        .cloned()
        .ok_or(STALE)?;
    import(state, session, ids).await
}
