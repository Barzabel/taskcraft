//! taskcraft-cli: human CLI + `mcp` subcommand (stdio MCP server) + `ui` (board; human writes via UI).
//! CLI surface per docs/storage-and-tools-spec.md §3, ui per §4.

mod export;
mod import;
mod mcp;
mod store;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use store::{Store, TaskView};

/// Import failure with a preformatted message: printed VERBATIM (without the usual
/// `error: ` prefix), because the CLI contract is exactly `import failed: line N: <reason>`
/// on stderr with a non-zero exit code (§8).
struct ImportFailure(String);

impl std::fmt::Debug for ImportFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::fmt::Display for ImportFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImportFailure {}

#[derive(Parser)]
#[command(
    name = "taskcraft-cli",
    version,
    about = "Local per-project task tracker: human CLI, MCP stdio server and board (human write via UI)"
)]
struct Cli {
    /// Data root directory (per-project subdirectories are created inside it).
    #[arg(
        long,
        global = true,
        env = "TASKCRAFT_DATA_DIR",
        default_value = "data"
    )]
    data_dir: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the MCP server over stdio (stdout carries only the protocol).
    Mcp,
    /// Serve the board on 127.0.0.1 (stop with Ctrl+C).
    Ui {
        /// TCP port to listen on
        #[arg(long)]
        port: Option<u16>,
    },
    /// Manage projects.
    Project {
        #[command(subcommand)]
        cmd: ProjectCmd,
    },
    /// Manage tasks.
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Append to / read the project journal (JOURNAL.md).
    Journal {
        #[command(subcommand)]
        cmd: JournalCmd,
    },
}

#[derive(Subcommand)]
enum ProjectCmd {
    /// List all projects.
    List,
    /// Create a project.
    Create { name: String },
}

#[derive(Subcommand)]
enum TaskCmd {
    /// Create a task.
    Create {
        project: String,
        subject: String,
        /// backlog | refinement | pending | in_progress | testing | blocked | completed
        #[arg(long)]
        status: Option<String>,
        /// low | medium | high | critical (default medium)
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        /// Comma-separated task ids, e.g. 1,2
        #[arg(long)]
        blocked_by: Option<String>,
    },
    /// Update a task (absent flags = unchanged; --owner "" unassigns).
    Update {
        project: String,
        id: u64,
        #[arg(long)]
        subject: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Executor's final answer (absent = unchanged, "" = clear)
        #[arg(long)]
        result: Option<String>,
        /// Any of the 8 statuses, including deleted
        #[arg(long)]
        status: Option<String>,
        /// low | medium | high | critical
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        /// Comma-separated task ids; empty string clears the list
        #[arg(long)]
        blocked_by: Option<String>,
    },
    /// List tasks (deleted hidden unless --status deleted).
    List {
        project: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        /// Filter: low | medium | high | critical
        #[arg(long)]
        priority: Option<String>,
        /// Print a Markdown checklist (§8) instead of the short list
        #[arg(long)]
        markdown: bool,
    },
    /// Show one task (including deleted).
    Get { project: String, id: u64 },
    /// Export tasks as a Markdown checklist (§8) — import-compatible round-trip.
    Export {
        project: String,
        /// Markdown checklist on stdout (the only export format, §8)
        #[arg(long)]
        markdown: bool,
        /// Filter by status; repeat for several statuses (--status pending --status testing)
        #[arg(long = "status", action = clap::ArgAction::Append)]
        status: Vec<String>,
    },
    /// Import tasks from a Markdown checklist (§8). `-` reads stdin as UTF-8 bytes.
    Import {
        project: String,
        /// Path to the markdown checklist, or `-` for stdin
        file: String,
        /// backlog | refinement | pending | in_progress | testing | blocked | completed (default backlog)
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        /// Author recorded in the single JOURNAL.md entry for this import
        #[arg(long)]
        author: Option<String>,
        /// Parse and report exactly as a real import, but write nothing
        #[arg(long)]
        dry_run: bool,
        /// Create duplicates instead of skipping subjects that already exist
        #[arg(long)]
        no_skip_duplicates: bool,
    },
    /// Claim a pending task for an agent (bus-spec §3.1): pending → in_progress + lease.
    Claim {
        project: String,
        id: u64,
        /// Agent id: 1..64 chars of A-Za-z0-9._-
        #[arg(long)]
        agent: String,
        /// Refuse a task whose owner is somebody else
        #[arg(long)]
        require_owner: bool,
        /// Lease length in seconds, 60..86400 (default 600)
        #[arg(long)]
        lease_ttl: Option<u64>,
    },
    /// Release a claim (bus-spec §3.2): in_progress → pending, claim fields cleared.
    Release {
        project: String,
        id: u64,
        /// Agent id that holds (or tries to release) the claim
        #[arg(long)]
        agent: String,
        /// Release somebody else's claim once its lease_until has passed (CLI only)
        #[arg(long)]
        force: bool,
    },
    /// Renew a claim (bus-spec §3.4, #50): lease_until = now + 600 s, status unchanged.
    Heartbeat {
        project: String,
        id: u64,
        /// Agent id that holds the claim
        #[arg(long)]
        agent: String,
    },
    /// Next work item for an agent (bus-spec §3.3). No work = empty stdout, exit 0.
    Next {
        project: String,
        /// Agent id: 1..64 chars of A-Za-z0-9._-
        #[arg(long)]
        agent: String,
        /// Author role hint (not a filter in v0.5)
        #[arg(long)]
        role: Option<String>,
        /// Only tasks with no owner or owned by this agent
        #[arg(long)]
        require_owner: bool,
    },
    /// Long-poll wait for next task for an agent (bus-spec §4.1). Returns task or empty on timeout.
    Wait {
        project: String,
        /// Agent id: 1..64 chars of A-Za-z0-9._-
        #[arg(long)]
        agent: String,
        /// Timeout in milliseconds (1..300000, default 30000)
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Poll interval in milliseconds (50..5000, default 200)
        #[arg(long)]
        poll_ms: Option<u64>,
    },
    /// Append-only comments on a task (bus-spec §2.5, v0.5 #47).
    Comment {
        #[command(subcommand)]
        cmd: CommentCmd,
    },
}

