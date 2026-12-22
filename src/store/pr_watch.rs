//! Persistent, read-only GitHub pull request checks for the local board.
use super::{Status, Store, StoreError, TaskView, acquire_lock, now};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{process::Stdio, time::Duration};
use uuid::Uuid;

/// #100: (task id, watch version, next due timestamp) for one live watch.
type PrSchedule = Vec<(u64, String, Option<i64>)>;
/// #100: a project's cached schedule plus the tasks.json mtime it was read at.
type ScheduleCache = Option<(Option<std::time::SystemTime>, PrSchedule)>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrStatus {
    state: String,
    draft: bool,
    review: String,
    ci: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head: Option<String>,
}

impl PrStatus {
    fn changed_from(&self, previous: &Self) -> bool {
        // Old snapshots did not include a head. Learning it is not a push.
        self.state != previous.state
            || self.draft != previous.draft
            || self.review != previous.review
            || self.ci != previous.ci
            || self.head_changed(previous)
    }

    fn head_changed(&self, previous: &Self) -> bool {
        self.head
            .as_deref()
            .zip(previous.head.as_deref())
            .is_some_and(|(a, b)| valid_head(a) && valid_head(b) && !a.eq_ignore_ascii_case(b))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Change {
    id: String,
    at: i64,
    url: String,
    before: PrStatus,
    after: PrStatus,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    #[default]
    Required,
    Related,
}

/// The first link retains the original on-disk and task_get shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrWatch {
    #[serde(flatten)]
    primary: PrLink,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    additional: Vec<PrLink>,
}

fn link_source(index: usize) -> String {
    if index == 0 {
        "task_get.pr_watch".to_owned()
    } else {
        format!("task_get.pr_watch.additional[{}]", index - 1)
    }
}

impl PrWatch {
    /// Only required links raise project risks. A failed refresh supersedes
    /// the cached result. Never echo a remote error, URL or repository name.
    pub(super) fn risks(
        &self,
        at: i64,
        since: Option<i64>,
        mut add: impl FnMut(bool, String, Option<i64>, String),
    ) {
        for (index, w) in self
            .links()
            .enumerate()
            .filter(|(_, w)| w.relation == Relation::Required)
        {
            let source = link_source(index);
            let Some(number) = pr_number(&w.url) else {
                add(
                    false,
                    "Некорректная ссылка на обязательный PR".into(),
                    None,
                    source,
                );
                continue;
            };
            let prefix = format!("PR №{number}");
            let last = w.checked_at.filter(|&t| t <= at);
            let mut issues = vec![];
            if w.error.is_some() {
                issues.push("ошибка чтения");
            } else {
                if let Some(s) = &w.status {
                    if s.state == "CLOSED" {
                        issues.push("закрыт без слияния");
                    }
                    if s.ci == "FAILED" {
                        issues.push("CI не прошёл");
                    }
                    if s.review == "CHANGES_REQUESTED" {
                        issues.push("запрошены изменения");
                    }
                }
                if !w.merged() && !w.status.as_ref().is_some_and(|s| s.state == "CLOSED") {
                    if w.next_at.is_none() {
                        issues.push("опрос остановлен без подтверждения слияния");
                    } else if w.next_at.is_some_and(|next| next.saturating_add(60) < at) {
                        issues.push("просрочен опрос");
                    }
                }
            }
            if !issues.is_empty() {
                add(
                    false,
                    format!("{prefix} · {}", issues.join(", ")),
                    last,
                    source.clone(),
                );
            }
            if let Some(start) = since
                && let Some((n, c)) = w
                    .changes
                    .iter()
                    .enumerate()
                    .skip(w.baseline)
                    .rev()
                    .find(|(_, c)| same_pr(&w.url, &c.url) && (start..=at).contains(&c.at))
            {
                let reason = if c.before.state != c.after.state {
                    match c.after.state.as_str() {
                        "MERGED" => "слит",
                        "CLOSED" => "закрыт без слияния",
                        "OPEN" => "открыт",
                        _ => "изменился статус",
                    }
                } else if c.after.head_changed(&c.before) {
                    "новая ревизия"
                } else if c.before.ci != c.after.ci {
                    "изменился результат CI"
                } else if c.before.review != c.after.review {
                    "изменилось ревью"
                } else if c.before.draft != c.after.draft {
                    "изменился статус черновика"
                } else {
                    "изменился снимок"
                };
                add(
                    true,
                    format!("{prefix} · {reason}"),
                    Some(c.at),
                    format!("{source}.changes[{n}]"),
                );
            }
        }
    }

    fn links(&self) -> impl Iterator<Item = &PrLink> + Clone {
        std::iter::once(&self.primary).chain(&self.additional)
    }

    fn links_mut(&mut self) -> impl Iterator<Item = &mut PrLink> {
        std::iter::once(&mut self.primary).chain(&mut self.additional)
    }

    pub(super) fn stop(&mut self) {
        for link in self.links_mut() {
            link.stop();
        }
    }

