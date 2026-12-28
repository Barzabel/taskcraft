//! A data root can have one preferred project. Its tasks remain in the project.
//! The catalog and the cross-project list are read models, never persisted.
use super::*;

const SETTINGS: &str = ".taskcraft-workspace.json";
const WORKSPACE_LOCK: &str = ".taskcraft-workspace.lock";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    primary: String,
}

#[derive(Serialize)]
pub struct Overview {
    pub primary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_error: Option<&'static str>,
    pub projects: Vec<ProjectSummary>,
}

#[derive(Serialize)]
pub struct ProjectSummary {
    pub name: String,
    pub created_at: String,
    pub primary: bool,
    pub unavailable: bool,
    pub task_count: usize,
    pub open_count: usize,
    pub blocked_count: usize,
    pub inbox_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    focus: Option<focus::Focus>,
    pub latest_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Vec<TaskRow>>,
}

// Do not send full tasks, excerpts from comments, file paths or results for a list.
#[derive(Serialize)]
pub struct TaskRow {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    jira_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    jira_site: Option<String>,
    subject: String,
    status: Status,
    priority: Priority,
    owner: Option<String>,
    updated_at: String,
    parent: Option<u64>,
}

fn conflict(message: impl Into<String>) -> StoreError {
    StoreError::WorkspaceConflict(message.into())
}

fn changed() -> StoreError {
    conflict("Primary project changed. Refresh the workspace and try again.")
}

fn parse_primary(bytes: &[u8]) -> Result<String> {
    let invalid = || {
        conflict(
            "Invalid workspace settings. Repair .taskcraft-workspace.json or run project primary --clear to back it up and clear the selection.",
        )
    };
    let settings: Settings = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    validate_project_name(&settings.primary).map_err(|_| invalid())?;
    Ok(settings.primary)
}

