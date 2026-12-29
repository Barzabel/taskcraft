//! taskcraft-cli: human CLI + `mcp` subcommand (stdio MCP server) + `ui` (board; human writes via UI).
//! CLI surface per docs/storage-and-tools-spec.md §3, ui per §4.

mod board_manager;
mod dispatch;
mod export;
mod import;
mod mcp;
mod models;
mod runner;
mod sha256;
mod store;
mod ui;

use std::path::{Path, PathBuf};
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
    #[arg(long, global = true, env = "TASKCRAFT_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Read Markdown references like docs/plan.md for one project (PROJECT=DIRECTORY).
    #[arg(long, global = true, env = "TASKCRAFT_PROJECT_DOCS")]
    project_docs: Option<String>,

    /// Model/provider registry (default: ~/.taskcraft/models.json).
    #[arg(long, global = true, env = "TASKCRAFT_MODELS")]
    model_config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the MCP server over stdio (stdout carries only the protocol).
    Mcp {
        /// Explicitly enable manager dispatch for the project in this trusted local file.
        #[arg(long)]
        dispatch_config: Option<PathBuf>,
        /// Limit this server to the runner's project and current work attempt.
        #[arg(long, allow_hyphen_values = true, requires_all = ["runner_task", "runner_agent", "runner_role", "runner_attempt"])]
        runner_project: Option<String>,
        #[arg(long, requires = "runner_project", value_parser = clap::value_parser!(u64).range(1..))]
        runner_task: Option<u64>,
        #[arg(long, requires = "runner_project", allow_hyphen_values = true)]
        runner_agent: Option<String>,
        #[arg(long, requires = "runner_project")]
        runner_role: Option<String>,
        #[arg(long, requires = "runner_project", value_parser = clap::value_parser!(u64).range(1..))]
        runner_attempt: Option<u64>,
    },
    /// Serve the board on 127.0.0.1 (stop with Ctrl+C).
    Ui {
        /// TCP port to listen on
        #[arg(long)]
        port: Option<u16>,
        /// Enable confirmed runs for one parent using a trusted local manager policy.
        #[arg(long)]
        manager_config: Option<PathBuf>,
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
    /// Register and inspect per-project agent sessions (#73).
    Agent {
        #[command(subcommand)]
        cmd: AgentCmd,
    },
    /// Inspect the model/provider registry and role routing (P0).
    Model {
        #[command(subcommand)]
        cmd: ModelCmd,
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
    /// Create a project. Use tasks or subtasks for stages of an existing project.
    Create {
        name: String,
        /// Explicitly start an independent project in a workspace with a primary.
        #[arg(long, conflicts_with = "primary")]
        separate: bool,
        /// Make the first project the default and guard against accidental new projects.
        #[arg(long)]
        primary: bool,
    },
    /// Show or change the preferred project in this data root.
    Primary {
        #[arg(conflicts_with = "clear")]
        name: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Associate this local project with a Git checkout and optional repository-relative outputs.
    Bind {
        project: String,
        #[arg(long)]
        repo: PathBuf,
        #[arg(long = "artifact")]
        artifacts: Vec<String>,
    },
    /// Remove the local checkout association without deleting historical results.
    Unbind { project: String },
    /// Run an explicit build in the linked checkout and record fresh artifacts on success.
    Build {
        project: String,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
}

#[derive(Subcommand)]
enum BudgetCmd {
    /// Confirm a call's price and optional token and request totals from a receipt.
    Reconcile {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        attempt: u64,
        /// Select an attempt from the verified workflow.
        #[arg(long)]
        verified: bool,
        #[arg(long)]
        event_id: String,
        #[arg(long, required_unless_present = "not_started")]
        cost_microusd: Option<u64>,
        /// Absolute input count for this call, paired with --output-tokens.
        #[arg(long, requires_all = ["cost_microusd", "output_tokens"])]
        input_tokens: Option<u64>,
        /// Absolute output count for this call, paired with --input-tokens.
        #[arg(long, requires_all = ["cost_microusd", "input_tokens"])]
        output_tokens: Option<u64>,
        /// Total provider requests in this event, including permission checks.
        #[arg(long, requires = "cost_microusd")]
        provider_requests: Option<u64>,
        /// Permission classifier requests included in --provider-requests.
        #[arg(long, requires = "provider_requests")]
        classifier_requests: Option<u64>,
        /// Confirm that this pending call was never sent.
        #[arg(long, conflicts_with_all = ["cost_microusd", "input_tokens", "output_tokens", "provider_requests", "classifier_requests"])]
        not_started: bool,
    },
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Show local spending across data roots or reconcile a pending receipt.
    Accounts {
        #[arg(long, requires = "cost_microusd")]
        settle: Option<String>,
        #[arg(long, requires = "settle")]
        cost_microusd: Option<u64>,
    },
    /// Prepare, save, verify or list independent advice. Read one JSON request from stdin.
    Assist { project: String, id: u64 },
    /// Preview a public batch from stdin. Confirm to use a paid manager and only free Qwen Code workers.
    Oss {
        project: String,
        id: u64,
        /// Review only previously saved, verified free answers. No worker calls.
        #[arg(long)]
        summarize: bool,
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Send the packet from agent assist. Automatic choices require a separate verify action.
    Send {
        project: String,
        id: u64,
        #[arg(long)]
        confirm: String,
        #[arg(long, default_value = "http", value_parser=["http","qwen"])]
        client: String,
    },
    /// Prepare a local continuation for a specific card. Never changes the task.
    Brief {
        project: String,
        id: u64,
        /// Refuse a stale task, attempt or checkout.
        #[arg(long)]
        expect: Option<String>,
    },
    /// Inspect host capacity and the shared queue. Pause only prevents new launches.
    Station {
        #[arg(long, conflicts_with = "resume")]
        pause: bool,
        #[arg(long)]
        resume: bool,
        /// Assess the disk containing this checkout (default: current directory).
        #[arg(long)]
        workdir: Option<PathBuf>,
    },
    /// Read personal work, inbox and team summary without acknowledging or renewing.
    Sync {
        project: Option<String>,
        #[arg(long)]
        agent: String,
        #[arg(long, required_unless_present = "local")]
        session: Option<String>,
        /// Use the session registered by this local account.
        #[arg(long, conflicts_with = "session")]
        local: bool,
        /// Maximum entries per list (1..50, default 3).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Read addressed comments across cards. Only explicitly acknowledged items are marked read.
    Inbox {
        project: Option<String>,
        #[arg(long)]
        agent: String,
        #[arg(long, required_unless_present = "local")]
        session: Option<String>,
        /// Use the session registered by this local account.
        #[arg(long, conflicts_with = "session")]
        local: bool,
        /// Acknowledge a processed TASK_ID:COMMENT_ID in order. Repeat for a batch.
        #[arg(long)]
        ack: Vec<store::team::Ack>,
        /// Page open requests after TASK_ID:COMMENT_ID. Does not acknowledge anything.
        #[arg(long)]
        requests_after: Option<store::team::Ack>,
        /// Maximum previews (1..50, default 10).
        #[arg(long)]
        limit: Option<usize>,
        /// Wait for new addressed messages (0..30000 ms).
        #[arg(long, default_value_t = 0)]
        wait_ms: u64,
    },
    /// Per-agent time, verification outcomes, token usage and covered cost as JSON.
    Stats { project: Option<String> },
    /// Quarantine answers left by stopped local runners. Never starts a model.
    RecoverRuns {
        project: Option<String>,
        #[command(flatten)]
        request: store::team::journal::Recovery,
    },
    /// Inspect an interrupted answer. Only a local manager may confirm or discard it.
    RecoverReport {
        project: Option<String>,
        #[command(flatten)]
        review: store::team::reports::Review,
    },
    /// Inspect the project's shared spending limit and unresolved calls.
    Budget {
        project: Option<String>,
        /// Set a total spending limit in millionths of a US dollar.
        #[arg(long, conflicts_with = "disable")]
        limit_microusd: Option<u64>,
        /// Disable after reconciling reservations. Keep usage history.
        #[arg(long)]
        disable: bool,
        #[command(subcommand)]
        action: Option<BudgetCmd>,
    },
    /// Preview interrupted work or explicitly resume one locally registered attempt.
    Resume {
        project: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        id: Option<u64>,
        #[arg(long, requires = "apply")]
        attempt: Option<u64>,
        #[arg(long, requires_all=["agent","id","attempt"])]
        apply: bool,
    },
    /// Inspect live plans, overlaps, staffing, suggestions and blockers as JSON.
    Team {
        project: Option<String>,
        /// Show this task's attempts, checkpoints and handoffs instead of the queue.
        #[arg(long)]
        id: Option<u64>,
        /// Summarize recent results, ongoing work, next tasks and outstanding decisions.
        #[arg(long, group = "summary", conflicts_with = "id")]
        brief: bool,
        /// Read a draft of current project risks, decisions and evidence.
        #[arg(long, group = "summary", conflicts_with_all = ["id","timeline","critical_path"])]
        risks: bool,
        /// With --risks, include last observed changes since this Unix second (inclusive).
        #[arg(long, requires = "risks")]
        since: Option<i64>,
        /// List the last 100 observed attempts and totals across all attempts. Optional --id.
        #[arg(long, conflicts_with = "brief")]
        timeline: bool,
        /// Continue the timeline with next_before from the previous page.
        #[arg(long, requires = "timeline")]
        before: Option<String>,
        /// Trace observed dependencies and waits for the project or --id.
        #[arg(long, conflicts_with_all = ["brief", "timeline"])]
        critical_path: bool,
        /// Maximum characters in the project brief or risk draft (500..24000, default 6000).
        #[arg(long, requires = "summary")]
        max_chars: Option<usize>,
        /// Include structured counts and shown task IDs with the Markdown brief.
        #[arg(long)]
        json: bool,
    },
    /// Session-bound atomic pickup, work intent, progress, handoff and completion.
    Work {
        project: Option<String>,
        #[arg(long)]
        agent: String,
        #[arg(long, required_unless_present = "local")]
        session: Option<String>,
        /// Select the session registered by the CLI under this local account.
        #[arg(long, conflicts_with = "session")]
        local: bool,
        /// Add up to three unread addressed messages to a non-null receipt.
        #[arg(long)]
        inbox: bool,
        #[command(subcommand)]
        action: store::team::WorkAction,
    },
    /// Create or idempotently refresh a registration session.
    Register {
        project: Option<String>,
        /// Stable logical worker id
        #[arg(long)]
        agent_id: String,
        /// Existing session for retry; omitted = generate a random UUID
        #[arg(long)]
        session_id: Option<String>,
        /// Worker role; repeat for multiple roles
        #[arg(long = "role", required = true)]
        roles: Vec<String>,
        /// Capability id; repeat for multiple capabilities
        #[arg(long = "capability")]
        capabilities: Vec<String>,
        /// Registration lease in seconds, 1..86400 (default 120)
        #[arg(long)]
        lease_ttl: Option<u64>,
    },
    /// Renew the matching registration session.
    Heartbeat {
        project: Option<String>,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        session_id: String,
        /// Replacement capability; repeat for multiple, absent = unchanged
        #[arg(long = "capability")]
        capabilities: Option<Vec<String>>,
        /// New registration lease length; absent = current TTL
        #[arg(long)]
        lease_ttl: Option<u64>,
    },
    /// Mark the matching live session draining (does not change task claims).
    Drain {
        project: Option<String>,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        session_id: String,
    },
    /// Remove the matching session (does not change task claims).
    Deregister {
        project: Option<String>,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        session_id: String,
    },
    /// List live and expired registrations by agent id.
    List { project: Option<String> },
    /// Serve the local manager's durable dispatch queue (one client at a time).
    Dispatch {
        /// Trusted operator JSON. The project is fixed in this file.
        #[arg(long)]
        config: PathBuf,
        /// Process at most one queued job and exit.
        #[arg(long, conflicts_with_all = ["check", "status"])]
        once: bool,
        /// Validate configuration and provider environment without starting an agent.
        #[arg(long, conflicts_with = "status")]
        check: bool,
        /// Print recent local dispatches without starting a worker.
        #[arg(long)]
        status: bool,
    },
    /// Run tasks through the role-resolved model chain (P1).
    Run {
        project: Option<String>,
        /// Worker role for registration and work_type routing
        #[arg(long)]
        role: String,
        /// Stable logical worker id (default: run-<role>-<pid>)
        #[arg(long)]
        agent_id: Option<String>,
        /// Specific task id; default = wait for the next eligible task
        #[arg(long)]
        task: Option<u64>,
        /// Only pick these comma-separated task IDs, waiting for dependencies until the deadline.
        #[arg(long, value_delimiter = ',', requires = "deadline_secs", conflicts_with_all = ["task", "once", "resume_attempt", "any_owner"])]
        plan: Vec<u64>,
        /// Seconds to admit new plan tasks. An active attempt keeps its existing model timeout.
        #[arg(long, requires = "plan")]
        deadline_secs: Option<u64>,
        /// Maximum distinct pickups this run (default: size of the plan).
        #[arg(long, requires = "plan")]
        max_tasks: Option<usize>,
        /// Qwen Code executable (default: qwen from PATH)
        #[arg(long)]
        qwen_bin: Option<PathBuf>,
        #[command(flatten)]
        client: runner::ClientOptions,
        /// Local dispatch authority for a manager working on one parent task.
        #[arg(long, requires_all = ["task", "agent_id"])]
        dispatch_config: Option<PathBuf>,
        /// Qwen Code tool approval. Use auto for the classifier on supported clients.
        #[arg(long, value_enum, default_value = "yolo")]
        approval_mode: runner::ApprovalMode,
        /// Require a structured report and exit unsuccessfully if any task was released.
        #[arg(long)]
        strict_report: bool,
        /// Use Qwen stream-json and offer the local adapter a one-call TASKCRAFT_REPORT_PATH.
        #[arg(long)]
        stream_recovery: bool,
        /// Directory where the agent edits code (default: current dir)
        #[arg(long)]
        workdir: Option<PathBuf>,
        /// Process at most one task and exit
        #[arg(long)]
        once: bool,
        /// Print resolved chain and command without registering or running
        #[arg(long)]
        dry_run: bool,
        /// Only take tasks with owner=null or owner == agent_id (now the default).
        #[arg(long)]
        require_owner: bool,
        /// Allow taking work assigned to another owner (previous runner default).
        #[arg(long, conflicts_with = "require_owner")]
        any_owner: bool,
        /// Spread equally urgent cards across idle sessions at pickup.
        #[arg(long, conflicts_with_all = ["task", "any_owner", "resume_attempt"])]
        balanced: bool,
        /// When idle, also take ready subtasks explicitly offered by their busy owner.
        #[arg(long, requires = "balanced")]
        accept_offers: bool,
        /// Capability to register for this run. Repeat for additional skills.
        #[arg(long = "capability", conflicts_with = "resume_attempt")]
        capabilities: Vec<String>,
        /// On success hand off to this work type instead of completing the task.
        #[arg(long)]
        handoff_to: Option<String>,
        /// Skip cards with this many ordinary handoffs since completion (minimum 1).
        #[arg(long)]
        max_handoffs: Option<usize>,
        /// Submit successful development to an independent tester expecting this stdout.
        #[arg(long, conflicts_with = "handoff_to")]
        verify_output: Option<String>,
        /// Recover just this attempt and load its checkpoints before running the model.
        #[arg(long, requires_all=["agent_id","task"])]
        resume_attempt: Option<u64>,
        /// Reserve this upper bound in micro-USD before each client invocation, including retries.
        #[arg(long)]
        reserve_microusd: Option<u64>,
        /// Task lease in seconds (default 600)
        #[arg(long)]
        lease_ttl: Option<u64>,
        /// Registration lease in seconds (default 120)
        #[arg(long)]
        registration_ttl: Option<u64>,
    },
}

#[derive(Subcommand)]
enum ModelCmd {
    /// List providers, models, tiers and role chains (no secret values).
    List {
        #[arg(long)]
        json: bool,
    },
    /// Resolve a role to its ordered model chain (unknown role = defaults).
    Resolve {
        role: String,
        #[arg(long)]
        json: bool,
    },
    /// Validate the config and check that referenced API key env vars are set.
    Check {
        /// Probe each provider's /models endpoint (requires curl)
        #[arg(long)]
        probe: bool,
    },
}

#[derive(Subcommand)]
enum TaskCmd {
    /// Find evidence across cards, discussions, attachments and decisions. Use "*" for filters only.
    Search {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        query: Option<String>,
        #[command(flatten)]
        filters: store::knowledge::SearchOptions,
        #[arg(long)]
        json: bool,
    },
    /// Prepare a brief for independent verification without modifying the task.
    ReviewPacket {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Maximum characters in the brief (500..24000, default 6000).
        #[arg(long)]
        max_chars: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// List or edit persistent references. A task may have up to five source cards.
    Sources {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Attach these task ids (comma-separated).
        #[arg(long, value_delimiter = ',')]
        add: Vec<u64>,
        /// Detach these references without editing the source tasks.
        #[arg(long, value_delimiter = ',')]
        remove: Vec<u64>,
        /// Preserve a search filter, e.g. comment, decision, attachment or document.
        #[arg(long, requires = "add")]
        source: Option<String>,
        /// Pin one exact comment from a single --add source task.
        #[arg(long, requires = "add", conflicts_with = "focus")]
        comment_id: Option<u64>,
        #[arg(long, requires = "add")]
        focus: Option<String>,
        #[arg(long, requires = "add")]
        note: Option<String>,
        /// Only save if the source list still has this revision.
        #[arg(long)]
        revision: Option<u64>,
        /// Supply all three worker fields to edit a task held by agent_work.
        #[arg(long, requires_all = ["session","attempt"])]
        agent: Option<String>,
        #[arg(long, requires = "agent")]
        session: Option<String>,
        #[arg(long, requires = "agent")]
        attempt: Option<u64>,
    },
    /// Inspect possible contradictions and their original quotes. No status changes.
    Conflicts {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Include other tasks from this project (up to 20).
        #[arg(long, value_delimiter = ',')]
        include: Vec<u64>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Collect a bounded Markdown brief with dependency results and source references.
    Context {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        #[arg(long)]
        max_chars: Option<usize>,
        /// Move excerpts around these search words to the front of the brief.
        #[arg(long)]
        focus: Option<String>,
        /// Also gather these task ids in one brief, comma-separated (up to five total).
        #[arg(long, value_delimiter = ',')]
        include: Vec<u64>,
        /// Select and focus a card, e.g. --pick 77/document=handoff_total_ms or --pick 87/comment:2.
        #[arg(long = "pick", value_name = "ID[/SOURCE]=QUERY")]
        picks: Vec<store::knowledge::ContextPick>,
        #[arg(long)]
        json: bool,
    },
    /// Run a check on a submitted revision as the independent tester in a verified workflow.
    /// For ordinary agent work handoffs, run the check separately and record the result with agent work.
    RunCheck {
        #[arg(long)]
        project: Option<String>,
        id: u64,
        #[command(flatten)]
        worker: store::Worker,
        #[arg(long)]
        revision: String,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Manage a verified developer → tester → human workflow.
    Workflow {
        #[arg(long)]
        project: Option<String>,
        id: u64,
        #[command(subcommand)]
        action: store::WorkflowAction,
    },
    /// Create a task.
    Create {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        subject: Option<String>,
        /// backlog | refinement | pending | in_progress | review | testing | blocked | completed
        #[arg(long)]
        status: Option<String>,
        /// general | analysis | design | development | testing | coordination | acceptance
        #[arg(long)]
        work_type: Option<String>,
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
        /// Existing task in this project to put the new card under. Does not add a dependency.
        #[arg(long)]
        parent: Option<u64>,
        /// Recurrence (#80): <days>d (1..365) or off; completing the task spawns the next one
        #[arg(long)]
        repeat: Option<String>,
        /// What the interval counts from: completion (default) | scheduled
        #[arg(long)]
        repeat_anchor: Option<String>,
    },
    /// Update a task (absent flags = unchanged; --owner "" unassigns).
    Update {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        #[arg(long)]
        subject: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Executor's final answer (absent = unchanged, "" = clear)
        #[arg(long)]
        result: Option<String>,
        /// Any of the 9 statuses, including deleted
        #[arg(long)]
        status: Option<String>,
        /// New work type; final work_type + owner must be compatible
        #[arg(long)]
        work_type: Option<String>,
        /// low | medium | high | critical
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        /// Comma-separated task ids; empty string clears the list
        #[arg(long)]
        blocked_by: Option<String>,
        /// Recurrence (#80): <days>d (1..365) sets it, off clears it
        #[arg(long)]
        repeat: Option<String>,
        /// What the interval counts from: completion (default) | scheduled
        #[arg(long)]
        repeat_anchor: Option<String>,
        /// Reviewer recorded on the task (#85): absent = unchanged, "" = clear
        #[arg(long)]
        reviewer: Option<String>,
    },
    /// List tasks (deleted hidden unless --status deleted).
    List {
        project: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        /// Filter: low | medium | high | critical
        #[arg(long)]
        priority: Option<String>,
        /// Show only recurring tasks (#80)
        #[arg(long)]
        recurring: bool,
        /// Print a Markdown checklist (§8) instead of the short list
        #[arg(long)]
        markdown: bool,
    },
    /// Show one task (including deleted).
    Get {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
    },
    /// Attach a file (photo, screenshot, document) to a task — copies it into
    /// data/<project>/attachments/<id>/, keeps only a light record in tasks.json (#79).
    Attach {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Source file to copy (any extension; kind defaults to image/document by extension)
        #[arg(long)]
        file: String,
        /// UTF-8 text extract (OCR output or a written excerpt) stored beside the file
        #[arg(long)]
        text: Option<String>,
        /// Human-readable caption shown on the board
        #[arg(long)]
        caption: Option<String>,
        /// image | screenshot | document (default: by extension)
        #[arg(long)]
        kind: Option<String>,
        /// Who attaches the file (human or agent name)
        #[arg(long)]
        author: Option<String>,
    },
    /// Read the attachments of a task (#79).
    Attachments {
        #[command(subcommand)]
        cmd: AttachmentCmd,
    },
    /// Send a task to review: in_progress → review (#85, idempotent).
    Review {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Reviewer recorded in the task (default: agent)
        #[arg(long)]
        agent: Option<String>,
    },
    /// Approve a task under review: review → completed, or → testing with --to testing (#85).
    Approve {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Target status of the approval: absent = completed, testing = testing
        #[arg(long)]
        to: Option<String>,
        /// Reviewer recorded in the task (default: agent)
        #[arg(long)]
        agent: Option<String>,
    },
    /// Return a task from review to development with a mandatory reason comment (#85).
    Return {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Review reason; it is appended as a comment and required (non-empty)
        #[arg(long)]
        reason: String,
        /// Reviewer recorded in the task and in the comment (default: agent)
        #[arg(long)]
        agent: Option<String>,
        /// Comment author role: человек|leader|manager|analyst|designer|developer|tester|agent|system
        #[arg(long)]
        role: Option<String>,
    },
    /// Export tasks as a Markdown checklist (§8) — import-compatible round-trip.
    Export {
        project: Option<String>,
        /// Markdown checklist on stdout (the only export format, §8)
        #[arg(long)]
        markdown: bool,
        /// Filter by status; repeat for several statuses (--status pending --status testing)
        #[arg(long = "status", action = clap::ArgAction::Append)]
        status: Vec<String>,
    },
    /// Inspect direct children, saved verification, human acceptance and unresolved blockers as JSON.
    PlanReview {
        project: Option<String>,
        #[arg(long)]
        parent: u64,
    },
    /// Preview a Markdown checklist under one parent. Repeat with --apply TOKEN to create all children.
    Plan {
        project: Option<String>,
        /// UTF-8 checklist or - for stdin. Indent "After: 1, 2" to depend on earlier items.
        #[arg(required_unless_present = "project")]
        file: Option<String>,
        /// Existing task in this project, e.g. the original analysis.
        #[arg(long)]
        parent: u64,
        /// Queue for development with testing. Each item must have an indented "Expected: value".
        #[arg(long)]
        verify: bool,
        /// Confirm the same preview. Omit to inspect the proposed cards without writing.
        #[arg(long)]
        apply: Option<String>,
    },
    /// Preview a local Jira CSV or list of keys/links. Repeat with --apply TOKEN to confirm.
    Jira {
        project: Option<String>,
        /// UTF-8 file or - for stdin. No connection to Jira is made.
        #[arg(required_unless_present = "project")]
        file: Option<String>,
        /// Site URL, e.g. https://example.atlassian.net. Optional when pasting issue links.
        #[arg(long, default_value = "")]
        site: String,
        /// Token from the preview of the same input and destination project.
        #[arg(long)]
        apply: Option<String>,
    },
    /// Import tasks from a Markdown checklist (§8). `-` reads stdin as UTF-8 bytes.
    Import {
        project: Option<String>,
        /// Path to the markdown checklist, or `-` for stdin
        #[arg(required_unless_present = "project")]
        file: Option<String>,
        /// backlog | refinement | pending | in_progress | review | testing | blocked | completed (default backlog)
        #[arg(long)]
        status: Option<String>,
        /// general | analysis | design | development | testing | coordination | acceptance
        #[arg(long)]
        work_type: Option<String>,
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
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Agent id: 1..64 chars of A-Za-z0-9._-
        #[arg(long)]
        agent: String,
        /// Refuse a task whose owner is somebody else
        #[arg(long)]
        require_owner: bool,
        /// Lease length in seconds, 60..86400 (default 600)
        #[arg(long)]
        lease_ttl: Option<u64>,
        /// Exact active registration session for typed work
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Release a claim (bus-spec §3.2): in_progress → pending, claim fields cleared.
    Release {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Agent id that holds (or tries to release) the claim
        #[arg(long)]
        agent: String,
        /// Release somebody else's claim once its lease_until has passed (CLI only)
        #[arg(long)]
        force: bool,
    },
    /// Renew a claim (bus-spec §3.4, #50): lease_until = now + 600 s, status unchanged.
    Heartbeat {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Agent id that holds the claim
        #[arg(long)]
        agent: String,
    },
    /// Next work item for an agent (bus-spec §3.3). No work = empty stdout, exit 0.
    Next {
        project: Option<String>,
        /// Agent id: 1..64 chars of A-Za-z0-9._-
        #[arg(long)]
        agent: String,
        /// Author role hint (not a filter in v0.5)
        #[arg(long)]
        role: Option<String>,
        /// Exact active registration session for typed work
        #[arg(long)]
        session_id: Option<String>,
        /// Only tasks with no owner or owned by this agent
        #[arg(long)]
        require_owner: bool,
    },
    /// Long-poll wait for next task for an agent (bus-spec §4.1). Returns task or empty on timeout.
    Wait {
        project: Option<String>,
        /// Agent id: 1..64 chars of A-Za-z0-9._-
        #[arg(long)]
        agent: String,
        /// Timeout in milliseconds (1..300000, default 30000)
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Poll interval in milliseconds (50..5000, default 200)
        #[arg(long)]
        poll_ms: Option<u64>,
        /// Exact active registration session for typed work
        #[arg(long)]
        session_id: Option<String>,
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
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Author name (free string, e.g. developer2)
        #[arg(long)]
        author: String,
        /// человек | leader | manager | analyst | designer | developer | tester | agent | system
        #[arg(long)]
        role: String,
        /// Comment text (non-empty)
        #[arg(long)]
        text: String,
        /// Use this author's local registration for a peer exchange.
        #[arg(long, requires = "exchange", conflicts_with = "session")]
        local: bool,
        #[command(flatten)]
        options: store::CommentOptions,
    },
    /// List comments ordered by created_at then id.
    List {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Last N in history, first N in cursor mode (1..500).
        #[arg(long)]
        limit: Option<usize>,
        /// Read forward after this id. Use 0 to start.
        #[arg(long)]
        after_id: Option<u64>,
        #[arg(long, requires = "after_id")]
        recipient: Option<String>,
        #[arg(long, requires = "after_id")]
        wait_ms: Option<u64>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AttachmentCmd {
    /// List the attachments of a task in attach order.
    List {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
    },
    /// Show one attachment: record, absolute path and text extract.
    Get {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        id: Option<u64>,
        /// Stored relative path or bare file name, e.g. photo.jpg
        #[arg(long)]
        file: String,
        /// Print the whole text extract instead of the capped inline copy
        #[arg(long)]
        full: bool,
    },
}

#[derive(Subcommand)]
enum JournalCmd {
    /// Append an entry.
    Append {
        project: Option<String>,
        #[arg(required_unless_present = "project")]
        text: Option<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Read entries (optionally only the last N).
    Read {
        project: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
}

/// `--agent` default of the review commands (#85): the reviewer is always recorded.
const DEFAULT_REVIEW_ACTOR: &str = "agent";

/// `--repeat` / `--repeat-anchor` (#80): `None` = flag absent (rule untouched); `Some(rule)`
/// with `rule = None` = `off` (clear the rule, no longer recurring).
fn repeat_rule(
    repeat: Option<&str>,
    anchor: Option<&str>,
) -> anyhow::Result<Option<Option<store::Repeat>>> {
    let Some(raw) = repeat else {
        if anchor.is_some() {
            return Err(anyhow::anyhow!("--repeat-anchor requires --repeat"));
        }
        return Ok(None);
    };
    let mut rule = store::parse_repeat_arg(raw)?;
    match rule.as_mut() {
        Some(rule) => {
            if let Some(anchor) = anchor {
                rule.anchor = store::parse_repeat_anchor(anchor)?;
            }
        }
        None if anchor.is_some() => {
            return Err(anyhow::anyhow!("--repeat-anchor requires --repeat <days>d"));
        }
        None => {}
    }
    Ok(Some(rule))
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
    // #80: recurring tasks are marked in the short list.
    let repeat = v
        .task
        .repeat
        .map(|r| format!(" [repeat {}d]", r.interval_days))
        .unwrap_or_default();
    println!(
        "#{} [{}] {}{}{}",
        v.task.id, v.task.status, v.task.subject, owner, repeat
    );
}

fn print_agent(a: &store::AgentRegistration) {
    println!("{} [{}] {}", a.agent_id, a.state.as_str(), a.session_id);
    println!("  roles: {}", a.roles.join(","));
    println!("  capabilities: {}", a.capabilities.join(","));
    println!(
        "  registered: {}  last_seen: {}  expires: {}",
        a.registered_at, a.last_seen_at, a.registration_expires_at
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
    if let Some(jira) = &v.jira {
        let _ = writeln!(out, "  jira: {} ({})", jira.url(), jira.status);
        if !jira.summary.is_empty() && jira.summary != t.subject {
            let _ = writeln!(out, "  jira_summary: {}", jira.summary);
        }
    }
    if !t.result.is_empty() {
        let _ = writeln!(out, "  result: {}", t.result.replace('\n', "\n  "));
    }
    // #79: printed only when present, so output for tasks without attachments stays unchanged.
    for (index, att) in v.attachments.iter().enumerate() {
        let _ = writeln!(
            out,
            "  attachment {}: {} ({})",
            index + 1,
            att.file,
            att.kind
        );
        if !att.caption.is_empty() {
            let _ = writeln!(out, "    caption: {}", att.caption);
        }
        if let Some(text_path) = &att.text_extract_path {
            let _ = writeln!(out, "    text_extract: {text_path}");
        }
    }
    if !t.blocked_by.is_empty() {
        let _ = writeln!(out, "  blocked_by: {:?}", t.blocked_by);
    }
    if !v.blocks.is_empty() {
        let _ = writeln!(out, "  blocks: {:?}", v.blocks);
    }
    let _ = writeln!(out, "  priority: {}", t.priority);
    if t.work_type != store::WorkType::General {
        let _ = writeln!(out, "  work_type: {}", t.work_type);
    }
    let _ = writeln!(out, "  human_accepted: {}", t.human_accepted);
    // #80: schedule lines appear only when set, so legacy output stays unchanged.
    if let Some(rule) = t.repeat {
        let _ = writeln!(
            out,
            "  repeat: {}d (anchor {})",
            rule.interval_days, rule.anchor
        );
    }
    if let Some(source) = t.recurring_from {
        let _ = writeln!(out, "  recurring_from: #{source}");
    }
    if let Some(parent) = v.parent {
        let _ = writeln!(out, "  parent: #{parent}");
    }
    // #85: the reviewer line appears only when set.
    if let Some(reviewer) = &t.reviewer {
        let _ = writeln!(out, "  reviewer: {reviewer}");
    }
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
    if t.workflow.is_some() {
        let public = serde_json::to_value(v).expect("serializable task");
        let _ = writeln!(
            out,
            "  workflow: {}",
            serde_json::to_string_pretty(&public["workflow"]).expect("serializable workflow")
        );
    }
    out
}

/// #111 (class #101): run an operator check command owning the whole process
/// tree (job/process group) with a wall timeout. stdout is drained on a
/// detached thread with a cap so a background descendant that inherits the
/// pipe cannot hang the CLI after the command itself exits; such descendants
/// are killed with the tree. Non-UTF8 output (typical CP866/CP1251 in Windows
/// cmd) is decoded lossily with a marker so the report is never lost.
fn run_check_command(
    command: &[String],
    root: Option<&std::path::Path>,
) -> anyhow::Result<(String, i32)> {
    use crate::runner::process::{Limit, Process};
    const CHECK_TIMEOUT_SECS: u64 = 600;
    const CHECK_OUTPUT_LIMIT: usize = crate::store::MAX_CHECK_OUTPUT_BYTES;
    let mut cmd = std::process::Command::new(&command[0]);
    if let Some(root) = root {
        cmd.current_dir(root);
    }
    cmd.args(&command[1..]);
    let mut process = Process::spawn(&mut cmd)?;
    drop(process.child.stdin.take());
    let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = buffer.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut out = process.child.stdout.take().expect("piped check output");
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        let mut kept = 0usize;
        loop {
            match std::io::Read::read(&mut out, &mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if kept < CHECK_OUTPUT_LIMIT {
                        let take = n.min(CHECK_OUTPUT_LIMIT - kept);
                        sink.lock().unwrap().extend_from_slice(&chunk[..take]);
                        kept += take;
                    }
                }
            }
        }
        let _ = done_tx.send(());
    });
    let mut errlog = process.child.stderr.take().expect("piped check stderr");
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut errlog, &mut std::io::stderr());
    });
    let mut limit = Limit::new(
        Some(std::time::Duration::from_secs(CHECK_TIMEOUT_SECS)),
        &|| false,
    );
    let status = process
        .wait(&mut limit)?
        .map_err(|reason| anyhow::anyhow!("check stopped: {reason}"))?;
    // The tree is dead; give the drain a bounded grace to reach EOF.
    let _ = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    let bytes = buffer.lock().unwrap().clone();
    let decoded = String::from_utf8_lossy(&bytes);
    let observed = if matches!(decoded, std::borrow::Cow::Owned(_)) {
        format!("{decoded}\n[check output was not valid UTF-8; decoded with replacement characters]")
    } else {
        decoded.into_owned()
    };
    // #112: lossy decoding can expand invalid bytes up to 3x; keep the stored
    // observation within the same cap the store enforces on Verify.
    let observed = crate::runner::cap_text_bytes(&observed, CHECK_OUTPUT_LIMIT);
    Ok((observed, status.code().unwrap_or(-1)))
}

fn print_task_full(v: &TaskView) {
    print!("{}", format_task_full(v));
}

/// One attachment record as printed by `task attach` / `task attachments …` (#79).
fn format_attachment(v: &store::AttachmentView) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} [{}] sha256={} added={}{}",
        v.file,
        v.kind,
        v.sha256,
        v.added_at,
        v.added_by
            .as_deref()
            .map(|a| format!(" by {a}"))
            .unwrap_or_default()
    );
    if !v.caption.is_empty() {
        let _ = writeln!(out, "  caption: {}", v.caption);
    }
    let _ = writeln!(out, "  path: {}", v.path);
    if let Some(text_path) = &v.text_extract_path {
        let _ = writeln!(out, "  text_extract: {text_path}");
    }
    out
}

/// Text extract on stdout, indented like the other multi-line CLI fields (#79).
fn print_attachment_text(v: &store::AttachmentView) {
    let Some(text) = &v.text_extract else {
        return;
    };
    println!("  text:");
    for line in text.lines() {
        println!("    {line}");
    }
    if v.text_extract_truncated {
        println!(
            "  text_truncated: true (inline cap {} chars, --full prints everything)",
            store::ATTACHMENT_TEXT_INLINE_LIMIT
        );
    }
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

#[derive(Debug)]
struct DetectedProject {
    name: String,
    data_dir: PathBuf,
}

fn project_names(data_dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    let entries = match std::fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(names),
        Err(e) => {
            return Err(anyhow::anyhow!(e).context(format!(
                "read data dir '{}' for project detection",
                data_dir.display()
            )));
        }
    };
    for entry in entries {
        let path = entry?.path();
        if path.join("project.json").is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    Ok(names)
}

fn detect_project(
    data_dir: &Path,
    data_dir_explicit: bool,
    cwd: &Path,
) -> anyhow::Result<DetectedProject> {
    if data_dir_explicit {
        if let Some(name) = Store::new(data_dir).resolve_primary_project()? {
            return Ok(DetectedProject {
                name,
                data_dir: data_dir.to_path_buf(),
            });
        }
        let name = cwd
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot detect project from cwd '{}': directory has no valid UTF-8 name; pass <project> explicitly",
                    cwd.display()
                )
            })?;
        if data_dir.join(name).join("project.json").is_file() {
            return Ok(DetectedProject {
                name: name.to_string(),
                data_dir: data_dir.to_path_buf(),
            });
        }
        let names = project_names(data_dir)?;
        if names.len() > 1 {
            return Err(anyhow::anyhow!(
                "ambiguous project detection from cwd '{}': data dir '{}' contains projects [{}], none named '{}'; pass <project> explicitly",
                cwd.display(),
                data_dir.display(),
                names.join(", "),
                name
            ));
        }
        return Err(anyhow::anyhow!(
            "cannot detect project from cwd '{}': project '{}' not found in data dir '{}'; pass <project> explicitly",
            cwd.display(),
            name,
            data_dir.display()
        ));
    }

    if let Some(detected) = discover_workspace(cwd, true)? {
        return Ok(detected);
    }
    Err(anyhow::anyhow!(
        "cannot detect project from cwd '{}': no ancestor contains data/<directory-name>/project.json; pass <project> explicitly or set --data-dir <path> or TASKCRAFT_DATA_DIR",
        cwd.display()
    ))
}

fn nearest_repository(cwd: &Path) -> anyhow::Result<Option<&Path>> {
    for ancestor in cwd.ancestors() {
        match std::fs::symlink_metadata(ancestor.join(".git")) {
            // A worktree has a file here. Its contents cannot widen the search.
            Ok(meta) if meta.is_file() || meta.is_dir() => return Ok(Some(ancestor)),
            Ok(_) => anyhow::bail!("Cannot verify repository boundary. Set --data-dir explicitly."),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(None)
}

// Only an omitted project can use basename matching or search outside Git.
// Inheriting a whole catalog requires a valid primary inside the nearest repo.
fn discover_workspace(cwd: &Path, infer_project: bool) -> anyhow::Result<Option<DetectedProject>> {
    let repo = nearest_repository(cwd)?;
    if repo.is_none() && !infer_project {
        return Ok(None);
    }
    for ancestor in cwd
        .ancestors()
        .take_while(|path| repo.is_none_or(|root| path.starts_with(root)))
    {
        let data_dir = ancestor.join("data");
        if repo.is_some() {
            let meta = match std::fs::symlink_metadata(&data_dir) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            // Windows junctions are reparse points, but may not be symlinks.
            #[cfg(windows)]
            let linked = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
            #[cfg(not(windows))]
            let linked = meta.is_symlink();
            if linked {
                anyhow::bail!("Cannot inherit a linked data directory. Set --data-dir explicitly.");
            }
            if !meta.is_dir() {
                continue;
            }
        } else if !data_dir.try_exists()? || !data_dir.is_dir() {
            continue;
        }
        let store = Store::new(&data_dir);
        if !infer_project && ancestor == cwd {
            // Direct access to the default root must allow inspection and repair.
            if !matches!(store.primary_project(), Ok(None)) {
                return Ok(None);
            }
        } else {
            let primary = store.resolve_primary_project();
            let primary = if repo.is_some() && ancestor != cwd {
                primary.map_err(|_| anyhow::anyhow!(
                    "Cannot verify the inherited primary project. Check workspace settings or set --data-dir explicitly."
                ))?
            } else {
                primary?
            };
            if let Some(name) = primary {
                return Ok(Some(DetectedProject { name, data_dir }));
            }
        }
        if infer_project
            && let Some(name) = ancestor.file_name().and_then(|n| n.to_str())
            && data_dir.join(name).join("project.json").is_file()
        {
            return Ok(Some(DetectedProject {
                name: name.to_string(),
                data_dir,
            }));
        }
        if repo.is_some() && !project_names(&data_dir)?.is_empty() {
            // A nearer legacy workspace owns this subtree, even with a different name.
            break;
        }
    }
    Ok(None)
}

fn resolve_catalog_root(data_dir: &mut PathBuf, explicit: bool, cwd: &Path) -> anyhow::Result<()> {
    if !explicit && let Some(workspace) = discover_workspace(cwd, false)? {
        *data_dir = workspace.data_dir;
    }
    Ok(())
}

fn resolve_project_arg(
    project: &mut Option<String>,
    data_dir: &mut PathBuf,
    data_dir_explicit: bool,
    cwd: &Path,
) -> anyhow::Result<()> {
    if project.is_some() {
        return resolve_catalog_root(data_dir, data_dir_explicit, cwd);
    }
    let detected = detect_project(data_dir, data_dir_explicit, cwd)?;
    *project = Some(detected.name);
    *data_dir = detected.data_dir;
    Ok(())
}

fn shift_project_value<T>(
    project: &mut Option<String>,
    value: &mut Option<T>,
    value_name: &str,
    parse: impl FnOnce(String) -> anyhow::Result<T>,
) -> anyhow::Result<()> {
    if value.is_none() {
        let raw = project
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing required argument <{value_name}>"))?;
        *value = Some(parse(raw)?);
    }
    Ok(())
}

fn parse_omitted_id(value: String) -> anyhow::Result<u64> {
    value
        .parse::<u64>()
        .map_err(|e| anyhow::anyhow!("invalid value '{value}' for '<ID>': {e}"))
}

fn read_bounded_text(path: &str, max_bytes: usize) -> anyhow::Result<String> {
    use std::io::Read;
    let input: Box<dyn Read> = if path == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(path)?)
    };
    let mut text = String::new();
    input.take(max_bytes as u64 + 1).read_to_string(&mut text)?;
    Ok(text)
}

fn normalize_omitted_project_args(command: &mut Command) -> anyhow::Result<()> {
    match command {
        Command::Task { cmd } => match cmd {
            TaskCmd::Search { project, query, .. } => {
                shift_project_value(project, query, "QUERY", Ok)
            }
            TaskCmd::Create {
                project, subject, ..
            } => shift_project_value(project, subject, "SUBJECT", Ok),
            TaskCmd::Context { project, id, .. }
            | TaskCmd::ReviewPacket { project, id, .. }
            | TaskCmd::Conflicts { project, id, .. }
            | TaskCmd::Sources { project, id, .. }
            | TaskCmd::Update { project, id, .. }
            | TaskCmd::Get { project, id }
            | TaskCmd::Attach { project, id, .. }
            | TaskCmd::Review { project, id, .. }
            | TaskCmd::Approve { project, id, .. }
            | TaskCmd::Return { project, id, .. }
            | TaskCmd::Claim { project, id, .. }
            | TaskCmd::Release { project, id, .. }
            | TaskCmd::Heartbeat { project, id, .. } => {
                shift_project_value(project, id, "ID", parse_omitted_id)
            }
            TaskCmd::Attachments { cmd } => match cmd {
                AttachmentCmd::List { project, id } => {
                    shift_project_value(project, id, "ID", parse_omitted_id)
                }
                AttachmentCmd::Get { project, id, .. } => {
                    shift_project_value(project, id, "ID", parse_omitted_id)
                }
            },
            TaskCmd::Plan { project, file, .. }
            | TaskCmd::Jira { project, file, .. }
            | TaskCmd::Import { project, file, .. } => {
                shift_project_value(project, file, "FILE", Ok)
            }
            TaskCmd::Comment { cmd } => match cmd {
                CommentCmd::Add { project, id, .. } | CommentCmd::List { project, id, .. } => {
                    shift_project_value(project, id, "ID", parse_omitted_id)
                }
            },
            TaskCmd::RunCheck { .. }
            | TaskCmd::Workflow { .. }
            | TaskCmd::PlanReview { .. }
            | TaskCmd::List { .. }
            | TaskCmd::Export { .. }
            | TaskCmd::Next { .. }
            | TaskCmd::Wait { .. } => Ok(()),
        },
        Command::Journal { cmd } => match cmd {
            JournalCmd::Append { project, text, .. } => {
                shift_project_value(project, text, "TEXT", Ok)
            }
            JournalCmd::Read { .. } => Ok(()),
        },
        Command::Mcp { .. }
        | Command::Ui { .. }
        | Command::Project { .. }
        | Command::Agent { .. }
        | Command::Model { .. } => Ok(()),
    }
}

fn resolve_command_project(
    command: &mut Command,
    data_dir: &mut PathBuf,
    data_dir_explicit: bool,
    cwd: &Path,
) -> anyhow::Result<()> {
    normalize_omitted_project_args(command)?;
    let project = match command {
        Command::Task { cmd } => match cmd {
            TaskCmd::Search { project, .. }
            | TaskCmd::Context { project, .. }
            | TaskCmd::ReviewPacket { project, .. }
            | TaskCmd::Conflicts { project, .. }
            | TaskCmd::Sources { project, .. }
            | TaskCmd::RunCheck { project, .. }
            | TaskCmd::Workflow { project, .. }
            | TaskCmd::Create { project, .. }
            | TaskCmd::Update { project, .. }
            | TaskCmd::List { project, .. }
            | TaskCmd::Get { project, .. }
            | TaskCmd::Attach { project, .. }
            | TaskCmd::Review { project, .. }
            | TaskCmd::Approve { project, .. }
            | TaskCmd::Return { project, .. }
            | TaskCmd::Export { project, .. }
            | TaskCmd::Plan { project, .. }
            | TaskCmd::PlanReview { project, .. }
            | TaskCmd::Jira { project, .. }
            | TaskCmd::Import { project, .. }
            | TaskCmd::Claim { project, .. }
            | TaskCmd::Release { project, .. }
            | TaskCmd::Heartbeat { project, .. }
            | TaskCmd::Next { project, .. }
            | TaskCmd::Wait { project, .. } => project,
            TaskCmd::Attachments { cmd } => match cmd {
                AttachmentCmd::List { project, .. } | AttachmentCmd::Get { project, .. } => project,
            },
            TaskCmd::Comment { cmd } => match cmd {
                CommentCmd::Add { project, .. } | CommentCmd::List { project, .. } => project,
            },
        },
        Command::Agent { cmd } => match cmd {
            AgentCmd::Dispatch { .. }
            | AgentCmd::Station { .. }
            | AgentCmd::Brief { .. }
            | AgentCmd::Assist { .. }
            | AgentCmd::Oss { .. }
            | AgentCmd::Send { .. }
            | AgentCmd::Accounts { .. } => {
                return resolve_catalog_root(data_dir, data_dir_explicit, cwd);
            }
            AgentCmd::Team { project, .. }
            | AgentCmd::Budget { project, .. }
            | AgentCmd::Inbox { project, .. }
            | AgentCmd::Sync { project, .. }
            | AgentCmd::Stats { project }
            | AgentCmd::RecoverRuns { project, .. }
            | AgentCmd::RecoverReport { project, .. }
            | AgentCmd::Resume { project, .. }
            | AgentCmd::Work { project, .. }
            | AgentCmd::Register { project, .. }
            | AgentCmd::Heartbeat { project, .. }
            | AgentCmd::Drain { project, .. }
            | AgentCmd::Deregister { project, .. }
            | AgentCmd::List { project }
            | AgentCmd::Run { project, .. } => project,
        },
        Command::Journal { cmd } => match cmd {
            JournalCmd::Append { project, .. } | JournalCmd::Read { project, .. } => project,
        },
        Command::Mcp { .. } | Command::Ui { .. } | Command::Project { .. } => {
            return resolve_catalog_root(data_dir, data_dir_explicit, cwd);
        }
        Command::Model { .. } => return Ok(()),
    };
    resolve_project_arg(project, data_dir, data_dir_explicit, cwd)
}

fn load_model_config(explicit: Option<&Path>) -> anyhow::Result<(PathBuf, models::ModelConfig)> {
    let path = models::resolve_config_path(explicit)?;
    let config = models::ModelConfig::load(&path)?;
    Ok((path, config))
}

fn format_role_policy(role: &str, policy: &models::RolePolicy) -> String {
    let fallback = if policy.fallback_on.is_empty() {
        "-".to_string()
    } else {
        policy
            .fallback_on
            .iter()
            .map(|class| class.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{role}  {}  attempts={}  fallback={fallback}",
        policy.chain.join(" -> "),
        policy.max_attempts
    )
}

fn print_model_list(path: &Path, config: &models::ModelConfig, json: bool) {
    if json {
        let value = models::sanitized_json(config, path, |name| std::env::var(name).ok());
        println!(
            "{}",
            serde_json::to_string_pretty(&value).expect("serialize model summary")
        );
        return;
    }
    println!("config: {}", path.display());
    println!("providers:");
    for (provider_id, provider) in &config.providers {
        let key = match &provider.api_key_env {
            Some(env) => {
                let present = std::env::var(env)
                    .map(|value| !value.is_empty())
                    .unwrap_or(false);
                format!("env {env} ({})", if present { "set" } else { "missing" })
            }
            None => "no key".to_string(),
        };
        println!(
            "  {provider_id}  {}  {}  timeout={}s  {key}",
            provider.kind, provider.base_url, provider.timeout_s
        );
    }
    println!("models:");
    for (alias, model) in &config.models {
        let context = model
            .context
            .map(|value| format!(" ctx={value}"))
            .unwrap_or_default();
        println!(
            "  {alias}  [{}]  {}/{}{context}",
            model.tier, model.provider, model.model
        );
    }
    println!("roles:");
    for (role, policy) in &config.roles {
        println!("  {}", format_role_policy(role, policy));
    }
    println!("  {}", format_role_policy("defaults", &config.defaults));
}

fn print_model_resolve(config: &models::ModelConfig, role: &str, json: bool) -> anyhow::Result<()> {
    let chain = config.resolve(role)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&chain)?);
    } else {
        for (index, model) in chain.iter().enumerate() {
            println!(
                "{}. {} [{}] {}/{} {} (timeout={}s)",
                index + 1,
                model.alias,
                model.tier,
                model.provider_id,
                model.model,
                model.base_url,
                model.timeout_s
            );
        }
    }
    Ok(())
}

fn model_check(path: &Path, config: &models::ModelConfig, probe: bool) -> anyhow::Result<()> {
    let findings = models::missing_api_key_envs(config, |name| std::env::var(name).ok());
    if !findings.is_empty() {
        let details = findings
            .iter()
            .map(|finding| {
                format!(
                    "provider '{}': env '{}' is not set",
                    finding.provider, finding.env
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("model config '{}': {details}", path.display());
    }
    if probe {
        let mut failed = false;
        for (provider_id, provider) in &config.providers {
            let result = models::probe_url(&provider.base_url, provider.timeout_s.min(10));
            println!(
                "{provider_id}: {} ({})",
                if result.reachable {
                    "reachable"
                } else {
                    "unreachable"
                },
                result.detail
            );
            failed |= !result.reachable;
        }
        if failed {
            anyhow::bail!("one or more providers are unreachable");
        }
        return Ok(());
    }
    println!(
        "ok: {} ({} providers, {} models)",
        path.display(),
        config.providers.len(),
        config.models.len()
    );
    Ok(())
}

fn read_assist_request<T: serde::de::DeserializeOwned>() -> anyhow::Result<T> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(65537)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 65536, "assistant request too large");
    Ok(serde_json::from_slice(&bytes)?)
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let cwd = std::env::current_dir().map_err(|e| anyhow::anyhow!("read current dir: {e}"))?;
    run_with_cwd(cli, &cwd).await
}

async fn run_with_cwd(mut cli: Cli, cwd: &Path) -> anyhow::Result<()> {
    let cwd = std::path::absolute(cwd).map_err(|e| anyhow::anyhow!("resolve current dir: {e}"))?;
    let data_dir_explicit = cli.data_dir.is_some();
    let configured_data_dir = cli.data_dir.unwrap_or_else(|| PathBuf::from("data"));
    let mut data_dir = if configured_data_dir.is_absolute() {
        configured_data_dir
    } else {
        cwd.join(configured_data_dir)
    };
    resolve_command_project(&mut cli.command, &mut data_dir, data_dir_explicit, &cwd)?;
    let model_config = cli.model_config.clone();
    let mut store = Store::new(data_dir.clone());
    if let Some(binding) = cli.project_docs {
        store.bind_docs(&binding, &cwd)?;
    }
    match cli.command {
        Command::Mcp {
            dispatch_config,
            runner_project,
            runner_task,
            runner_agent,
            runner_role,
            runner_attempt,
        } => {
            let scope = match (
                runner_project,
                runner_task,
                runner_agent,
                runner_role,
                runner_attempt,
            ) {
                (None, None, None, None, None) => None,
                (Some(project), Some(task), Some(agent), Some(role), Some(attempt)) => Some(
                    store::RunnerScope::new(project, task, agent, role, attempt)?,
                ),
                _ => anyhow::bail!("incomplete runner scope"),
            };
            let manager = dispatch_config
                .map(|path| -> anyhow::Result<_> {
                    let config = dispatch::Config::load(&path)?;
                    Ok(store.bind_dispatch(config, scope.as_ref())?)
                })
                .transpose()?;
            mcp::serve_stdio(store, scope, manager).await?
        }
        Command::Ui {
            port,
            manager_config,
        } => {
            let manager = manager_config
                .as_deref()
                .map(|path| board_manager::Board::load(path, &data_dir))
                .transpose()?;
            ui::serve(store, port.unwrap_or(ui::DEFAULT_PORT), manager).await?;
        }
        Command::Model { cmd } => match cmd {
            ModelCmd::List { json } => {
                let (path, config) = load_model_config(model_config.as_deref())?;
                print_model_list(&path, &config, json);
            }
            ModelCmd::Resolve { role, json } => {
                let (_, config) = load_model_config(model_config.as_deref())?;
                print_model_resolve(&config, &role, json)?;
            }
            ModelCmd::Check { probe } => {
                let (path, config) = load_model_config(model_config.as_deref())?;
                model_check(&path, &config, probe)?;
            }
        },
        Command::Project { cmd } => match cmd {
            ProjectCmd::Bind {
                project,
                repo,
                artifacts,
            } => {
                let info = store.bind_workspace(&project, &cwd.join(repo), artifacts)?;
                println!("{}", serde_json::to_string_pretty(&info)?);
            }
            ProjectCmd::Unbind { project } => store.unbind_workspace(&project)?,
            ProjectCmd::Build { project, command } => {
                let info = store.project_build(&project, &command)?;
                println!("{}", serde_json::to_string_pretty(&info)?);
            }
            ProjectCmd::List => {
                let overview = store.workspace_overview(false)?;
                match overview.settings_error {
                    Some("invalid") => eprintln!(
                        "Invalid workspace settings. Run project primary --clear to back them up and reset the selection."
                    ),
                    Some(_) => eprintln!(
                        "Cannot read .taskcraft-workspace.json. Check the file and permissions."
                    ),
                    None => {
                        if let Some(name) = &overview.primary
                            && !overview
                                .projects
                                .iter()
                                .any(|p| p.primary && !p.unavailable)
                        {
                            eprintln!(
                                "Primary project '{name}' is unavailable. Select a different project explicitly."
                            );
                        }
                    }
                }
                for p in overview.projects {
                    let marker = if p.primary { " [primary]" } else { "" };
                    let health = if p.unavailable { " [unavailable]" } else { "" };
                    println!("{}  (created {}){marker}{health}", p.name, p.created_at);
                }
            }
            ProjectCmd::Primary { name, clear } => {
                if clear {
                    if let Some(backup) = store.clear_primary_project()? {
                        eprintln!(
                            "Saved invalid workspace settings to '{}'.",
                            backup.display()
                        );
                    }
                } else if let Some(name) = name {
                    if name.is_empty() {
                        anyhow::bail!("use --clear to unset the primary project");
                    }
                    let old = store.primary_project()?.unwrap_or_default();
                    store.set_primary_project(&name, &old)?;
                }
                println!(
                    "{}",
                    store.primary_project()?.as_deref().unwrap_or("(none)")
                );
            }
            ProjectCmd::Create {
                name,
                separate,
                primary,
            } => {
                let p = store.create_project_with_policy(&name, separate, primary)?;
                println!("created project '{}' at {}", p.name, p.created_at);
            }
        },
        Command::Task { cmd } => match cmd {
            TaskCmd::Create {
                project,
                subject,
                status,
                work_type,
                priority,
                description,
                owner,
                blocked_by,
                parent,
                repeat,
                repeat_anchor,
            } => {
                let blocked_by = blocked_by.as_deref().map(parse_blocked_by).transpose()?;
                // #91/D1: `--repeat`/`--repeat-anchor` валидируются ДО создания задачи, иначе
                // опечатка в правиле оставляла бы полу-созданную таску без периодичности.
                let rule = repeat_rule(repeat.as_deref(), repeat_anchor.as_deref())?;
                let mut v = store.task_create_with_parent(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    subject
                        .as_deref()
                        .expect("subject normalized before dispatch"),
                    description.as_deref().unwrap_or(""),
                    status.as_deref(),
                    priority.as_deref(),
                    owner,
                    blocked_by,
                    work_type.as_deref(),
                    parent,
                )?;
                if let Some(rule) = rule {
                    v = store.task_set_repeat(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        v.task.id,
                        rule,
                    )?;
                }
                print_task_full(&v);
            }
            TaskCmd::Update {
                project,
                id,
                subject,
                description,
                result,
                status,
                work_type,
                priority,
                owner,
                blocked_by,
                repeat,
                repeat_anchor,
                reviewer,
            } => {
                // --owner "" unassigns; absent flag leaves owner unchanged.
                let owner = owner.map(|o| if o.is_empty() { None } else { Some(o) });
                // #85: same rule for the reviewer (absent = unchanged, "" = clear).
                let reviewer = reviewer.map(|r| if r.is_empty() { None } else { Some(r) });
                let blocked_by = blocked_by.as_deref().map(parse_blocked_by).transpose()?;
                let project_name = project
                    .as_deref()
                    .expect("project resolved before dispatch")
                    .to_string();
                let task_id = id.expect("id normalized before dispatch");
                // #80: the rule is applied BEFORE the status change, so a command that sets
                // `--repeat 7d --status completed` closes a recurring cycle with the new rule.
                if let Some(rule) = repeat_rule(repeat.as_deref(), repeat_anchor.as_deref())? {
                    store.task_set_repeat(&project_name, task_id, rule)?;
                }
                let v = store.task_update_with_reviewer(
                    &project_name,
                    task_id,
                    subject.as_deref(),
                    description.as_deref(),
                    result.as_deref(),
                    status.as_deref(),
                    priority.as_deref(),
                    owner,
                    blocked_by,
                    work_type.as_deref(),
                    reviewer,
                )?;
                print_task_full(&v);
            }
            TaskCmd::List {
                project,
                status,
                owner,
                priority,
                recurring,
                markdown,
            } => {
                let mut views = store.task_list(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    status.as_deref(),
                    owner.as_deref(),
                    priority.as_deref(),
                )?;
                // #80: `--recurring` narrows the list to tasks that will spawn the next instance.
                if recurring {
                    views.retain(|v| v.task.repeat.is_some());
                }
                if markdown {
                    print!(
                        "{}",
                        export::render_checklist(
                            project
                                .as_deref()
                                .expect("project resolved before dispatch"),
                            &views
                        )
                    );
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
                let views = store.task_export(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &status,
                )?;
                print!(
                    "{}",
                    export::render_checklist(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        &views
                    )
                );
            }
            TaskCmd::Search {
                project,
                query,
                filters,
                json,
            } => {
                let page = store.task_search(&project.unwrap(), &query.unwrap(), &filters)?;
                println!(
                    "{}",
                    if json {
                        serde_json::to_string(&page)?
                    } else {
                        page.render()
                    }
                );
            }
            TaskCmd::Sources {
                project,
                id,
                add,
                remove,
                source,
                comment_id,
                focus,
                note,
                revision,
                agent,
                session,
                attempt,
            } => {
                use store::knowledge::{SourceEdit, SourceInput};
                if comment_id.is_some() && add.len() != 1 {
                    anyhow::bail!("--comment-id requires exactly one --add task");
                }
                let worker = agent.map(|agent| store::Worker {
                    agent,
                    session: session.unwrap(),
                    attempt: attempt.unwrap(),
                });
                let add = add
                    .into_iter()
                    .map(|id| SourceInput {
                        id,
                        comment_id,
                        source: source.clone(),
                        focus: focus.clone().unwrap_or_default(),
                        note: note.clone().unwrap_or_default(),
                    })
                    .collect();
                let sources = store.task_sources(
                    &project.unwrap(),
                    id.unwrap(),
                    SourceEdit {
                        add,
                        remove,
                        revision,
                    },
                    worker.as_ref(),
                )?;
                println!("{}", serde_json::to_string(&sources)?);
            }
            TaskCmd::Conflicts {
                project,
                id,
                include,
                limit,
            } => {
                let view = store.task_conflicts(&project.unwrap(), id.unwrap(), &include, limit)?;
                println!("{}", serde_json::to_string_pretty(&view)?);
            }
            TaskCmd::ReviewPacket {
                project,
                id,
                max_chars,
                json,
            } => {
                let packet = store.review_packet(&project.unwrap(), id.unwrap(), max_chars)?;
                if json {
                    println!("{}", serde_json::to_string(&packet)?);
                } else {
                    println!("{}", packet.text);
                    if packet.truncated {
                        eprintln!("Пакет сокращён. Проверьте первичные источники.");
                    }
                    for warning in packet.warnings {
                        eprintln!("! {warning}");
                    }
                }
            }
            TaskCmd::Context {
                project,
                id,
                max_chars,
                focus,
                include,
                picks,
                json,
            } => {
                let context = store.collect_context(store::knowledge::ContextRequest {
                    project: project.unwrap(),
                    id: id.unwrap(),
                    max_chars,
                    focus,
                    include,
                    picks,
                })?;
                if json {
                    println!("{}", serde_json::to_string(&context)?);
                } else {
                    println!("{}", context.text);
                    if context.truncated {
                        eprintln!(
                            "Контекст сокращён. Увеличьте --max-chars или откройте исходную задачу."
                        );
                    }
                    for warning in context.warnings {
                        eprintln!("! {warning}");
                    }
                }
            }
            TaskCmd::Get { project, id } => {
                print_task_full(
                    &store.task_get(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        id.expect("id normalized before dispatch"),
                    )?,
                );
            }
            TaskCmd::Attach {
                project,
                id,
                file,
                text,
                caption,
                kind,
                author,
            } => {
                let view = store.task_attach(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    id.expect("id normalized before dispatch"),
                    Path::new(&file),
                    text.as_deref().map(Path::new),
                    caption.as_deref().unwrap_or_default(),
                    kind.as_deref(),
                    author.as_deref(),
                )?;
                print!("{}", format_attachment(&view));
                print_attachment_text(&view);
            }
            TaskCmd::Attachments { cmd } => match cmd {
                AttachmentCmd::List { project, id } => {
                    let views = store.task_attachments(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        id.expect("id normalized before dispatch"),
                    )?;
                    println!("attachments: {}", views.len());
                    for (index, view) in views.iter().enumerate() {
                        println!();
                        println!("#{}", index + 1);
                        print!("{}", format_attachment(view));
                    }
                }
                AttachmentCmd::Get {
                    project,
                    id,
                    file,
                    full,
                } => {
                    let view = store.attachment_read(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        id.expect("id normalized before dispatch"),
                        &file,
                        full,
                    )?;
                    print!("{}", format_attachment(&view));
                    print_attachment_text(&view);
                }
            },
            TaskCmd::Review { project, id, agent } => {
                let v = store.task_review_request(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    id.expect("id normalized before dispatch"),
                    agent.as_deref().unwrap_or(DEFAULT_REVIEW_ACTOR),
                )?;
                print_task_full(&v);
            }
            TaskCmd::Approve {
                project,
                id,
                to,
                agent,
            } => {
                let v = store.task_review_approve(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    id.expect("id normalized before dispatch"),
                    agent.as_deref().unwrap_or(DEFAULT_REVIEW_ACTOR),
                    to.as_deref(),
                )?;
                print_task_full(&v);
            }
            TaskCmd::Return {
                project,
                id,
                reason,
                agent,
                role,
            } => {
                let v = store.task_review_return(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    id.expect("id normalized before dispatch"),
                    agent.as_deref().unwrap_or(DEFAULT_REVIEW_ACTOR),
                    role.as_deref().unwrap_or(DEFAULT_REVIEW_ACTOR),
                    &reason,
                )?;
                print_task_full(&v);
            }
            TaskCmd::PlanReview { project, parent } => {
                let project = project
                    .as_deref()
                    .expect("project resolved before dispatch");
                let review = store.plan_review(project, parent)?;
                println!("{}", serde_json::to_string_pretty(&review)?);
            }
            TaskCmd::Plan {
                project,
                file,
                parent,
                verify,
                apply,
            } => {
                let path = file.expect("file normalized before dispatch");
                let text = read_bounded_text(&path, store::plan::MAX_TEXT_BYTES)?;
                let plan = store.task_plan(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    parent,
                    store::plan::PlanInput {
                        text,
                        verify,
                        apply,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&plan)?);
            }
            TaskCmd::Jira {
                project,
                file,
                site,
                apply,
            } => {
                let path = file.expect("file normalized before dispatch");
                let text = read_bounded_text(&path, store::jira::MAX_TEXT_BYTES)?;
                let project = project
                    .as_deref()
                    .expect("project resolved before dispatch");
                let applied = apply.is_some();
                let plan = store.jira_import(
                    project,
                    store::jira::JiraImport {
                        base_url: site,
                        text,
                        apply,
                    },
                )?;
                if let Some(warning) = &plan.journal_warning {
                    eprintln!("{warning}");
                }
                let mut output = serde_json::json!(plan);
                output["project"] = serde_json::json!(project);
                output["applied"] = serde_json::json!(applied);
                println!("{}", serde_json::to_string_pretty(&output)?);
            }
            TaskCmd::Import {
                project,
                file,
                status,
                work_type,
                owner,
                author,
                dry_run,
                no_skip_duplicates,
            } => {
                let file = file.expect("file normalized before dispatch");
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
                let report = store.task_import_with_work_type(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &items,
                    status.as_deref(),
                    owner,
                    author.as_deref(),
                    !no_skip_duplicates,
                    dry_run,
                    work_type.as_deref(),
                )?;
                print_import_report(&report);
            }
            TaskCmd::RunCheck {
                project,
                id,
                mut worker,
                revision,
                command,
            } => {
                let project = project.as_deref().expect("project resolved");
                if worker.session == "@local" {
                    worker.session = store.local_registration(project, &worker.agent)?.session_id;
                }
                let binding = store.binding(project)?;
                let _permit = store.wait_station(
                    project,
                    Some(id),
                    "check",
                    binding.as_ref().map_or(cwd.as_path(), |b| b.root.as_path()),
                    || Ok(()),
                )?;
                let candidate = store.check_candidate(project, id, &worker, &revision)?;
                let started = std::time::Instant::now();
                let (observed, exit_code) = run_check_command(&command, candidate.root())?;
                let candidate = candidate.timed(started.elapsed());
                let report = store::Report {
                    revision,
                    check: serde_json::to_string(&command)?,
                    observed,
                    exit_code,
                };
                let view = store.record_local_check(project, id, worker, report, candidate)?;
                print_task_full(&view);
                anyhow::ensure!(
                    view.task.status == store::Status::Completed,
                    "check failed; task queued for development"
                );
            }
            TaskCmd::Workflow {
                project,
                id,
                mut action,
            } => {
                use store::WorkflowAction::*;
                match &mut action {
                    Checkpoint { worker, .. }
                    | Renew { worker }
                    | Release { worker }
                    | Submit { worker, .. }
                    | Verify { worker, .. }
                    | Reject { worker, .. }
                        if worker.session == "@local" =>
                    {
                        worker.session = store
                            .local_registration(project.as_deref().unwrap(), &worker.agent)?
                            .session_id;
                    }
                    _ => {}
                }
                let view = store.task_workflow(
                    project.as_deref().expect("project resolved"),
                    id,
                    action,
                )?;
                print_task_full(&view);
            }
            TaskCmd::Claim {
                project,
                id,
                agent,
                require_owner,
                lease_ttl,
                mut session_id,
            } => {
                if session_id.as_deref() == Some("@local") {
                    session_id = Some(
                        store
                            .local_registration(project.as_deref().unwrap(), &agent)?
                            .session_id,
                    );
                }
                print_task_full(
                    &store.task_claim_with_session(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        id.expect("id normalized before dispatch"),
                        &agent,
                        require_owner,
                        lease_ttl,
                        session_id.as_deref(),
                    )?,
                );
            }
            TaskCmd::Release {
                project,
                id,
                agent,
                force,
            } => {
                print_task_full(
                    &store.task_release(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        id.expect("id normalized before dispatch"),
                        &agent,
                        force,
                    )?,
                );
            }
            TaskCmd::Heartbeat { project, id, agent } => {
                print_task_full(
                    &store.task_heartbeat(
                        project
                            .as_deref()
                            .expect("project resolved before dispatch"),
                        id.expect("id normalized before dispatch"),
                        &agent,
                    )?,
                );
            }
            TaskCmd::Next {
                project,
                agent,
                role,
                session_id,
                require_owner,
            } => {
                // "No work" is not an error: empty stdout and exit 0 (bus-spec §5.2).
                if let Some(v) = store.task_next_with_session(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &agent,
                    role.as_deref(),
                    require_owner,
                    session_id.as_deref(),
                )? {
                    print_task_full(&v);
                }
            }
            TaskCmd::Wait {
                project,
                agent,
                timeout_ms,
                poll_ms,
                session_id,
            } => {
                let timeout_ms = timeout_ms.unwrap_or(30000);
                let poll_ms = poll_ms.unwrap_or(200);
                match store.task_wait_with_session(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &agent,
                    timeout_ms,
                    poll_ms,
                    session_id.as_deref(),
                )? {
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
                    local,
                    mut options,
                } => {
                    let project = project
                        .as_deref()
                        .expect("project resolved before dispatch");
                    if local {
                        options.session =
                            Some(store.local_registration(project, &author)?.session_id);
                    }
                    let c = store.comment_post(
                        project,
                        id.expect("id normalized before dispatch"),
                        &author,
                        &role,
                        &text,
                        options,
                    )?;
                    println!("added comment #{} at {}", c.id, c.created_at);
                }
                CommentCmd::List {
                    project,
                    id,
                    limit,
                    after_id,
                    recipient,
                    wait_ms,
                    json,
                } => {
                    let v = store
                        .read_comment_feed(
                            project
                                .as_deref()
                                .expect("project resolved before dispatch"),
                            id.expect("id normalized before dispatch"),
                            after_id,
                            limit,
                            recipient.as_deref(),
                            wait_ms.unwrap_or_default(),
                        )
                        .await?;
                    if json {
                        println!("{}", serde_json::to_string(&v)?);
                        return Ok(());
                    }
                    for c in &v.comments {
                        println!(
                            "[{}] {} {} ({}){}{}: {}",
                            c.id,
                            c.created_at,
                            c.author,
                            c.role,
                            c.meta
                                .recipient
                                .as_ref()
                                .map(|n| format!(" → {n}"))
                                .unwrap_or_default(),
                            c.meta
                                .reply_to
                                .map(|n| format!(" ↩ №{n}"))
                                .unwrap_or_default(),
                            c.text
                        );
                    }
                    if let Some(cursor) = v.after_id {
                        println!("after_id={cursor}");
                    }
                }
            },
        },
        Command::Agent { cmd } => match cmd {
            AgentCmd::Stats { project } => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&store.team_stats(&project.unwrap())?)?
                );
            }
            AgentCmd::RecoverRuns { project, request } => {
                let view = store.recover_runs(&project.unwrap(), request)?;
                println!("{}", serde_json::to_string_pretty(&view)?);
            }
            AgentCmd::RecoverReport { project, review } => {
                let view = store.recover_report(&project.unwrap(), review)?;
                println!("{}", serde_json::to_string_pretty(&view)?);
            }
            AgentCmd::Budget {
                project,
                limit_microusd,
                disable,
                action,
            } => {
                let project = project.unwrap();
                let view = match action {
                    Some(BudgetCmd::Reconcile {
                        id,
                        attempt,
                        verified,
                        event_id,
                        cost_microusd,
                        input_tokens,
                        output_tokens,
                        provider_requests,
                        classifier_requests,
                        ..
                    }) => {
                        if limit_microusd.is_some() || disable {
                            anyhow::bail!("change the limit and reconcile a call separately");
                        }
                        store.reconcile_budget(
                            &project,
                            id,
                            attempt,
                            verified,
                            &event_id,
                            cost_microusd.map(|cost_microusd| {
                                store::team::budget::ProviderReceipt {
                                    cost_microusd,
                                    tokens: input_tokens.zip(output_tokens),
                                    requests: provider_requests
                                        .map(|total| (total, classifier_requests)),
                                }
                            }),
                        )?
                    }
                    None if limit_microusd.is_some() || disable => {
                        store.set_team_budget(&project, limit_microusd)?
                    }
                    None => store.team_budget(&project)?,
                };
                println!("{}", serde_json::to_string_pretty(&view)?);
            }
            AgentCmd::Team {
                project,
                id,
                brief,
                risks,
                since,
                timeline,
                before,
                critical_path,
                max_chars,
                json,
            } => {
                let project = project.unwrap();
                let view = if risks {
                    store.team_risks(&project, max_chars.unwrap_or(6000), since)?
                } else if critical_path {
                    store.critical_path(&project, id)?
                } else if timeline {
                    store.team_timeline_page(&project, id, before.as_deref())?
                } else {
                    store.team_view(&project, id, brief.then_some(max_chars.unwrap_or(6000)))?
                };
                if (brief || risks) && !json {
                    println!("{}", view["text"].as_str().expect("project brief text"));
                } else {
                    println!("{}", serde_json::to_string_pretty(&view)?);
                }
            }
            AgentCmd::Resume {
                project,
                agent,
                id,
                attempt,
                apply,
            } => {
                let project = project.unwrap();
                if apply {
                    let receipt = store.resume_attempt(
                        &project,
                        &agent.unwrap(),
                        id.unwrap(),
                        attempt.unwrap(),
                        None,
                        None,
                    )?;
                    println!("{}", serde_json::to_string(&receipt)?);
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&store.resume_preview(
                            &project,
                            agent.as_deref(),
                            id
                        )?)?
                    );
                }
            }
            AgentCmd::Sync {
                project,
                agent,
                session,
                local: _,
                limit,
            } => {
                let project = project.unwrap();
                let summary = match session {
                    Some(session) => store.agent_sync(store::team::SyncRequest {
                        project,
                        agent,
                        session,
                        limit,
                    }),
                    None => store.agent_sync_local(&project, &agent, limit),
                }?;
                println!("{}", serde_json::to_string_pretty(&summary)?);
            }
            AgentCmd::Inbox {
                project,
                agent,
                session,
                local,
                ack,
                requests_after,
                limit,
                wait_ms,
            } => {
                let project = project.unwrap();
                let session = if local {
                    store.local_registration(&project, &agent)?.session_id
                } else {
                    session.unwrap()
                };
                let page = store
                    .agent_inbox(store::team::InboxRequest {
                        project,
                        agent,
                        session,
                        ack,
                        requests_after,
                        limit,
                        wait_ms,
                    })
                    .await?;
                println!("{}", serde_json::to_string_pretty(&page)?);
            }
            AgentCmd::Work {
                project,
                agent,
                session,
                local,
                inbox,
                action,
            } => {
                let project = project.unwrap();
                let session = if local {
                    store.local_registration(&project, &agent)?.session_id
                } else {
                    session.unwrap()
                };
                let receipt = store.work_with_inbox(&project, &agent, &session, action, inbox)?;
                println!("{}", serde_json::to_string(&receipt)?);
            }
            AgentCmd::Register {
                project,
                agent_id,
                session_id,
                roles,
                capabilities,
                lease_ttl,
            } => {
                let agent = store.agent_register(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &agent_id,
                    session_id.as_deref(),
                    roles,
                    capabilities,
                    lease_ttl,
                )?;
                store.remember_local(project.as_deref().unwrap(), &agent)?;
                print_agent(&agent);
            }
            AgentCmd::Heartbeat {
                project,
                agent_id,
                session_id,
                capabilities,
                lease_ttl,
            } => {
                let agent = store.agent_heartbeat(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &agent_id,
                    &session_id,
                    capabilities,
                    lease_ttl,
                )?;
                print_agent(&agent);
            }
            AgentCmd::Drain {
                project,
                agent_id,
                session_id,
            } => {
                let agent = store.agent_drain(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &agent_id,
                    &session_id,
                )?;
                print_agent(&agent);
            }
            AgentCmd::Deregister {
                project,
                agent_id,
                session_id,
            } => {
                let agent = store.agent_deregister(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    &agent_id,
                    &session_id,
                )?;
                println!(
                    "deregistered agent '{}' session {}",
                    agent.agent_id, agent.session_id
                );
            }
            AgentCmd::List { project } => {
                for agent in store.agent_list(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                )? {
                    print_agent(&agent);
                }
            }
            AgentCmd::Accounts {
                settle,
                cost_microusd,
            } => {
                let view = if let Some(token) = settle {
                    store.settle_account(&token, cost_microusd.expect("clap requires cost"))?
                } else {
                    store.account_status()?
                };
                println!("{}", serde_json::to_string_pretty(&view)?);
            }
            AgentCmd::Assist { project, id } => {
                let v = store.assist(&project, id, read_assist_request()?)?;
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
            AgentCmd::Oss {
                project,
                id,
                confirm,
                summarize,
            } => {
                let v = store.oss(
                    &project,
                    id,
                    read_assist_request()?,
                    confirm.as_deref(),
                    summarize,
                )?;
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
            AgentCmd::Send {
                project,
                id,
                confirm,
                client,
            } => {
                let v =
                    store.send_advice(&project, id, read_assist_request()?, &confirm, &client)?;
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
            AgentCmd::Brief {
                project,
                id,
                expect,
            } => {
                let packet = store.brief(&project, id, expect.as_deref())?;
                println!("{}", serde_json::to_string_pretty(&packet)?);
            }
            AgentCmd::Station {
                pause,
                resume,
                workdir,
            } => {
                let paused = (pause || resume).then_some(pause);
                let status = store.station_status(workdir.as_deref().unwrap_or(&cwd), paused)?;
                println!("{}", serde_json::to_string_pretty(&status)?);
            }
            AgentCmd::Dispatch {
                config,
                once,
                check,
                status,
            } => {
                dispatch::serve(store, &data_dir, &config, once, check, status)?;
            }
            AgentCmd::Run {
                project,
                role,
                agent_id,
                task,
                plan,
                deadline_secs,
                max_tasks,
                qwen_bin,
                client,
                dispatch_config,
                approval_mode,
                strict_report,
                stream_recovery,
                workdir,
                once,
                dry_run,
                require_owner,
                any_owner,
                balanced,
                accept_offers,
                capabilities,
                handoff_to,
                max_handoffs,
                verify_output,
                resume_attempt,
                reserve_microusd,
                lease_ttl,
                registration_ttl,
            } => {
                let project = project
                    .as_deref()
                    .expect("project resolved before dispatch")
                    .to_string();
                let agent_id =
                    agent_id.unwrap_or_else(|| format!("run-{role}-{}", std::process::id()));
                let opts = runner::RunOptions {
                    project,
                    role,
                    agent_id,
                    task_id: task,
                    task_plan: deadline_secs
                        .map(|secs| runner::TaskPlan::new(plan, secs, max_tasks))
                        .transpose()?,
                    model_config: model_config.clone(),
                    qwen_bin: qwen_bin.unwrap_or_else(|| PathBuf::from("qwen")),
                    client,
                    dispatch_config,
                    ticket: None,
                    board_run: None,
                    approval_mode,
                    strict_report,
                    stream_recovery,
                    workdir: workdir.unwrap_or_else(|| cwd.to_path_buf()),
                    once,
                    dry_run,
                    require_owner: require_owner || !any_owner,
                    balanced,
                    accept_offers,
                    capabilities,
                    handoff_to,
                    max_handoffs,
                    verify_output,
                    resume_attempt,
                    reserve_microusd,
                    lease_ttl: lease_ttl.unwrap_or(runner::DEFAULT_LEASE_TTL_SECS),
                    registration_ttl: registration_ttl
                        .unwrap_or(runner::DEFAULT_REGISTRATION_TTL_SECS),
                    idle_timeout: runner::DEFAULT_IDLE_TIMEOUT,
                    poll_interval: runner::DEFAULT_POLL_INTERVAL,
                    heartbeat_interval: None,
                    trace_dir: None,
                };
                runner::run(store, &data_dir, opts)?;
            }
        },
        Command::Journal { cmd } => match cmd {
            JournalCmd::Append {
                project,
                text,
                author,
            } => {
                let e = store.journal_append(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    text.as_deref().expect("text normalized before dispatch"),
                    author.as_deref(),
                )?;
                println!("appended entry at {}", e.ts);
            }
            JournalCmd::Read { project, limit } => {
                for e in store.journal_read(
                    project
                        .as_deref()
                        .expect("project resolved before dispatch"),
                    limit,
                )? {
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

    // Test commands run in parallel. Disable inherited options on this parser
    // only, keeping explicit flags and the production parser unchanged.
    fn test_command() -> clap::Command {
        use clap::CommandFactory;
        Cli::command().mut_args(|arg| arg.env(None))
    }

    fn parse_test_cli<I, T>(args: I) -> Result<Cli, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        use clap::FromArgMatches;
        let mut matches = test_command().try_get_matches_from(args)?;
        Cli::from_arg_matches_mut(&mut matches)
    }

    #[test]
    fn budget_reconcile_requires_a_complete_priced_token_pair() {
        let parse = |suffix: &str| {
            let args = "taskcraft-cli agent budget p reconcile --id 1 --attempt 1 --event-id a";
            parse_test_cli(args.split_whitespace().chain(suffix.split_whitespace()))
        };
        for valid in [
            "--not-started",
            "--cost-microusd 0",
            "--cost-microusd 0 --input-tokens 0 --output-tokens 0",
        ] {
            parse(valid).unwrap();
        }
        for invalid in [
            "--input-tokens 0 --output-tokens 1",
            "--cost-microusd 0 --input-tokens 1",
            "--cost-microusd 0 --output-tokens 1",
            "--not-started --input-tokens 0 --output-tokens 0",
            "--not-started --input-tokens 1",
            "--not-started --output-tokens 1",
            "--not-started --cost-microusd 0 --input-tokens 0 --output-tokens 0",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
    }

    fn view(human_accepted: bool) -> TaskView {
        TaskView {
            jira: None,
            parent: None,
            task: Task {
                id: 7,
                project: "p".into(),
                subject: "t".into(),
                description: String::new(),
                result: String::new(),
                attachments: Vec::new(),
                status: Status::Completed,
                work_type: store::WorkType::General,
                priority: Priority::Medium,
                human_accepted,
                owner: None,
                reviewer: None,
                claimed_by: None,
                claimed_at: None,
                workflow: None,
                lease_until: None,
                repeat: None,
                recurring_from: None,
                pr_watch: None,
                blocked_by: vec![],
                created_at: "2026-11-29T12:00:00Z".into(),
                updated_at: "2026-11-29T12:00:00Z".into(),
            },
            blocks: vec![],
            attachments: vec![],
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
        let mut cmd = test_command();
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
        let mut cmd = test_command();
        let mut texts = vec![cmd.render_help().to_string()];
        for sub in ["ui", "task", "project", "journal", "mcp", "agent", "model"] {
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

    #[test]
    fn mcp_accepts_only_a_complete_runner_profile_or_no_profile() {
        let args = [
            "--runner-project",
            "-p",
            "--runner-task",
            "1",
            "--runner-agent",
            "-bot",
            "--runner-role",
            "analyst",
            "--runner-attempt",
            "2",
        ];
        let parse = |args: &[&str]| {
            parse_test_cli(
                ["taskcraft-cli", "mcp"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        assert!(parse(&[]).is_ok());
        assert!(parse(&args).is_ok());
        for i in (0..args.len()).step_by(2) {
            let mut partial = args.to_vec();
            partial.drain(i..i + 2);
            assert!(parse(&partial).is_err(), "{partial:?}");
        }
        for index in [3, 9] {
            let mut invalid = args;
            invalid[index] = "0";
            assert!(parse(&invalid).is_err());
        }
    }

    #[test]
    fn cli_parses_model_subcommands() {
        let cli = parse_test_cli([
            "taskcraft-cli",
            "--model-config",
            "cfg.json",
            "model",
            "resolve",
            "developer",
            "--json",
        ])
        .unwrap();
        assert_eq!(
            cli.model_config.as_deref(),
            Some(std::path::Path::new("cfg.json"))
        );
        match cli.command {
            Command::Model {
                cmd: ModelCmd::Resolve { role, json },
            } => {
                assert_eq!(role, "developer");
                assert!(json);
            }
            _ => panic!("expected model resolve"),
        }

        let cli = parse_test_cli(["taskcraft-cli", "model", "check"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Model {
                cmd: ModelCmd::Check { .. }
            }
        ));
    }

    fn normalized_project_operand(args: &[&str]) -> (Option<String>, Option<String>) {
        let mut cli = parse_test_cli(args.iter()).unwrap();
        normalize_omitted_project_args(&mut cli.command).unwrap();
        match &cli.command {
            Command::Task { cmd } => match cmd {
                TaskCmd::Create {
                    project, subject, ..
                } => (project.clone(), subject.clone()),
                TaskCmd::Search { project, query, .. } => (project.clone(), query.clone()),
                TaskCmd::Context { project, id, .. }
                | TaskCmd::ReviewPacket { project, id, .. }
                | TaskCmd::Conflicts { project, id, .. }
                | TaskCmd::Sources { project, id, .. }
                | TaskCmd::Update { project, id, .. }
                | TaskCmd::Get { project, id }
                | TaskCmd::Attach { project, id, .. }
                | TaskCmd::Review { project, id, .. }
                | TaskCmd::Approve { project, id, .. }
                | TaskCmd::Return { project, id, .. }
                | TaskCmd::Claim { project, id, .. }
                | TaskCmd::Release { project, id, .. }
                | TaskCmd::Heartbeat { project, id, .. } => {
                    (project.clone(), id.map(|id| id.to_string()))
                }
                TaskCmd::Attachments { cmd } => match cmd {
                    AttachmentCmd::List { project, id }
                    | AttachmentCmd::Get { project, id, .. } => {
                        (project.clone(), id.map(|id| id.to_string()))
                    }
                },
                TaskCmd::RunCheck { project, id, .. } | TaskCmd::Workflow { project, id, .. } => {
                    (project.clone(), Some(id.to_string()))
                }
                TaskCmd::List { project, .. }
                | TaskCmd::Export { project, .. }
                | TaskCmd::PlanReview { project, .. }
                | TaskCmd::Next { project, .. }
                | TaskCmd::Wait { project, .. } => (project.clone(), None),
                TaskCmd::Plan { project, file, .. }
                | TaskCmd::Jira { project, file, .. }
                | TaskCmd::Import { project, file, .. } => (project.clone(), file.clone()),
                TaskCmd::Comment { cmd } => match cmd {
                    CommentCmd::Add { project, id, .. } | CommentCmd::List { project, id, .. } => {
                        (project.clone(), id.map(|id| id.to_string()))
                    }
                },
            },
            Command::Journal { cmd } => match cmd {
                JournalCmd::Append { project, text, .. } => (project.clone(), text.clone()),
                JournalCmd::Read { project, .. } => (project.clone(), None),
            },
            Command::Mcp { .. }
            | Command::Ui { .. }
            | Command::Project { .. }
            | Command::Agent { .. }
            | Command::Model { .. } => unreachable!(),
        }
    }

    #[test]
    fn cli_accepts_explicit_and_omitted_project() {
        let cases: &[(&[&str], Option<&str>, Option<&str>)] = &[
            (
                &["taskcraft-cli", "task", "plan-review", "p", "--parent", "1"],
                Some("p"),
                None,
            ),
            (
                &["taskcraft-cli", "task", "plan-review", "--parent", "1"],
                None,
                None,
            ),
            (
                &["taskcraft-cli", "task", "create", "p", "subject"],
                Some("p"),
                Some("subject"),
            ),
            (
                &["taskcraft-cli", "task", "create", "subject"],
                None,
                Some("subject"),
            ),
            (
                &["taskcraft-cli", "task", "update", "p", "1"],
                Some("p"),
                Some("1"),
            ),
            (&["taskcraft-cli", "task", "update", "1"], None, Some("1")),
            (
                &["taskcraft-cli", "task", "get", "p", "1"],
                Some("p"),
                Some("1"),
            ),
            (&["taskcraft-cli", "task", "get", "1"], None, Some("1")),
            (&["taskcraft-cli", "task", "list", "p"], Some("p"), None),
            (&["taskcraft-cli", "task", "list"], None, None),
            (
                &["taskcraft-cli", "task", "export", "p", "--markdown"],
                Some("p"),
                None,
            ),
            (
                &["taskcraft-cli", "task", "export", "--markdown"],
                None,
                None,
            ),
            (
                &["taskcraft-cli", "task", "import", "p", "tasks.md"],
                Some("p"),
                Some("tasks.md"),
            ),
            (
                &["taskcraft-cli", "task", "import", "tasks.md"],
                None,
                Some("tasks.md"),
            ),
            (
                &["taskcraft-cli", "task", "claim", "p", "1", "--agent", "a"],
                Some("p"),
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "claim", "1", "--agent", "a"],
                None,
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "release", "p", "1", "--agent", "a"],
                Some("p"),
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "release", "1", "--agent", "a"],
                None,
                Some("1"),
            ),
            (
                &[
                    "taskcraft-cli",
                    "task",
                    "heartbeat",
                    "p",
                    "1",
                    "--agent",
                    "a",
                ],
                Some("p"),
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "heartbeat", "1", "--agent", "a"],
                None,
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "next", "p", "--agent", "a"],
                Some("p"),
                None,
            ),
            (
                &["taskcraft-cli", "task", "next", "--agent", "a"],
                None,
                None,
            ),
            (
                &["taskcraft-cli", "task", "wait", "p", "--agent", "a"],
                Some("p"),
                None,
            ),
            (
                &["taskcraft-cli", "task", "wait", "--agent", "a"],
                None,
                None,
            ),
            (
                &[
                    "taskcraft-cli",
                    "task",
                    "comment",
                    "add",
                    "p",
                    "1",
                    "--author",
                    "a",
                    "--role",
                    "agent",
                    "--text",
                    "text",
                ],
                Some("p"),
                Some("1"),
            ),
            (
                &[
                    "taskcraft-cli",
                    "task",
                    "comment",
                    "add",
                    "1",
                    "--author",
                    "a",
                    "--role",
                    "agent",
                    "--text",
                    "text",
                ],
                None,
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "comment", "list", "p", "1"],
                Some("p"),
                Some("1"),
            ),
            (
                &["taskcraft-cli", "task", "comment", "list", "1"],
                None,
                Some("1"),
            ),
            (
                &["taskcraft-cli", "journal", "append", "p", "text"],
                Some("p"),
                Some("text"),
            ),
            (
                &["taskcraft-cli", "journal", "append", "text"],
                None,
                Some("text"),
            ),
            (&["taskcraft-cli", "journal", "read", "p"], Some("p"), None),
            (&["taskcraft-cli", "journal", "read"], None, None),
        ];
        for (args, project, operand) in cases {
            let actual = normalized_project_operand(args);
            assert_eq!(actual.0.as_deref(), *project, "project for {args:?}");
            assert_eq!(actual.1.as_deref(), *operand, "operand for {args:?}");
        }
        for args in [
            &["taskcraft-cli", "task", "create"][..],
            &["taskcraft-cli", "task", "get"][..],
            &["taskcraft-cli", "task", "import"][..],
            &["taskcraft-cli", "journal", "append"][..],
        ] {
            assert!(
                parse_test_cli(args).is_err(),
                "missing operand accepted: {args:?}"
            );
        }
    }

    #[test]
    fn primary_only_fills_omitted_project_in_selected_root() {
        let dir = tempfile::TempDir::new().unwrap();
        let data = dir.path().join("data");
        let store = Store::new(&data);
        store
            .create_project_with_policy("app", false, true)
            .unwrap();
        store
            .create_project_with_policy("other", true, false)
            .unwrap();
        let cwd = dir.path().join("unknown");
        assert_eq!(detect_project(&data, true, &cwd).unwrap().name, "app");
        let mut selected = Some("other".to_string());
        resolve_project_arg(&mut selected, &mut data.clone(), true, &cwd).unwrap();
        assert_eq!(selected.as_deref(), Some("other"));
        std::fs::rename(data.join("app"), data.join("elsewhere")).unwrap();
        assert!(detect_project(&data, true, &cwd).is_err());
    }

    #[tokio::test]
    async fn nested_cli_respects_primary_and_never_falls_back_on_damage() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let nested = root.join("src/nested");
        std::fs::create_dir_all(&nested).unwrap();
        let data = root.join("data");
        let store = Store::new(&data);
        for project in ["repo", "app"] {
            store.project_create(project).unwrap();
            store
                .task_create(project, "original", "", None, None, None, None)
                .unwrap();
        }
        store.set_primary_project("app", "").unwrap();
        let other = data.join("repo/tasks.json");
        let unchanged = std::fs::read(&other).unwrap();
        let update = |subject| {
            parse_test_cli(["taskcraft-cli", "task", "update", "1", "--subject", subject]).unwrap()
        };
        for (cwd, subject) in [(&root, "root"), (&nested, "nested")] {
            run_with_cwd(update(subject), cwd).await.unwrap();
            assert_eq!(store.task_get("app", 1).unwrap().task.subject, subject);
            assert_eq!(std::fs::read(&other).unwrap(), unchanged);
        }

        let primary = data.join("app");
        let tasks = primary.join("tasks.json");
        let before = std::fs::read(&tasks).unwrap();
        let meta = primary.join("project.json");
        let valid = std::fs::read(&meta).unwrap();
        std::fs::copy(data.join("repo/project.json"), &meta).unwrap();
        assert!(run_with_cwd(update("wrong board"), &nested).await.is_err());
        assert_eq!(std::fs::read(&tasks).unwrap(), before);
        std::fs::write(&meta, valid).unwrap();
        std::fs::write(&tasks, "{").unwrap();
        assert!(detect_project(&data, true, &nested).is_err());
        std::fs::rename(primary, data.join("renamed")).unwrap();
        assert!(run_with_cwd(update("missing"), &nested).await.is_err());
        assert_eq!(std::fs::read(&other).unwrap(), unchanged);
    }

    #[tokio::test]
    async fn primary_clear_recovers_broken_settings_without_touching_projects() {
        let temp = tempfile::TempDir::new().unwrap();
        let data = temp.path().join("data");
        let store = Store::new(&data);
        store.project_create("existing").unwrap();
        let tasks = data.join("existing/tasks.json");
        let original = std::fs::read(&tasks).unwrap();
        let settings = data.join(".taskcraft-workspace.json");
        for broken in ["{", r#"{"primary":""}"#, r#"{"primary":".."}"#] {
            std::fs::write(&settings, broken).unwrap();
            assert!(detect_project(&data, true, &temp.path().join("existing")).is_err());
            assert!(store.project_create("unexpected").is_err());
            assert!(!data.join("unexpected").exists());
            let mut cli =
                parse_test_cli(["taskcraft-cli", "project", "primary", "--clear"]).unwrap();
            cli.data_dir = Some(data.clone());
            run_with_cwd(cli, temp.path()).await.unwrap();
            assert!(!settings.exists());
            assert!(std::fs::read_dir(&data).unwrap().any(|entry| {
                let path = entry.unwrap().path();
                path.is_file() && std::fs::read(&path).unwrap() == broken.as_bytes()
            }));
            assert_eq!(std::fs::read(&tasks).unwrap(), original);
        }
    }

    fn implicit_root(cwd: &Path, args: &[&str]) -> anyhow::Result<PathBuf> {
        let mut cli = parse_test_cli(std::iter::once("taskcraft-cli").chain(args.iter().copied()))?;
        let mut root = cwd.join("data");
        resolve_command_project(&mut cli.command, &mut root, false, cwd)?;
        Ok(root)
    }

    #[tokio::test]
    async fn git_workspace_shares_the_primary_root_but_preserves_named_projects() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().join("Продукт А");
        let cwd = repo.join("src/data/client");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        let root = repo.join("data");
        let store = Store::new(&root);
        store
            .create_project_with_policy("shop", false, true)
            .unwrap();
        store
            .create_project_with_policy("notes", true, false)
            .unwrap();
        for args in [
            &["project", "primary"][..],
            &["project", "list"],
            &["project", "create", "extra"],
            &["task", "list"],
            &["task", "get", "notes", "1"],
            &["mcp"],
            &["ui"],
        ] {
            assert_eq!(implicit_root(&cwd, args).unwrap(), root, "{args:?}");
        }
        let command = |args: &[&str]| {
            parse_test_cli(std::iter::once("taskcraft-cli").chain(args.iter().copied())).unwrap()
        };
        run_with_cwd(command(&["task", "create", "first"]), &cwd)
            .await
            .unwrap();
        run_with_cwd(command(&["task", "create", "notes", "second"]), &cwd)
            .await
            .unwrap();
        assert_eq!(store.task_get("shop", 1).unwrap().task.subject, "first");
        assert_eq!(store.task_get("notes", 1).unwrap().task.subject, "second");
        assert!(
            run_with_cwd(command(&["project", "create", "extra"]), &cwd)
                .await
                .is_err()
        );
        assert!(!cwd.join("data").exists());
        assert!(!root.join("extra").exists());
        let mut explicit = command(&["project", "create", "separate"]);
        explicit.data_dir = Some(PathBuf::from("isolated"));
        run_with_cwd(explicit, &cwd).await.unwrap();
        assert!(cwd.join("isolated/separate/project.json").is_file());
    }

    #[test]
    fn git_workspace_stops_at_nested_repositories_and_legacy_data() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path();
        std::fs::create_dir(repo.join(".git")).unwrap();
        Store::new(repo.join("data"))
            .create_project_with_policy("private", false, true)
            .unwrap();
        for kind in ["directory", "file", "legacy"] {
            let inner = repo.join(kind);
            let cwd = inner.join("sub");
            std::fs::create_dir_all(&cwd).unwrap();
            match kind {
                "directory" => std::fs::create_dir(inner.join(".git")).unwrap(),
                "file" => std::fs::write(inner.join(".git"), "gitdir: ../elsewhere").unwrap(),
                _ => {
                    Store::new(inner.join("data"))
                        .project_create("different")
                        .unwrap();
                }
            }
            for args in [
                &["mcp"][..],
                &["ui"],
                &["project", "list"],
                &["task", "get", "private", "1"],
            ] {
                assert_eq!(implicit_root(&cwd, args).unwrap(), cwd.join("data"));
            }
            assert!(implicit_root(&cwd, &["task", "list"]).is_err());
            let store = Store::new(inner.join("data"));
            store.project_create(kind).unwrap();
            assert_eq!(
                implicit_root(&cwd, &["task", "list"]).unwrap(),
                inner.join("data")
            );
            assert_eq!(implicit_root(&cwd, &["mcp"]).unwrap(), cwd.join("data"));
            store.set_primary_project(kind, "").unwrap();
            assert_eq!(implicit_root(&cwd, &["ui"]).unwrap(), inner.join("data"));
        }
    }

    #[test]
    fn git_workspace_rejects_damaged_inheritance_without_disclosing_the_project() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path();
        std::fs::create_dir(repo.join(".git")).unwrap();
        Store::new(repo.join("data"))
            .create_project_with_policy("outer", false, true)
            .unwrap();
        let inner = repo.join("inner");
        let cwd = inner.join("src");
        std::fs::create_dir_all(&cwd).unwrap();
        let root = inner.join("data");
        std::fs::create_dir(&root).unwrap();
        let settings = root.join(".taskcraft-workspace.json");
        for bad in ["{", r#"{"primary":"confidential"}"#] {
            std::fs::write(&settings, bad).unwrap();
            for args in [
                &["mcp"][..],
                &["ui"],
                &["project", "create", "new"],
                &["task", "list"],
            ] {
                let error = implicit_root(&cwd, args).unwrap_err();
                let text = format!("{error:#}");
                assert!(
                    text.contains("--data-dir") && !text.contains("confidential"),
                    "{text}"
                );
            }
            assert_eq!(
                implicit_root(&inner, &["project", "primary", "--clear"]).unwrap(),
                root
            );
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), bad);
            assert!(!cwd.join("data").exists());
        }
    }

    #[test]
    fn git_workspace_does_not_grant_catalog_access_outside_a_repository() {
        let temp = tempfile::TempDir::new().unwrap();
        let cwd = temp.path().join("sub");
        std::fs::create_dir(&cwd).unwrap();
        let data = temp.path().join("data");
        Store::new(&data)
            .create_project_with_policy("shop", false, true)
            .unwrap();
        assert_eq!(implicit_root(&cwd, &["task", "list"]).unwrap(), data);
        for args in [
            &["project", "list"][..],
            &["task", "get", "shop", "1"],
            &["mcp"],
            &["ui"],
        ] {
            assert_eq!(implicit_root(&cwd, args).unwrap(), cwd.join("data"));
        }
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn git_workspace_does_not_inherit_a_linked_data_directory() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let cwd = repo.join("src");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        let outside = temp.path().join("private");
        Store::new(&outside)
            .create_project_with_policy("shop", false, true)
            .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, repo.join("data")).unwrap();
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_dir(&outside, repo.join("data")) {
            if error.raw_os_error() == Some(1314) {
                return; // Windows may require a privilege to create symlinks.
            }
            panic!("{error}");
        }
        for args in [&["mcp"][..], &["ui"], &["task", "list"]] {
            assert!(implicit_root(&cwd, args).is_err());
        }
    }

    #[test]
    fn detects_project_at_root_and_nearest_matching_ancestor() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let nested = root.join("src/nested");
        std::fs::create_dir_all(&nested).unwrap();
        Store::new(root.join("data"))
            .project_create("repo")
            .unwrap();

        for cwd in [&root, &nested] {
            let detected = detect_project(Path::new("data"), false, cwd).unwrap();
            assert_eq!(detected.name, "repo");
            assert_eq!(detected.data_dir, root.join("data"));
        }

        let nearer = root.join("src");
        Store::new(nearer.join("data"))
            .project_create("src")
            .unwrap();
        let detected = detect_project(Path::new("data"), false, &nested).unwrap();
        assert_eq!(detected.name, "src");
        assert_eq!(detected.data_dir, nearer.join("data"));
    }

    #[test]
    fn explicit_data_dir_requires_basename_match_and_reports_ambiguity() {
        let temp = tempfile::TempDir::new().unwrap();
        let data = temp.path().join("data");
        let store = Store::new(&data);
        store.project_create("alpha").unwrap();
        store.project_create("beta").unwrap();
        let alpha = temp.path().join("work/alpha");
        let other = temp.path().join("work/other");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let detected = detect_project(&data, true, &alpha).unwrap();
        assert_eq!(detected.name, "alpha");
        assert_eq!(detected.data_dir, data);
        let err = detect_project(&data, true, &other).unwrap_err();
        assert!(
            err.to_string().contains("ambiguous project detection"),
            "{err}"
        );
        assert!(err.to_string().contains("alpha, beta"), "{err}");

        let solo = temp.path().join("solo-data");
        Store::new(&solo).project_create("solo").unwrap();
        let err = detect_project(&solo, true, &other).unwrap_err();
        assert!(
            err.to_string().contains("project 'other' not found"),
            "{err}"
        );
        assert!(
            !err.to_string().contains("'solo'"),
            "must not guess sole project: {err}"
        );
    }

    #[test]
    fn missing_detection_and_explicit_project_are_deterministic() {
        let temp = tempfile::TempDir::new().unwrap();
        let cwd = temp.path().join("empty");
        std::fs::create_dir_all(&cwd).unwrap();
        let err = detect_project(Path::new("data"), false, &cwd).unwrap_err();
        assert!(err.to_string().contains("cannot detect project"), "{err}");
        assert!(err.to_string().contains("no ancestor contains"), "{err}");

        let mut project = Some("explicit".to_string());
        let mut data = cwd.join("missing-data");
        resolve_project_arg(&mut project, &mut data, true, &cwd).unwrap();
        assert_eq!(project.as_deref(), Some("explicit"));
        assert_eq!(data, cwd.join("missing-data"));
    }

    #[tokio::test]
    async fn cli_e2e_explicit_root_and_nested_project_detection() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let nested = root.join("src/nested");
        std::fs::create_dir_all(&nested).unwrap();
        let store = Store::new(root.join("data"));
        store.project_create("repo").unwrap();
        store.project_create("other").unwrap();

        run_with_cwd(
            parse_test_cli(["taskcraft-cli", "task", "create", "other", "explicit"]).unwrap(),
            &root,
        )
        .await
        .unwrap();
        run_with_cwd(
            parse_test_cli(["taskcraft-cli", "task", "create", "root task"]).unwrap(),
            &root,
        )
        .await
        .unwrap();
        run_with_cwd(
            parse_test_cli(["taskcraft-cli", "task", "create", "nested task"]).unwrap(),
            &nested,
        )
        .await
        .unwrap();

        let subjects = |project| {
            let mut subjects: Vec<_> = store
                .task_list(project, None, None, None)
                .unwrap()
                .into_iter()
                .map(|v| v.task.subject)
                .collect();
            subjects.sort();
            subjects
        };
        assert_eq!(subjects("other"), ["explicit"]);
        assert_eq!(subjects("repo"), ["nested task", "root task"]);

        let err = run_with_cwd(
            parse_test_cli(["taskcraft-cli", "task", "get", "999"]).unwrap(),
            &nested,
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "task not found: #999 in project 'repo'");

        let err = run_with_cwd(
            parse_test_cli(["taskcraft-cli", "task", "list", "ghost"]).unwrap(),
            &root,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().starts_with(&format!(
                "project 'ghost' not found in data dir '{}'",
                root.join("data").display()
            )),
            "{err}"
        );
    }

    /// #91 (D1 из приёмки #87): `--repeat` валидируется ДО создания задачи — невалидное
    /// значение не оставляет полу-созданную таску в tasks.json.
    #[tokio::test]
    async fn cli_create_with_invalid_repeat_creates_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::new(root.join("data"));
        store.project_create("repo").unwrap();
        let path = root.join("data/repo/tasks.json");
        let before = std::fs::read(&path).unwrap();

        for bad in ["0d", "abc", "-1d", "366", "неделя"] {
            // `--repeat=<value>` keeps clap from reading `-1d` as a flag; the store-level
            // parser then rejects it, exactly like the other invalid rules.
            let arg = format!("--repeat={bad}");
            let err = run_with_cwd(
                parse_test_cli([
                    "taskcraft-cli",
                    "task",
                    "create",
                    "repo",
                    "recurring",
                    arg.as_str(),
                ])
                .unwrap(),
                &root,
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("invalid repeat")
                    || err.to_string().contains("invalid value"),
                "{bad}: {err}"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                before,
                "no task may be created for --repeat {bad}"
            );
        }
        // a bad anchor is the same class of error and must not create the task either
        let err = run_with_cwd(
            parse_test_cli([
                "taskcraft-cli",
                "task",
                "create",
                "repo",
                "recurring",
                "--repeat",
                "7d",
                "--repeat-anchor",
                "weekly",
            ])
            .unwrap(),
            &root,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("invalid repeat anchor"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), before);

        // an anchor WITHOUT --repeat is refused before any create as well
        let err = run_with_cwd(
            parse_test_cli([
                "taskcraft-cli",
                "task",
                "create",
                "repo",
                "recurring",
                "--repeat-anchor",
                "scheduled",
            ])
            .unwrap(),
            &root,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("--repeat-anchor requires --repeat"),
            "{err}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "anchor without repeat must not create a task"
        );

        // the valid case still creates exactly one persistent task
        run_with_cwd(
            parse_test_cli([
                "taskcraft-cli",
                "task",
                "create",
                "repo",
                "recurring",
                "--repeat",
                "7d",
            ])
            .unwrap(),
            &root,
        )
        .await
        .unwrap();
        let tasks = store.task_list("repo", None, None, None).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task.repeat.map(|r| r.interval_days), Some(7));
    }

    #[tokio::test]
    async fn cli_e2e_missing_and_ambiguous_detection_fail_clearly() {
        let temp = tempfile::TempDir::new().unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let err = run_with_cwd(
            parse_test_cli(["taskcraft-cli", "task", "list"]).unwrap(),
            &outside,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("no ancestor contains"), "{err}");

        let data = temp.path().join("data");
        let store = Store::new(&data);
        store.project_create("alpha").unwrap();
        store.project_create("beta").unwrap();
        let err = run_with_cwd(
            parse_test_cli([
                "taskcraft-cli",
                "--data-dir",
                data.to_str().unwrap(),
                "task",
                "list",
            ])
            .unwrap(),
            &outside,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("ambiguous project detection"),
            "{err}"
        );
        assert!(
            err.to_string().contains("pass <project> explicitly"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn cli_e2e_taskcraft_data_dir_child() {
        if std::env::var_os("TASKCRAFT_TEST_ENV_CHILD").is_none() {
            return;
        }
        // This is the one test of real env resolution. Only accept the known
        // relative path, then resolve it against a fresh child-owned directory.
        let cli = Cli::try_parse_from(["taskcraft-cli", "task", "create", "from env"]).unwrap();
        assert_eq!(cli.data_dir.as_deref(), Some(Path::new("custom-data")));
        assert!(cli.project_docs.is_none() && cli.model_config.is_none());
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("repo");
        let data = root.join("custom-data");
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::new(&data);
        store.project_create("repo").unwrap();
        run_with_cwd(cli, &root).await.unwrap();
        let tasks = store.task_list("repo", None, None, None).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task.subject, "from env");
        assert!(!root.join("data").exists());
    }

    #[test]
    fn cli_e2e_uses_taskcraft_data_dir() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "tests::cli_e2e_taskcraft_data_dir_child",
                "--exact",
                "--nocapture",
            ])
            .env("TASKCRAFT_TEST_ENV_CHILD", "1")
            .env("TASKCRAFT_DATA_DIR", "custom-data")
            .env_remove("TASKCRAFT_PROJECT_DOCS")
            .env_remove("TASKCRAFT_MODELS")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child stdout:\n{}\nchild stderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn cli_tests_leave_inherited_projects_untouched() {
        let temp = tempfile::TempDir::new().unwrap();
        let data = temp.path().join("parent");
        let local = temp.path().join("local");
        let store = Store::new(&data);
        store
            .create_project_with_policy("repo", false, true)
            .unwrap();
        store
            .create_project_with_policy("other", true, false)
            .unwrap();
        let before = ["repo", "other"].map(|project| {
            store
                .task_create(project, "control", "", None, None, None, None)
                .unwrap();
            let file = data.join(project).join("tasks.json");
            let bytes = std::fs::read(&file).unwrap();
            (file, bytes)
        });
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::cli_e2e_explicit_root_and_nested_project_detection",
                "tests::cli_create_with_invalid_repeat_creates_nothing",
                "tests::cli_e2e_missing_and_ambiguous_detection_fail_clearly",
            ])
            .env("TASKCRAFT_DATA_DIR", &data)
            .env("TASKCRAFT_LOCAL_DIR", &local)
            .env_remove("TASKCRAFT_PROJECT_DOCS")
            .env_remove("TASKCRAFT_MODELS")
            .output()
            .unwrap();
        for (path, bytes) in before {
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
        assert!(!local.exists());
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("3 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn cli_agent_identity_lifecycle_on_temp_data_dir() {
        let temp = tempfile::TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        let data = temp.path().join("identity-data");
        std::fs::create_dir_all(&cwd).unwrap();
        let store = Store::new(&data);
        store.project_create("repo").unwrap();
        let run_agent = |args: &[&str]| {
            let mut full = vec![
                "taskcraft-cli",
                "--data-dir",
                data.to_str().unwrap(),
                "agent",
            ];
            full.extend_from_slice(args);
            parse_test_cli(full).unwrap()
        };

        run_with_cwd(
            run_agent(&[
                "register",
                "repo",
                "--agent-id",
                "dev-a",
                "--session-id",
                "session-a",
                "--role",
                "developer",
                "--capability",
                "rust.test",
                "--lease-ttl",
                "60",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        assert_eq!(
            store.agent_list("repo").unwrap()[0].state,
            store::AgentState::Active
        );

        run_with_cwd(
            run_agent(&[
                "heartbeat",
                "repo",
                "--agent-id",
                "dev-a",
                "--session-id",
                "session-a",
                "--capability",
                "cli",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        assert_eq!(store.agent_list("repo").unwrap()[0].capabilities, ["cli"]);

        run_with_cwd(
            run_agent(&[
                "drain",
                "repo",
                "--agent-id",
                "dev-a",
                "--session-id",
                "session-a",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        run_with_cwd(run_agent(&["list", "repo"]), &cwd)
            .await
            .unwrap();
        assert_eq!(
            store.agent_list("repo").unwrap()[0].state,
            store::AgentState::Draining
        );

        run_with_cwd(
            run_agent(&[
                "deregister",
                "repo",
                "--agent-id",
                "dev-a",
                "--session-id",
                "session-a",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        assert!(store.agent_list("repo").unwrap().is_empty());
        assert!(!temp.path().join("data").exists());
    }

    #[tokio::test]
    async fn cli_typed_work_create_claim_and_import_on_temp_data_dir() {
        let temp = tempfile::TempDir::new().unwrap();
        let cwd = temp.path().join("repo");
        let data = temp.path().join("workflow-data");
        std::fs::create_dir_all(&cwd).unwrap();
        let store = Store::new(&data);
        store.project_create("repo").unwrap();
        let cli = |args: &[&str]| {
            let mut full = vec!["taskcraft-cli", "--data-dir", data.to_str().unwrap()];
            full.extend_from_slice(args);
            parse_test_cli(full).unwrap()
        };
        run_with_cwd(
            cli(&[
                "agent",
                "register",
                "repo",
                "--agent-id",
                "dev-a",
                "--session-id",
                "session-dev",
                "--role",
                "developer",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        run_with_cwd(
            cli(&[
                "task",
                "create",
                "repo",
                "typed",
                "--work-type",
                "development",
                "--owner",
                "dev-a",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        run_with_cwd(
            cli(&[
                "task",
                "next",
                "repo",
                "--agent",
                "dev-a",
                "--session-id",
                "session-dev",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        run_with_cwd(
            cli(&[
                "task",
                "claim",
                "repo",
                "1",
                "--agent",
                "dev-a",
                "--session-id",
                "session-dev",
            ]),
            &cwd,
        )
        .await
        .unwrap();
        assert_eq!(
            store.task_get("repo", 1).unwrap().task.work_type,
            store::WorkType::Development
        );
        assert_eq!(
            store
                .task_get("repo", 1)
                .unwrap()
                .task
                .claimed_by
                .as_deref(),
            Some("dev-a")
        );

        let input = temp.path().join("typed.md");
        std::fs::write(
            &input,
            "<!-- taskcraft: {\"work_type\":\"development\",\"owner\":\"dev-a\"} -->\n- imported\n",
        )
        .unwrap();
        run_with_cwd(
            cli(&["task", "import", "repo", input.to_str().unwrap()]),
            &cwd,
        )
        .await
        .unwrap();
        assert_eq!(
            store.task_get("repo", 2).unwrap().task.work_type,
            store::WorkType::Development
        );
        assert!(!temp.path().join("data").exists());
    }

    // #111: run-check must not hang on a background child holding stdout, and
    // must record a report even for non-UTF8 (CP866) output.
    #[test]
    fn run_check_drains_background_child_and_decodes_non_utf8() {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let dir = tempfile::tempdir().unwrap();
        // The parent exits immediately but leaves a child holding stdout open.
        let script = "import subprocess, sys; subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)']); print('parent done')";
        let command = vec![python.to_string(), "-c".into(), script.into()];
        let started = std::time::Instant::now();
        let (observed, code) = run_check_command(&command, Some(dir.path())).unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "run-check hung on inherited stdout"
        );
        assert_eq!(code, 0);
        assert!(observed.contains("parent done"), "{observed}");
        // CP866 "Привет" — invalid UTF-8, the report must still be recorded.
        let script = r"import sys; sys.stdout.buffer.write(b'\xcf\xf0\xe8\xe2\xe5\xf2')";
        let command = vec![python.to_string(), "-c".into(), script.into()];
        let (observed, code) = run_check_command(&command, Some(dir.path())).unwrap();
        assert_eq!(code, 0);
        assert!(observed.contains("decoded with replacement"), "{observed}");
        // Plain UTF-8 output passes through without the marker.
        let command = vec![python.to_string(), "-c".into(), "print('ok')".into()];
        let (observed, code) = run_check_command(&command, Some(dir.path())).unwrap();
        assert_eq!(code, 0);
        assert!(observed.contains("ok"));
        assert!(!observed.contains("decoded with replacement"));
    }
}