    pub(super) fn observation(&self) -> String {
        if self.additional.is_empty() {
            return self.primary.observation("task_get.pr_watch");
        }
        let required = self.links().filter(|w| w.relation == Relation::Required);
        let count = required.clone().count();
        let merged = required.filter(|w| w.merged()).count();
        let total = self.additional.len() + 1;
        let mut summary = if count == 0 {
            "Нет обязательных PR".to_string()
        } else {
            format!("Слито обязательных PR {merged} из {count}")
        };
        if count != total {
            summary.push_str(&format!(" · связанных {}", total - count));
        }
        let mut items = self.links().enumerate().collect::<Vec<_>>();
        items.sort_by_key(|(_, link)| {
            (
                link.relation == Relation::Related,
                !link.problem(),
                link.merged(),
            )
        });
        for (index, link) in items.iter().take(4) {
            let source = link_source(*index);
            summary.push_str(" | ");
            summary.push_str(&link.observation(&source));
        }
        if total > 4 {
            summary.push_str(&format!(" | ещё {} в task_get.pr_watch", total - 4));
        }
        summary
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PrLink {
    #[serde(default)]
    relation: Relation,
    // A fresh baseline on restart or URL change must not revive old alerts.
    #[serde(default)]
    baseline: usize,
    version: String,
    url: String,
    minutes: u32,
    next_at: Option<i64>,
    claim: Option<String>,
    checked_at: Option<i64>,
    status: Option<PrStatus>,
    error: Option<String>,
    changes: Vec<Change>,
}

impl PrLink {
    fn new(url: String, minutes: u32, relation: Relation) -> Self {
        Self {
            version: Uuid::new_v4().to_string(),
            url,
            minutes,
            relation,
            next_at: Some(Utc::now().timestamp()),
            checked_at: None,
            claim: None,
            status: None,
            error: None,
            changes: vec![],
            baseline: 0,
        }
    }

    fn reschedule(&mut self, url: String, minutes: u32, relation: Option<Relation>) {
        if !same_pr(&self.url, &url) || self.next_at.is_none() {
            self.status = None;
            self.checked_at = None;
            self.error = None;
            self.baseline = self.changes.len();
        }
        self.url = url;
        self.version = Uuid::new_v4().to_string();
        self.minutes = minutes;
        if let Some(value) = relation {
            self.relation = value;
        }
        self.claim = None;
        let at = Utc::now().timestamp();
        self.next_at = Some(if self.status.is_none() {
            at
        } else {
            at + i64::from(minutes) * 60
        });
    }

    fn merged(&self) -> bool {
        self.error.is_none()
            && pr_number(&self.url).is_some()
            && self.status.as_ref().is_some_and(|s| s.state == "MERGED")
    }

    fn problem(&self) -> bool {
        self.error.is_some()
            || pr_number(&self.url).is_none()
            || self.status.as_ref().is_some_and(|s| {
                s.state == "CLOSED" || s.ci == "FAILED" || s.review == "CHANGES_REQUESTED"
            })
    }

    /// Project only a bounded observation into a brief. The URL, claim,
    /// diagnostics and change history stay on the original card.
    fn observation(&self, source: &str) -> String {
        let Some(number) = pr_number(&self.url) else {
            return format!("PR · некорректная ссылка · {source}");
        };
        let mut line = format!("PR №{number}");
        if self.relation == Relation::Related {
            line.push_str(" · связанный");
        }
        if self.next_at.is_none() {
            line.push_str(" · опрос остановлен");
        }
        // checked_at records an attempt, including failures. Do not pair
        // an old approval with the time of a failed refresh.
        if self.error.is_some() {
            line.push_str(" · ошибка чтения");
        } else if let Some(s) = &self.status {
            if self.next_at.is_some_and(|at| at <= Utc::now().timestamp()) {
                line.push_str(" · пора обновить");
            }
            line.push_str(" · снимок ");
            line.push_str(match s.state.as_str() {
                state @ ("OPEN" | "MERGED" | "CLOSED") => state,
                _ => "?",
            });
            if let Some(head) = s.head.as_deref().filter(|h| valid_head(h)) {
                line.push_str(&format!(" · {}", &head[..10]));
            }
            if s.draft {
                line.push_str(" · черновик");
            }
            match s.review.as_str() {
                "" => {}
                review @ ("APPROVED" | "REVIEW_REQUIRED" | "CHANGES_REQUESTED") => {
                    line.push_str(" · ");
                    line.push_str(review);
                }
                _ => line.push_str(" · ревью ?"),
            }
            line.push_str(" · CI ");
            line.push_str(match s.ci.as_str() {
                ci @ ("PENDING" | "PASSED" | "FAILED" | "NONE") => ci,
                _ => "?",
            });
        } else {
            line.push_str(" · нет снимка");
        }
        if let Some(at) = self
            .checked_at
            .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
        {
            line.push_str(&format!(" · попытка {}", at.format("%Y-%m-%d %H:%M UTC")));
        } else if self.status.is_some() || self.error.is_some() {
            line.push_str(" · время неизвестно");
        }
        line.push_str(" · ");
        line.push_str(source);
        line
    }

    fn stop(&mut self) {
        self.claim = None;
        self.next_at = None;
    }

    fn due(&self, at: i64) -> bool {
        self.next_at.is_some_and(|next| next <= at)
    }

    fn record(&mut self, result: Result<PrStatus, String>, at: i64) {
        self.claim = None;
        self.checked_at = Some(at);
        self.next_at = Some(at + i64::from(self.minutes) * 60);
        match result {
            Err(message) => self.error = Some(message),
            Ok(status) => {
                self.error = None;
                if let Some(before) = &self.status
                    && status.changed_from(before)
                {
                    self.changes.push(Change {
                        id: Uuid::new_v4().to_string(),
                        at,
                        url: self.url.clone(),
                        before: before.clone(),
                        after: status.clone(),
                    });
                }
                if matches!(status.state.as_str(), "MERGED" | "CLOSED") {
                    self.stop();
                }
                self.status = Some(status);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Schedule {
        url: String,
        minutes: u32,
        version: Option<String>,
        relation: Option<Relation>,
    },
    Add {
        url: String,
        minutes: u32,
        #[serde(default)]
        relation: Relation,
    },
    Remove {
        version: String,
    },
    Stop {
        version: String,
    },
}

fn pr_number(url: &str) -> Option<u64> {
    let path = url.strip_prefix("https://github.com/")?;
    let mut parts = path.split('/');
    let segment = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    if !segment(parts.next()?) || !segment(parts.next()?) || parts.next()? != "pull" {
        return None;
    }
    let digits = parts.next()?;
    if parts.next().is_some() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

fn same_pr(a: &str, b: &str) -> bool {
    matches!((pr_number(a), pr_number(b)), (Some(x), Some(y)) if x == y)
        && a.rsplit_once('/')
            .zip(b.rsplit_once('/'))
            .is_some_and(|((x, _), (y, _))| x.eq_ignore_ascii_case(y))
}

fn valid_head(head: &str) -> bool {
    matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit())
}

fn stale_version() -> StoreError {
    StoreError::Workflow("Настройки изменились. Обновите карточку.".into())
}

impl Command {
    fn apply(self, slot: &mut Option<PrWatch>) -> super::Result<()> {
        let (url, minutes, relation, version, append) = match self {
            Self::Stop { version } => {
                let link = slot
                    .as_mut()
                    .and_then(|w| w.links_mut().find(|l| l.version == version))
                    .ok_or_else(stale_version)?;
                link.stop();
                link.version = Uuid::new_v4().to_string();
                return Ok(());
            }
            Self::Remove { version } => {
                let watch = slot.as_mut().ok_or_else(stale_version)?;
                if watch.primary.version == version {
                    if watch.additional.is_empty() {
                        *slot = None;
                    } else {
                        watch.primary = watch.additional.remove(0);
                    }
                } else {
                    let index = watch
                        .additional
                        .iter()
                        .position(|l| l.version == version)
                        .ok_or_else(stale_version)?;
                    watch.additional.remove(index);
                }
                return Ok(());
            }
            Self::Schedule {
                url,
                minutes,
                relation,
                version,
            } => (url, minutes, relation, version, false),
            Self::Add {
                url,
                minutes,
                relation,
            } => (url, minutes, Some(relation), None, true),
        };
        let url = url.trim().trim_end_matches('/').to_string();
        if pr_number(&url).is_none() || !(1..=10080).contains(&minutes) {
            return Err(StoreError::InvalidPrWatch);
        }
        if let Some(watch) = slot {
            if watch
                .links()
                .any(|w| Some(&w.version) != version.as_ref() && same_pr(&w.url, &url))
            {
                return Err(StoreError::Workflow(
                    "Этот PR уже связан с карточкой.".into(),
                ));
            }
            if append {
                watch
                    .additional
                    .push(PrLink::new(url, minutes, relation.unwrap_or_default()));
            } else {
                let link = watch
                    .links_mut()
                    .find(|l| Some(&l.version) == version.as_ref())
                    .ok_or_else(stale_version)?;
                link.reschedule(url, minutes, relation);
            }
        } else if version.is_some() {
            return Err(stale_version());
        } else {
            *slot = Some(PrWatch {
                primary: PrLink::new(url, minutes, relation.unwrap_or_default()),
                additional: vec![],
            });
        }
        Ok(())
    }
}

impl Store {
    pub fn edit_pr_watch(
        &self,
        project: &str,
        id: u64,
        command: Command,
    ) -> super::Result<TaskView> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let task = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        if matches!(task.status, Status::Completed | Status::Deleted) {
            return Err(StoreError::Workflow("Карточка уже закрыта".into()));
        }
        command.apply(&mut task.pr_watch)?;
        task.updated_at = now();
        let updated = task.clone();
        super::project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    #[cfg(test)]
    fn due_prs(&self, project: &str, at: i64) -> super::Result<Vec<(u64, String)>> {
        self.due_prs_cached(project, at, &mut None)
    }

    /// #100: cheap mtime of tasks.json so the monitor can skip re-parsing an
    /// unchanged file. None when it cannot be stat'd (forces a re-read).
    fn tasks_mtime(&self, project: &str) -> Option<std::time::SystemTime> {
        let path = self.project_dir(project).ok()?.join("tasks.json");
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    /// #100: the watch schedule (task id, version, next_at) for live tasks.
    fn pr_schedule(&self, project: &str) -> super::Result<PrSchedule> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let mut schedule = Vec::new();
        for t in &data.tasks {
            if !matches!(t.status, Status::Completed | Status::Deleted)
                && let Some(watch) = &t.pr_watch
            {
                for w in watch.links() {
                    schedule.push((t.id, w.version.clone(), w.next_at));
                }
            }
        }
        Ok(schedule)
    }

    /// #100: task count for the board selector, cached by tasks.json mtime so
    /// /api/projects does not re-parse every project on each request. Keyed by
    /// the full file path so distinct projects never share an entry.
    pub(crate) fn cached_task_count(&self, project: &str) -> usize {
        use std::collections::HashMap;
        use std::sync::Mutex;
        static CACHE: Mutex<Option<HashMap<String, (std::time::SystemTime, usize)>>> =
            Mutex::new(None);
        let Ok(dir) = self.project_dir(project) else {
            return 0;
        };
        let path = dir.join("tasks.json");
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let key = path.display().to_string();
        if let Some(m) = mtime {
            let mut guard = CACHE.lock().unwrap();
            if let Some((cached_m, count)) = guard.get_or_insert_with(HashMap::new).get(&key)
                && *cached_m == m
            {
                return *count;
            }
        }
        let count = self
            .task_list(project, None, None, None)
            .map(|v| v.len())
            .unwrap_or(0);
        if let Some(m) = mtime {
            CACHE
                .lock()
                .unwrap()
                .get_or_insert_with(HashMap::new)
                .insert(key, (m, count));
        }
        count
    }

    /// #100: due watches reusing a per-project mtime cache. An unchanged
    /// tasks.json is parsed only once; watches still fire on time because the
    /// cached schedule is filtered against the current clock every tick. A
    /// write (check reschedule, edit) bumps mtime and invalidates the cache.
    fn due_prs_cached(
        &self,
        project: &str,
        at: i64,
        cache: &mut ScheduleCache,
    ) -> super::Result<Vec<(u64, String)>> {
        let mtime = self.tasks_mtime(project);
        let fresh = cache
            .as_ref()
            .is_some_and(|(m, _)| mtime.is_some() && *m == mtime);
        if !fresh {
            *cache = Some((mtime, self.pr_schedule(project)?));
        }
        let (_, schedule) = cache.as_ref().expect("cache populated");
        Ok(schedule
            .iter()
            .filter(|(_, _, next)| next.is_some_and(|n| n <= at))
            .map(|(id, version, _)| (*id, version.clone()))
            .collect())
    }

    // Both acquisition and completion re-read under the same lock as ordinary task writes.
    fn update_watch<T>(
        &self,
        project: &str,
        id: u64,
        version: &str,
        change: impl FnOnce(&mut PrLink) -> Option<T>,
    ) -> super::Result<Option<T>> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let result = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id && !matches!(t.status, Status::Completed | Status::Deleted))
            .and_then(|t| t.pr_watch.as_mut())
            .and_then(|w| w.links_mut().find(|l| l.version == version))
            .and_then(change);
        if result.is_some() {
            super::project_work::save(&dir, &mut data)?;
        }
        Ok(result)
    }

    async fn check_pr<F>(
        &self,
        project: &str,
        id: u64,
        version: &str,
        read: impl FnOnce(String) -> F,
    ) -> super::Result<()>
    where
        F: std::future::Future<Output = Result<PrStatus, String>>,
    {
        let token = Uuid::new_v4().to_string();
        let url = self.update_watch(project, id, version, |w| {
            let at = Utc::now().timestamp();
            if !w.due(at) {
                return None;
            }
            w.claim = Some(token.clone());
            w.next_at = Some(at + 60);
            Some(w.url.clone())
        })?;
        if let Some(url) = url {
            let result = read(url).await;
            self.update_watch(project, id, version, |w| {
                if w.claim.as_ref() != Some(&token) {
                    return None;
                }
                w.record(result, Utc::now().timestamp());
                Some(())
            })?;
        }
        Ok(())
    }
}

async fn read_pr(url: String) -> Result<PrStatus, String> {
    if pr_number(&url).is_none() {
        return Err("Некорректная ссылка на GitHub PR".into());
    }
    // Only the aggregate CI outcome is part of the observed status. Job ordering and URLs
    // can vary between otherwise identical API responses.
    let query = r#"[.statusCheckRollup[]? | (.conclusion // "" | if . == "" then null else . end) // .state // .status] as $checks |
      {state, head: (.headRefOid // null), draft: .isDraft, review: (.reviewDecision // ""), ci:
        (if ($checks|length)==0 then "NONE"
         elif any($checks[]; .=="FAILURE" or .=="ERROR" or .=="CANCELLED" or .=="TIMED_OUT" or .=="ACTION_REQUIRED" or .=="STARTUP_FAILURE" or .=="STALE") then "FAILED"
         elif all($checks[]; .=="SUCCESS" or .=="SKIPPED" or .=="NEUTRAL") then "PASSED"
         else "PENDING" end)}"#;
    let mut gh = tokio::process::Command::new("gh");
    gh.args([
        "pr",
        "view",
        &url,
        "--json",
        "state,isDraft,reviewDecision,statusCheckRollup,headRefOid",
        "--jq",
        query,
    ])
    .env("GH_PROMPT_DISABLED", "1")
    .env("GH_NO_UPDATE_NOTIFIER", "1")
    .stdin(Stdio::null())
    .kill_on_drop(true);
    #[cfg(windows)]
    gh.creation_flags(0x08000000);
    let out = tokio::time::timeout(Duration::from_secs(30), gh.output())
        .await
        .map_err(|_| "GitHub не ответил за 30 секунд".to_string())?
        .map_err(|_| "Не удалось запустить GitHub CLI (gh)".to_string())?;
    if !out.status.success() {
        return Err(
            "Не удалось прочитать PR. Проверьте ссылку, доступ gh и соединение с GitHub.".into(),
        );
    }
    let result: PrStatus =
        serde_json::from_slice(&out.stdout).map_err(|_| "Не удалось разобрать ответ GitHub")?;
    if result.head.as_deref().is_some_and(|h| !valid_head(h)) {
        return Err("Некорректная ревизия GitHub".into());
    }
    Ok(result)
}

pub async fn monitor(store: Store) {
    // #100: per-project mtime cache of the watch schedule, so an unchanged
    // tasks.json is not re-parsed every 5 s tick.
    type Cache = std::collections::HashMap<String, ScheduleCache>;
    let mut cache: Cache = Default::default();
    loop {
        // #96: discovery takes blocking project locks; run it on the blocking
        // pool, then perform the async PR checks on the runtime.
        let discovery = store.clone();
        let mut tick_cache = std::mem::take(&mut cache);
        let (due, returned) = tokio::task::spawn_blocking(move || {
            let mut due: Vec<(String, Vec<(u64, String)>)> = Vec::new();
            let projects = match discovery.project_list() {
                Ok(projects) => projects,
                Err(e) => {
                    eprintln!("PR checks: {e}");
                    return (due, tick_cache);
                }
            };
            let at = Utc::now().timestamp();
            for project in projects {
                let entry = tick_cache.entry(project.name.clone()).or_default();
                match discovery.due_prs_cached(&project.name, at, entry) {
                    Ok(ids) => due.push((project.name, ids)),
                    Err(e) => eprintln!("PR checks {}: {e}", project.name),
                }
            }
            (due, tick_cache)
        })
        .await
        .unwrap_or_default();
        cache = returned;
        for (project, ids) in due {
            for (id, version) in ids {
                if let Err(e) = store.check_pr(&project, id, &version, read_pr).await {
                    eprintln!("PR check {project}/{id}: {e}");
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store, String) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.project_create("p").unwrap();
        store
            .task_create("p", "PR", "", Some("review"), None, None, None)
            .unwrap();
        let task = store
            .edit_pr_watch(
                "p",
                1,
                Command::Schedule {
                    url: "https://github.com/acme/demo/pull/42".into(),
                    minutes: 2,
                    version: None,
                    relation: None,
                },
            )
            .unwrap()
            .task;
        (dir, store, task.pr_watch.unwrap().primary.version)
    }

    fn add(store: &Store, repo: &str, relation: Relation) -> String {
        let watch = store
            .edit_pr_watch(
                "p",
                1,
                Command::Add {
                    url: format!("https://github.com/acme/{repo}/pull/42"),
                    minutes: 5,
                    relation,
                },
            )
            .unwrap()
            .task
            .pr_watch
            .unwrap();
        watch.additional.last().unwrap().version.clone()
    }

    fn current_watch(store: &Store) -> PrWatch {
        store.task_get("p", 1).unwrap().task.pr_watch.unwrap()
    }

    #[test]
    fn due_prs_cache_skips_unchanged_files_and_invalidates_on_write() {
        let (dir, store, version) = setup();
        let path = dir.path().join("p/tasks.json");
        let mut cache = None;
        // The fresh watch is due now; the first call parses and warms the cache.
        let due = store
            .due_prs_cached("p", Utc::now().timestamp(), &mut cache)
            .unwrap();
        assert_eq!(due, [(1, version.clone())]);
        assert!(cache.is_some());
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        // Corrupt the file but restore its mtime: a cache hit must NOT re-parse.
        std::fs::write(&path, b"{ this is not json").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let due = store
            .due_prs_cached("p", Utc::now().timestamp(), &mut cache)
            .unwrap();
        assert_eq!(due, [(1, version.clone())], "unchanged mtime must reuse cache");
        // A later clock still fires the cached watch without re-parsing.
        assert_eq!(
            store.due_prs_cached("p", i64::MAX, &mut cache).unwrap(),
            [(1, version.clone())]
        );
        // Bumping mtime invalidates the cache: the corrupt file now fails to parse.
        let later = mtime + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(
            store
                .due_prs_cached("p", Utc::now().timestamp(), &mut cache)
                .is_err()
        );
    }

    #[test]
    fn reads_legacy_watch_and_default_schedule_preserves_other_links() {
        let legacy = serde_json::json!({
            "version":"old", "url":"https://github.com/acme/demo/pull/42", "minutes":2,
            "next_at":1000, "checked_at":100, "claim":null, "error":null, "changes":[],
            "status":{"state":"OPEN","draft":false,"review":"APPROVED","ci":"NONE"}
        });
        let mut slot: Option<PrWatch> = serde_json::from_value(legacy.clone()).unwrap();
        let restored = serde_json::to_value(&slot).unwrap();
        assert_eq!(restored["relation"], "required");
        assert!(restored.get("additional").is_none());
        for (key, val) in legacy.as_object().unwrap() {
            assert_eq!(&restored[key], val);
        }
        Command::Add {
            url: "https://github.com/acme/tools/pull/42".into(),
            minutes: 1,
            relation: Relation::Related,
        }
        .apply(&mut slot)
        .unwrap();
        let old_edit: Command = serde_json::from_value(serde_json::json!({
            "action":"schedule","url":legacy["url"],"version":"old","minutes":10
        }))
        .unwrap();
        old_edit.apply(&mut slot).unwrap();
        let w = slot.unwrap();
        assert_eq!(w.additional.len(), 1);
        assert_eq!(w.additional[0].relation, Relation::Related);
        assert_eq!(w.primary.status.unwrap().review, "APPROVED");
    }

    #[test]
    fn conflicting_writers_cannot_attach_the_same_pr_twice() {
        let (dir, store, _) = setup();
        let results = {
            let gate = std::sync::Barrier::new(2);
            let attempt = |suffix: &str| {
                let worker = Store::new(dir.path());
                gate.wait();
                worker.edit_pr_watch(
                    "p",
                    1,
                    Command::Add {
                        url: format!("https://github.com/{suffix}"),
                        minutes: 1,
                        relation: Relation::Required,
                    },
                )
            };
            // The gate and closure outlive both joins.
            std::thread::scope(|s| {
                let first = s.spawn(|| attempt("ACME/other/pull/0042/"));
                let second = attempt("acme/OTHER/pull/42");
                [first.join().unwrap(), second]
            })
        };
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(
            results
                .iter()
                .any(|r| matches!(r, Err(StoreError::Workflow(_))))
        );
        let watch = current_watch(&store);
        assert_eq!(watch.additional.len(), 1);
        assert!(
            store
                .edit_pr_watch(
                    "p",
                    1,
                    Command::Schedule {
                        url: watch.primary.url.clone(),
                        minutes: 2,
                        version: Some(watch.additional[0].version.clone()),
                        relation: None
                    }
                )
                .is_err()
        );
        assert_eq!(current_watch(&store), watch);
    }

    #[tokio::test]
    async fn removing_one_link_during_poll_preserves_the_other_claim_and_drops_stale_result() {
        let (dir, store, first) = setup();
        let second = add(&store, "tools", Relation::Related);
        let other = Store::new(dir.path());
        store
            .check_pr("p", 1, &first, |_| async {
                other
                    .check_pr("p", 1, &second, |url| {
                        assert!(url.contains("/tools/"));
                        async {
                            store
                                .edit_pr_watch(
                                    "p",
                                    1,
                                    Command::Remove {
                                        version: first.clone(),
                                    },
                                )
                                .unwrap();
                            Ok(status("OPEN"))
                        }
                    })
                    .await
                    .unwrap();
                Ok(status("MERGED"))
            })
            .await
            .unwrap();
        let after = current_watch(&store);
        assert!(after.additional.is_empty());
        assert_eq!(after.primary.version, second);
        assert_eq!(after.primary.status.unwrap().state, "OPEN");
        assert!(
            store
                .edit_pr_watch("p", 1, Command::Remove { version: first })
                .is_err()
        );
        store
            .edit_pr_watch("p", 1, Command::Remove { version: second })
            .unwrap();
        assert!(other.task_get("p", 1).unwrap().task.pr_watch.is_none());
    }

    #[tokio::test]
    async fn two_required_and_one_related_pr_have_separate_status_and_no_acceptance_power() {
        let (dir, store, first) = setup();
        let second = add(&store, "tools", Relation::Required);
        let third = add(&store, "docs", Relation::Related);
        assert_eq!(store.due_prs("p", Utc::now().timestamp()).unwrap().len(), 3);
        for (version, state) in [(&first, "MERGED"), (&second, "CLOSED"), (&third, "OPEN")] {
            store
                .check_pr("p", 1, version, |_| async { Ok(status(state)) })
                .await
                .unwrap();
        }
        let reopened = Store::new(dir.path());
        let watch = current_watch(&reopened);
        assert_eq!(
            reopened.due_prs("p", i64::MAX).unwrap(),
            [(1, third.clone())]
        );
        assert!(watch.links().take(2).all(|link| link.next_at.is_none()));
        assert!(watch.additional[0].problem());
        let brief = reopened.team_view("p", None, Some(6000)).unwrap();
        for text in [
            reopened.task_context("p", 1, None).unwrap().text,
            reopened.review_packet("p", 1, None).unwrap().text,
            brief["text"].as_str().unwrap().to_string(),
        ] {
            assert!(
                text.contains("Слито обязательных PR 1 из 2 · связанных 1"),
                "{text}"
            );
            assert!(
                text.contains("CLOSED") && text.contains("additional[0]"),
                "{text}"
            );
            assert!(!text.contains("github.com") && !text.contains("acme"));
        }
        let updated = reopened
            .edit_pr_watch(
                "p",
                1,
                Command::Schedule {
                    url: watch.additional[0].url.clone(),
                    minutes: 2,
                    version: Some(second),
                    relation: None,
                },
            )
            .unwrap()
            .task
            .pr_watch
            .unwrap();
        store
            .check_pr("p", 1, &updated.additional[0].version, |_| async {
                Ok(status("MERGED"))
            })
            .await
            .unwrap();
        let t = store.task_get("p", 1).unwrap().task;
        assert!(
            t.pr_watch
                .unwrap()
                .observation()
                .contains("Слито обязательных PR 2 из 2")
        );
        assert_eq!(t.status, Status::Review);
        assert!(!t.human_accepted);
        store
            .task_update(
                "p",
                1,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        assert!(
            current_watch(&store)
                .links()
                .all(|l| l.claim.is_none() && l.next_at.is_none())
        );
        assert!(
            store
                .edit_pr_watch("p", 1, Command::Stop { version: third })
                .is_err()
        );
    }

    #[test]
    fn head_only_change_is_recorded_once_and_old_notifications_stay_in_history_after_restart() {
        let (_dir, store, _) = setup();
        let mut link = current_watch(&store).primary;
        link.record(
            Ok(PrStatus {
                review: "APPROVED".into(),
                ..status("OPEN")
            }),
            0,
        );
        for (i, h) in ["a", "b", "b"].iter().enumerate() {
            link.record(
                Ok(PrStatus {
                    head: Some(h.repeat(40)),
                    review: "APPROVED".into(),
                    ..status("OPEN")
                }),
                i as i64,
            );
        }
        assert_eq!(link.changes.len(), 1);
        assert!(link.observation("source").contains("bbbbbbbbbb"));
        link.stop();
        link.reschedule(link.url.clone(), 1, None);
        assert_eq!(link.baseline, 1);
        assert!(link.status.is_none());
        assert_eq!(link.changes.len(), 1);
    }

    #[test]
    fn risk_history_requires_two_known_heads_and_limits_to_the_current_period() {
        let (_dir, store, _) = setup();
        let mut watch = current_watch(&store);
        let list = |w: &PrWatch| {
            let mut rows = Vec::new();
            w.risks(300, Some(0), |change, label, at, source| {
                rows.push((change, label, at, source))
            });
            rows
        };
        watch.primary.record(Ok(status("OPEN")), 100);
        watch.primary.record(
            Ok(PrStatus {
                head: Some("a".repeat(40)),
                ci: "FAILED".into(),
                ..status("OPEN")
            }),
            200,
        );
        let facts = list(&watch);
        assert_eq!(facts.len(), 2);
        assert!(facts[0].1.contains("CI не прошёл"));
        assert!(facts[1].0 && facts[1].1.contains("изменился результат CI"));
        assert_eq!(facts[1].2, Some(200));
        assert_eq!(facts[1].3, "task_get.pr_watch.changes[0]");
        watch.primary.record(Err("private".into()), 250);
        let facts = list(&watch);
        assert!(facts[0].1.contains("ошибка чтения"));
        assert!(!facts[0].1.contains("private") && !facts[0].1.contains("CI"));
        watch.primary.stop();
        watch.primary.reschedule(watch.primary.url.clone(), 1, None);
        assert!(list(&watch).is_empty());
        watch.primary.next_at = Some(239);
        assert!(list(&watch)[0].1.contains("просрочен опрос"));
        watch.primary.relation = Relation::Related;
        assert!(list(&watch).is_empty());
    }

    #[test]
    fn observations_bound_link_details_and_do_not_call_related_prs_required() {
        let (_dir, store, _) = setup();
        for n in 0..6 {
            add(&store, &format!("project{n}"), Relation::Related);
        }
        let mut watch = current_watch(&store);
        watch.primary.relation = Relation::Related;
        watch.additional.last_mut().unwrap().error = Some("private data".into());
        let view = watch.observation();
        assert!(view.contains("Нет обязательных PR") && view.contains("ещё 3"));
        assert!(view.contains("ошибка чтения") && !view.contains("private data"));
        assert_eq!(view.matches("PR №").count(), 4);
    }

    fn status(state: &str) -> PrStatus {
        PrStatus {
            state: state.into(),
            draft: false,
            review: String::new(),
            ci: "PENDING".into(),
            head: None,
        }
    }

    fn due_now(store: &Store, version: &str) {
        store
            .update_watch("p", 1, version, |w| {
                w.next_at = Some(0);
                Some(())
            })
            .unwrap();
    }

    #[test]
    fn observed_pr_is_bounded_read_only_and_independent_of_acceptance() {
        let (dir, store, version) = setup();
        let file = dir.path().join("p/tasks.json");
        for i in 2..=5 {
            store
                .task_create("p", &format!("Other {i}"), "", None, None, None, None)
                .unwrap();
        }
        store
            .update_watch("p", 1, &version, |w| {
                w.record(
                    Ok(PrStatus {
                        review: "CHANGES_REQUESTED".into(),
                        ci: "FAILED".into(),
                        draft: true,
                        ..status("OPEN")
                    }),
                    1_767_225_600,
                );
                Some(())
            })
            .unwrap();
        let snapshot = std::fs::read(&file).unwrap();
        let brief = store.team_view("p", None, Some(6000)).unwrap();
        let packet = store.review_packet("p", 1, None).unwrap();
        assert!(!packet.trusted);
        for text in [
            store.task_context("p", 1, None).unwrap().text,
            packet.text,
            brief["text"].as_str().unwrap().into(),
        ] {
            for value in [
                "PR №42",
                "OPEN",
                "CHANGES_REQUESTED",
                "FAILED",
                "черновик",
                "UTC",
                "task_get.pr_watch",
            ] {
                assert!(text.contains(value), "{text}");
            }
            assert!(!text.contains("github.com") && !text.contains("acme"));
        }
        let focused = store
            .focused_context("p", 1, None, Some("source"), &[])
            .unwrap();
        assert!(!focused.text.contains("task_get.pr_watch"));
        let bundle = store
            .focused_context("p", 1, Some(1750), None, &[2, 3, 4, 5])
            .unwrap();
        assert!(bundle.text.chars().count() <= 1750);
        let small = store.review_packet("p", 1, Some(500)).unwrap();
        assert!(small.chars <= 500);
        let after = store.task_get("p", 1).unwrap().task;
        assert_eq!(after.status, Status::Review);
        assert!(!after.human_accepted);
        assert_eq!(std::fs::read(&file).unwrap(), snapshot);
    }

    #[test]
    fn observation_never_quotes_unknown_fields_or_confuses_a_stopped_check_with_a_merge() {
        let (_dir, store, _) = setup();
        let mut w = store
            .task_get("p", 1)
            .unwrap()
            .task
            .pr_watch
            .unwrap()
            .primary;
        w.url = "https://github.com/acme/demo/pull/00042".into();
        w.record(
            Ok(PrStatus {
                state: "OPEN\nAPPROVED".into(),
                review: "private reviewer".into(),
                ci: "PASSED".repeat(2000),
                head: Some("f".repeat(39) + "?"),
                draft: false,
            }),
            0,
        );
        w.checked_at = Some(i64::MAX);
        let summary = w.observation("task_get.pr_watch");
        assert_eq!(
            summary,
            "PR №42 · пора обновить · снимок ? · ревью ? · CI ? · время неизвестно · task_get.pr_watch"
        );
        w.record(Err("secret diagnostic".into()), 123);
        w.stop();
        let stopped = w.observation("task_get.pr_watch");
        assert!(stopped.contains("опрос остановлен · ошибка чтения"));
        assert!(!stopped.contains("secret") && !stopped.contains("MERGED"));
        for suffix in [
            "0",
            "+42",
            "18446744073709551616",
            "42\n",
            "42/extra",
            "42?private",
        ] {
            w.url = format!("https://github.com/acme/demo/pull/{suffix}");
            assert_eq!(
                w.observation("task_get.pr_watch"),
                "PR · некорректная ссылка · task_get.pr_watch"
            );
        }
    }

    #[test]
    fn rescheduling_after_failure_cannot_date_a_cached_success_as_fresh() {
        let (_dir, store, version) = setup();
        store
            .update_watch("p", 1, &version, |w| {
                w.record(
                    Ok(PrStatus {
                        ci: "PASSED".into(),
                        review: "APPROVED".into(),
                        ..status("OPEN")
                    }),
                    100,
                );
                w.record(Err("secret diagnostic".into()), 200);
                Some(())
            })
            .unwrap();
        let schedule = |n, version| {
            store
                .edit_pr_watch(
                    "p",
                    1,
                    Command::Schedule {
                        url: format!("https://github.com/acme/demo/pull/{n}"),
                        minutes: 3,
                        version: Some(version),
                        relation: None,
                    },
                )
                .unwrap()
                .task
                .pr_watch
                .unwrap()
                .primary
        };
        let same = schedule(42, version);
        assert!(same.error.is_some());
        assert_eq!(same.checked_at, Some(200));
        assert_eq!(same.status.unwrap().review, "APPROVED");
        let text = store.review_packet("p", 1, None).unwrap().text;
        assert!(
            text.contains("ошибка") && !text.contains("secret diagnostic"),
            "{text}"
        );
        assert!(!text.contains("APPROVED") && !text.contains("PASSED"));
        let changed = schedule(43, same.version);
        assert!(
            changed.status.is_none() && changed.checked_at.is_none() && changed.error.is_none()
        );
        let text = store.task_context("p", 1, None).unwrap().text;
        assert!(text.contains("PR №43") && !text.contains("PR №42") && !text.contains("APPROVED"));
    }

    #[tokio::test]
    async fn baseline_unchanged_error_and_terminal_change_survive_restart() {
        let (dir, store, version) = setup();
        store
            .check_pr("p", 1, &version, |_| async { Ok(status("OPEN")) })
            .await
            .unwrap();
        let reopened = Store::new(dir.path());
        let current = || {
            reopened
                .task_get("p", 1)
                .unwrap()
                .task
                .pr_watch
                .unwrap()
                .primary
        };
        let first = current();
        assert_eq!(first.next_at.unwrap() - first.checked_at.unwrap(), 120);
        assert!(first.changes.is_empty());
        reopened
            .check_pr("p", 1, &version, |_| async {
                panic!("read before the deadline")
            })
            .await
            .unwrap();
        for result in [
            Err("offline".to_string()),
            Ok(status("OPEN")),
            Ok(status("MERGED")),
        ] {
            due_now(&reopened, &version);
            reopened
                .check_pr("p", 1, &version, |_| async { result })
                .await
                .unwrap();
        }
        let last = current();
        assert_eq!(last.changes.len(), 1);
        assert_eq!(last.changes[0].before.state, "OPEN");
        assert_eq!(last.changes[0].after.state, "MERGED");
        assert!(last.next_at.is_none() && last.error.is_none());
        assert_eq!(
            reopened.task_get("p", 1).unwrap().task.status,
            Status::Review
        );
        assert_eq!(
            reopened
                .load_tasks(dir.path().join("p").as_path(), "p")
                .unwrap()
                .tasks
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn stop_during_request_discards_result_and_stale_editor() {
        let (_dir, store, version) = setup();
        store
            .check_pr("p", 1, &version, |_| async {
                assert!(
                    store
                        .due_prs("p", Utc::now().timestamp())
                        .unwrap()
                        .is_empty()
                );
                store
                    .edit_pr_watch(
                        "p",
                        1,
                        Command::Stop {
                            version: version.clone(),
                        },
                    )
                    .unwrap();
                Ok(status("OPEN"))
            })
            .await
            .unwrap();
        let w = store
            .task_get("p", 1)
            .unwrap()
            .task
            .pr_watch
            .unwrap()
            .primary;
        assert!(w.next_at.is_none() && w.status.is_none() && w.checked_at.is_none());
        assert!(
            store
                .edit_pr_watch("p", 1, Command::Stop { version })
                .is_err()
        );
    }
}
