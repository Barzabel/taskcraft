//! One private file per client invocation. MCP may reconnect or run multiple
//! stdio servers. Reserve a call before routing it, without holding the file
//! lock while the handler runs (notably a long poll for dispatch status).
use super::{DISPATCH_TOOLS, RUNNER_TOOLS};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

const HISTORY: usize = 64;
pub(crate) const ENV: &str = "TASKCRAFT_RUNNER_CALLS";

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Started,
    Ok,
    ScopeDenied,
    InvalidRequest,
    ToolError,
    LimitExceeded,
}

#[derive(Serialize, Deserialize)]
struct Call {
    number: u64,
    tool: String,
    outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    max_tool_calls: Option<u32>,
    requested: u64,
    scope_denied: bool,
    recent: VecDeque<Call>,
}

pub(crate) struct Summary {
    pub any: bool,
    pub scope_denied: bool,
    pub exceeded: bool,
}

#[derive(Clone)]
pub(crate) struct Log(PathBuf);

pub(crate) fn known(name: &str) -> &'static str {
    RUNNER_TOOLS
        .iter()
        .chain(DISPATCH_TOOLS)
        .copied()
        .find(|tool| *tool == name)
        .unwrap_or("unknown")
}

impl Log {
    pub fn create(home: &Path, max_tool_calls: Option<u32>) -> io::Result<Self> {
        let path = home.join("taskcraft-mcp-calls.json");
        serde_json::to_writer(
            File::create_new(&path)?,
            &State {
                max_tool_calls,
                requested: 0,
                scope_denied: false,
                recent: VecDeque::new(),
            },
        )?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn attach(path: PathBuf) -> io::Result<Self> {
        if path
            .file_name()
            .is_none_or(|name| name != "taskcraft-mcp-calls.json")
            || !path.symlink_metadata()?.is_file()
        {
            return Err(io::Error::other("invalid runner MCP call log"));
        }
        Ok(Self(path))
    }

    fn locked(&self) -> io::Result<(File, State)> {
        let mut file = OpenOptions::new().read(true).write(true).open(&self.0)?;
        file.lock()?;
        if file.metadata()?.len() > 32768 {
            return Err(io::Error::other("invalid runner MCP call log"));
        }
        let mut bytes = vec![];
        file.read_to_end(&mut bytes)?;
        let state = serde_json::from_slice(&bytes)?;
        Ok((file, state))
    }

    fn save(mut file: File, state: &State) -> io::Result<()> {
        let bytes = serde_json::to_vec(state)?;
        file.rewind()?;
        file.write_all(&bytes)?;
        file.set_len(bytes.len() as u64)
    }

    pub fn begin(&self, tool: &str) -> io::Result<Option<u64>> {
        let (file, mut state) = self.locked()?;
        state.requested = state.requested.saturating_add(1);
        let number = state.requested;
        let allowed = state
            .max_tool_calls
            .is_none_or(|max| number <= u64::from(max));
        if state.recent.len() >= HISTORY {
            state.recent.pop_front();
        }
        state.recent.push_back(Call {
            number,
            tool: known(tool).into(),
            outcome: if allowed {
                Outcome::Started
            } else {
                Outcome::LimitExceeded
            },
        });
        Self::save(file, &state)?;
        Ok(allowed.then_some(number))
    }

    pub fn finish(&self, number: u64, outcome: Outcome) -> io::Result<()> {
        let (file, mut state) = self.locked()?;
        state.scope_denied |= outcome == Outcome::ScopeDenied;
        if let Some(call) = state.recent.iter_mut().find(|call| call.number == number) {
            call.outcome = outcome;
        }
        Self::save(file, &state)
    }

    pub fn report(
        &self,
        trace: &crate::runner::Trace,
        task: u64,
        attempt: usize,
    ) -> io::Result<Summary> {
        let (_, state) = self.locked()?;
        for call in &state.recent {
            trace.emit("runner_mcp_call", serde_json::json!({
                "task_id":task, "attempt":attempt, "number":call.number, "tool":known(&call.tool),
                "outcome":call.outcome, "max_tool_calls":state.max_tool_calls
            }));
        }
        Ok(Summary {
            any: state.requested > 0,
            scope_denied: state.scope_denied,
            exceeded: state
                .max_tool_calls
                .is_some_and(|max| state.requested > u64::from(max)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_servers_share_a_single_invocation_limit() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::create(dir.path(), Some(6)).unwrap();
        let barrier = std::sync::Barrier::new(12);
        std::thread::scope(|scope| {
            let handles = (0..12)
                .map(|_| {
                    scope.spawn(|| {
                        let peer = Log::attach(log.path().to_owned()).unwrap();
                        barrier.wait();
                        let entry = peer.begin("task_get").unwrap();
                        if let Some(number) = entry {
                            peer.finish(number, Outcome::Ok).unwrap();
                        }
                        entry
                    })
                })
                .collect::<Vec<_>>();
            let mut numbers = handles
                .into_iter()
                .filter_map(|h| h.join().unwrap())
                .collect::<Vec<_>>();
            numbers.sort_unstable();
            assert_eq!(numbers, [1, 2, 3, 4, 5, 6]);
        });
        let (_, state) = log.locked().unwrap();
        assert_eq!(state.requested, 12);
        assert_eq!(
            state
                .recent
                .iter()
                .filter(|e| e.outcome == Outcome::Ok)
                .count(),
            6
        );
        assert_eq!(
            state
                .recent
                .iter()
                .filter(|e| e.outcome == Outcome::LimitExceeded)
                .count(),
            6
        );
    }

    #[test]
    fn history_is_bounded_and_untrusted_tool_names_never_reach_the_trace() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::create(dir.path(), None).unwrap();
        let first = log.begin("task_get").unwrap().unwrap();
        log.finish(first, Outcome::ScopeDenied).unwrap();
        for _ in 0..HISTORY + 1 {
            log.begin("secret-tool-name").unwrap();
        }
        let trace = crate::runner::Trace::create(dir.path(), "abc").unwrap();
        let summary = log.report(&trace, 42, 1).unwrap();
        assert!(summary.any && summary.scope_denied && !summary.exceeded);
        let text = std::fs::read_to_string(trace.path()).unwrap();
        assert_eq!(text.lines().count(), HISTORY);
        assert!(!text.contains("secret-tool-name"));
        assert!(text.contains("unknown"));
    }

    #[test]
    fn damaged_budget_rejects_new_calls_without_resetting_usage() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::create(dir.path(), Some(1)).unwrap();
        assert_eq!(log.begin("task_get").unwrap(), Some(1));
        std::fs::write(log.path(), b"broken").unwrap();
        assert!(log.begin("task_comment_add").is_err());
        assert_eq!(std::fs::read(log.path()).unwrap(), b"broken");
    }
}