impl Store {
    // Keep the project lock protocol away from legacy projects and unrelated
    // files named tasks.json.lock or tasks.json.guard.lock in the data root.
    fn lock_workspace(&self) -> Result<lock::ProjectLock> {
        let dir = self.root.join(WORKSPACE_LOCK);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if local_entry(&dir)? != LocalEntry::Directory
                    || local_entry(&dir.join("project.json"))? != LocalEntry::Missing
                    || local_entry(&dir.join("tasks.json"))? != LocalEntry::Missing
                {
                    return Err(conflict(
                        "Workspace lock path is occupied. No changes were made.",
                    ));
                }
            }
            Err(e) => return Err(io_op("create workspace lock directory", &dir, e)),
        }
        acquire_lock(&dir)
    }

    fn settings_bytes(&self) -> Result<Option<Vec<u8>>> {
        let path = self.root.join(SETTINGS);
        match local_entry(&path) {
            Ok(LocalEntry::File) => {}
            Ok(LocalEntry::Missing) => return Ok(None),
            // A legacy project may have used this name before settings existed.
            Ok(LocalEntry::Directory)
                if local_entry(&path.join("project.json"))? == LocalEntry::File =>
            {
                return Ok(None);
            }
            Ok(_) => {
                return Err(conflict(
                    "Workspace settings must be a regular file. Check .taskcraft-workspace.json.",
                ));
            }
            Err(e) => return Err(io_op("inspect workspace settings", &path, e)),
        }
        fs::read(&path)
            .map(Some)
            .map_err(|e| io_op("read workspace settings", &path, e))
    }

    pub fn primary_project(&self) -> Result<Option<String>> {
        self.settings_bytes()?
            .as_deref()
            .map(parse_primary)
            .transpose()
    }

    // The catalog can display a broken primary, but it cannot be selected
    // automatically. Never infer identity from the advisory tasks.json fields.
    fn check_primary_target(&self, name: &str) -> Result<()> {
        let dir = self.project_dir(name)?;
        let path = dir.join("project.json");
        let meta: ProjectMeta =
            serde_json::from_slice(&fs::read(&path)?).map_err(|e| corrupt(&path, e))?;
        if meta.name != name {
            return Err(conflict("Select an existing project from project_list."));
        }
        self.load_tasks(&dir, name)?;
        Ok(())
    }

    pub fn resolve_primary_project(&self) -> Result<Option<String>> {
        let primary = self.primary_project()?;
        if let Some(name) = &primary {
            self.check_primary_target(name).map_err(|e| conflict(format!(
                "Primary project '{name}' is unavailable. Select a project explicitly or run project primary --clear. {e}"
            )))?;
        }
        Ok(primary)
    }

    /// Explicit CLI recovery only. Never let a stale request clear a repaired
    /// setting, and preserve the original bytes before removing invalid data.
    pub fn clear_primary_project(&self) -> Result<Option<PathBuf>> {
        let Some(observed) = self.settings_bytes()? else {
            return Ok(None);
        };
        self.clear_observed_primary(&observed)
    }

    fn clear_observed_primary(&self, observed: &[u8]) -> Result<Option<PathBuf>> {
        let _lock = self.lock_workspace()?;
        if self.settings_bytes()?.as_deref() != Some(observed) {
            return Err(changed());
        }
        let path = self.root.join(SETTINGS);
        let backup = if parse_primary(observed).is_err() {
            let backup = self
                .root
                .join(format!("{SETTINGS}.{}.bak", uuid::Uuid::new_v4()));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup)
                .map_err(|e| io_op("create workspace settings backup", &backup, e))?;
            file.write_all(observed)
                .and_then(|_| file.sync_all())
                .map_err(|e| io_op("save workspace settings backup", &backup, e))?;
            Some(backup)
        } else {
            None
        };
        fs::remove_file(&path).map_err(|e| io_op("clear primary project", &path, e))?;
        Ok(backup)
    }

    /// The UI must send the primary it saw. Another browser or CLI may have
    /// changed it since the dialog opened. Empty means no primary.
    pub fn set_primary_project(&self, name: &str, expected: &str) -> Result<()> {
        if !name.is_empty() {
            validate_project_name(name)?;
        }
        if !self.root.try_exists()? {
            if !name.is_empty() {
                return Err(StoreError::ProjectNotFound {
                    name: name.into(),
                    data_dir: self.data_dir_display(),
                });
            }
            return if expected.is_empty() {
                Ok(())
            } else {
                Err(changed())
            };
        }
        let _lock = self.lock_workspace()?;
        let current = self.primary_project()?;
        if current.as_deref().unwrap_or_default() != expected {
            return Err(changed());
        }
        if !name.is_empty() {
            self.check_primary_target(name)?;
            self.write_primary(name)?;
        } else if current.is_some() {
            let path = self.root.join(SETTINGS);
            fs::remove_file(&path).map_err(|e| io_op("clear primary project", &path, e))?;
        }
        Ok(())
    }

    fn write_primary(&self, name: &str) -> Result<()> {
        if !local_entry(&self.root.join(SETTINGS))?.file_or_missing() {
            return Err(conflict(
                "An existing directory occupies the workspace settings path.",
            ));
        }
        write_json_atomic(
            &self.root,
            SETTINGS,
            &Settings {
                primary: name.into(),
            },
        )
    }

    /// Only the human UI and explicit CLI commands can opt out of reuse.
    /// Serialize with set_primary_project, including while creating the first project.
    pub fn create_project_with_policy(
        &self,
        name: &str,
        separate: bool,
        primary: bool,
    ) -> Result<ProjectMeta> {
        self.create_in_workspace(name, separate, primary.then_some(true))
    }

    /// An unchecked primary preference is still a first-project request.
    pub fn create_first_project(&self, name: &str, primary: bool) -> Result<ProjectMeta> {
        self.create_in_workspace(name, false, Some(primary))
    }

    fn create_in_workspace(
        &self,
        name: &str,
        separate: bool,
        first: Option<bool>,
    ) -> Result<ProjectMeta> {
        validate_project_name(name)?;
        if [SETTINGS, WORKSPACE_LOCK]
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
        {
            return Err(StoreError::InvalidProjectName(
                "reserved for workspace settings or locking".into(),
            ));
        }
        if separate && first.is_some() {
            return Err(conflict(
                "Choose either a separate project or the first primary project.",
            ));
        }
        fs::create_dir_all(&self.root)?;
        let _lock = self.lock_workspace()?;
        if local_entry(&self.root.join(name))? != LocalEntry::Missing {
            return Err(StoreError::ProjectExists(name.into()));
        }
        if let Some(selected) = self.primary_project()?
            && !separate
        {
            if self.check_primary_target(&selected).is_err() {
                return Err(conflict(format!(
                    "Primary project '{selected}' is unavailable. Repair it or use project primary to change or clear the selection."
                )));
            }
            return Err(conflict(format!(
                "Primary project: '{selected}'. Reuse it with task_create (parent for subtasks). Only a person can create a separate project in the UI or with project create --separate."
            )));
        }
        if first.is_some() {
            // A damaged project still occupies the workspace. Its JSON should
            // neither bypass the first-project guard nor prevent a useful error.
            for entry in fs::read_dir(&self.root)? {
                let path = entry?.path();
                if local_entry(&path)? == LocalEntry::Directory
                    && local_entry(&path.join("project.json"))? != LocalEntry::Missing
                {
                    return Err(conflict(
                        "The workspace already contains projects. Select one as primary.",
                    ));
                }
            }
        }
        let project = self.create_project_locked(name)?;
        if first == Some(true) {
            return self.select_created_project(project);
        }
        Ok(project)
    }

    // project.json is already visible. Never roll it back or ask the caller
    // to repeat creation if the separate preference could not be published.
    fn select_created_project(&self, project: ProjectMeta) -> Result<ProjectMeta> {
        match self.write_primary(&project.name) {
            Ok(()) => Ok(project),
            Err(cause) => Err(StoreError::ProjectCreatedWithoutPrimary {
                project,
                cause: Box::new(cause),
            }),
        }
    }

    pub fn workspace_overview(&self, with_tasks: bool) -> Result<Overview> {
        self.workspace_catalog(with_tasks, false)
    }

    pub(crate) fn workspace_catalog(&self, with_tasks: bool, with_focus: bool) -> Result<Overview> {
        // A bad preference must not hide independent project files. Only this
        // read model degrades. Writes and implicit selection still fail closed.
        let (primary, settings_error) = match self.settings_bytes() {
            Ok(Some(bytes)) => match parse_primary(&bytes) {
                Ok(name) => (Some(name), None),
                Err(_) => (None, Some("invalid")),
            },
            Ok(None) => (None, None),
            Err(_) => (None, Some("unreadable")),
        };
        let mut projects = Vec::new();
        if self.root.exists() {
            for entry in fs::read_dir(&self.root)? {
                let dir = entry?.path();
                let Some(files) = ProjectFiles::inspect(&dir) else {
                    continue;
                };
                // A stale or broken project must not hide healthy siblings or
                // redirect an action to a different directory via metadata.
                let name = files.name;
                let meta = files.metadata().ok().flatten();
                let mut summary = ProjectSummary {
                    name: name.into(),
                    created_at: meta
                        .as_ref()
                        .map(|m| m.created_at.clone())
                        .unwrap_or_default(),
                    primary: primary.as_deref() == Some(name),
                    unavailable: true,
                    open_count: 0,
                    task_count: 0,
                    blocked_count: 0,
                    inbox_count: 0,
                    focus: None,
                    latest_at: None,
                    tasks: with_tasks.then(Vec::new),
                };
                if files.tasks == LocalEntry::File
                    && meta.is_some()
                    && let Ok(data) = self.load_tasks(&dir, name)
                {
                    summary.unavailable = false;
                    summary.inbox_count = data.work.inbox_count(&data.tasks);
                    if with_focus {
                        summary.focus = focus::next(&data);
                    }
                    let mut sites = std::collections::HashMap::new();
                    for task in data.tasks {
                        if task.status == Status::Deleted {
                            continue;
                        }
                        summary.task_count += 1;
                        summary.open_count += usize::from(task.status != Status::Completed);
                        summary.blocked_count += usize::from(task.status == Status::Blocked);
                        if summary
                            .latest_at
                            .as_ref()
                            .is_none_or(|t| t < &task.updated_at)
                        {
                            summary.latest_at = Some(task.updated_at.clone());
                        }
                        if let Some(rows) = &mut summary.tasks {
                            let jira = data
                                .work
                                .jira
                                .get(&task.id)
                                .filter(|j| jira::is_key(&j.key));
                            // Validate each site once per project. Only publish canonical
                            // bases, even if a stored snapshot was edited by hand.
                            let site = jira.filter(|j| {
                                *sites.entry(j.base_url.as_str()).or_insert_with(|| {
                                    jira::issue_link(&j.url()).is_some_and(|(base, key)| {
                                        base == j.base_url && key == j.key
                                    })
                                })
                            });
                            rows.push(TaskRow {
                                id: task.id,
                                jira_key: jira.map(|j| j.key.clone()),
                                jira_site: site.map(|j| j.base_url.clone()),
                                subject: task.subject,
                                status: task.status,
                                priority: task.priority,
                                owner: task.owner,
                                updated_at: task.updated_at,
                                parent: data.work.parents.get(&task.id).copied(),
                            });
                        }
                    }
                }
                projects.push(summary);
            }
        }
        projects.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Overview {
            primary,
            settings_error,
            projects,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn legacy_list_checks_identity_but_does_not_require_readable_tasks() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        for name in ["healthy", "old", "unreadable", "renamed"] {
            store.project_create(name).unwrap();
        }
        fs::remove_file(dir.path().join("old/tasks.json")).unwrap();
        fs::write(dir.path().join("unreadable/tasks.json"), "{").unwrap();
        fs::copy(
            dir.path().join("healthy/project.json"),
            dir.path().join("renamed/project.json"),
        )
        .unwrap();
        let listed = store.project_list().unwrap();
        assert_eq!(
            listed.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["healthy", "old", "unreadable"]
        );
        assert!(
            listed
                .iter()
                .all(|p| serde_json::to_value(p).unwrap().as_object().unwrap().len() == 2)
        );
        assert_eq!(store.project_get("old").unwrap().name, "old");
        let view = store.workspace_overview(true).unwrap();
        assert_eq!(view.projects.len(), 4);
        for project in view.projects {
            assert_eq!(project.unavailable, project.name != "healthy");
        }
        assert!(store.set_primary_project("renamed", "").is_err());
        fs::write(dir.path().join("renamed/project.json"), "{").unwrap();
        assert!(matches!(store.project_list(), Err(StoreError::Corrupt(_))));
        assert_eq!(store.workspace_overview(false).unwrap().projects.len(), 4);
    }

    #[cfg(any(unix, windows))]
    fn check_linked_project(
        file: Option<&str>,
        dangling: bool,
        link: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    ) {
        use crate::store::jira::JiraImport;
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("workspace"));
        let outside = Store::new(tmp.path().join("other"));
        store.project_create("healthy").unwrap();
        outside.project_create("linked").unwrap();
        let mut input = JiraImport {
            base_url: "https://jira.example.test".into(),
            text: "Issue key,Summary\nDEMO-1,external-subject".into(),
            apply: None,
        };
        input.apply = Some(outside.jira_import("linked", input.clone()).unwrap().token);
        outside.jira_import("linked", input.clone()).unwrap();
        outside
            .process_action(
                "linked",
                serde_json::from_value(serde_json::json!({
                    "action":"ask", "task":1, "assignee":"team", "question":"external-question"
                }))
                .unwrap(),
            )
            .unwrap();
        input.text = "DEMO-1".into();
        input.apply = None;
        let source = outside.root.join("linked");
        let dir = store.root.join("linked");
        let (target, shortcut) = if let Some(name) = file {
            fs::create_dir(&dir).unwrap();
            let other = if name == "tasks.json" {
                "project.json"
            } else {
                "tasks.json"
            };
            fs::copy(source.join(other), dir.join(other)).unwrap();
            (source.join(name), dir.join(name))
        } else {
            (source.clone(), dir.clone())
        };
        let target = if dangling {
            tmp.path().join("absent")
        } else {
            target
        };
        if let Err(e) = link(&target, &shortcut) {
            // Some Windows accounts lack the symbolic link privilege. The
            // independent junction test requires no such privilege.
            #[cfg(windows)]
            if e.raw_os_error() == Some(1314) {
                return;
            }
            panic!("cannot create test link: {e}");
        }
        let snapshot =
            || ["project.json", "tasks.json"].map(|name| fs::read(source.join(name)).unwrap());
        let before = snapshot();
        assert!(store.set_primary_project("linked", "").is_err());
        write_json_atomic(
            &store.root,
            SETTINGS,
            &Settings {
                primary: "linked".into(),
            },
        )
        .unwrap();
        assert!(store.resolve_primary_project().is_err());
        let listed = store.project_list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "healthy");
        for with_tasks in [false, true] {
            let overview = store.workspace_overview(with_tasks).unwrap();
            assert_eq!(overview.projects.len(), 1 + usize::from(file.is_some()));
            assert!(!overview.projects[0].unavailable);
            assert!(
                !serde_json::to_string(&overview)
                    .unwrap()
                    .contains("external-")
            );
            if file.is_some() {
                let p = &overview.projects[1];
                assert!(p.primary && p.unavailable);
                assert_eq!((p.task_count, p.inbox_count, p.open_count), (0, 0, 0));
                assert!(p.latest_at.is_none());
                assert!(p.tasks.as_ref().is_none_or(Vec::is_empty));
                if file == Some("project.json") {
                    assert!(p.created_at.is_empty());
                }
            }
        }
        assert_eq!(
            store.decisions_inbox(true).unwrap()["open"],
            serde_json::json!([])
        );
        let plan = store.jira_import("healthy", input.clone()).unwrap();
        assert!(plan.rows[0].matches.is_empty());
        assert!(store.jira_import("linked", input).is_err());
        assert!(store.task_get("linked", 1).is_err());
        if file != Some("project.json") {
            assert!(store.load_tasks(&dir, "linked").is_err());
        }
        assert!(
            store
                .task_create("linked", "new", "", None, None, None, None)
                .is_err()
        );
        assert!(
            store
                .project_update("linked", "test", Some("new"), None, None)
                .is_err()
        );
        assert!(write_json_atomic(&dir, file.unwrap_or("tasks.json"), &false).is_err());
        assert!(local_entry(&shortcut).unwrap() == LocalEntry::Other);
        assert_eq!(snapshot(), before);
        if dangling {
            assert!(!target.exists());
        }
    }

    fn old_stage(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("{name}.{}.tmp", std::process::id()))
    }

    #[test]
    fn old_settings_stage_can_be_a_project_name() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let path = old_stage(tmp.path(), SETTINGS);
        let name = path.file_name().unwrap().to_str().unwrap();
        store.create_first_project(name, true).unwrap();
        assert_eq!(
            store.resolve_primary_project().unwrap().as_deref(),
            Some(name)
        );
        assert_eq!(store.project_get(name).unwrap().name, name);
    }

    #[test]
    fn writes_leave_existing_pid_files_and_hard_links_untouched() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path());
        let settings_stage = old_stage(tmp.path(), SETTINGS);
        fs::write(&settings_stage, "unrelated").unwrap();
        store.create_first_project("healthy", true).unwrap();
        let dir = tmp.path().join("healthy");
        let project_stage = old_stage(&dir, "project.json");
        let task_stage = old_stage(&dir, "tasks.json");
        fs::hard_link(&settings_stage, &project_stage).unwrap();
        fs::hard_link(&settings_stage, &task_stage).unwrap();
        store
            .project_update("healthy", "test", Some("new"), None, None)
            .unwrap();
        store
            .task_create("healthy", "task", "", None, None, None, None)
            .unwrap();
        assert_eq!(store.project_get("healthy").unwrap().description, "new");
        assert_eq!(store.task_get("healthy", 1).unwrap().task.subject, "task");
        assert_eq!(
            store.resolve_primary_project().unwrap().as_deref(),
            Some("healthy")
        );
        for path in [settings_stage, project_stage, task_stage] {
            assert_eq!(fs::read_to_string(path).unwrap(), "unrelated");
        }
    }

    #[test]
    fn failed_write_and_rename_remove_only_their_own_temporary_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let old = old_stage(root, SETTINGS);
        fs::write(&old, "keep").unwrap();
        let settings = root.join(SETTINGS);
        fs::write(&settings, r#"{"primary":"original"}"#).unwrap();
        let before = fs::read(&settings).unwrap();
        let failed = write_atomic(root, SETTINGS, |file| {
            file.write_all(b"partial")?;
            assert_eq!(fs::read(&settings)?, before);
            Err(std::io::Error::other("simulated write failure"))
        });
        assert!(matches!(failed, Err(StoreError::Io(_))));
        assert_eq!(fs::read(&settings).unwrap(), before);
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);

        // An existing directory cannot be replaced by a file.
        fs::create_dir(root.join("occupied")).unwrap();
        let failed = write_text_atomic(root, "occupied", "new");
        assert!(matches!(failed, Err(StoreError::Io(_))));
        assert!(root.join("occupied").is_dir());
        assert_eq!(fs::read_dir(root).unwrap().count(), 3);
        assert_eq!(fs::read_to_string(&old).unwrap(), "keep");
        write_json_atomic(
            root,
            SETTINGS,
            &Settings {
                primary: "next".into(),
            },
        )
        .unwrap();
        assert_eq!(
            Store::new(root).primary_project().unwrap().as_deref(),
            Some("next")
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 3);
    }

    #[test]
    fn overlapping_writes_in_one_process_publish_only_complete_files() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let path = dir.join("ABOUT.md");
        fs::write(&path, "original").unwrap();
        write_atomic(dir, "ABOUT.md", |file| {
            file.write_all(b"first ")?;
            assert_eq!(fs::read_to_string(&path)?, "original");
            std::thread::scope(|scope| {
                scope
                    .spawn(|| write_text_atomic(dir, "ABOUT.md", "second"))
                    .join()
                    .unwrap()
                    .unwrap();
            });
            file.write_all(b"complete")?;
            assert_eq!(fs::read_to_string(&path)?, "second");
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "first complete");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_link_at_an_old_staging_path_cannot_redirect_a_regular_write() {
        let tmp = TempDir::new().unwrap();
        let store = Store::new(tmp.path().join("workspace"));
        store.project_create("healthy").unwrap();
        let dir = store.root.join("healthy");
        let target = tmp.path().join("untouched");
        fs::write(&target, "original").unwrap();
        let stages = [
            old_stage(&dir, "tasks.json"),
            old_stage(&store.root, SETTINGS),
        ];
        for stage in &stages {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, stage).unwrap();
            #[cfg(windows)]
            if let Err(e) = std::os::windows::fs::symlink_file(&target, stage) {
                if e.raw_os_error() == Some(1314) {
                    return;
                }
                panic!("cannot create test link: {e}");
            }
        }
        store
            .task_create("healthy", "new", "", None, None, None, None)
            .unwrap();
        store.set_primary_project("healthy", "").unwrap();
        assert_eq!(store.task_get("healthy", 1).unwrap().task.subject, "new");
        assert_eq!(
            store.resolve_primary_project().unwrap().as_deref(),
            Some("healthy")
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        assert!(stages.iter().all(|p| p.is_symlink()));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_directories_and_files_never_feed_catalogs_or_redirect_writes() {
        for dangling in [false, true] {
            for file in [None, Some("project.json"), Some("tasks.json")] {
                check_linked_project(file, dangling, |target, path| {
                    #[cfg(unix)]
                    {
                        std::os::unix::fs::symlink(target, path)
                    }
                    #[cfg(windows)]
                    if file.is_some() {
                        std::os::windows::fs::symlink_file(target, path)
                    } else {
                        std::os::windows::fs::symlink_dir(target, path)
                    }
                });
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn junction_is_not_an_ordinary_project_directory() {
        check_linked_project(None, false, |target, path| {
            let result = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "New-Item -ItemType Junction -Path $env:TC_LINK -Target $env:TC_TARGET -ErrorAction Stop | Out-Null"])
                .env("TC_LINK", path)
                .env("TC_TARGET", target)
                .output()?;
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(())
        });
    }

    #[test]
    fn a_primary_is_opt_in_atomic_and_does_not_move_tasks() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("first").unwrap();
        store.project_create("next").unwrap();
        let file = dir.path().join("first/tasks.json");
        let before = fs::read(&file).unwrap();
        store.set_primary_project("first", "").unwrap();
        let reopened = Store::new(dir.path());
        assert_eq!(
            reopened.primary_project().unwrap().as_deref(),
            Some("first")
        );
        assert!(matches!(
            reopened.project_create("trial"),
            Err(StoreError::WorkspaceConflict(_))
        ));
        assert!(!dir.path().join("trial").exists());
        assert!(reopened.set_primary_project("next", "").is_err());
        assert!(reopened.set_primary_project("missing", "first").is_err());
        assert!(reopened.set_primary_project("../other", "first").is_err());
        reopened
            .create_project_with_policy("independent", true, false)
            .unwrap();
        assert_eq!(store.primary_project().unwrap().as_deref(), Some("first"));
        reopened.set_primary_project("next", "first").unwrap();
        store.set_primary_project("", "next").unwrap();
        assert_eq!(reopened.primary_project().unwrap(), None);
        assert_eq!(before, fs::read(file).unwrap());
        store.project_create("trial").unwrap();
    }

    #[test]
    fn selection_failure_keeps_the_published_project_and_can_be_retried() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let project = store.project_create("shop").unwrap();
        let settings = dir.path().join(SETTINGS);
        fs::create_dir(&settings).unwrap();
        let error = store.select_created_project(project).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("Project 'shop' was created"));
        assert!(message.contains("project primary <name>"));
        assert!(matches!(
            error,
            StoreError::ProjectCreatedWithoutPrimary { .. }
        ));
        assert_eq!(store.project_get("shop").unwrap().name, "shop");
        fs::remove_dir(&settings).unwrap();
        store.set_primary_project("shop", "").unwrap();
        assert_eq!(
            store.resolve_primary_project().unwrap().as_deref(),
            Some("shop")
        );
    }

    #[test]
    fn primary_recovery_cannot_clear_a_concurrent_repair() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("app").unwrap();
        let settings = dir.path().join(SETTINGS);
        fs::write(&settings, "{").unwrap();
        let stale = store.settings_bytes().unwrap().unwrap();
        assert!(store.set_primary_project("", "").is_err());
        assert_eq!(fs::read(&settings).unwrap(), stale);
        store.clear_primary_project().unwrap();
        store.set_primary_project("app", "").unwrap();
        assert!(matches!(
            store.clear_observed_primary(&stale),
            Err(StoreError::WorkspaceConflict(_))
        ));
        assert_eq!(
            store.resolve_primary_project().unwrap().as_deref(),
            Some("app")
        );
        assert_eq!(store.clear_primary_project().unwrap(), None);
        assert!(!settings.exists());
    }

    #[test]
    fn broken_preferences_keep_the_catalog_readable_but_block_default_writes() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("app").unwrap();
        let path = dir.path().join(SETTINGS);
        fs::write(&path, "broken").unwrap();
        let view = store.workspace_overview(true).unwrap();
        assert_eq!(view.settings_error, Some("invalid"));
        assert!(view.primary.is_none());
        assert_eq!(view.projects[0].name, "app");
        assert!(!view.projects[0].unavailable);
        assert!(store.resolve_primary_project().is_err());
        assert!(
            store
                .create_project_with_policy("extra", true, false)
                .is_err()
        );
        assert!(store.set_primary_project("app", "").is_err());
        let backup = store.clear_primary_project().unwrap().unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"broken");
        fs::create_dir(&path).unwrap();
        assert_eq!(
            store.workspace_overview(false).unwrap().settings_error,
            Some("unreadable")
        );
        assert!(store.clear_primary_project().is_err());
        assert!(!dir.path().join("extra").exists());
    }

    #[test]
    fn primary_handles_missing_root_and_damaged_neighbor() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("missing");
        let store = Store::new(&root);
        assert!(matches!(
            store.set_primary_project("absent", ""),
            Err(StoreError::ProjectNotFound { .. })
        ));
        assert_eq!(store.clear_primary_project().unwrap(), None);
        store.set_primary_project("", "").unwrap();
        assert!(!root.exists());
        store.project_create("damaged").unwrap();
        fs::write(root.join("damaged/project.json"), "{").unwrap();
        assert!(matches!(
            store.create_project_with_policy("extra", false, true),
            Err(StoreError::WorkspaceConflict(_))
        ));
        assert!(!root.join("extra").exists());
        assert!(!root.join(SETTINGS).exists());
        store.project_create("healthy").unwrap();
        store.set_primary_project("healthy", "").unwrap();
        let rows = store.workspace_overview(false).unwrap().projects;
        assert!(rows[0].unavailable);
        assert!(rows[1].primary);
        fs::rename(root.join("healthy"), root.join("renamed")).unwrap();
        let err = store.project_create("extra").unwrap_err();
        assert!(err.to_string().contains("unavailable"));
        assert!(!root.join("extra").exists());
        store.clear_primary_project().unwrap();
        assert!(root.join("renamed/tasks.json").is_file());
    }

    #[test]
    fn primary_reserves_only_new_workspace_paths_and_preserves_legacy_projects() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        for name in [SETTINGS, WORKSPACE_LOCK] {
            for spelling in [name.to_string(), name.to_uppercase()] {
                assert!(matches!(
                    store.create_project_with_policy(&spelling, false, true),
                    Err(StoreError::InvalidProjectName(_))
                ));
            }
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        for name in ["tasks.json.guard.lock", "tasks.json.lock"] {
            store.create_project_locked(name).unwrap();
        }
        store.project_create("next").unwrap();
        store.set_primary_project("next", "").unwrap();
        store.clear_primary_project().unwrap();
        store.create_project_locked(SETTINGS).unwrap();
        assert_eq!(store.primary_project().unwrap(), None);
        assert!(store.set_primary_project("next", "").is_err());
        assert_eq!(store.clear_primary_project().unwrap(), None);
        assert_eq!(store.workspace_overview(false).unwrap().projects.len(), 4);
        assert!(dir.path().join(SETTINGS).join("tasks.json").is_file());
    }

    #[test]
    fn primary_never_clears_a_directory_or_locks_inside_a_legacy_project() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.create_project_locked(WORKSPACE_LOCK).unwrap();
        let lock_dir = dir.path().join(WORKSPACE_LOCK);
        let marker = lock_dir.join("tasks.json.lock");
        fs::write(&marker, "taskcraft-v2 unrelated").unwrap();
        assert!(store.project_create("extra").is_err());
        assert_eq!(
            fs::read_to_string(marker).unwrap(),
            "taskcraft-v2 unrelated"
        );
        assert!(!dir.path().join("extra").exists());
        let settings = dir.path().join(SETTINGS);
        fs::create_dir(&settings).unwrap();
        fs::write(settings.join("important"), "intact").unwrap();
        assert!(store.clear_primary_project().is_err());
        assert_eq!(
            fs::read_to_string(settings.join("important")).unwrap(),
            "intact"
        );
    }

    #[cfg(unix)]
    #[test]
    fn primary_rejects_settings_symlinks_even_when_dangling() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let settings = dir.path().join(SETTINGS);
        let target = dir.path().join("unrelated");
        std::os::unix::fs::symlink(&target, &settings).unwrap();
        assert!(store.clear_primary_project().is_err());
        fs::write(&target, "intact").unwrap();
        assert!(store.clear_primary_project().is_err());
        assert!(settings.is_symlink());
        assert_eq!(fs::read_to_string(target).unwrap(), "intact");
    }

    #[test]
    fn racing_first_project_requests_publish_one_primary() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let jobs: Vec<_> = (0..5)
            .map(|i| {
                let s = store.clone();
                std::thread::spawn(move || {
                    s.create_project_with_policy(&format!("p{i}"), false, true)
                })
            })
            .collect();
        let results: Vec<_> = jobs.into_iter().map(|j| j.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        let overview = store.workspace_overview(false).unwrap();
        assert_eq!(overview.projects.len(), 1);
        assert!(overview.projects[0].primary);
        assert_eq!(overview.primary.as_ref(), Some(&overview.projects[0].name));
    }

    #[test]
    fn overview_exposes_only_the_jira_key_and_verified_site() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create("shop").unwrap();
        let project = dir.path().join("shop");
        let sites = [
            "https://work.example.test/Jira",
            "https://work.example.test/jira",
            "https://other.example.test:8443/Jira",
            "https://private@work.example.invalid",
            "https://work.example.test/browse/ABC-1?private",
            "https://work.example.test/Jira",
        ];
        for _ in sites {
            store
                .task_create("shop", "local", "private notes", None, None, None, None)
                .unwrap();
        }
        let mut data = store.load_tasks(&project, "shop").unwrap();
        for (index, base_url) in sites.iter().enumerate() {
            data.work.jira.insert(
                index as u64 + 1,
                jira::JiraSnapshot {
                    key: if index == 5 { "ABC-10" } else { "ABC-1" }.into(),
                    base_url: (*base_url).into(),
                    summary: "private summary".into(),
                    status: "private status".into(),
                },
            );
        }
        write_json_atomic(&project, "tasks.json", &data).unwrap();
        let result = serde_json::to_value(store.workspace_overview(true).unwrap()).unwrap();
        let rows = result["projects"][0]["tasks"].as_array().unwrap();
        assert_eq!(rows.len(), sites.len());
        for index in [0, 1, 2, 5] {
            assert_eq!(rows[index]["jira_site"], sites[index]);
        }
        assert_eq!(rows[0]["jira_key"], "ABC-1");
        assert_eq!(rows[5]["jira_key"], "ABC-10");
        assert!(rows[3].get("jira_site").is_none() && rows[4].get("jira_site").is_none());
        assert!(!result.to_string().contains("private"));
        let catalog = serde_json::to_string(&store.workspace_overview(false).unwrap()).unwrap();
        assert!(!catalog.contains("jira_site") && !catalog.contains("example.test"));
    }

    #[test]
    fn overview_keeps_scopes_and_private_content_separate() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        for project in ["a", "b", "broken", "bad-meta"] {
            store.project_create(project).unwrap();
            store
                .task_create(
                    project,
                    "visible",
                    "private description",
                    Some("blocked"),
                    None,
                    None,
                    None,
                )
                .unwrap();
        }
        store
            .task_create_with_parent(
                "a",
                "child",
                "",
                Some("completed"),
                None,
                None,
                None,
                None,
                Some(1),
            )
            .unwrap();
        let mut data = store.load_tasks(&dir.path().join("b"), "b").unwrap();
        data.tasks[0].status = Status::Deleted;
        write_json_atomic(&dir.path().join("b"), "tasks.json", &data).unwrap();
        fs::write(dir.path().join("broken/tasks.json"), "bad").unwrap();
        fs::write(dir.path().join("bad-meta/project.json"), "{").unwrap();
        let summary = store.workspace_overview(false).unwrap();
        assert_eq!(summary.projects.len(), 4);
        assert!(summary.projects.iter().all(|p| p.tasks.is_none()));
        assert_eq!(summary.projects.iter().filter(|p| p.unavailable).count(), 2);
        assert_eq!(summary.projects[0].open_count, 1);
        assert_eq!(summary.projects[0].blocked_count, 1);
        assert_eq!(summary.projects[0].task_count, 2);
        assert_eq!(summary.projects[1].task_count, 0);
        let full = store.workspace_overview(true).unwrap();
        let json = serde_json::to_string(&full).unwrap();
        assert!(!json.contains("private description"));
        assert!(!json.contains("attachments"));
        assert_eq!(full.projects[0].tasks.as_ref().unwrap()[1].parent, Some(1));
    }
}
