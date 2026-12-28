//! One local execution slot across all data roots owned by this operator.
//! A short registry lock orders requests. An independent OS lease proves
//! liveness even when a client, a board or the machine dies without cleanup.
use super::{LocalEntry, Store, local_entry, now, write_json_atomic};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod resources;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Limits {
    max_cpu_percent: u64,
    min_ram_mib: u64,
    min_commit_mib: u64,
    min_system_mib: u64,
    min_work_mib: u64,
    min_temp_mib: u64,
    wait_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_cpu_percent: 95,
            min_ram_mib: 1024,
            min_commit_mib: 1024,
            min_system_mib: 768,
            min_work_mib: 512,
            min_temp_mib: 256,
            wait_secs: 300,
        }
    }
}

impl Limits {
    fn load(root: &Path) -> Result<Self> {
        let path = root.join("station.json");
        if local_entry(&path)? == LocalEntry::Missing {
            return Ok(Self::default());
        }
        ensure!(
            local_entry(&path)? == LocalEntry::File && fs::metadata(&path)?.len() <= 65536,
            "invalid station.json"
        );
        let v: Self = serde_json::from_slice(&fs::read(path)?).context("invalid station.json")?;
        ensure!(
            (1..=86400).contains(&v.wait_secs),
            "station wait_secs must be 1..86400"
        );
        ensure!(
            (1..=100).contains(&v.max_cpu_percent),
            "max_cpu_percent must be 1..100"
        );
        Ok(v)
    }
    fn blocker(&self, r: resources::Resources) -> Option<&'static str> {
        if r.cpu_percent.is_some_and(|v| v > self.max_cpu_percent) {
            return Some("cpu");
        }
        for (value, bound, reason) in [
            (r.ram_mib, self.min_ram_mib, "memory"),
            (r.commit_mib, self.min_commit_mib, "commit"),
            (r.system_mib, self.min_system_mib, "system_disk"),
            (r.work_mib, self.min_work_mib, "work_disk"),
            (r.temp_mib, self.min_temp_mib, "temp_disk"),
        ] {
            if value.is_some_and(|v| v < bound) {
                return Some(reason);
            }
        }
        // A missing disk may signal a disconnected checkout. Do not start
        // work there. Commit is intentionally absent on overcommitting Linux.
        if (self.min_work_mib > 0 && r.work_mib.is_none())
            || (self.min_temp_mib > 0 && r.temp_mib.is_none())
            || (self.min_system_mib > 0 && r.system_mib.is_none())
            || (cfg!(windows) && self.min_commit_mib > 0 && r.commit_mib.is_none())
            || (cfg!(any(windows, target_os = "linux"))
                && self.min_ram_mib > 0
                && r.ram_mib.is_none())
        {
            return Some("measurement");
        }
        None
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Job {
    id: String,
    scope: String,
    project: String,
    task: Option<u64>,
    kind: String,
    queued_at: String,
    started_at: Option<String>,
    blocker: Option<String>,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Eq, Clone)]
struct Queue {
    paused: bool,
    jobs: Vec<Job>,
}

impl Queue {
    fn retire(&mut self, index: usize) {
        let job = self.jobs.remove(index);
        if job.started_at.is_some() {
            // Include peers that arrived while this job was running.
            self.jobs
                .sort_by_key(|j| j.scope == job.scope && j.project == job.project);
        }
    }

    fn status(&self, scope: &str) -> Vec<Value> {
        self.jobs.iter().map(|j|{
            let local=j.scope==scope;
            json!({"id":j.id,"project":local.then_some(&j.project),"task":if local {j.task} else {None},
                "kind":if local{j.kind.as_str()}else{"external"},"queued_at":j.queued_at,
                "started_at":j.started_at,"state":if j.started_at.is_some(){"running"}else{"waiting"},
                "reason":if j.started_at.is_some(){None}else if self.paused{Some("paused")}else{Some(j.blocker.as_deref().unwrap_or("queue"))}})
        }).collect()
    }

    fn admit(&mut self, id: &str, blocker: Option<&str>) -> Result<Option<String>> {
        let j = self
            .jobs
            .iter_mut()
            .find(|j| j.id == id)
            .context("station entry disappeared")?;
        j.blocker = blocker.map(str::to_owned);
        if self.paused {
            return Ok(Some("paused".into()));
        }
        if let Some(reason) = blocker {
            return Ok(Some(reason.into()));
        }
        if self.jobs.iter().any(|j| j.started_at.is_some()) {
            return Ok(Some("occupied".into()));
        }
        let Some(index) = self.jobs.iter().position(|j| j.blocker.is_none()) else {
            return Ok(Some("queue".into()));
        };
        if self.jobs[index].id != id {
            return Ok(Some("queue".into()));
        }
        let mut job = self.jobs.remove(index);
        job.started_at = Some(now());
        self.jobs.insert(0, job);
        Ok(None)
    }
}

