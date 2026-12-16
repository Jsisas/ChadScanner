//! Item, task, hideout and trader data from json.tarkov.dev (plus TarkovTracker's extra tasks and their names), cached on
//! disk and refreshed in the background.
use crate::config::Mode;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

pub const ENDPOINTS: [&str; 10] =
    ["items", "items_en", "tasks", "tasks_en", "hideout", "hideout_en", "traders", "traders_en", "barters", "crafts"];
/// Cache/body key of TarkovTracker's `tasks-core` (json.tarkov.dev plus tasks only its overlay has; names are `@tt:`
/// references resolved through `TRACKER_STRINGS`). Optional: kept out of `ENDPOINTS`, which are all required.
const TRACKER_TASKS: &str = "tt_tasks_core";
/// Cache/body key of TarkovTracker's `strings` bundle, pruned to task names
/// (`@tt:overlay:/tasks/<id>/name` and `@tt:overlay:/modes/<mode>/tasks/<id>/name`).
/// Optional, like `TRACKER_TASKS`.
const TRACKER_STRINGS: &str = "tt_strings";
const REFRESH: Duration = Duration::from_secs(600);
const RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub struct TraderPrice {
    pub trader: String,
    pub price_rub: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub id: String,
    pub short_name: String,
    /// Full English name; TarkovTracker searches and labels cards by it.
    pub name: String,
    pub width: i64,
    pub height: i64,
    pub avg24h: Option<i64>,
    pub sell_to_trader: Vec<TraderPrice>,
}

impl Item {
    /// avg24hPrice per inventory slot (integer division, as RatScanner).
    pub fn price_per_slot(&self) -> Option<i64> {
        self.avg24h.map(|p| p / (self.width * self.height).max(1))
    }

    pub fn best_trader(&self) -> Option<&TraderPrice> {
        self.sell_to_trader.iter().max_by_key(|t| t.price_rub)
    }
}

