//! Command-line surface (spec 6.1).

use crate::ids::{EntityId, QId, TaskId};
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "estado",
    version,
    about = "Record AI-agent progress as an append-only log"
)]
pub struct Cli {
    /// Project folder (any folder inside the project works)
    #[arg(short = 'C', global = true, value_name = "PATH")]
    pub project: Option<PathBuf>,
    /// Acting agent handle (e.g. agy-squirrel, codex-otter); also read from ESTADO_AGENT
    #[arg(long = "as", global = true, value_name = "HANDLE")]
    pub actor: Option<String>,
    /// Connect the viewer to a saved remote server (from `estado connect`)
    #[arg(long, value_name = "NAME")]
    pub server: Option<String>,
    /// How many recent events the viewer lists under the tasks (0 hides them)
    #[arg(long, value_name = "N", default_value_t = 20)]
    pub recent: usize,
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

#[derive(Args, Debug, Clone, Copy, Default)]
pub struct InstallArgs {
    #[arg(long)]
    pub claude: bool,
    #[arg(long)]
    pub codex: bool,
    #[arg(long)]
    pub antigravity: bool,
    /// `estado serve` as a user service (launchd on macOS, systemd on Linux)
    #[arg(long)]
    pub server: bool,
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug, Clone, Default)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ServeArgs {
    /// Listen on ADDR (IP or IP:PORT) instead of 127.0.0.1 and the private addresses
    /// (repeat for several)
    #[arg(long, value_name = "ADDR")]
    pub listen: Vec<String>,
    /// Stop when stdin closes (tests)
    #[arg(long, hide = true)]
    pub stop_on_eof: bool,
    #[command(subcommand)]
    pub action: Option<ServeCmd>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ServeCmd {
    /// Pair a device: print a QR code and a pair URL carrying its token
    Pair {
        /// The device's name, one word (e.g. phone)
        name: String,
        /// An address the device reaches this machine at, HOST or HOST:PORT (repeat);
        /// default: this machine's LAN and Tailscale addresses
        #[arg(long, value_name = "HOST")]
        addr: Vec<String>,
    },
    /// List paired devices
    Clients,
    /// Start the server service set up by `estado install --server` (also at every login)
    Start,
    /// Stop the server service (it starts again at the next login)
    Stop,
    /// Revoke a paired device's token
    Revoke { name: String },
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallHow {
    Accept,
    Reject,
    Option,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailState {
    On,
    Off,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Create .estado/ and register the project
    Init {
        path: Option<PathBuf>,
        /// Start the log in detail mode (descriptions and context)
        #[arg(long)]
        detail: bool,
    },
    /// Add a task, or a subtask with PARENT; prints the new id
    Add {
        #[arg(allow_hyphen_values = true, value_name = "PARENT_OR_TITLE")]
        first: String,
        #[arg(allow_hyphen_values = true, value_name = "TITLE")]
        second: Option<String>,
        /// Full self-contained explanation for someone unfamiliar with the problem
        #[arg(long, alias = "desc", allow_hyphen_values = true, value_name = "TEXT")]
        body: Option<String>,
        /// Priority: P0 urgent/critical, P1 high, P2 normal, P3 low
        #[arg(long, value_parser = parse_priority_arg)]
        priority: Option<u8>,
    },
    /// Set or change a task or subtask's priority (P0-P3)
    Priority {
        id: TaskId,
        #[arg(value_parser = parse_priority_arg, value_name = "P0-P3")]
        priority: u8,
    },
    Start {
        id: TaskId,
        /// Optional expected duration (e.g. 5m, 30m, 1h30m)
        #[arg(long, value_name = "DUR")]
        expect: Option<String>,
        /// Reassign claim if owned by or offered to another agent (notifies previous owner's inbox)
        #[arg(long)]
        force: bool,
    },
    /// Release your claim on a task or subtask
    Release {
        id: TaskId,
        /// Release even if owned by another agent
        #[arg(long)]
        force: bool,
    },
    /// Offer/delegate a task or subtask to another agent
    Offer {
        id: TaskId,
        /// Target agent handle or `@tool` shorthand (e.g. @codex-otter, @codex)
        to: String,
        /// Optional handoff note
        #[arg(allow_hyphen_values = true)]
        note: Option<String>,
        /// Offer even if claimed by another agent
        #[arg(long)]
        force: bool,
    },
    /// Accept an offered task or subtask (claims and starts it atomically)
    Accept {
        id: TaskId,
        /// Accept even if offered to or owned by another agent
        #[arg(long)]
        force: bool,
    },
    /// Acquire an advisory lock on a named resource or path
    Lock {
        resource: String,
        /// Optional reason for holding the lock
        #[arg(allow_hyphen_values = true)]
        reason: Option<String>,
        /// Take over an existing lock held by another agent (notifies previous holder's inbox)
        #[arg(long)]
        force: bool,
    },
    /// Release an advisory lock on a named resource or path
    Unlock {
        resource: String,
        /// Unlock even if held by another agent
        #[arg(long)]
        force: bool,
    },
    /// List active and recent agents, master role, claims, locks, and inbox counts
    Agents,
    /// Register an agent session in the project roster (prints assigned <tool>-<animal> handle)
    Join {
        /// Tool name (e.g. claude, codex, antigravity)
        tool: String,
        /// Session id (defaults to a generated id)
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Delivery mode: push (background waiter) or pull (hook/prompt)
        #[arg(long, value_name = "push|pull")]
        mode: Option<String>,
        /// Optional custom handle instead of generated <tool>-<animal>
        #[arg(long, value_name = "HANDLE")]
        handle: Option<String>,
    },
    /// Leave the project roster and release your claims and locks
    Leave {
        /// Agent handle to mark inactive (defaults to acting agent)
        handle: Option<String>,
        /// Optional reason
        #[arg(long, allow_hyphen_values = true)]
        reason: Option<String>,
    },
    /// Show, transfer, or unilaterally take (`--take`) the single project master role
    Master {
        /// Target agent handle or `@tool` shorthand (omit to show current master or with `--take`)
        target: Option<String>,
        /// Unilaterally take the master role for the acting agent (e.g. after old master hits quota)
        #[arg(long)]
        take: bool,
        /// Optional handoff context note stored in estado for the new master
        #[arg(long, allow_hyphen_values = true, value_name = "TEXT")]
        note: Option<String>,
    },
    /// Deliver and print pending recalls/messages in this agent's inbox
    Inbox {
        /// Agent handle (defaults to `--as` / ESTADO_AGENT / sole active agent)
        #[arg(long, value_name = "HANDLE")]
        agent: Option<String>,
    },
    /// PCT is 40 or 40%
    Progress {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        pct: String,
        #[arg(allow_hyphen_values = true)]
        msg: String,
        #[arg(allow_hyphen_values = true)]
        slow: Option<String>,
        /// Optional expected duration (e.g. 5m, 30m, 1h30m)
        #[arg(long, value_name = "DUR")]
        expect: Option<String>,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    /// Stall on an open question (QID) or a free-text reason
    Stall {
        id: TaskId,
        #[arg(allow_hyphen_values = true, value_name = "QID|REASON")]
        on: String,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    Resume {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        msg: Option<String>,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    Done {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        msg: Option<String>,
        /// Detailed wrap-up context (what changed, why, how to verify)
        #[arg(long, allow_hyphen_values = true, value_name = "TEXT")]
        body: Option<String>,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    Fail {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        reason: String,
        /// Detailed failure context (root cause, diagnostics, next steps)
        #[arg(long, allow_hyphen_values = true, value_name = "TEXT")]
        body: Option<String>,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    Cancel {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        reason: String,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    Rename {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        title: String,
    },
    Delete {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        reason: Option<String>,
        /// Override another agent's claim on this task
        #[arg(long)]
        force: bool,
    },
    /// Default SHA: current HEAD
    Committed {
        id: TaskId,
        sha: Option<String>,
    },
    /// This work needs no commit (research, setup, a decision)
    NoCommit {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        reason: Option<String>,
    },
    /// Default target: upstream of the current branch
    Pushed {
        id: TaskId,
        target: Option<String>,
    },
    Pr {
        id: TaskId,
        pr: String,
    },
    /// Give a task its brief: goal, constraints, how to know it is done
    Describe {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Record what changed, why, what is left and what to watch out for
    Context {
        id: TaskId,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Send a message to the master agent or to a specific `@agent`
    #[command(alias = "msg")]
    Message {
        /// Either `"text"` (to master) or `@agent "text"` (directed message)
        #[arg(num_args = 1..=2, value_name = "[@AGENT] TEXT")]
        args: Vec<String>,
        /// Recipient agent handle (alternative to positional `@agent`)
        #[arg(long, value_name = "HANDLE")]
        to: Option<String>,
        /// Optional task, question, or decision id to anchor this conversation thread to
        #[arg(long, value_name = "ID")]
        on: Option<EntityId>,
        /// The client it comes from (a single word)
        #[arg(long)]
        from: Option<String>,
    },
    /// Answer the user's message Mn (shown under it in the viewer)
    Reply {
        m: crate::ids::MId,
        /// Text starting with `-` goes after `--`
        text: String,
    },
    /// Set the project's one-line description (max 100 characters; latest wins)
    About {
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Show or set the project's display name (max 40 characters; latest wins)
    Name {
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
    },
    /// Turn detail mode on or off for this project
    Detail {
        state: DetailState,
        #[arg(allow_hyphen_values = true)]
        reason: Option<String>,
    },
    /// Archive the current plan and start fresh
    Clean {
        #[arg(allow_hyphen_values = true)]
        reason: Option<String>,
    },
    /// Ask a question; prints the new id
    Ask {
        /// Hyphen values are not taken here, so the flags after the text still parse; a
        /// question that starts with `-` goes after `--`.
        #[arg(num_args = 1..=2, value_name = "[TASK] TEXT")]
        args: Vec<String>,
        /// What you would choose (with --sure)
        #[arg(long, allow_hyphen_values = true, requires = "sure")]
        pick: Option<String>,
        /// How sure you are that the pick is right: 0-100 (a trailing % is fine)
        #[arg(long, value_parser = parse_sure, requires = "pick")]
        sure: Option<u8>,
        /// A choice the user can take from the viewer (repeat, up to 9)
        #[arg(long = "option", allow_hyphen_values = true, value_name = "TEXT")]
        options: Vec<String>,
        /// Full self-contained context: what the problem is, why it matters, and tradeoffs
        #[arg(long, alias = "body", allow_hyphen_values = true)]
        why: Option<String>,
        /// How urgent: P0 nothing can move, P1 blocks most or critical work, P2 important
        /// but work goes on, P3 can wait
        #[arg(long, value_parser = parse_priority_arg)]
        priority: Option<u8>,
    },
    /// Update an open question's recommended pick and/or confidence %
    Pick {
        q: QId,
        /// New recommended pick (optional when only updating --sure on an existing pick)
        #[arg(allow_hyphen_values = true, value_name = "PICK")]
        text: Option<String>,
        /// Alternate flag form for the new recommended pick
        #[arg(long, allow_hyphen_values = true, conflicts_with = "text")]
        pick: Option<String>,
        /// How sure you are that the pick is right: 0-100 (a trailing % is fine)
        #[arg(long, value_parser = parse_sure)]
        sure: Option<u8>,
    },
    Answer {
        q: QId,
        #[arg(allow_hyphen_values = true)]
        summary: String,
    },
    Retire {
        q: QId,
        #[arg(allow_hyphen_values = true)]
        why: String,
    },
    /// Ask the agent to put an open question to the user again, or pass it the user's reply
    /// (accept or reject its pick, or choose option N); the agent confirms in chat
    Recall {
        q: QId,
        how: Option<RecallHow>,
        /// The option number, with `option`
        n: Option<u8>,
    },
    /// Block until a recall or message arrives for this agent; print what to act on
    Wait {
        /// Agent handle to wait for (e.g. agy-squirrel, codex-otter); defaults to ESTADO_AGENT or master/all
        #[arg(long, value_name = "HANDLE")]
        agent: Option<String>,
        /// Optional timeout in seconds (useful for foreground standby mode)
        #[arg(long, value_name = "SECS")]
        timeout: Option<u64>,
    },
    /// Record a decision; prints the new id
    Decide {
        /// Text starting with `-` goes after `--`, so the flags after it still parse.
        #[arg(num_args = 1..=3, value_name = "[QID] [TASK] TEXT")]
        args: Vec<String>,
        /// Full self-contained explanation of the problem, reasoning, and tradeoffs
        #[arg(long, alias = "why", allow_hyphen_values = true, value_name = "TEXT")]
        body: Option<String>,
        /// An alternative not taken, and why not (repeat)
        #[arg(long = "alt", allow_hyphen_values = true, value_name = "TEXT")]
        alts: Vec<String>,
    },
    /// Backfill the log from a file of reconstructed history
    Import {
        file: PathBuf,
        #[arg(allow_hyphen_values = true)]
        note: Option<String>,
    },
    Status {
        #[arg(long)]
        full: bool,
    },
    /// Print a Markdown brief for another agent: the whole plan, or one task (ID)
    Handoff {
        id: Option<TaskId>,
    },
    All {
        /// Show only projects from this saved server (from `estado connect`)
        #[arg(long, value_name = "NAME")]
        server: Option<String>,
    },
    #[command(hide = true)]
    Hook {
        agent: String,
        event: String,
    },
    Install(InstallArgs),
    Uninstall(InstallArgs),
    /// Serve every project on this machine to your own devices over HTTPS
    Serve(ServeArgs),
    /// Save, list, or remove remote `estado serve` connections (~/.estado/servers)
    Connect {
        /// Pair URL printed by `estado serve pair NAME` (`estado://pair?...`)
        url: Option<String>,
        /// Name to save the server under (defaults to the URL's host name)
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// List saved remote servers
        #[arg(long)]
        list: bool,
        /// Remove a saved remote server by name
        #[arg(long, value_name = "NAME")]
        remove: Option<String>,
    },
}

/// `--sure`: a whole number from 0 to 100, with or without a trailing `%`.
fn parse_sure(s: &str) -> Result<u8, String> {
    let n = s.strip_suffix('%').unwrap_or(s);
    match n.parse::<u8>() {
        Ok(v) if v <= 100 => Ok(v),
        _ => Err(format!("{s:?} is not a percentage from 0 to 100")),
    }
}

/// `--priority`: P0 to P3 (or 0 to 3).
fn parse_priority_arg(s: &str) -> Result<u8, String> {
    crate::event::parse_priority(s).ok_or_else(|| format!("{s:?} is not a priority from P0 to P3"))
}
