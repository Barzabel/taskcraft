//! Machine-local checkout binding. No paths or commands are taken from project data.
//! Git and build processes, file reads and hashing always run outside the tasks lock.
use super::*;
use crate::runner::process::{Limit, Process};
use std::io::Read;
use std::process::Command;

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_OUTPUTS: usize = 16;
/// #101: default wall ceiling for an operator build command, and the cap on
/// build stdout forwarded to the CLI stderr before the rest is drained.
const BUILD_TIMEOUT_SECS: u64 = 600;
const BUILD_OUTPUT_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) root: PathBuf,
    artifacts: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Artifact {
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: String,
    pub dirty: bool,
    pub artifacts: Vec<Artifact>,
    pub missing: Vec<String>,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Build {
    pub revision: String,
    pub at: String,
    pub artifacts: Vec<Artifact>,
}

mod checkpoint;

fn error(message: &str) -> StoreError {
    StoreError::Workflow(message.to_owned())
}

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.fsmonitor=false", "--no-pager"])
        .args(args)
        .output()
        .map_err(|_| error("cannot inspect the linked Git checkout"))?;
    if !output.status.success() {
        return Err(error("linked Git checkout unavailable or missing a commit"));
    }
    Ok(output.stdout)
}

fn revision(root: &Path) -> Result<String> {
    let value = git(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let value = String::from_utf8_lossy(&value);
    let id = value.trim();
    if !matches!(id.len(), 40 | 64) || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(error("invalid Git revision"));
    }
    Ok(id.into())
}

fn checked_name(name: &str) -> Result<String> {
    let name = name.replace('\\', "/");
    if name.len() > 320
        || name.contains(':')
        || name.chars().any(char::is_control)
        || name.split('/').any(|p| {
            p.is_empty()
                || matches!(p, "." | "..")
                || p.eq_ignore_ascii_case(".git")
                || p.ends_with([' ', '.'])
        })
    {
        return Err(error("artifact must be a repository-relative file path"));
    }
    Ok(name)
}

impl Binding {
    fn path(&self, name: &str) -> Result<PathBuf> {
        let path = self.root.join(checked_name(name)?);
        if path.try_exists()? && !path.canonicalize()?.starts_with(&self.root) {
            return Err(error("artifact resolves outside the linked checkout"));
        }
        Ok(path)
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let head = revision(&self.root)?;
        let mut artifacts = vec![];
        let mut missing = vec![];
        for name in &self.artifacts {
            let path = self.path(name)?;
            if !path.try_exists()? {
                missing.push(name.clone());
                continue;
            }
            let meta = path.metadata()?;
            if !meta.is_file() || meta.len() > MAX_BYTES {
                return Err(error("artifact must be a regular file of at most 128 MiB"));
            }
            let mut body = Vec::new();
            fs::File::open(&path)?
                .take(MAX_BYTES + 1)
                .read_to_end(&mut body)?;
            let after = path.metadata()?;
            if body.len() as u64 != meta.len()
                || meta.len() != after.len()
                || meta.modified()? != after.modified()?
            {
                return Err(error(
                    "artifact changed during capture, retry after the build",
                ));
            }
            artifacts.push(Artifact {
                file: name.clone(),
                bytes: meta.len(),
                sha256: crate::sha256::hex(&body),
            });
        }
        let dirty = !git(
            &self.root,
            &["status", "--porcelain=v1", "--untracked-files=normal"],
        )?
        .is_empty();
        if head != revision(&self.root)? {
            return Err(error("Git HEAD changed during capture, retry"));
        }
        Ok(Snapshot {
            revision: head,
            dirty,
            artifacts,
            missing,
            at: now(),
            build_at: None,
        })
    }

    fn stamps(&self) -> Result<Vec<Option<std::time::SystemTime>>> {
        self.artifacts
            .iter()
            .map(|name| {
                let path = self.path(name)?;
                Ok(if path.try_exists()? {
                    Some(path.metadata()?.modified()?)
                } else {
                    None
                })
            })
            .collect()
    }
}