#[derive(Debug, Clone, Default)]
pub struct TaskRequirement {
    pub task: String,
    pub status: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TraderRequirement {
    pub trader: String,
    pub requirement_type: String,
    pub compare_method: String,
    pub value: f64,
}

#[derive(Debug, Clone, Default)]
pub struct OtherRequirement {
    pub kind: String,
    pub variable_id: String,
    pub compare_method: String,
    pub value: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Objective {
    pub id: String,
    pub kind: String,
    pub count: u32,
    pub optional: bool,
    pub found_in_raid: bool,
    pub items: Vec<String>,
    /// `mark` objectives.
    pub marker_item: Option<String>,
    /// `buildWeapon` objectives.
    pub build_item: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub min_player_level: u32,
    pub task_requirements: Vec<TaskRequirement>,
    pub trader_requirements: Vec<TraderRequirement>,
    pub other_requirements: Vec<OtherRequirement>,
    pub faction_name: String,
    pub kappa_required: bool,
    pub lightkeeper_required: bool,
    pub objectives: Vec<Objective>,
}

#[derive(Debug, Clone, Default)]
pub struct HideoutRequirement {
    pub id: String,
    pub item: String,
    pub count: u32,
    pub fir: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StationLevel {
    /// `"<station>-<level>"`, TarkovTracker's hideout module id.
    pub id: String,
    pub level: u8,
    pub item_requirements: Vec<HideoutRequirement>,
    /// (station id, level) that must be built first.
    pub station_requirements: Vec<(String, u8)>,
    pub trader_requirements: Vec<TraderRequirement>,
}

#[derive(Debug, Clone, Default)]
pub struct Station {
    pub id: String,
    pub name: String,
    pub levels: Vec<StationLevel>,
}

/// Barter or craft: only the inputs matter here.
#[derive(Debug, Clone, Default)]
pub struct Recipe {
    pub required_items: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub items: HashMap<String, Item>,
    pub tasks: HashMap<String, Task>,
    pub stations: Vec<Station>,
    pub barters: Vec<Recipe>,
    pub crafts: Vec<Recipe>,
    /// Trader id → name.
    pub traders: HashMap<String, String>,
    /// Story-chain counter id → (required value, task id) of every task it gates.
    pub chains: HashMap<String, Vec<(f64, String)>>,
    /// Task id → number of tasks that (transitively) require it.
    pub task_unlocks: HashMap<String, u32>,
    /// Station level id → number of station levels that (transitively) require it.
    pub level_unlocks: HashMap<String, u32>,
    /// Tasks json.tarkov.dev lists but TarkovTracker's task list for this mode lacks; empty when that list isn't loaded.
    pub untracked: HashSet<String>,
}

/// For each node, how many nodes are reachable through `edges` (node → direct dependents).
fn reach_counts(edges: &HashMap<String, Vec<String>>) -> HashMap<String, u32> {
    edges
        .keys()
        .map(|start| {
            let mut seen = std::collections::HashSet::new();
            let mut stack: Vec<&String> = edges[start].iter().collect();
            while let Some(n) = stack.pop() {
                if seen.insert(n) {
                    stack.extend(edges.get(n).into_iter().flatten());
                }
            }
            (start.clone(), seen.len() as u32)
        })
        .collect()
}

impl Catalog {
    fn compute_unlocks(&mut self) {
        let mut task_edges: HashMap<String, Vec<String>> = HashMap::new();
        for t in self.tasks.values() {
            for r in &t.task_requirements {
                task_edges.entry(r.task.clone()).or_default().push(t.id.clone());
            }
        }
        self.task_unlocks = reach_counts(&task_edges);

        let mut level_edges: HashMap<String, Vec<String>> = HashMap::new();
        let id_of = |station: &str, level: u8| {
            self.stations.iter().find(|s| s.id == station)?.levels.iter().find(|l| l.level == level).map(|l| l.id.clone())
        };
        for s in &self.stations {
            for (i, l) in s.levels.iter().enumerate() {
                if let Some(next) = s.levels.get(i + 1) {
                    level_edges.entry(l.id.clone()).or_default().push(next.id.clone());
                }
                for (rs, rl) in &l.station_requirements {
                    if let Some(req) = id_of(rs, *rl) {
                        level_edges.entry(req).or_default().push(l.id.clone());
                    }
                }
            }
        }
        self.level_unlocks = reach_counts(&level_edges);
    }
}

// ---- raw json.tarkov.dev shapes (only the fields used) ----

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTraderPrice {
    trader: String,
    #[serde(rename = "priceRUB")]
    price_rub: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawItem {
    id: String,
    short_name: String,
    name: String,
    width: i64,
    height: i64,
    avg24h_price: Option<f64>,
    sell_to_trader: Vec<RawTraderPrice>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTaskReq {
    task: String,
    status: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTraderReq {
    trader: String,
    requirement_type: String,
    compare_method: String,
    value: f64,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawOtherReq {
    #[serde(rename = "type")]
    kind: String,
    variable_id: Option<String>,
    compare_method: Option<String>,
    value: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawObjective {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    count: Option<f64>,
    optional: bool,
    found_in_raid: bool,
    items: Vec<Value>,
    marker_item: Option<Value>,
    item: Option<Value>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTask {
    id: String,
    name: String,
    min_player_level: Option<u32>,
    task_requirements: Vec<RawTaskReq>,
    trader_requirements: Vec<RawTraderReq>,
    other_requirements: Vec<RawOtherReq>,
    faction_name: Option<String>,
    kappa_required: Option<bool>,
    lightkeeper_required: Option<bool>,
    objectives: Vec<RawObjective>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawAttributes {
    #[serde(rename = "foundInRaid")]
    found_in_raid: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawHideoutReq {
    id: String,
    item: Option<Value>,
    count: Option<f64>,
    attributes: Option<RawAttributes>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawLevel {
    id: String,
    level: u8,
    item_requirements: Vec<RawHideoutReq>,
    station_level_requirements: Vec<RawStationReq>,
    trader_requirements: Vec<RawTraderReq>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawStationReq {
    station: Option<Value>,
    level: u8,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawStation {
    id: String,
    name: String,
    levels: Vec<RawLevel>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawCount {
    item: Option<Value>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawRecipe {
    required_items: Vec<RawCount>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawTrader {
    id: String,
    name: String,
}

/// An item reference: either an id string or an object with an `id`.
fn ref_id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => o.get("id").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

fn data(body: &[u8]) -> anyhow::Result<Value> {
    let mut v: Value = serde_json::from_slice(body)?;
    Ok(v.get_mut("data").map(Value::take).ok_or_else(|| anyhow::anyhow!("no `data` field"))?)
}

fn translations(body: &[u8]) -> anyhow::Result<HashMap<String, String>> {
    Ok(serde_json::from_value(data(body)?)?)
}

fn tr(map: &HashMap<String, String>, key: &str) -> String {
    map.get(key).cloned().unwrap_or_else(|| key.to_owned())
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTrackerTaskReq {
    task: Option<Value>,
    status: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTrackerTraderReq {
    trader: Option<Value>,
    requirement_type: Option<String>,
    compare_method: Option<String>,
    value: Option<f64>,
}

/// A task as `tasks-core` serves it: references are `{id, name}` objects and most fields may be absent or null.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawTrackerTask {
    id: String,
    name: Option<String>,
    min_player_level: Option<u32>,
    task_requirements: Option<Vec<RawTrackerTaskReq>>,
    normalized_trader_requirements: Option<Vec<RawTrackerTraderReq>>,
    other_requirements: Option<Vec<RawOtherReq>>,
    faction_name: Option<String>,
    kappa_required: Option<bool>,
    lightkeeper_required: Option<bool>,
    objectives: Option<Vec<RawObjective>>,
}

impl From<RawTrackerTask> for RawTask {
    fn from(t: RawTrackerTask) -> RawTask {
        RawTask {
            name: t.name.unwrap_or_else(|| t.id.clone()),
            id: t.id,
            min_player_level: t.min_player_level,
            task_requirements: t
                .task_requirements
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| Some(RawTaskReq { task: r.task.as_ref().and_then(ref_id)?, status: r.status.unwrap_or_default() }))
                .collect(),
            trader_requirements: t
                .normalized_trader_requirements
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| {
                    Some(RawTraderReq {
                        trader: r.trader.as_ref().and_then(ref_id)?,
                        requirement_type: r.requirement_type.unwrap_or_default(),
                        compare_method: r.compare_method.unwrap_or_default(),
                        value: r.value.unwrap_or(0.0),
                    })
                })
                .collect(),
            other_requirements: t.other_requirements.unwrap_or_default(),
            faction_name: t.faction_name,
            kappa_required: t.kappa_required,
            lightkeeper_required: t.lightkeeper_required,
            objectives: t.objectives.unwrap_or_default(),
        }
    }
}

/// Tasks from a `tasks-core` response. Never fails: an unusable response or element is logged and skipped.
fn tracker_tasks(body: &[u8]) -> Vec<RawTask> {
    let list = match data(body) {
        Ok(mut d) => d.get_mut("tasks").map(Value::take),
        Err(e) => {
            log::warn!("TarkovTracker tasks unusable: {e:#}");
            return Vec::new();
        }
    };
    let Some(Value::Array(list)) = list else {
        log::warn!("TarkovTracker tasks unusable: no `tasks` array");
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|v| match serde_json::from_value::<RawTrackerTask>(v) {
            Ok(t) if !t.id.is_empty() => Some(RawTask::from(t)),
            Ok(_) => None,
            Err(e) => {
                log::warn!("TarkovTracker task skipped: {e}");
                None
            }
        })
        .collect()
}

fn is_overlay_task_name_key(k: &str) -> bool {
    let rest = if let Some(r) = k.strip_prefix("@tt:overlay:/tasks/") {
        r
    } else if let Some(r) = k.strip_prefix("@tt:overlay:/modes/") {
        let Some((_, after_tasks)) = r.split_once("/tasks/") else {
            return false;
        };
        after_tasks
    } else {
        return false;
    };
    matches!(rest.split_once('/'), Some((id, "name")) if !id.is_empty())
}

/// The `strings` bundle reduced to task names (the full one is ~7 MB), keeping its overlay version for cache checks.
fn prune_strings(body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let v: Value = serde_json::from_slice(body)?;
    let strings = v
        .pointer("/data/strings")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("no `strings` object"))?;
    let kept: serde_json::Map<String, Value> = strings
        .iter()
        .filter(|(k, v)| is_overlay_task_name_key(k) && v.is_string())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    anyhow::ensure!(!kept.is_empty(), "no task names");
    let version = v.pointer("/dataOverlay/version").and_then(Value::as_str);
    Ok(serde_json::to_vec(&serde_json::json!({"data":{"strings": kept}, "dataOverlay":{"version": version}}))?)
}

fn strings_version(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v.pointer("/dataOverlay/version").and_then(Value::as_str).map(str::to_owned)
}

/// Resolved names from a (pruned) strings bundle. Never fails: an unusable body is logged and gives an empty map.
fn tracker_strings(body: &[u8]) -> HashMap<String, String> {
    let parsed = data(body).and_then(|mut d| Ok(serde_json::from_value(d.get_mut("strings").map(Value::take).unwrap_or_default())?));
    parsed.unwrap_or_else(|e| {
        log::warn!("TarkovTracker strings unusable: {e:#}");
        HashMap::new()
    })
}

/// A tasks-core name: `@tt:` references resolve through the strings bundle; an unresolved one falls back to the
/// task id made readable (`placeholder_pay_the_fare` -> "Pay the fare") rather than showing the reference.
fn tracker_task_name(strings: &HashMap<String, String>, name: &str, id: &str) -> String {
    if !name.starts_with("@tt:") {
        return name.to_owned();
    }
    if let Some(s) = strings.get(name) {
        return s.clone();
    }
    let readable = id.strip_prefix("placeholder_").unwrap_or(id).replace('_', " ");
    let mut chars = readable.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or(readable)
}

fn task_from_raw(r: RawTask, tasks_en: &HashMap<String, String>, chains: &mut HashMap<String, Vec<(f64, String)>>) -> Task {
    let other_requirements: Vec<OtherRequirement> = r
        .other_requirements
        .into_iter()
        .map(|o| OtherRequirement {
            kind: o.kind,
            variable_id: o.variable_id.unwrap_or_default(),
            compare_method: o.compare_method.unwrap_or_default(),
            value: o.value.unwrap_or(0.0),
        })
        .collect();
    for o in &other_requirements {
        if !o.variable_id.is_empty() && o.kind.eq_ignore_ascii_case("globalVariable") {
            chains.entry(o.variable_id.clone()).or_default().push((o.value, r.id.clone()));
        }
    }
    Task {
        name: tr(tasks_en, &r.name),
        min_player_level: r.min_player_level.unwrap_or(0),
        task_requirements: r.task_requirements.into_iter().map(|t| TaskRequirement { task: t.task, status: t.status }).collect(),
        trader_requirements: r
            .trader_requirements
            .into_iter()
            .map(|t| TraderRequirement {
                trader: t.trader,
                requirement_type: t.requirement_type,
                compare_method: t.compare_method,
                value: t.value,
            })
            .collect(),
        other_requirements,
        faction_name: r.faction_name.unwrap_or_default(),
        kappa_required: r.kappa_required.unwrap_or(false),
        lightkeeper_required: r.lightkeeper_required.unwrap_or(false),
        objectives: r
            .objectives
            .into_iter()
            .map(|o| Objective {
                id: o.id,
                kind: o.kind,
                count: o.count.unwrap_or(0.0).max(0.0) as u32,
                optional: o.optional,
                found_in_raid: o.found_in_raid,
                items: o.items.iter().filter_map(ref_id).collect(),
                marker_item: o.marker_item.as_ref().and_then(ref_id),
                build_item: o.item.as_ref().and_then(ref_id),
            })
            .collect(),
        id: r.id,
    }
}

impl Catalog {
    /// `bodies`: raw response per endpoint name in `ENDPOINTS`.
    pub fn build(bodies: &HashMap<&str, Vec<u8>>) -> anyhow::Result<Catalog> {
        let body = |name: &str| bodies.get(name).map(Vec::as_slice).ok_or_else(|| anyhow::anyhow!("missing {name}"));
        let items_en = translations(body("items_en")?)?;
        let tasks_en = translations(body("tasks_en")?)?;
        let hideout_en = translations(body("hideout_en")?)?;
        let traders_en = translations(body("traders_en")?)?;

        let mut items_data = data(body("items")?)?;
        let raw_items: HashMap<String, RawItem> = serde_json::from_value(items_data.get_mut("items").map(Value::take).unwrap_or_default())?;
        let items = raw_items
            .into_values()
            .map(|r| {
                let item = Item {
                    short_name: tr(&items_en, &r.short_name),
                    name: tr(&items_en, &r.name),
                    width: r.width,
                    height: r.height,
                    avg24h: r.avg24h_price.filter(|p| *p > 0.0).map(|p| p as i64),
                    sell_to_trader: r
                        .sell_to_trader
                        .into_iter()
                        .map(|t| TraderPrice { trader: t.trader, price_rub: t.price_rub.unwrap_or(0.0) as i64 })
                        .collect(),
                    id: r.id,
                };
                (item.id.clone(), item)
            })
            .collect();

        let mut tasks_data = data(body("tasks")?)?;
        let raw_tasks: HashMap<String, RawTask> = serde_json::from_value(tasks_data.get_mut("tasks").map(Value::take).unwrap_or_default())?;
        let mut chains: HashMap<String, Vec<(f64, String)>> = HashMap::new();
        let mut tasks: HashMap<String, Task> = raw_tasks
            .into_values()
            .map(|r| {
                let task = task_from_raw(r, &tasks_en, &mut chains);
                (task.id.clone(), task)
            })
            .collect();
        // Tasks only TarkovTracker's overlay has (e.g. "Pay the Fare!"); json.tarkov.dev wins on shared ids.
        // Their names are `@tt:` references, resolved through `TRACKER_STRINGS`.
        let tt_strings = bodies.get(TRACKER_STRINGS).map(|b| tracker_strings(b)).unwrap_or_default();
        let tracker = bodies.get(TRACKER_TASKS).map(|b| tracker_tasks(b)).unwrap_or_default();
        // tarkov.dev lists some tasks TarkovTracker's own list for this mode lacks (e.g. "Private Clinic" in PvE); its
        // needed items never count them. Only known once its list loaded.
        let untracked = if tracker.is_empty() {
            HashSet::new()
        } else {
            let known: HashSet<&str> = tracker.iter().map(|r| r.id.as_str()).collect();
            tasks.keys().filter(|id| !known.contains(id.as_str())).cloned().collect()
        };
        for mut r in tracker {
            if !tasks.contains_key(&r.id) {
                r.name = tracker_task_name(&tt_strings, &r.name, &r.id);
                let task = task_from_raw(r, &tasks_en, &mut chains);
                tasks.insert(task.id.clone(), task);
            }
        }

        let raw_stations: HashMap<String, RawStation> = serde_json::from_value(data(body("hideout")?)?)?;
        let mut stations: Vec<Station> = raw_stations
            .into_values()
            .map(|s| Station {
                name: tr(&hideout_en, &s.name),
                levels: s
                    .levels
                    .into_iter()
                    .map(|l| StationLevel {
                        id: l.id,
                        level: l.level,
                        item_requirements: l
                            .item_requirements
                            .into_iter()
                            .filter_map(|q| {
                                Some(HideoutRequirement {
                                    item: q.item.as_ref().and_then(ref_id)?,
                                    id: q.id,
                                    count: q.count.unwrap_or(0.0).max(0.0) as u32,
                                    fir: q.attributes.and_then(|a| a.found_in_raid).unwrap_or(false),
                                })
                            })
                            .collect(),
                        station_requirements: l
                            .station_level_requirements
                            .iter()
                            .filter_map(|r| Some((r.station.as_ref().and_then(ref_id)?, r.level)))
                            .collect(),
                        trader_requirements: l
                            .trader_requirements
                            .into_iter()
                            .map(|t| TraderRequirement {
                                trader: t.trader,
                                requirement_type: t.requirement_type,
                                compare_method: t.compare_method,
                                value: t.value,
                            })
                            .collect(),
                    })
                    .collect(),
                id: s.id,
            })
            .collect();
        stations.sort_by(|a, b| a.name.cmp(&b.name));
        for s in &mut stations {
            s.levels.sort_by_key(|l| l.level);
        }

        let recipes = |name: &str| -> anyhow::Result<Vec<Recipe>> {
            let raw: Vec<RawRecipe> = serde_json::from_value(data(body(name)?)?)?;
            Ok(raw
                .into_iter()
                .map(|r| Recipe { required_items: r.required_items.iter().filter_map(|c| c.item.as_ref().and_then(ref_id)).collect() })
                .collect())
        };

        let raw_traders: HashMap<String, RawTrader> = serde_json::from_value(data(body("traders")?)?)?;
        let traders = raw_traders.into_values().map(|t| (t.id, tr(&traders_en, &t.name))).collect();

        let mut c = Catalog {
            items,
            tasks,
            stations,
            barters: recipes("barters")?,
            crafts: recipes("crafts")?,
            traders,
            chains,
            untracked,
            ..Default::default()
        };
        c.compute_unlocks();
        Ok(c)
    }
}

/// The active mode's catalog; swapped whole on refresh. `None` until the first load succeeds.
pub struct Store {
    current: RwLock<Option<Arc<Catalog>>>,
}

fn cache_file(dir: &Path, mode: Mode, endpoint: &str) -> PathBuf {
    dir.join(format!("{}_{endpoint}.json", mode.api()))
}

/// Catalog from the on-disk cache only (no network); used by the Settings window.
pub fn load_cached(cache_dir: &Path, mode: Mode) -> Option<Catalog> {
    let mut bodies = HashMap::new();
    for ep in ENDPOINTS {
        bodies.insert(ep, std::fs::read(cache_file(cache_dir, mode, ep)).ok()?);
    }
    if let Ok(b) = std::fs::read(cache_file(cache_dir, mode, TRACKER_TASKS)) {
        bodies.insert(TRACKER_TASKS, b);
    }
    if let Ok(b) = std::fs::read(cache_file(cache_dir, mode, TRACKER_STRINGS)) {
        bodies.insert(TRACKER_STRINGS, b);
    }
    Catalog::build(&bodies).map_err(|e| log::warn!("cached {} data unusable: {e:#}", mode.api())).ok()
}

pub(crate) fn agent() -> anyhow::Result<ureq::Agent> {
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(native_tls::TlsConnector::new()?))
        .timeout(Duration::from_secs(60))
        .user_agent("ChadScanner/0.1 (+https://github.com/Jsisas/ChadScanner)")
        .build())
}

/// Where the catalog comes from; the tests point both at a local server.
struct Hosts {
    tarkov_dev: String,
    tracker: String,
}

impl Default for Hosts {
    fn default() -> Hosts {
        Hosts { tarkov_dev: "https://json.tarkov.dev".into(), tracker: "https://tarkovtracker.org".into() }
    }
}

/// TarkovTracker's `tasks-core`: json.tarkov.dev's tasks plus the ones only its overlay has.
fn tracker_tasks_url(host: &str, mode: Mode) -> String {
    format!("{host}/api/tarkov/tasks-core?gameMode={}&lang=en", mode.api())
}

/// TarkovTracker's name bundle; covers every game mode, so no `gameMode`.
fn tracker_strings_url(host: &str) -> String {
    format!("{host}/api/tarkov/strings?lang=en")
}

fn fetch_all(agent: &ureq::Agent, cache_dir: &Path, mode: Mode, hosts: &Hosts) -> anyhow::Result<Catalog> {
    let mut bodies = HashMap::new();
    for ep in ENDPOINTS {
        let url = format!("{}/{}/{ep}", hosts.tarkov_dev, mode.api());
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut agent.get(&url).call()?.into_reader(), &mut body)?;
        bodies.insert(ep, body);
    }
    // Optional: tasks only TarkovTracker's overlay has. A failed or non-JSON response keeps the cached copy.
    let url = tracker_tasks_url(&hosts.tracker, mode);
    let fetched = (|| -> anyhow::Result<(Vec<u8>, Option<String>)> {
        let resp = agent.get(&url).call()?;
        let version = resp.header("x-overlay-version").map(str::to_owned);
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut resp.into_reader(), &mut body)?;
        data(&body)?;
        Ok((body, version))
    })();
    let fresh = fetched.map_err(|e| log::warn!("TarkovTracker tasks: {e:#}")).ok();
    let overlay_version = fresh.as_ref().and_then(|(_, v)| v.clone());
    let fetched_fresh = fresh.is_some();
    let tracker = fresh.map(|(b, _)| b).or_else(|| std::fs::read(cache_file(cache_dir, mode, TRACKER_TASKS)).ok());
    if let Some(b) = tracker {
        bodies.insert(TRACKER_TASKS, b);
    }
    // Task names: the bundle is big, so refetch only when tasks-core is fresh and the overlay version moved.
    let cached_strings = std::fs::read(cache_file(cache_dir, mode, TRACKER_STRINGS)).ok();
    let stale = match (&cached_strings, &overlay_version) {
        (None, _) => true,
        (Some(c), Some(v)) => strings_version(c).as_deref() != Some(v.as_str()),
        (Some(_), None) => false,
    };
    let strings = if fetched_fresh && stale {
        let url = tracker_strings_url(&hosts.tracker);
        let pruned = (|| -> anyhow::Result<Vec<u8>> {
            let mut body = Vec::new();
            std::io::Read::read_to_end(&mut agent.get(&url).call()?.into_reader(), &mut body)?;
            prune_strings(&body)
        })();
        pruned.map_err(|e| log::warn!("TarkovTracker strings: {e:#}")).ok().or(cached_strings)
    } else {
        cached_strings
    };
    if let Some(b) = strings {
        bodies.insert(TRACKER_STRINGS, b);
    }
    let catalog = Catalog::build(&bodies)?;
    // Cache only a set that parsed, so a bad response never replaces a good cache.
    for (ep, body) in &bodies {
        if let Err(e) = crate::config::write_atomic(&cache_file(cache_dir, mode, ep), body) {
            log::warn!("caching {ep}: {e}");
        }
    }
    Ok(catalog)
}

impl Store {
    /// Loads the cache now, then fetches in the background every 10 min (60 s after a failure).
    /// `on_missing` is called once when there is neither cache nor a successful first fetch.
    pub fn start(mode: Mode, cache_dir: PathBuf, on_missing: impl Fn() + Send + 'static) -> Arc<Store> {
        Self::start_at(Hosts::default(), mode, cache_dir, on_missing, REFRESH, RETRY)
    }

    /// `start` against other hosts, waiting `refresh` after a fetch and `retry` after a failure.
    fn start_at(
        hosts: Hosts,
        mode: Mode,
        cache_dir: PathBuf,
        on_missing: impl Fn() + Send + 'static,
        refresh: Duration,
        retry: Duration,
    ) -> Arc<Store> {
        let cached = load_cached(&cache_dir, mode).map(Arc::new);
        if cached.is_some() {
            log::info!("{} data loaded from cache", mode.api());
        }
        let store = Arc::new(Store { current: RwLock::new(cached) });
        let weak: Weak<Store> = Arc::downgrade(&store);
        std::thread::Builder::new()
            .name(format!("data-{}", mode.api()))
            .spawn(move || {
                let agent = match agent() {
                    Ok(a) => a,
                    Err(e) => return log::error!("TLS setup failed: {e:#}"),
                };
                let mut warned = false;
                loop {
                    let Some(store) = weak.upgrade() else { return };
                    let wait = match fetch_all(&agent, &cache_dir, mode, &hosts) {
                        Ok(c) => {
                            log::info!("{} data refreshed: {} items, {} tasks", mode.api(), c.items.len(), c.tasks.len());
                            *store.current.write().unwrap() = Some(Arc::new(c));
                            refresh
                        }
                        Err(e) => {
                            log::warn!("{} data fetch failed: {e:#}; retrying in 60 s", mode.api());
                            if store.get().is_none() && !warned {
                                warned = true;
                                on_missing();
                            }
                            retry
                        }
                    };
                    drop(store);
                    std::thread::sleep(wait);
                }
            })
            .expect("spawn data thread");
        store
    }

    pub fn get(&self) -> Option<Arc<Catalog>> {
        self.current.read().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn base() -> HashMap<&'static str, Vec<u8>> {
        let mut b: HashMap<&str, Vec<u8>> = HashMap::new();
        b.insert("items", br#"{"data":{"items":{"a":{"id":"a","name":"a Name","shortName":"a ShortName","width":1,"height":2,"avg24hPrice":1001,"sellToTrader":[{"trader":"t1","priceRUB":10},{"trader":"t2","priceRUB":30}]}},"fleaMarket":{}}}"#.to_vec());
        b.insert("items_en", br#"{"data":{"a Name":"Alpha","a ShortName":"A"}}"#.to_vec());
        b.insert("tasks", br#"{"data":{"tasks":{"q":{"id":"q","name":"q name","trader":"t1","minPlayerLevel":5,"taskRequirements":[],"traderRequirements":[],"otherRequirements":[{"id":"x","type":"globalVariable","variableId":"v","compareMethod":">=","value":3}],"factionName":"Any","kappaRequired":true,"lightkeeperRequired":false,"objectives":[{"id":"o","type":"mark","count":1,"optional":false,"markerItem":"a"}]}}}}"#.to_vec());
        b.insert("tasks_en", br#"{"data":{"q name":"Quest"}}"#.to_vec());
        b.insert("hideout", br#"{"data":{"s":{"id":"s","name":"s_name","levels":[{"id":"s-1","level":1,"itemRequirements":[{"id":"r","item":"a","count":2,"attributes":{"foundInRaid":true}}]}]}}}"#.to_vec());
        b.insert("hideout_en", br#"{"data":{"s_name":"Stash"}}"#.to_vec());
        b.insert("traders", br#"{"data":{"t1":{"id":"t1","name":"t1 Nickname"}}}"#.to_vec());
        b.insert("traders_en", br#"{"data":{"t1 Nickname":"Prapor"}}"#.to_vec());
        b.insert(
            "barters",
            br#"{"data":[{"trader":"t1","requiredItems":[{"item":"a","count":155.1}],"offeredItem":{"item":"b","count":1}}]}"#.to_vec(),
        );
        b.insert("crafts", br#"{"data":[{"requiredItems":[{"item":"a","count":1}],"productItem":{"item":"b"}}]}"#.to_vec());
        b
    }

    #[test]
    fn builds_from_tarkov_dev_shapes() {
        let c = Catalog::build(&base()).unwrap();
        let a = &c.items["a"];
        assert_eq!(a.short_name, "A");
        assert_eq!(a.name, "Alpha");
        assert_eq!(a.price_per_slot(), Some(500));
        assert_eq!(a.best_trader().unwrap().trader, "t2");
        assert_eq!(c.tasks["q"].name, "Quest");
        assert_eq!(c.tasks["q"].objectives[0].marker_item.as_deref(), Some("a"));
        assert_eq!(c.stations[0].name, "Stash");
        assert!(c.stations[0].levels[0].item_requirements[0].fir);
        assert_eq!(c.traders["t1"], "Prapor");
        assert_eq!(c.barters[0].required_items, vec!["a"]);
        assert_eq!(c.chains["v"], vec![(3.0, "q".to_owned())]);
    }

    #[test]
    fn merges_tasks_only_tarkov_tracker_has() {
        let mut b = base();
        b.insert(
            TRACKER_TASKS,
            br#"{"data":{"tasks":[
                {"id":"q","name":"Overridden","minPlayerLevel":40},
                {"id":"placeholder_x","name":"@tt:overlay:/tasks/placeholder_x/name","minPlayerLevel":null,"otherRequirements":[{"type":"dialogue","id":"d"}],
                 "taskRequirements":[{"task":{"id":"q","name":"Quest"},"status":["complete"]}],
                 "normalizedTraderRequirements":[{"requirementType":"level","compareMethod":">=","value":2,"trader":{"id":"t1","name":"Prapor"}}],
                 "objectives":[{"id":"o1","type":"findItem","count":1,"foundInRaid":true,"optional":false,"items":[{"id":"a","name":"A"}]},
                               {"id":"o2","type":"giveItem","count":1,"foundInRaid":true,"optional":false,"items":[{"id":"a","name":"A"}]}]},
                {"id":"placeholder_pay_the_fare","name":"@tt:overlay:/tasks/placeholder_pay_the_fare/name"},
                {"id":"broken","name":"Broken","objectives":5}
            ]}}"#
                .to_vec(),
        );
        b.insert(TRACKER_STRINGS, br#"{"data":{"strings":{"@tt:overlay:/tasks/placeholder_x/name":"Pay"}}}"#.to_vec());
        let c = Catalog::build(&b).unwrap();
        assert_eq!(c.tasks["q"].name, "Quest", "json.tarkov.dev wins on shared ids");
        assert_eq!(c.tasks["q"].min_player_level, 5);
        let x = &c.tasks["placeholder_x"];
        assert_eq!(x.name, "Pay", "`@tt:` name resolved through the strings bundle");
        assert_eq!(c.tasks["placeholder_pay_the_fare"].name, "Pay the fare", "unresolved falls back to the readable id");
        assert_eq!(x.min_player_level, 0);
        assert_eq!(x.objectives.len(), 2);
        assert_eq!(x.objectives[0].items, vec!["a"]);
        assert_eq!(x.task_requirements[0].task, "q");
        assert_eq!(x.trader_requirements[0].trader, "t1");
        assert_eq!(x.other_requirements[0].kind, "dialogue");
        assert!(!c.tasks.contains_key("broken"));
    }

    #[test]
    fn unusable_tarkov_tracker_body_is_ignored() {
        let mut b = base();
        b.insert(TRACKER_TASKS, b"<html>".to_vec());
        let c = Catalog::build(&b).unwrap();
        assert!(c.tasks.contains_key("q"));
        assert!(c.untracked.is_empty(), "no TarkovTracker list loaded: nothing is known to be missing from it");
    }

    #[test]
    fn tasks_missing_from_the_tarkov_tracker_list_are_untracked() {
        let mut b = base();
        b.insert(TRACKER_TASKS, br#"{"data":{"tasks":[{"id":"other","name":"Other"}]}}"#.to_vec());
        let c = Catalog::build(&b).unwrap();
        assert!(c.tasks.contains_key("q") && c.tasks.contains_key("other"));
        assert_eq!(c.untracked, HashSet::from(["q".to_owned()]));
    }

    #[test]
    fn unlock_counts_are_transitive() {
        use crate::data::{Station, StationLevel, Task, TaskRequirement};
        let mut c = Catalog::default();
        let t = |id: &str, pre: &[&str]| Task {
            id: id.into(),
            task_requirements: pre.iter().map(|p| TaskRequirement { task: (*p).into(), status: vec![] }).collect(),
            ..Default::default()
        };
        for task in [t("a", &[]), t("b", &["a"]), t("c", &["b"]), t("d", &["a"])] {
            c.tasks.insert(task.id.clone(), task);
        }
        let lvl = |id: &str, level, req: Vec<(String, u8)>| StationLevel {
            id: id.into(),
            level,
            station_requirements: req,
            ..Default::default()
        };
        c.stations = vec![
            Station { id: "g".into(), levels: vec![lvl("g-1", 1, vec![]), lvl("g-2", 2, vec![])], ..Default::default() },
            Station { id: "w".into(), levels: vec![lvl("w-1", 1, vec![("g".into(), 2)])], ..Default::default() },
        ];
        c.compute_unlocks();
        assert_eq!((c.task_unlocks["a"], c.task_unlocks["b"]), (3, 1));
        // g-1 → g-2 → w-1
        assert_eq!((c.level_unlocks["g-1"], c.level_unlocks["g-2"]), (2, 1));
    }

    #[test]
    fn unlock_counts_survive_shared_dependents_cycles_and_unknown_stations() {
        use crate::data::{Station, StationLevel, Task, TaskRequirement};
        let mut c = Catalog::default();
        let t = |id: &str, pre: &[&str]| Task {
            id: id.into(),
            task_requirements: pre.iter().map(|p| TaskRequirement { task: (*p).into(), status: vec![] }).collect(),
            ..Default::default()
        };
        // d needs both b and c, which both need a: d is reachable from a along two paths and counted once.
        // x and y need each other: a loop must not hang the walk.
        for task in [t("a", &[]), t("b", &["a"]), t("c", &["a"]), t("d", &["b", "c"]), t("x", &["y"]), t("y", &["x"])] {
            c.tasks.insert(task.id.clone(), task);
        }
        let lvl = |id: &str, level, req: Vec<(String, u8)>| StationLevel {
            id: id.into(),
            level,
            station_requirements: req,
            ..Default::default()
        };
        c.stations = vec![Station {
            id: "s".into(),
            levels: vec![lvl("s-1", 1, vec![("nope".into(), 9)]), lvl("s-2", 2, vec![("s".into(), 7)])],
            ..Default::default()
        }];
        c.compute_unlocks();
        assert_eq!(c.task_unlocks["a"], 3);
        assert_eq!(c.task_unlocks["x"], 2, "a loop counts both members");
        assert_eq!(c.level_unlocks["s-1"], 1, "a requirement on a station that does not exist adds no edge");
        assert!(!c.level_unlocks.contains_key("s-2"));
    }

    #[test]
    fn only_global_variable_requirements_with_a_variable_form_chains() {
        let mut b = base();
        b.insert(
            "tasks",
            br#"{"data":{"tasks":{"q":{"id":"q","name":"q name","otherRequirements":[
                {"id":"x","type":"dialogue","variableId":"v","value":1},
                {"id":"y","type":"GLOBALVARIABLE","variableId":"v2","value":4},
                {"id":"z","type":"globalVariable","variableId":"","value":2}]}}}}"#
                .to_vec(),
        );
        let c = Catalog::build(&b).unwrap();
        assert_eq!(c.chains.len(), 1, "{:?}", c.chains);
        assert_eq!(c.chains["v2"], vec![(4.0, "q".to_owned())], "the type is matched case-insensitively");
    }
}

#[cfg(test)]
mod fetch_tests;

/// Smoke tests against the live TarkovTracker `tasks-core`; `#[ignore]`d, run by the daily pipeline.
#[cfg(test)]
mod tasks_core_live;
