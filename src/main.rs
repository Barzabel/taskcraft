//! taskcraft-cli: human CLI + `mcp` subcommand (stdio MCP server) + `ui` (board; human writes via UI).
//! CLI surface per docs/storage-and-tools-spec.md §3, ui per §4.

mod mcp;
mod store;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use store::{Store, TaskView};

#[derive(Parser)]
#[command(
    name = "taskcraft-cli",
    version,
    about = "Local per-project task tracker: human CLI, MCP stdio server and board (human write via UI)"
)]
struct Cli {
    /// Data root directory (per-project subdirectories are created inside it).
    #[arg(long, global = true, env = "TASKCRAFT_DATA_DIR", default_value = "data")]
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
    },
    /// Show one task (including deleted).
    Get { project: String, id: u64 },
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
    println!("#{} [{}] {}{}", v.task.id, v.task.status, v.task.subject, owner);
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
    let _ = writeln!(out, "  created: {}  updated: {}", t.created_at, t.updated_at);
    out
}

fn print_task_full(v: &TaskView) {
    print!("{}", format_task_full(v));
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
            } => {
                for v in store.task_list(
                    &project,
                    status.as_deref(),
                    owner.as_deref(),
                    priority.as_deref(),
                )? {
                    print_task_short(&v);
                }
            }
            TaskCmd::Get { project, id } => {
                print_task_full(&store.task_get(&project, id)?);
            }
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
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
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
            assert!(!t.contains("read-only"), "misleading read-only in help: {t}");
        }
    }
}