impl Snapshot {
    pub fn short(&self) -> String {
        let mut text = format!(
            "Git {}{}",
            self.revision.chars().take(12).collect::<String>(),
            if self.dirty {
                " · есть изменения"
            } else {
                ""
            }
        );
        if let Some(at) = &self.build_at {
            text.push_str(&format!(" · сборка {at}"));
        } else if !self.artifacts.is_empty() {
            text.push_str(" · файлы без подтверждённой сборки");
        }
        for a in &self.artifacts {
            text.push_str(&format!(
                "\n{} · {} байт · SHA-256 {}",
                a.file, a.bytes, a.sha256
            ));
        }
        if !self.missing.is_empty() {
            text.push_str(&format!("\nНет файлов: {}", self.missing.join(", ")));
        }
        text
    }

    /// Capture times alone are not a new revision or new build output.
    pub(super) fn same_content(&self, other: &Self) -> bool {
        self.revision == other.revision
            && self.dirty == other.dirty
            && self.artifacts == other.artifacts
            && self.missing == other.missing
    }

    pub fn matches(&self, other: &Self) -> bool {
        !self.dirty && self.same_content(other)
    }
}

impl Store {
    // The fingerprint scopes two identically named projects in different data roots.
    // In particular a portable tasks.json can never request access to a checkout.
    pub(super) fn local_dir(&self, project: &str) -> Result<PathBuf> {
        let path = self.project_dir(project)?.canonicalize()?;
        Ok(self
            .local_root()?
            .join(crate::sha256::hex(path.as_os_str().as_encoded_bytes())))
    }