pub(super) fn guard(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)?;
    ensure!(
        local_entry(dir)? == LocalEntry::Directory,
        "unsafe station folder"
    );
    let path = dir.join("station.lock");
    ensure!(
        local_entry(&path)?.file_or_missing(),
        "unsafe station guard"
    );
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => anyhow::bail!("station lock: {e}"),
        }
    }
}

fn live(dir: &Path, job: &Job) -> Result<bool> {
    let id = Uuid::parse_str(&job.id)?;
    ensure!(id.to_string() == job.id, "invalid station lease id");
    let path = dir.join(format!("{id}.lease"));
    match local_entry(&path)? {
        LocalEntry::Missing => return Ok(false),
        LocalEntry::File => (),
        _ => anyhow::bail!("unsafe station lease"),
    }
    let file = File::options().read(true).write(true).open(&path)?;
    match file.try_lock() {
        Ok(()) => {
            drop(file);
            let _ = fs::remove_file(path);
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn change<T>(dir: &Path, edit: impl FnOnce(&mut Queue) -> Result<T>) -> Result<T> {
    let _guard = guard(dir)?;
    let path = dir.join("queue.json");
    let mut q: Queue = match local_entry(&path)? {
        LocalEntry::Missing => Queue::default(),
        LocalEntry::File if fs::metadata(&path)?.len() <= 1024 * 1024 => {
            serde_json::from_slice(&fs::read(path)?).context("invalid station queue")?
        }
        _ => anyhow::bail!("invalid station queue"),
    };
    let before = q.clone();
    for i in (0..q.jobs.len()).rev() {
        if !live(dir, &q.jobs[i])? {
            q.retire(i);
        }
    }
    let result = edit(&mut q)?;
    if q != before {
        write_json_atomic(dir, "queue.json", &q)?;
    }
    Ok(result)
}

/// Own the worker slot through delivery. Dropping this value never changes a
/// task, a budget reservation or a dispatch outcome.
pub(crate) struct Permit {
    dir: PathBuf,
    id: String,
    file: Option<File>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let _ = change(&self.dir, |q| {
            if let Some(i) = q.jobs.iter().position(|j| j.id == self.id) {
                q.retire(i);
            }
            Ok(())
        });
        drop(self.file.take());
        let _ = fs::remove_file(self.dir.join(format!("{}.lease", self.id)));
    }
}

impl Permit {
    pub(crate) fn identify(&self, task: u64) -> Result<()> {
        change(&self.dir, |q| {
            q.jobs
                .iter_mut()
                .find(|j| j.id == self.id)
                .context("station entry missing")?
                .task = Some(task);
            Ok(())
        })
    }
}
impl Store {
    pub(super) fn station_scope(&self) -> String {
        let path = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        crate::sha256::hex(path.as_os_str().as_encoded_bytes())
    }

    pub(crate) fn station_status(&self, workdir: &Path, paused: Option<bool>) -> Result<Value> {
        let root = self.local_root()?;
        let limits = Limits::load(&root)?;
        let dir = root.join("station");
        let probe = resources::read(workdir);
        let scope = self.station_scope();
        let q = if paused.is_none() && local_entry(&dir)? == LocalEntry::Missing {
            Queue::default()
        } else {
            change(&dir, |q| {
                if let Some(value) = paused {
                    q.paused = value;
                }
                Ok(q.clone())
            })?
        };
        let reason = if q.paused {
            Some("paused")
        } else if !q.jobs.is_empty() {
            Some("queue")
        } else {
            limits.blocker(probe)
        };
        Ok(
            json!({"paused":q.paused,"capacity":1,"jobs":q.status(&scope),"limits":limits,
            "resources":probe,"reason":reason}),
        )
    }

    pub(crate) fn wait_station(
        &self,
        project: &str,
        task: Option<u64>,
        kind: &str,
        workdir: &Path,
        mut on_wait: impl FnMut() -> Result<()>,
    ) -> Result<Permit> {
        let root = self.local_root()?;
        let dir = root.join("station");
        let mut limits = Limits::load(&root)?;
        let start = Instant::now();
        ensure!(
            workdir.is_dir(),
            "station expects an existing working directory"
        );
        let id = Uuid::new_v4().to_string();
        let scope = self.station_scope();
        let job = Job {
            id: id.clone(),
            scope,
            project: project.into(),
            task,
            kind: kind.into(),
            queued_at: now(),
            started_at: None,
            blocker: None,
        };
        let mut blocker = limits.blocker(resources::read(workdir));
        let mut created = false;
        let (file, mut reason) = change(&dir, |q| {
            ensure!(q.jobs.len() < 128, "station queue is full");
            let path = dir.join(format!("{id}.lease"));
            let file = File::options()
                .create_new(true)
                .read(true)
                .write(true)
                .open(path)?;
            created = true;
            file.try_lock()?;
            q.jobs.push(job);
            let reason = q.admit(&id, blocker)?;
            Ok((file, reason))
        })
        .inspect_err(|_| {
            // The UUID is unique to this request. A failed atomic update must
            // not leave a lease behind.
            if created {
                let _ = fs::remove_file(dir.join(format!("{id}.lease")));
            }
        })?;
        let permit = Permit {
            dir,
            id,
            file: Some(file),
        };
        let mut previous = String::new();
        while let Some(why) = reason {
            if why != previous {
                eprintln!("station waiting: {why}");
                previous = why.clone();
            }
            ensure!(
                start.elapsed() < Duration::from_secs(limits.wait_secs),
                "station wait timed out: {why}"
            );
            on_wait()?;
            std::thread::sleep(Duration::from_millis(350));
            on_wait()?;
            limits = Limits::load(&root)?;
            ensure!(
                start.elapsed() < Duration::from_secs(limits.wait_secs),
                "station wait timed out: {why}"
            );
            let measured = limits.blocker(resources::read(workdir));
            // After pressure, require two good measurements to restart.
            let cooling = blocker.is_some() && measured.is_none();
            blocker = measured;
            reason = change(&permit.dir, |q| {
                q.admit(
                    &permit.id,
                    if cooling { Some("recovering") } else { blocker },
                )
            })?;
        }
        Ok(permit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn job(project: &str, id: &str) -> Job {
        Job {
            id: id.into(),
            scope: "local".into(),
            project: project.into(),
            kind: "test".into(),
            task: None,
            queued_at: now(),
            started_at: None,
            blocker: None,
        }
    }

    #[test]
    fn station_orders_projects_and_skips_a_blocked_disk() {
        let mut q = Queue {
            paused: false,
            jobs: vec![job("a", "1"), job("a", "2"), job("b", "3"), job("c", "4")],
        };
        assert_eq!(q.admit("2", None).unwrap().as_deref(), Some("queue"));
        assert_eq!(q.admit("1", None).unwrap(), None);
        assert_eq!(q.admit("3", None).unwrap().as_deref(), Some("occupied"));
        q.retire(0);
        assert_eq!(q.admit("2", None).unwrap().as_deref(), Some("queue"));
        assert_eq!(
            q.admit("3", Some("work_disk")).unwrap().as_deref(),
            Some("work_disk")
        );
        assert_eq!(q.admit("4", None).unwrap(), None);
        assert_eq!(q.jobs[0].id, "4");
    }

    #[test]
    fn station_yields_to_another_project_even_when_it_arrived_during_work() {
        let mut q = Queue::default();
        q.jobs.push(job("a", "1"));
        assert_eq!(q.admit("1", None).unwrap(), None);
        q.jobs.extend([job("a", "2"), job("b", "3")]);
        q.retire(0);
        assert_eq!(q.admit("2", None).unwrap().as_deref(), Some("queue"));
    }

    #[test]
    fn station_limits_and_pause_do_not_reclaim_an_active_launch() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let permit = store
            .wait_station("one", None, "test", root.path(), || Ok(()))
            .unwrap();
        let status = store.station_status(root.path(), Some(true)).unwrap();
        assert_eq!(status["jobs"][0]["state"], "running");
        assert_eq!(status["reason"], "paused");
        drop(permit);
        let status = store.station_status(root.path(), Some(false)).unwrap();
        assert_eq!(status["jobs"], json!([]));
        assert_eq!(status["paused"], false);
        let mut r = resources::Resources {
            commit_mib: Some(1),
            ..Default::default()
        };
        assert_eq!(Limits::default().blocker(r), Some("commit"));
        r.system_mib = Some(0);
        r.commit_mib = Some(20000);
        assert_eq!(Limits::default().blocker(r), Some("system_disk"));
    }
}