#[derive(Subcommand)]
enum CommentCmd {
    /// Add a comment (append-only: a correction is a new comment).
    Add {
        project: String,
        id: u64,
        /// Author name (free string, e.g. developer2)
        #[arg(long)]
        author: String,
        /// человек | leader | manager | analyst | designer | developer | tester | agent | system
        #[arg(long)]
        role: String,
        /// Comment text (non-empty)
        #[arg(long)]
        text: String,
    },
    /// List comments ordered by created_at then id.
    List {
        project: String,
        id: u64,
        /// Show only the last N comments
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Subcommand)]
enum JournalCmd {
    /// Append an entry.
    Append {
        project: String,
        text: String,
        #[arg(long)]
        author: Option<String>,
    },
    /// Read entries (optionally only the last N).
    Read {
        project: String,
        #[arg(long)]
        limit: Option<usize>,
    },
}

fn parse_blocked_by(s: &str) -> anyhow::Result<Vec<u64>> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<u64>()
                .map_err(|_| anyhow::anyhow!("invalid blocked_by id: '{p}'"))
        })
        .collect()
}

fn print_task_short(v: &TaskView) {
    let owner = v
        .task
        .owner
        .as_deref()
        .map(|o| format!(" (owner: {o})"))
        .unwrap_or_default();
    println!(
        "#{} [{}] {}{}",
        v.task.id, v.task.status, v.task.subject, owner
    );
}

/// Full task output (`task get`/create/update): line order is part of the CLI contract.
fn format_task_full(v: &TaskView) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let owner = v
        .task
        .owner
        .as_deref()
        .map(|o| format!(" (owner: {o})"))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "#{} [{}] {}{}",
        v.task.id, v.task.status, v.task.subject, owner
    );
    let t = &v.task;
    if !t.description.is_empty() {
        let _ = writeln!(out, "  {}", t.description.replace('\n', "\n  "));
    }
    if !t.result.is_empty() {
        let _ = writeln!(out, "  result: {}", t.result.replace('\n', "\n  "));
    }
    if !t.blocked_by.is_empty() {
        let _ = writeln!(out, "  blocked_by: {:?}", t.blocked_by);
    }
    if !v.blocks.is_empty() {
        let _ = writeln!(out, "  blocks: {:?}", v.blocks);
    }
    let _ = writeln!(out, "  priority: {}", t.priority);
    let _ = writeln!(out, "  human_accepted: {}", t.human_accepted);
    // v0.5 claim fields (§12.1): printed ONLY when the task is claimed, so the output for
    // unclaimed tasks stays byte-identical to the pre-v0.5 CLI contract.
    if let Some(claimer) = &t.claimed_by {
        let _ = writeln!(out, "  claimed_by: {claimer}");
        if let Some(at) = &t.claimed_at {
            let _ = writeln!(out, "  claimed_at: {at}");
        }
        if let Some(until) = &t.lease_until {
            let _ = writeln!(out, "  lease_until: {until}");
        }
    }
    let _ = writeln!(
        out,
        "  created: {}  updated: {}",
        t.created_at, t.updated_at
    );
    out
}

fn print_task_full(v: &TaskView) {
    print!("{}", format_task_full(v));
}

