//! Persistent, read-only GitHub pull request checks for the local board.
use super::{Status, Store, StoreError, TaskView, acquire_lock, now};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{process::Stdio, time::Duration};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrStatus {
    state: String,
    draft: bool,
    review: String,
    ci: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Change {
    id: String,
    at: i64,
    url: String,
    before: PrStatus,
    after: PrStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrWatch {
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

impl PrWatch {
    /// Project only a bounded observation into a brief. The URL, claim,
    /// diagnostics and change history stay on the original card.
    pub(super) fn observation(&self) -> String {
        let Some(number) = pr_number(&self.url) else {
            return "PR · некорректная ссылка · task_get.pr_watch".into();
        };
        let mut line = format!("PR №{number}");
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
        line.push_str(" · task_get.pr_watch");
        line
    }

    pub(super) fn stop(&mut self) {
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
                    && before != &status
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
        let expected = match &command {
            Command::Schedule { version, .. } => version.as_deref(),
            Command::Stop { version } => Some(version.as_str()),
        };
        if task.pr_watch.as_ref().map(|w| w.version.as_str()) != expected {
            return Err(StoreError::Workflow(
                "Настройки изменились. Обновите карточку.".into(),
            ));
        }
        match command {
            Command::Schedule { url, minutes, .. } => {
                let url = url.trim().trim_end_matches('/');
                if pr_number(url).is_none() || !(1..=10080).contains(&minutes) {
                    return Err(StoreError::InvalidPrWatch);
                }
                let at = Utc::now().timestamp();
                let mut watch = task.pr_watch.take().unwrap_or_else(|| PrWatch {
                    version: String::new(),
                    url: String::new(),
                    minutes,
                    next_at: None,
                    checked_at: None,
                    claim: None,
                    status: None,
                    error: None,
                    changes: vec![],
                });
                if watch.url != url || watch.next_at.is_none() {
                    watch.status = None;
                    watch.checked_at = None;
                    watch.error = None;
                }
                watch.url = url.into();
                watch.version = Uuid::new_v4().to_string();
                watch.minutes = minutes;
                watch.claim = None;
                // Establish the baseline immediately; a reschedule retains the current baseline.
                watch.next_at = Some(if watch.status.is_none() {
                    at
                } else {
                    at + i64::from(minutes) * 60
                });
                task.pr_watch = Some(watch);
            }
            Command::Stop { .. } => {
                let watch = task.pr_watch.as_mut().expect("matched an existing version");
                watch.stop();
                watch.version = Uuid::new_v4().to_string();
            }
        }
        task.updated_at = now();
        let updated = task.clone();
        super::project_work::save(&dir, &mut data)?;
        Ok(self.view(&data, &updated))
    }

    fn due_prs(&self, project: &str, at: i64) -> super::Result<Vec<u64>> {
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        Ok(data
            .tasks
            .iter()
            .filter(|t| {
                !matches!(t.status, Status::Completed | Status::Deleted)
                    && t.pr_watch.as_ref().is_some_and(|w| w.due(at))
            })
            .map(|t| t.id)
            .collect())
    }

    // Both acquisition and completion re-read under the same lock as ordinary task writes.
    fn update_watch<T>(
        &self,
        project: &str,
        id: u64,
        change: impl FnOnce(&mut PrWatch) -> Option<T>,
    ) -> super::Result<Option<T>> {
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let result = data
            .tasks
            .iter_mut()
            .find(|t| t.id == id && !matches!(t.status, Status::Completed | Status::Deleted))
            .and_then(|t| t.pr_watch.as_mut())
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
        read: impl FnOnce(String) -> F,
    ) -> super::Result<()>
    where
        F: std::future::Future<Output = Result<PrStatus, String>>,
    {
        let token = Uuid::new_v4().to_string();
        let url = self.update_watch(project, id, |w| {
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
            self.update_watch(project, id, |w| {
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
      {state, draft: .isDraft, review: (.reviewDecision // ""), ci:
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
        "state,isDraft,reviewDecision,statusCheckRollup",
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
    serde_json::from_slice(&out.stdout).map_err(|_| "Не удалось разобрать ответ GitHub".into())
}

pub async fn monitor(store: Store) {
    loop {
        match store.project_list() {
            Ok(projects) => {
                for project in projects {
                    match store.due_prs(&project.name, Utc::now().timestamp()) {
                        Ok(ids) => {
                            for id in ids {
                                if let Err(e) = store.check_pr(&project.name, id, read_pr).await {
                                    eprintln!("PR check {}/{}: {e}", project.name, id);
                                }
                            }
                        }
                        Err(e) => eprintln!("PR checks {}: {e}", project.name),
                    }
                }
            }
            Err(e) => eprintln!("PR checks: {e}"),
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
                },
            )
            .unwrap()
            .task;
        (dir, store, task.pr_watch.unwrap().version)
    }

    fn status(state: &str) -> PrStatus {
        PrStatus {
            state: state.into(),
            draft: false,
            review: String::new(),
            ci: "PENDING".into(),
        }
    }

    fn due_now(store: &Store) {
        store
            .update_watch("p", 1, |w| {
                w.next_at = Some(0);
                Some(())
            })
            .unwrap();
    }

    #[test]
    fn observed_pr_is_bounded_read_only_and_independent_of_acceptance() {
        let (dir, store, _) = setup();
        let file = dir.path().join("p/tasks.json");
        for i in 2..=5 {
            store
                .task_create("p", &format!("Other {i}"), "", None, None, None, None)
                .unwrap();
        }
        store
            .update_watch("p", 1, |w| {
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
        let mut w = store.task_get("p", 1).unwrap().task.pr_watch.unwrap();
        w.url = "https://github.com/acme/demo/pull/00042".into();
        w.record(
            Ok(PrStatus {
                state: "OPEN\nAPPROVED".into(),
                review: "private reviewer".into(),
                ci: "PASSED".repeat(2000),
                draft: false,
            }),
            0,
        );
        w.checked_at = Some(i64::MAX);
        let summary = w.observation();
        assert_eq!(
            summary,
            "PR №42 · пора обновить · снимок ? · ревью ? · CI ? · время неизвестно · task_get.pr_watch"
        );
        w.record(Err("secret diagnostic".into()), 123);
        w.stop();
        let stopped = w.observation();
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
                w.observation(),
                "PR · некорректная ссылка · task_get.pr_watch"
            );
        }
    }

    #[test]
    fn rescheduling_after_failure_cannot_date_a_cached_success_as_fresh() {
        let (_dir, store, version) = setup();
        store
            .update_watch("p", 1, |w| {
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
                    },
                )
                .unwrap()
                .task
                .pr_watch
                .unwrap()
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
        let (dir, store, _) = setup();
        store
            .check_pr("p", 1, |_| async { Ok(status("OPEN")) })
            .await
            .unwrap();
        let reopened = Store::new(dir.path());
        let current = || reopened.task_get("p", 1).unwrap().task.pr_watch.unwrap();
        let first = current();
        assert_eq!(first.next_at.unwrap() - first.checked_at.unwrap(), 120);
        assert!(first.changes.is_empty());
        reopened
            .check_pr("p", 1, |_| async { panic!("read before the deadline") })
            .await
            .unwrap();
        for result in [
            Err("offline".to_string()),
            Ok(status("OPEN")),
            Ok(status("MERGED")),
        ] {
            due_now(&reopened);
            reopened
                .check_pr("p", 1, |_| async { result })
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
            .check_pr("p", 1, |_| async {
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
        let w = store.task_get("p", 1).unwrap().task.pr_watch.unwrap();
        assert!(w.next_at.is_none() && w.status.is_none() && w.checked_at.is_none());
        assert!(
            store
                .edit_pr_watch("p", 1, Command::Stop { version })
                .is_err()
        );
    }
}
