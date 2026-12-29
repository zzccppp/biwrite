use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use biwrite_providers::{ProviderConfig, ProviderKind, WireApi, config::anthropic_base};
use serde::{Deserialize, de::DeserializeOwned};

use crate::secrets;

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FILES: usize = 512;
const MAX_ROWS: usize = 4096;

#[derive(Clone)]
pub(super) enum Source {
    Home(PathBuf),
    Export(PathBuf),
}

pub(super) fn root(custom: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    custom
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|p| p.join(".ccauth")))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Station {
    name: String,
    url: String,
    key: String,
    mode: String,
    models: Vec<String>,
}

#[derive(Deserialize)]
struct Export {
    ccauth_export_version: u32,
    stations: Vec<Item<Station>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Item<T> {
    Valid(T),
    Invalid(serde::de::IgnoredAny),
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Probe {
    results: Vec<Item<ResultRow>>,
    catalogs: BTreeMap<String, Item<Vec<String>>>,
}

/// `model`, `available` and `endpoint` are null when the site did not answer.
#[derive(Deserialize)]
struct ResultRow {
    site: String,
    model: Option<String>,
    available: Option<bool>,
    endpoint: Option<String>,
    reason: Option<String>,
    client: Option<String>,
    checked_at: Option<String>,
    /// Left over from before the last daily check.
    #[serde(skip)]
    old: bool,
}

impl ResultRow {
    /// The day of the check, as a day number.
    fn day(&self) -> Option<i32> {
        let mut parts = self.checked_at.as_deref()?.get(..10)?.split('-');
        let year = parts.next()?.parse().ok()?;
        let month = parts.next()?.parse::<u8>().ok()?.try_into().ok()?;
        let day = parts.next()?.parse().ok()?;
        let date = time::Date::from_calendar_date(year, month, day).ok()?;
        Some(date.to_julian_day())
    }
}

/// `probe_off`: sites whose owner turned one-off requests off in ccauth.
#[derive(Deserialize, Default)]
#[serde(default)]
struct State {
    probe_off: Vec<String>,
}

#[derive(Clone, PartialEq)]
pub(super) struct Candidate {
    pub config: ProviderConfig,
    pub site: String,
    pub host: String,
    pub key: String,
    pub status: &'static str,
}

impl Candidate {
    /// It can be imported, whether or not ccauth got an answer.
    pub fn enabled(&self) -> bool {
        matches!(self.status, "available" | "unknown" | "unavailable")
    }

    /// Usable rows come first in the list.
    fn rank(&self) -> usize {
        ["available", "unknown", "unavailable"]
            .iter()
            .position(|s| *s == self.status)
            .unwrap_or(3)
    }
}

#[derive(Default)]
pub(super) struct Data {
    pub rows: Vec<Candidate>,
    pub skipped: usize,
    pub found: bool,
}

fn read<T: DeserializeOwned>(root: &Path, file: &Path, budget: &mut u64) -> Option<T> {
    let path = file.canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() {
        return None;
    }
    let limit = MAX_BYTES.min(*budget);
    if path.metadata().ok()?.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    *budget = budget.saturating_sub(bytes.len() as u64);
    if bytes.len() as u64 > limit {
        return None;
    }
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()
}

impl Source {
    pub fn load(&self) -> Data {
        let mut data = self.read();
        // ccauth checks its sites every day. With something available, the
        // rows that cannot be imported are left out; the ones it could not
        // reach stay, for the author to choose. With nothing available,
        // every row stays and says why.
        if data.rows.iter().any(|r| r.status == "available") {
            data.rows.retain(Candidate::enabled);
        }
        data.rows.sort_by_key(Candidate::rank);
        data
    }

    fn read(&self) -> Data {
        let mut data = Data::default();
        let mut budget = MAX_BYTES * 4;
        let mut sites = BTreeMap::<String, Station>::new();
        let mut probe = Probe::default();
        match self {
            Source::Export(path) => {
                data.found = true;
                let export = path
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .and_then(|dir| read::<Export>(&dir, path, &mut budget));
                let Some(export) = export.filter(|e| e.ccauth_export_version == 1) else {
                    data.skipped += 1;
                    return data;
                };
                data.skipped += export.stations.len().saturating_sub(MAX_FILES);
                for item in export.stations.into_iter().take(MAX_FILES) {
                    if let Item::Valid(site) = item {
                        sites.insert(site.name.clone(), site);
                    } else {
                        data.skipped += 1;
                    }
                }
            }
            Source::Home(path) => {
                let Ok(dir) = path.canonicalize() else {
                    return data;
                };
                data.found = dir.is_dir();
                let mut left = MAX_FILES;
                for folder in ["sites", "providers"] {
                    let Ok(sub) = dir.join("agy").join(folder).canonicalize() else {
                        continue;
                    };
                    if !sub.starts_with(&dir) {
                        data.skipped += 1;
                        continue;
                    }
                    let Ok(entries) = fs::read_dir(sub) else {
                        continue;
                    };
                    for entry in entries.flatten().take(MAX_FILES * 2) {
                        let file = entry.path();
                        if file.extension().is_none_or(|ext| ext != "json") {
                            continue;
                        }
                        if left == 0 {
                            data.skipped += 1;
                            break;
                        }
                        left -= 1;
                        let Some(src) = read::<Station>(&dir, &file, &mut budget) else {
                            data.skipped += 1;
                            continue;
                        };
                        let Some(name) = file.file_stem().and_then(|s| s.to_str()) else {
                            continue;
                        };
                        let site = sites.entry(name.to_owned()).or_default();
                        if site.url.is_empty() {
                            site.url = src.url;
                        }
                        if site.key.is_empty() {
                            site.key = src.key;
                        }
                        if site.mode.is_empty() {
                            site.mode = src.mode;
                        }
                        site.models.extend(src.models);
                    }
                }
                let state = dir.join("agy").join("state.json");
                let state = read::<State>(&dir, &state, &mut budget).unwrap_or_default();
                for name in state.probe_off {
                    sites.remove(&name);
                }
                let file = dir.join("probe.json");
                if file.symlink_metadata().is_ok() {
                    if let Some(p) = read(&dir, &file, &mut budget) {
                        probe = p;
                    } else {
                        data.skipped += 1;
                    }
                }
            }
        }
        let mut results = BTreeMap::new();
        let newest = probe.results.iter().filter_map(|item| match item {
            Item::Valid(row) => row.day(),
            Item::Invalid(_) => None,
        });
        let newest = newest.max();
        for item in probe.results {
            if let Item::Valid(mut row) = item {
                row.old = row
                    .day()
                    .zip(newest)
                    .is_some_and(|(day, last)| day + 1 < last);
                if let Some(site) = sites.get_mut(&row.site)
                    && let Some(model) = row.model.clone().filter(|m| !m.is_empty())
                {
                    site.models.push(model.clone());
                    let key = (row.site.clone(), model);
                    if !results.get(&key).is_some_and(restricted) {
                        results.insert(key, row);
                    }
                }
            } else {
                data.skipped += 1;
            }
        }
        for (name, mut site) in sites {
            match probe.catalogs.remove(&name) {
                Some(Item::Valid(models)) => site.models.extend(models),
                Some(Item::Invalid(_)) => data.skipped += 1,
                None => {}
            }
            let models = std::mem::take(&mut site.models)
                .into_iter()
                .collect::<BTreeSet<_>>();
            if models.is_empty() {
                match candidate(&name, &site, "", None) {
                    Some(row) => data.rows.push(row),
                    None => data.skipped += 1,
                }
            }
            for model in models {
                if data.rows.len() >= MAX_ROWS {
                    data.skipped += 1;
                    return data;
                }
                let result = results.remove(&(name.clone(), model.clone()));
                match candidate(&name, &site, &model, result.as_ref()) {
                    Some(row) => data.rows.push(row),
                    None => data.skipped += 1,
                }
            }
        }
        data
    }
}

fn restricted(row: &ResultRow) -> bool {
    row.client.as_deref() == Some("codex")
        || row.reason.as_ref().is_some_and(|r| {
            r.contains("仅允许官方 Codex 客户端")
                || r.to_lowercase().contains("requires official codex client")
        })
}

/// Sites that answer ccauth but turn BiWrite away.
fn refuses(host: &str) -> bool {
    host == "agentrouter.org" || host.ends_with(".agentrouter.org")
}

/// A row of the list; an empty `model` stands for a site whose models are unknown.
fn candidate(
    name: &str,
    site: &Station,
    model: &str,
    result: Option<&ResultRow>,
) -> Option<Candidate> {
    let name = secrets::name_to_store(name).ok()?;
    let key = site.key.trim();
    if name.is_empty()
        || model.len() > 256
        || model.chars().any(char::is_control)
        || secrets::may_be_secret(model)
        || site.url.len() > 2048
        || key.len() > 4096
        || key.bytes().any(|b| !b.is_ascii_graphic())
    {
        return None;
    }
    let url = reqwest::Url::parse(site.url.trim()).ok()?;
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let host = url.host_str()?.to_owned();
    if !key.is_empty()
        && [&name, &host, &site.url, model]
            .iter()
            .any(|s| s.contains(key))
    {
        return None;
    }
    let base = url.as_str().trim_end_matches('/');
    let endpoint = result
        .and_then(|r| r.endpoint.as_deref())
        .unwrap_or(&site.mode);
    let mut config = ProviderConfig {
        name: format!("{name} · {model}"),
        kind: ProviderKind::OpenaiCompatible,
        model: model.into(),
        base_url: format!("{}/v1", anthropic_base(base)),
        ..Default::default()
    };
    let mut status = match result.filter(|r| !r.old).map(|r| r.available) {
        None => "unknown",
        Some(Some(true)) => "available",
        Some(_) => "unavailable",
    };
    match endpoint {
        "/v1/responses" | "responses" | "codex" => config.wire_api = WireApi::Responses,
        "/v1/messages" | "anthropic" | "claude" | "messages" => {
            config.kind = ProviderKind::Anthropic;
            config.base_url = anthropic_base(base).into();
        }
        e if e.starts_with("/v1beta/") || e == "gemini" => {
            config.base_url = format!(
                "{}/v1beta/openai",
                anthropic_base(base).trim_end_matches("/v1beta")
            );
        }
        _ => {}
    }
    if model.is_empty() {
        status = "untested";
    }
    if key.is_empty() {
        status = "missing";
    }
    if result.is_some_and(restricted) || refuses(&host) {
        status = "unsupported";
    }
    Some(Candidate {
        config: if model.is_empty() {
            config.validated_for_models().ok()?
        } else {
            config.validated().ok()?
        },
        site: name,
        host,
        key: key.into(),
        status,
    })
}