/// §8 output contract: `imported N tasks: #a–#b` (or `imported 0 tasks`) plus one
/// `skipped: line N → …` line per skipped duplicate. `--dry-run` prints exactly the same
/// output as a real import (P5) — no extra markers.
fn print_import_report(r: &store::ImportReport) {
    let n = r.created.len();
    match (r.first_id(), r.last_id()) {
        (Some(a), Some(b)) => println!("imported {n} tasks: #{a}–#{b}"),
        _ => println!("imported {n} tasks"),
    }
    for s in &r.skipped {
        match s.target {
            store::ImportSkipTarget::ExistingTask(id) => {
                println!("skipped: line {} → #{id}", s.line)
            }
            store::ImportSkipTarget::EarlierLine { line, id: Some(id) } => {
                println!("skipped: line {} → line {line} (#{id})", s.line)
            }
            store::ImportSkipTarget::EarlierLine { line, id: None } => {
                println!("skipped: line {} → line {line}", s.line)
            }
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let store = Store::new(cli.data_dir);
    match cli.command {
        Command::Mcp => mcp::serve_stdio(store).await?,
        Command::Ui { port } => ui::serve(store, port.unwrap_or(ui::DEFAULT_PORT)).await?,
        Command::Project { cmd } => match cmd {
            ProjectCmd::List => {
                for p in store.project_list()? {
                    println!("{}  (created {})", p.name, p.created_at);
                }
            }
            ProjectCmd::Create { name } => {
                let p = store.project_create(&name)?;
                println!("created project '{}' at {}", p.name, p.created_at);
            }
        },
        Command::Task { cmd } => match cmd {
            TaskCmd::Create {
                project,
                subject,
                status,
                priority,
                description,
                owner,
                blocked_by,
            } => {
                let blocked_by = blocked_by.as_deref().map(parse_blocked_by).transpose()?;
                let v = store.task_create(
                    &project,
                    &subject,
                    description.as_deref().unwrap_or(""),
                    status.as_deref(),
                    priority.as_deref(),
                    owner,
                    blocked_by,
                )?;
                print_task_full(&v);
            }
            TaskCmd::Update {
                project,
                id,
                subject,
                description,
                result,
                status,
                priority,
                owner,
                blocked_by,
            } => {
                // --owner "" unassigns; absent flag leaves owner unchanged.
                let owner = owner.map(|o| if o.is_empty() { None } else { Some(o) });
                let blocked_by = blocked_by.as_deref().map(parse_blocked_by).transpose()?;
                let v = store.task_update(
                    &project,
                    id,
                    subject.as_deref(),
                    description.as_deref(),
                    result.as_deref(),
                    status.as_deref(),
                    priority.as_deref(),
                    owner,
                    blocked_by,
                )?;
                print_task_full(&v);
            }
            TaskCmd::List {
                project,
                status,
                owner,
                priority,
                markdown,
            } => {
                let views = store.task_list(
                    &project,
                    status.as_deref(),
                    owner.as_deref(),
                    priority.as_deref(),
                )?;
                if markdown {
                    print!("{}", export::render_checklist(&project, &views));
                } else {
                    for v in views {
                        print_task_short(&v);
                    }
                }
            }
            TaskCmd::Export {
                project,
                markdown,
                status,
            } => {
                if !markdown {
                    // §8 has exactly one export format; fail loudly instead of guessing.
                    return Err(anyhow::anyhow!(
                        "export: only --markdown is supported (task export <project> --markdown)"
                    ));
                }
                let views = store.task_export(&project, &status)?;
                print!("{}", export::render_checklist(&project, &views));
            }
            TaskCmd::Get { project, id } => {
                print_task_full(&store.task_get(&project, id)?);
            }
            TaskCmd::Import {
                project,
                file,
                status,
                owner,
                author,
                dry_run,
                no_skip_duplicates,
            } => {
                let bytes = if file == "-" {
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                        .map_err(|e| anyhow::anyhow!("read stdin: {e}"))?;
                    buf
                } else {
                    std::fs::read(&file).map_err(|e| anyhow::anyhow!("read {file}: {e}"))?
                };
                // Strict UTF-8 (§8: ошибка с позицией байта) and syntax checks happen
                // BEFORE the store is touched, so a bad file cannot mutate tasks.json.
                let text = import::decode_input(&bytes)
                    .map_err(|e| ImportFailure(format!("import failed: {e}")))?;
                let items = import::parse_checklist(&text)
                    .map_err(|e| ImportFailure(format!("import failed: {e}")))?;
                let report = store.task_import(
                    &project,
                    &items,
                    status.as_deref(),
                    owner,
                    author.as_deref(),
                    !no_skip_duplicates,
                    dry_run,
                )?;
                print_import_report(&report);
            }
            TaskCmd::Claim {
                project,
                id,
                agent,
                require_owner,
                lease_ttl,
            } => {
                print_task_full(&store.task_claim(
                    &project,
                    id,
                    &agent,
                    require_owner,
                    lease_ttl,
                )?);
            }
            TaskCmd::Release {
                project,
                id,
                agent,
                force,
            } => {
                print_task_full(&store.task_release(&project, id, &agent, force)?);
            }
            TaskCmd::Heartbeat { project, id, agent } => {
                print_task_full(&store.task_heartbeat(&project, id, &agent)?);
            }
            TaskCmd::Next {
                project,
                agent,
                role,
                require_owner,
            } => {
                // "No work" is not an error: empty stdout and exit 0 (bus-spec §5.2).
                if let Some(v) =
                    store.task_next(&project, &agent, role.as_deref(), require_owner)?
                {
                    print_task_full(&v);
                }
            }
            TaskCmd::Wait {
                project,
                agent,
                timeout_ms,
                poll_ms,
            } => {
                let timeout_ms = timeout_ms.unwrap_or(30000);
                let poll_ms = poll_ms.unwrap_or(200);
                match store.task_wait(&project, &agent, timeout_ms, poll_ms)? {
                    (Some(v), waited_ms) => {
                        print_task_full(&v);
                        eprintln!("waited_ms: {}", waited_ms);
                    }
                    (None, waited_ms) => {
                        eprintln!("waited_ms: {}", waited_ms);
                    }
                }
            }
            TaskCmd::Comment { cmd } => match cmd {
                CommentCmd::Add {
                    project,
                    id,
                    author,
                    role,
                    text,
                } => {
                    let c = store.comment_add(&project, id, &author, &role, &text)?;
                    println!("added comment #{} at {}", c.id, c.created_at);
                }
                CommentCmd::List { project, id, limit } => {
                    let v = store.comments_read(&project, id, limit)?;
                    for c in &v.comments {
                        println!(
                            "[{}] {} {} ({}): {}",
                            c.id, c.created_at, c.author, c.role, c.text
                        );
                    }
                }
            },
        },
        Command::Journal { cmd } => match cmd {
            JournalCmd::Append {
                project,
                text,
                author,
            } => {
                let e = store.journal_append(&project, &text, author.as_deref())?;
                println!("appended entry at {}", e.ts);
            }
            JournalCmd::Read { project, limit } => {
                for e in store.journal_read(&project, limit)? {
                    println!(
                        "[{}] {}: {}",
                        e.ts,
                        e.author.as_deref().unwrap_or("-"),
                        e.text
                    );
                }
            }
        },
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => match e.downcast::<ImportFailure>() {
            // Import errors are printed verbatim: the contract is `import failed: line N: <reason>`.
            Ok(f) => {
                eprintln!("{}", f.0);
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("error: {e:#}");
                ExitCode::FAILURE
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Priority, Status, Task};

    fn view(human_accepted: bool) -> TaskView {
        TaskView {
            task: Task {
                id: 7,
                project: "p".into(),
                subject: "t".into(),
                description: String::new(),
                result: String::new(),
                status: Status::Completed,
                priority: Priority::Medium,
                human_accepted,
                owner: None,
                claimed_by: None,
                claimed_at: None,
                lease_until: None,
                blocked_by: vec![],
                created_at: "2026-11-29T12:00:00Z".into(),
                updated_at: "2026-11-29T12:00:00Z".into(),
            },
            blocks: vec![],
        }
    }

    #[test]
    fn task_get_prints_human_accepted_after_priority() {
        let text = format_task_full(&view(true));
        assert!(
            text.contains("  priority: medium\n  human_accepted: true\n"),
            "{text}"
        );
        let text = format_task_full(&view(false));
        assert!(
            text.contains("  priority: medium\n  human_accepted: false\n"),
            "{text}"
        );
    }

    #[test]
    fn cli_help_has_no_human_accepted_flag() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let mut texts = vec![cmd.render_help().to_string()];
        if let Some(task) = cmd.find_subcommand_mut("task") {
            texts.push(task.render_help().to_string());
            for sc in ["create", "update", "list", "get"] {
                if let Some(sub) = task.find_subcommand_mut(sc) {
                    texts.push(sub.render_help().to_string());
                }
            }
        }
        assert!(texts.len() >= 5, "task subcommand help not rendered");
        for t in &texts {
            assert!(!t.contains("human_accepted"), "help leaks the flag: {t}");
        }
    }

    #[test]
    fn cli_texts_have_no_read_only_wording() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let mut texts = vec![cmd.render_help().to_string()];
        for sub in ["ui", "task", "project", "journal", "mcp"] {
            if let Some(sc) = cmd.find_subcommand_mut(sub) {
                texts.push(sc.render_help().to_string());
            }
        }
        assert!(texts.len() >= 5, "subcommand help not rendered");
        for t in &texts {
            assert!(
                !t.contains("read-only"),
                "misleading read-only in help: {t}"
            );
        }
    }
}