    pub(super) fn local_root(&self) -> Result<PathBuf> {
        #[cfg(not(test))]
        let local = std::env::var_os("TASKCRAFT_LOCAL_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .map(|p| PathBuf::from(p).join(".taskcraft").join("local"))
            })
            .filter(|p| p.is_absolute())
            .ok_or_else(|| {
                error("use an absolute TASKCRAFT_LOCAL_DIR or set your home directory")
            })?;
        #[cfg(test)]
        let local = self.root.join(".local");
        Ok(local)
    }

    pub(crate) fn binding(&self, project: &str) -> Result<Option<Binding>> {
        let path = self.local_dir(project)?.join("workspace.json");
        // This error may become a shared release reason. A local metadata
        // failure precedes the task write, so a fenced draft is still safe.
        let unreadable = || error("cannot read local checkout binding");
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| unreadable()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(unreadable()),
        }
    }

    pub fn bind_workspace(
        &self,
        project: &str,
        repo: &Path,
        artifacts: Vec<String>,
    ) -> Result<Snapshot> {
        let dir = self.local_dir(project)?;
        let root = repo.canonicalize()?;
        if !git(&root, &["rev-parse", "--show-prefix"])?
            .iter()
            .all(u8::is_ascii_whitespace)
        {
            return Err(error("choose the top-level Git checkout directory"));
        }
        let mut names = Vec::new();
        for name in artifacts {
            let name = checked_name(&name)?;
            if names.iter().any(|n: &String| n.eq_ignore_ascii_case(&name))
                || names.len() >= MAX_OUTPUTS
            {
                return Err(error("provide at most 16 distinct artifact paths"));
            }
            names.push(name);
        }
        let binding = Binding {
            root,
            artifacts: names,
        };
        let snapshot = binding.snapshot()?;
        fs::create_dir_all(&dir)?;
        let _lock = acquire_lock(&dir)?;
        write_json_atomic(&dir, "workspace.json", &binding)?;
        Ok(snapshot)
    }

    pub fn unbind_workspace(&self, project: &str) -> Result<()> {
        let dir = self.local_dir(project)?;
        if dir.is_dir() {
            let _lock = acquire_lock(&dir)?;
            let path = dir.join("workspace.json");
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub fn snapshot(&self, project: &str) -> Result<Option<Snapshot>> {
        Ok(self
            .checkout_snapshot(project)?
            .map(|(_, snapshot)| snapshot))
    }

    /// Resolve the directory and its evidence from the same local binding.
    pub(super) fn checkout_snapshot(&self, project: &str) -> Result<Option<(PathBuf, Snapshot)>> {
        let Some(binding) = self.binding(project)? else {
            return Ok(None);
        };
        let snapshot = self.snapshot_at(project, &binding)?;
        Ok(Some((binding.root, snapshot)))
    }

    pub(crate) fn check_binding(&self, project: &str, expected: &Binding) -> Result<()> {
        if self.binding(project)?.as_ref() != Some(expected) {
            return Err(error("checkout binding changed during verified work"));
        }
        Ok(())
    }

    pub(super) fn snapshot_at(&self, project: &str, binding: &Binding) -> Result<Snapshot> {
        let mut snapshot = binding.snapshot()?;
        if !snapshot.dirty && snapshot.missing.is_empty() && !snapshot.artifacts.is_empty() {
            let data = self.load_tasks(&self.project_dir(project)?, project)?;
            snapshot.build_at = data
                .work
                .builds
                .iter()
                .rev()
                .find(|b| b.revision == snapshot.revision && b.artifacts == snapshot.artifacts)
                .map(|b| b.at.clone());
        }
        Ok(snapshot)
    }

    pub fn project_build(&self, project: &str, command: &[String]) -> Result<Build> {
        let binding = self
            .binding(project)?
            .ok_or_else(|| error("use project bind with --artifact first"))?;
        if command.is_empty() || binding.artifacts.is_empty() {
            return Err(error(
                "a build needs a command and at least one configured artifact",
            ));
        }
        let _permit = self
            .wait_station(project, None, "build", &binding.root, || Ok(()))
            .map_err(|e| error(&format!("station: {e}")))?;
        if self.binding(project)?.as_ref() != Some(&binding) {
            return Err(error("checkout changed while waiting for the station"));
        }
        let before = binding.snapshot()?;
        if before.dirty {
            return Err(error(
                "build requires a clean checkout before and after the command",
            ));
        }
        let stamps = binding.stamps()?;
        // #101: own the whole build tree (job/process group) with a wall timeout.
        // stdout/stderr are drained on detached threads so a background descendant
        // that inherits stdout cannot hang the CLI after the command itself exits;
        // such descendants are killed with the tree on completion or timeout.
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..]).current_dir(&binding.root);
        let mut process = Process::spawn(&mut cmd)?;
        drop(process.child.stdin.take());
        let mut log = process.child.stdout.take().expect("piped build output");
        std::thread::spawn(move || {
            // Keep stdout machine-readable even for verbose builds, capped, then
            // drain the remainder so the build never blocks on a full pipe.
            let mut capped = (&mut log).take(BUILD_OUTPUT_LIMIT);
            let _ = std::io::copy(&mut capped, &mut std::io::stderr());
            let _ = std::io::copy(&mut log, &mut std::io::sink());
        });
        let mut errlog = process.child.stderr.take().expect("piped build stderr");
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut errlog, &mut std::io::stderr());
        });
        let mut limit = Limit::new(Some(std::time::Duration::from_secs(BUILD_TIMEOUT_SECS)), &|| false);
        let status = process
            .wait(&mut limit)
            .map_err(|e| error(&format!("build I/O: {e}")))?
            .map_err(|reason| error(&format!("build stopped: {reason}")))?;
        if !status.success() {
            return Err(error("build command failed, no build recorded"));
        }
        let after = binding.snapshot()?;
        if after.dirty
            || before.revision != after.revision
            || !after.missing.is_empty()
            || self.binding(project)?.as_ref() != Some(&binding)
        {
            return Err(error(
                "build changed checkout, changed revision or did not produce all outputs",
            ));
        }
        for (i, stamp) in binding.stamps()?.iter().enumerate() {
            if stamps[i] == *stamp && before.artifacts.contains(&after.artifacts[i]) {
                return Err(error(
                    "build left a stale artifact untouched, no build recorded",
                ));
            }
        }
        let record = Build {
            revision: after.revision,
            at: after.at,
            artifacts: after.artifacts,
        };
        let dir = self.project_dir(project)?;
        let _lock = acquire_lock(&dir)?;
        let mut data = self.load_tasks(&dir, project)?;
        let builds = &mut data.work.builds;
        builds.push(record.clone());
        if builds.len() > 25 {
            builds.drain(..builds.len() - 25);
        }
        project_work::save(&dir, &mut data)?;
        Ok(record)
    }
}
