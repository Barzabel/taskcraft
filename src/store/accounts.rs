//! Optional local spending ceiling across independent TaskCraft data roots.
//! Account admission precedes the project transaction. A crash or missing
//! receipt deliberately leaves a pending entry until an operator reconciles it.
use super::{
    LocalEntry, Result, Store, StoreError, local_entry, now, station, team, write_json_atomic,
};
use crate::models::{ResolvedModel, ResolvedPlan, Tier};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use url::Url;
use uuid::Uuid;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    accounts: BTreeMap<String, Group>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    endpoints: Vec<String>,
    limit_microusd: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    account: String,
    scope: String,
    project: String,
    task: u64,
    attempt: Option<u64>,
    event: String,
    at: String,
    max_microusd: u64,
    cost_microusd: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    entries: BTreeMap<String, Entry>,
}

pub(crate) struct Hold {
    pub(crate) id: String,
}

fn error(message: &str) -> StoreError {
    StoreError::Workflow(format!("account: {message}"))
}
fn invalid() -> StoreError {
    error("check accounts.json and local billing ledger")
}

fn endpoint(base: &str) -> Result<String> {
    let uri = Url::parse(base).map_err(|_| invalid())?;
    if !matches!(uri.scheme(), "http" | "https")
        || !uri.username().is_empty()
        || uri.password().is_some()
        || uri.query().is_some()
        || uri.fragment().is_some()
        || uri.host_str().is_none()
    {
        return Err(invalid());
    }
    Ok(uri.to_string().trim_end_matches('/').to_owned())
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path, max: u64) -> Result<T> {
    match local_entry(path)? {
        LocalEntry::Missing => Ok(T::default()),
        LocalEntry::File if fs::metadata(path)?.len() <= max => {
            serde_json::from_slice(&fs::read(path)?).map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

impl Policy {
    fn load(root: &Path) -> Result<Self> {
        let policy: Self = read(&root.join("accounts.json"), 65536)?;
        let mut endpoints = BTreeSet::new();
        for (name, group) in &policy.accounts {
            if name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || group.limit_microusd > team::MAX_USAGE
                || group.endpoints.is_empty()
            {
                return Err(invalid());
            }
            for url in &group.endpoints {
                if !endpoints.insert(endpoint(url)?) {
                    return Err(error("repeated endpoint"));
                }
            }
        }
        Ok(policy)
    }

    fn lookup(&self, url: &str) -> Result<Option<&str>> {
        let key = endpoint(url)?;
        for (name, group) in &self.accounts {
            for url in &group.endpoints {
                if endpoint(url)? == key {
                    return Ok(Some(name));
                }
            }
        }
        if self.accounts.is_empty() || crate::models::is_loopback_url(url) {
            return Ok(None);
        }
        Err(error("endpoint not covered by accounts.json"))
    }
}

impl Ledger {
    fn totals(&self, group: &str, limit: u64) -> (u64, u64, Option<u64>) {
        let (mut known, mut reserved) = (0u64, 0u64);
        for row in self.entries.values().filter(|e| e.account == group) {
            if let Some(cost) = row.cost_microusd {
                known = known.saturating_add(cost);
            } else {
                reserved = reserved.saturating_add(row.max_microusd);
            }
        }
        (
            known,
            reserved,
            (reserved == 0).then(|| limit.saturating_sub(known)),
        )
    }

    fn status(&self, scope: &str, policy: &Policy) -> Value {
        let mut accounts = BTreeMap::new();
        for (name, group) in &policy.accounts {
            let limit = group.limit_microusd;
            let (spent, reserved, remaining) = self.totals(name, limit);
            let unresolved=self.entries.iter().filter(|(_,r)|r.account==*name && r.cost_microusd.is_none())
                .map(|(id,r)|if scope==r.scope{
                    json!({"id":id,"project":r.project,"task":r.task,"attempt":r.attempt,"event":r.event,"at":r.at,"max_microusd":r.max_microusd})
                }else{json!({"external":true,"max_microusd":r.max_microusd})}).collect::<Vec<_>>();
            accounts.insert(name,json!({"limit_microusd":limit,"known_microusd":spent,"reserved_microusd":reserved,
                "remaining_microusd":remaining,"blocked":remaining.unwrap_or(0)==0,"unresolved":unresolved}));
        }
        json!({"accounts":accounts})
    }
}

impl Store {
    fn billing<T>(
        &self,
        edit: impl FnOnce(&mut Ledger, &Policy) -> Result<(T, bool)>,
    ) -> Result<T> {
        let root = self.local_root()?;
        let dir = root.join("billing");
        let _guard = station::guard(&dir).map_err(|_| invalid())?;
        let policy = Policy::load(&root)?;
        let mut ledger: Ledger = read(&dir.join("ledger.json"), 16 * 1024 * 1024)?;
        if ledger
            .entries
            .values()
            .any(|e| !policy.accounts.contains_key(&e.account) || e.max_microusd == 0)
        {
            return Err(invalid());
        }
        let (v, write) = edit(&mut ledger, &policy)?;
        if write {
            if ledger.entries.len() > 16384
                || serde_json::to_vec_pretty(&ledger)
                    .map_err(|_| invalid())?
                    .len()
                    >= 16 * 1024 * 1024
            {
                return Err(error("billing ledger is full"));
            }
            write_json_atomic(&dir, "ledger.json", &ledger)?;
        }
        Ok(v)
    }

    pub(crate) fn account_status(&self) -> Result<Value> {
        let scope = self.station_scope();
        self.billing(|ledger, policy| Ok((ledger.status(&scope, policy), false)))
    }

    pub(crate) fn check_payment_routes(
        &self,
        plan: &ResolvedPlan,
        amount: Option<u64>,
    ) -> Result<()> {
        let root = self.local_root()?;
        let policy = Policy::load(&root)?;
        let mut groups = BTreeSet::new();
        for m in plan.chain.iter().take(plan.max_attempts) {
            check_runner(m)?;
            if let Some(key) = policy.lookup(&m.base_url)? {
                groups.insert(key);
                if !amount.is_some_and(|n| (1..=team::MAX_USAGE).contains(&n)) {
                    return Err(error("provide a positive --reserve-microusd"));
                }
            }
        }
        if groups.len() > 1 {
            return Err(error("automatic fallback between paid accounts disabled"));
        }
        // Refuse an unaffordable worker before taking ownership of the task.
        // Admission repeats this check under the ledger lock after queueing.
        if !groups.is_empty()
            || local_entry(&root.join("billing/ledger.json"))? != LocalEntry::Missing
        {
            self.billing(|ledger, current| {
                for name in groups {
                    let group = current.accounts.get(name).ok_or_else(invalid)?;
                    let remaining = ledger
                        .totals(name, group.limit_microusd)
                        .2
                        .ok_or_else(|| error("unpriced call, reconcile before retrying"))?;
                    if amount.is_none_or(|max| max > remaining) {
                        return Err(error("insufficient remaining funds"));
                    }
                }
                Ok(((), false))
            })?;
        }
        Ok(())
    }

    pub(crate) fn reserve_account(
        &self,
        project: &str,
        task: u64,
        attempt: Option<u64>,
        event: &str,
        base: &str,
        amount: Option<u64>,
    ) -> Result<Option<Hold>> {
        let root = self.local_root()?;
        if attempt.is_some()
            && local_entry(&root.join("accounts.json"))? == LocalEntry::Missing
            && local_entry(&root.join("billing/ledger.json"))? == LocalEntry::Missing
        {
            return Ok(None);
        }
        let scope = self.station_scope();
        self.billing(|ledger, policy| {
            let Some(name) = policy.lookup(base)? else {
                if attempt.is_none() {
                    return Err(error("configure a shared account for this endpoint"));
                }
                return Ok((None, false));
            };
            let max = amount
                .filter(|n| (1..=team::MAX_USAGE).contains(n))
                .ok_or_else(|| error("positive reservation required"))?;
            let group = &policy.accounts[name];
            let remaining = ledger
                .totals(name, group.limit_microusd)
                .2
                .ok_or_else(|| error("unpriced call, reconcile before retrying"))?;
            if max > remaining {
                return Err(error("insufficient remaining funds"));
            }
            if ledger.entries.values().any(|e| {
                e.scope == scope
                    && e.project == project
                    && e.task == task
                    && e.attempt == attempt
                    && e.event == event
            }) {
                return Err(error("request already submitted"));
            }
            let id = Uuid::new_v4().to_string();
            ledger.entries.insert(
                id.clone(),
                Entry {
                    account: name.to_owned(),
                    scope,
                    project: project.into(),
                    task,
                    attempt,
                    event: event.into(),
                    at: now(),
                    max_microusd: max,
                    cost_microusd: None,
                },
            );
            Ok((Some(Hold { id }), true))
        })
    }

    pub(crate) fn cancel_account(&self, h: &Hold) -> Result<()> {
        self.billing(|ledger, _| {
            let old = ledger.entries.get(&h.id).ok_or_else(invalid)?;
            if old.cost_microusd.is_some() {
                return Err(error("cost already recorded"));
            }
            ledger.entries.remove(&h.id);
            Ok(((), true))
        })
    }

    pub(crate) fn finish_account(&self, h: &Hold, cost: Option<u64>) -> Result<()> {
        let Some(cost) = cost else { return Ok(()) };
        self.billing(|ledger, _| {
            let row = ledger.entries.get_mut(&h.id).ok_or_else(invalid)?;
            if cost > team::MAX_USAGE || row.cost_microusd.is_some_and(|n| n != cost) {
                return Err(error("invalid or conflicting receipt"));
            }
            row.cost_microusd = Some(cost);
            Ok(((), true))
        })
    }

    pub(crate) fn settle_account(&self, id: &str, cost: u64) -> Result<Value> {
        if cost > team::MAX_USAGE {
            return Err(error("invalid cost"));
        }
        let scope = self.station_scope();
        if self
            .station_status(Path::new("."), None)
            .map_err(|_| invalid())?["jobs"]
            .as_array()
            .is_none_or(|a| !a.is_empty())
        {
            return Err(error("settle after active workers exit"));
        }
        let row = self.billing(|ledger, _| {
            let row = ledger
                .entries
                .get(id)
                .filter(|r| r.scope == scope)
                .ok_or_else(|| error("check data root and event id"))?;
            Ok((row.clone(), false))
        })?;
        if row.cost_microusd.is_some_and(|v| v != cost) {
            return Err(error("price already recorded"));
        }
        if row.cost_microusd.is_none() {
            if let Some(attempt) = row.attempt {
                self.settle_runner_price(&row.project, row.task, attempt, &row.event, cost)?;
            } else {
                self.advice_price(&row.project, id, cost)?;
            }
            self.finish_account(&Hold { id: id.into() }, Some(cost))?;
        }
        self.account_status()
    }
}

fn check_runner(m: &ResolvedModel) -> Result<()> {
    let uri = Url::parse(&m.base_url).map_err(|_| invalid())?;
    let host = uri.host_str().unwrap_or("").trim_end_matches('.');
    if matches!(
        host,
        "token-plan.maas.qwencloudapi.com" | "token-plan.maas.qianwenaiapi.com"
    ) || m
        .api_key_env
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("QWENCLOUD_TOKEN_PLAN_API_KEY"))
    {
        return Err(error(
            "Qwen Token Plan is interactive only. Use agent assist",
        ));
    }
    let id = m.model.to_ascii_lowercase();
    if (m.tier == Tier::Free && !crate::models::is_loopback_url(&m.base_url))
        || id.contains(":free")
        || id == "openrouter/free"
        || (host == "openrouter.ai" && id == "openrouter/auto")
    {
        return Err(error(
            "use a public text packet for a free model, not the workspace runner",
        ));
    }
    Ok(())
}
