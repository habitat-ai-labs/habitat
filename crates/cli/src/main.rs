//! `habitat`: command-line interface for Habitat AI.
//!
//! Pre-alpha. Agents are created from flags or Markdown definitions, run with
//! a real mind and built-in tools, and live a full lifecycle: sleep, wake,
//! mutate, retire with a legacy, and move to another machine as a bundle.
//! Bodies (microVMs) are not built yet: tools run in this process.

mod agent_tools;
mod daemon;
mod demo;
mod notify;
mod remote;
mod review;
mod service;
mod setup;
mod tree;

use habitat_broker::EgressPolicy;
use habitat_minds::{Mind, Minds, Pricing};
use habitat_runtime::agent::{self, AgentConfig, AgentEnd, AgentEvent, AgentSpec};
use habitat_runtime::lifecycle::{self, Ending};
use habitat_runtime::memory::{self, Recall};
use habitat_runtime::{Outcome, RunError, tools};

use clap::{Parser, Subcommand};
use habitat_core::bundle;
use habitat_core::definition::{self, AgentDefinition, MaxSteps};
use habitat_core::grants::{Grants, Permission};
use habitat_core::history::{HaltKind, History, Record};
use habitat_core::keys::{self, Recipient as KeyRecipient};
use habitat_core::secrets::Secrets;
use habitat_core::when;
use habitat_core::{CoreError, Goal, LifecycleState, Limits, LogEntry};
use habitat_runtime::Runner;
use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// Agents that outlive their machines.
#[derive(Debug, Parser)]
#[command(name = "habitat", version, about, long_about = None)]
struct Cli {
    /// Habitat's home directory; agents live in its `agents` folder. Same as
    /// `HABITAT_HOME`. Defaults to `~/.habitat`.
    #[arg(long, global = true, value_name = "DIR")]
    home: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Write a definition file to start from, `NAME.md` in this folder: edit it,
    /// then `habitat create --from NAME.md`. Keep it in git with your code.
    Init {
        /// Name of the agent (a-z, 0-9, `-`, `_`), also the file's name.
        name: String,
        /// Its mind, for example `openrouter/<vendor>/<model>`.
        #[arg(long)]
        mind: Option<String>,
        /// A domain its work needs. Repeat for more.
        #[arg(long = "allow-domain", value_name = "DOMAIN")]
        allow_domains: Vec<String>,
        /// Write it in this folder instead of the current one.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Replace the file if it exists.
        #[arg(long)]
        force: bool,
    },
    /// Create an agent from flags, from a definition file, or both (flags win).
    Create {
        /// Name of the agent (a-z, 0-9, `-`, `_`). Can come from the file's `name`.
        name: Option<String>,
        /// A Markdown definition: optional frontmatter (goal, done_when, mind, budget_usd,
        /// tools, ...) and a body with the agent's prompt. A plain AGENTS.md works too.
        #[arg(long, value_name = "FILE", alias = "instructions")]
        from: Option<PathBuf>,
        /// What the agent should achieve.
        #[arg(long)]
        goal: Option<String>,
        /// How its owner checks that the goal is met.
        #[arg(long)]
        done: Option<String>,
        /// Maximum spend in US dollars (default 10).
        #[arg(long)]
        budget: Option<f64>,
        /// Maximum lifetime in days (default 30).
        #[arg(long)]
        ttl_days: Option<u32>,
        /// Default mind, for example `openrouter/<vendor>/<model>`.
        #[arg(long)]
        mind: Option<String>,
        /// A domain its work needs (subdomains included); `*` for any. Repeat for
        /// more. Saved in its definition, so it travels with the agent.
        #[arg(long = "allow-domain", value_name = "DOMAIN")]
        allow_domains: Vec<String>,
        /// A value it is created with, `name=value`: filled in where its goal,
        /// done condition or definition say `{{name}}`, and shown to it.
        /// Repeat for more. One definition, many agents: one per ticket, per
        /// customer, per file.
        #[arg(long = "input", value_name = "NAME=VALUE")]
        inputs: Vec<String>,
    },
    /// Review a change to a git repository with agents: reviewers side by
    /// side, a verifier that keeps or drops each finding, and a fixer that
    /// proposes a patch for each one kept. Settings come from
    /// .habitat/review/review.toml at the base commit. Running it again
    /// resumes it. Writes REVIEW.md, review.json and fixes.patch.
    Review {
        /// Review a GitHub pull request on origin using gh. Writes a local preview.
        #[arg(long, conflicts_with_all = ["base", "head"], value_parser = clap::value_parser!(u64).range(1..))]
        pr: Option<u64>,
        /// Review only commits since the last complete review of this PR.
        #[arg(long, requires = "pr")]
        incremental: bool,
        /// Persist state in an Actions bot comment (pull_request_target workflows only).
        #[arg(long, requires = "pr")]
        actions_state: bool,
        /// Publish new verified inline comments to GitHub (requires --pr).
        #[arg(long, requires = "pr")]
        post: bool,
        /// The branch or commit the change goes into.
        #[arg(long, default_value = "main")]
        base: String,
        /// The change: a branch or commit.
        #[arg(long, default_value = "HEAD")]
        head: String,
        /// The repository (any folder inside it).
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The mind of every agent that does not name its own (default: the
        /// settings' `mind`).
        #[arg(long)]
        mind: Option<String>,
        /// Dollars for the whole review (default: the settings', else 1).
        #[arg(long)]
        budget: Option<f64>,
        /// Where to write REVIEW.md, review.json and fixes.patch (default:
        /// the review agent's workspace).
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
    },
    /// Make a child agent that works for PARENT: from a definition or flags,
    /// with part of PARENT's budget, within PARENT's lifetime and domains,
    /// and no more permissions than PARENT holds. PARENT needs `habitat
    /// grant PARENT --spawn`. When PARENT stops, its children stop too.
    Spawn {
        /// The agent the child works for.
        parent: String,
        /// Name of the child. Default: PARENT-<definition name>-N. Spawning a
        /// name that is already PARENT's child does nothing, so a script can
        /// run again safely.
        name: Option<String>,
        /// A Markdown definition, as for `habitat create`.
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
        /// What the child should achieve.
        #[arg(long)]
        goal: Option<String>,
        /// How its parent checks that the goal is met.
        #[arg(long)]
        done: Option<String>,
        /// Dollars set aside for it from PARENT's budget (default: the
        /// definition's `budget_usd`, else 1, at most what PARENT has left).
        #[arg(long)]
        budget: Option<f64>,
        /// Lifetime in days (default and at most: what PARENT has left).
        #[arg(long)]
        ttl_days: Option<u32>,
        /// Its mind (default: the definition's, else PARENT's).
        #[arg(long)]
        mind: Option<String>,
        /// A domain its work needs; one PARENT reaches. Repeat for more.
        /// Default: the definition's, else PARENT's.
        #[arg(long = "allow-domain", value_name = "DOMAIN")]
        allow_domains: Vec<String>,
        /// A value it is created with, `name=value`, as for `habitat create`.
        #[arg(long = "input", value_name = "NAME=VALUE")]
        inputs: Vec<String>,
        /// Let it run programs in a shell, if PARENT may.
        #[arg(long)]
        shell: bool,
        /// Let it open pages in your browser, if PARENT may.
        #[arg(long)]
        browser: bool,
        /// Let it read this folder, inside one PARENT may read. Repeat for several.
        #[arg(long, value_name = "DIR")]
        read: Vec<PathBuf>,
        /// Let it change this folder, inside one PARENT may change. Repeat for several.
        #[arg(long, value_name = "DIR")]
        write: Vec<PathBuf>,
        /// Let it use this secret, if PARENT may. Repeat for several.
        #[arg(long, value_name = "NAME")]
        secret: Vec<String>,
        /// Let it use this MCP server, if PARENT may. Repeat for several.
        #[arg(long, value_name = "NAME")]
        mcp: Vec<String>,
        /// A file or folder of PARENT's workspace (relative to it), copied
        /// to the same place in the child's. Repeat for several.
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<String>,
        /// Let it spawn its own children: as many as PARENT may and one level
        /// less, unless --max-children or --max-depth say fewer.
        #[arg(long)]
        spawn: bool,
        /// With --spawn: how many children it may spawn in all.
        #[arg(long, value_name = "N", requires = "spawn")]
        max_children: Option<u32>,
        /// With --spawn: how many levels below it.
        #[arg(long, value_name = "N", requires = "spawn")]
        max_depth: Option<u32>,
    },
    /// Wait until PARENT's children end: here, until they do (for a script or
    /// a terminal), or with --sleep, by putting PARENT to sleep without a body
    /// until they do; the daemon then wakes it, and it is told what they left.
    Wait {
        /// The agent whose children to wait for.
        parent: String,
        /// Children to wait for. Default: all whose results it has not received.
        children: Vec<String>,
        /// Stop waiting when the first of them ends, instead of all.
        #[arg(long)]
        any: bool,
        /// Stop waiting after this long (`30m`, `2h`, `1d`) or at this time.
        /// Default: here, no limit; with --sleep, the end of PARENT's lifetime.
        #[arg(long, value_name = "WHEN")]
        timeout: Option<String>,
        /// Put PARENT to sleep until then instead of waiting here.
        #[arg(long)]
        sleep: bool,
    },
    /// Show what PARENT's children left, and give it to PARENT once they end:
    /// the budget they did not spend, and their legacy and exported files
    /// (`exports` in their definition) under `children/<name>/` in its workspace.
    Result {
        /// The agent the children work for.
        parent: String,
        /// Children to read. Default: all of them.
        children: Vec<String>,
        /// Print JSON, one object per child, for scripts.
        #[arg(long)]
        json: bool,
    },
    /// Update an agent's definition, default mind or domains. Every change is kept in the log.
    Set {
        /// Name of the agent.
        name: String,
        /// A new definition file. Its goal, done condition, budget and lifetime, if set,
        /// must match the agent's: those are fixed at creation.
        #[arg(long, value_name = "FILE", alias = "instructions")]
        from: Option<PathBuf>,
        /// New default mind.
        #[arg(long)]
        mind: Option<String>,
        /// The domains its work needs, replacing the ones it had; `*` for any.
        /// Repeat for more. Saved in its definition, so they travel with it.
        #[arg(long = "allow-domain", value_name = "DOMAIN")]
        allow_domains: Vec<String>,
    },
    /// List agents, children under the agent that spawned them.
    #[command(alias = "agents")]
    List,
    /// Show an agent's goal, state and progress.
    Status {
        /// Name of the agent.
        name: String,
    },
    /// Show what an agent remembers: its facts and its latest summary.
    Memory {
        /// Name of the agent.
        name: String,
    },
    /// Show an agent's log.
    Log {
        /// Name of the agent.
        name: String,
        /// Print raw JSON lines instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Run an agent in a body with a given mind.
    Run {
        /// Name of the agent.
        name: String,
        /// Where it runs: `vm` (its own VM: no network card, sees only its
        /// workspace) or `host` (on this computer, as you, with your grants).
        /// Defaults to the definition's `body`, else `vm`.
        #[arg(long, value_parser = ["host", "vm"])]
        body: Option<String>,
        /// The browser it drives: `lightpanda` (inside its VM) or
        /// `cdp:wss://...` (any CDP endpoint; `{{secret:NAME}}` placeholders
        /// are filled from granted secrets). Defaults to the definition's.
        #[arg(long, value_name = "BROWSER")]
        browser: Option<String>,
        /// Memory for its VM, in MiB. Defaults to the definition's `memory`,
        /// else 384, or 1024 with `browser: lightpanda`.
        #[arg(long, value_name = "MIB")]
        memory: Option<u32>,
        /// Virtual CPUs for this VM (1-64, default: definition's cpu or 2).
        #[arg(long)]
        cpu: Option<u32>,
        /// Model to think with, for this run: `anthropic/<model>`, `openai/<model>`,
        /// `openrouter/<vendor>/<model>`, `fireworks/<model>` or `ollama/<model>`.
        /// Defaults to the agent's own mind. With --demo, it writes the summary in step 5.
        #[arg(long)]
        mind: Option<String>,
        /// Stop after this step number, counting steps already in the log (default 60).
        #[arg(long, value_name = "STEP")]
        max_steps: Option<u64>,
        /// Ask the mind to reason with this effort before each answer.
        /// Supported by OpenRouter and OpenAI-style providers.
        #[arg(long, value_name = "EFFORT", value_parser = ["none", "minimal", "low", "medium", "high", "xhigh", "max"])]
        reasoning: Option<String>,
        /// Summarize older steps when the conversation passes this many tokens,
        /// estimated. Default: a quarter of the model's context window, from
        /// 8000 to 128000 (24000 when the window is unknown).
        #[arg(long, value_name = "TOKENS")]
        compact_at: Option<u64>,
        /// For this run only, the domains it may reach (subdomains included),
        /// instead of its saved ones. Repeat for more. To keep them, use
        /// `habitat set NAME --allow-domain`. Without either, any domain is allowed.
        #[arg(long = "allow-domain", value_name = "DOMAIN")]
        allow_domains: Vec<String>,
        /// Price of the mind's input, in US dollars per million tokens. Used for the budget.
        #[arg(long, value_name = "USD", requires = "price_out")]
        price_in: Option<f64>,
        /// Price of the mind's output, in US dollars per million tokens. Used for the budget.
        #[arg(long, value_name = "USD", requires = "price_in")]
        price_out: Option<f64>,
        /// Run the built-in demo plan (simulated, no model or network needed).
        #[arg(long)]
        demo: bool,
        /// Demo only: exit right after this step is recorded.
        #[arg(long, value_name = "STEP", requires = "demo")]
        crash_after: Option<u64>,
        /// Demo only: exit in the middle of this step, after its intent and before its result.
        #[arg(long, value_name = "STEP", requires = "demo")]
        crash_during: Option<u64>,
        /// Demo only: pause before each executed step, in milliseconds.
        #[arg(long, default_value_t = 400, value_name = "MS")]
        delay_ms: u64,
    },
    /// Put an agent to sleep until a time. `run` continues it after that time.
    Sleep {
        /// Name of the agent.
        name: String,
        /// When to wake: 2026-12-05T08:00:00Z, 2026-12-05, or a duration such as 2h, 3d, 1w.
        #[arg(long)]
        until: String,
        /// Why it sleeps, kept in the log.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Wake a sleeping agent now, or let a blocked one go on.
    Wake {
        /// Name of the agent.
        name: String,
    },
    /// Give an agent a new goal. Its history, memory and files stay; a retired agent
    /// comes back to work. The change is kept in the log. With only --add-budget or
    /// --ttl-days, it keeps its goal and gets more budget or time.
    Mutate {
        /// Name of the agent.
        name: String,
        /// A new definition for the new goal: its frontmatter `goal`, `done_when`,
        /// `budget_usd`, `ttl_days` and `mind` apply, and its body becomes the prompt.
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
        /// The new goal (or `goal` in the definition).
        #[arg(long)]
        goal: Option<String>,
        /// How its owner will check the new goal (or `done_when` in the definition).
        #[arg(long)]
        done: Option<String>,
        /// Dollars to add to its budget.
        #[arg(long, value_name = "USD")]
        add_budget: Option<f64>,
        /// New lifetime in days, counted from its birth.
        #[arg(long)]
        ttl_days: Option<u32>,
    },
    /// Retire an agent before it meets its goal, leaving its legacy in legacy.md.
    /// The agents it spawned stop too.
    Retire {
        /// Name of the agent.
        name: String,
        /// Why it is retired, kept in its legacy.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Move an agent to another machine. It stops living here and resumes there
    /// from its last step: over SSH in one command (`--to ssh://user@host`), or
    /// through a bundle file that `habitat import` brings in on the other side.
    Move {
        /// Name of the agent.
        name: String,
        /// Where to: `ssh://[user@]host[:port]` (encrypted to that machine's
        /// key and imported there), or a bundle file to write, such as
        /// `agent.habitat`.
        #[arg(long, value_name = "ssh://HOST|FILE")]
        to: String,
        /// Over SSH: install Habitat on the other machine first if it is missing.
        #[arg(long)]
        install: bool,
        /// Encrypt to this public key (`age1pq1...`, from `habitat key` on the
        /// receiving machine) or to the keys in this file. Repeat for several.
        /// Without it, the bundle is locked with a passphrase.
        #[arg(long = "recipient", value_name = "KEY|FILE")]
        recipients: Vec<String>,
        /// Write the bundle without encryption. Anyone with the file can read the agent.
        #[arg(long, conflicts_with = "recipients")]
        no_encrypt: bool,
    },
    /// Bring an agent in from a bundle file made by `habitat move`.
    Import {
        /// The bundle file, or `-` to read it from standard input.
        file: PathBuf,
        /// Identity file to open bundles encrypted to a key. Defaults to this
        /// machine's key (see `habitat key`).
        #[arg(long, value_name = "FILE")]
        identity: Option<PathBuf>,
    },
    /// Print this machine's public key, creating its key the first time.
    /// Other machines encrypt bundles to it with `habitat move --recipient`.
    Key,
    /// Let an agent reach beyond its workspace on this machine, as you: run a
    /// shell, open pages in your browser, read or write a folder, use secrets
    /// and MCP servers. Recorded in its log; dropped when it moves away or
    /// retires.
    Grant {
        /// Name of the agent.
        name: String,
        /// Run programs in a shell, as you.
        #[arg(long)]
        shell: bool,
        /// Open pages in your browser (`browser.show`).
        #[arg(long)]
        browser: bool,
        /// Read files in this folder. Repeat for several.
        #[arg(long, value_name = "DIR")]
        read: Vec<PathBuf>,
        /// Read and write files in this folder. Repeat for several.
        #[arg(long, value_name = "DIR")]
        write: Vec<PathBuf>,
        /// Let the broker use this secret from `habitat secret` in the agent's
        /// requests to the secret's domains. Repeat for several.
        #[arg(long, value_name = "NAME")]
        secret: Vec<String>,
        /// Let it use the tools of this MCP server from `habitat mcp`. The
        /// server runs on this machine, as you. Repeat for several.
        #[arg(long, value_name = "NAME")]
        mcp: Vec<String>,
        /// Let it spawn child agents (`habitat spawn`), each with part of its
        /// budget and no more permissions than it holds.
        #[arg(long)]
        spawn: bool,
        /// With --spawn: how many children it may spawn in all (default 10).
        #[arg(long, value_name = "N", requires = "spawn")]
        max_children: Option<u32>,
        /// With --spawn: how many levels below it (default 2: its children
        /// may spawn their own, and those may not).
        #[arg(long, value_name = "N", requires = "spawn")]
        max_depth: Option<u32>,
    },
    /// Take permissions back. Without options, takes them all.
    Revoke {
        /// Name of the agent.
        name: String,
        /// The shell permission.
        #[arg(long)]
        shell: bool,
        /// The browser permission.
        #[arg(long)]
        browser: bool,
        /// A folder given with --read.
        #[arg(long, value_name = "DIR")]
        read: Vec<PathBuf>,
        /// A folder given with --write.
        #[arg(long, value_name = "DIR")]
        write: Vec<PathBuf>,
        /// A secret given with --secret.
        #[arg(long, value_name = "NAME")]
        secret: Vec<String>,
        /// An MCP server given with --mcp.
        #[arg(long, value_name = "NAME")]
        mcp: Vec<String>,
        /// The permission to spawn agents.
        #[arg(long)]
        spawn: bool,
    },
    /// Manage this machine's MCP servers (`mcp.json` in the Habitat home, in
    /// Claude Code's `.mcp.json` format). Agents use the ones you grant them.
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Manage this machine's secrets: where their values come from and which
    /// domains they may be sent to. Values are never stored by Habitat.
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// Keep agents on schedule: wake sleeping agents when their time comes
    /// and run them, start the children agents spawn, and retire agents whose
    /// lifetime ended. Runs until stopped (Ctrl+C), checking every --interval
    /// seconds.
    Daemon {
        /// Check once and exit, for a scheduler such as cron or Task Scheduler.
        #[arg(long)]
        once: bool,
        /// Seconds between checks.
        #[arg(long, default_value_t = 60, value_name = "SECONDS")]
        interval: u64,
        /// Run at most this many agents at once. Default: as many as fit in
        /// half of this machine's memory, each counted at its VM's size.
        #[arg(long, value_name = "N")]
        max_parallel: Option<usize>,
        /// Stop a run that writes nothing to its history or its output for
        /// this many minutes, and try it again later.
        #[arg(long, default_value_t = 30, value_name = "MINUTES")]
        stall_minutes: u64,
        /// Start in the background, with no window, and return at once (what
        /// the service does on Windows).
        #[arg(long)]
        detach: bool,
    },
    /// Run the daemon as a service of this system: it starts when you log
    /// in, runs in the background and starts again if it stops.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Be told when an agent meets its goal, is blocked or stops: a webhook
    /// (Slack, Discord, any JSON POST) or a command on this machine. Without
    /// options, shows what is set.
    Notify {
        /// An address that receives each event as a JSON POST (`text` and
        /// `content` hold the message, for Slack and Discord).
        #[arg(long, value_name = "URL")]
        webhook: Option<String>,
        /// A command to run for each event, with the event as JSON on its
        /// input and in HABITAT_EVENT, HABITAT_AGENT and HABITAT_TEXT.
        #[arg(long, value_name = "COMMAND")]
        command: Option<String>,
        /// Which events: finished, blocked, stopped, retrying. Default:
        /// finished, blocked and stopped.
        #[arg(long, value_name = "EVENTS", value_delimiter = ',')]
        on: Vec<String>,
        /// Stop telling anything.
        #[arg(long)]
        off: bool,
        /// Send a test event now.
        #[arg(long)]
        test: bool,
    },
    /// Show where agents can run on this machine: the host, and which VM
    /// backends are ready or what each one is missing.
    Bodies,
    /// Install what VMs need on this machine (QEMU, the hypervisor, KVM
    /// access) and download the VM image, asking before each step.
    Setup {
        /// Run every step without asking.
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum McpAction {
    /// Add or replace a server: a local program after `--`, or a remote one
    /// with --url. `${VAR}` in values is read from the environment when an
    /// agent runs.
    Add {
        /// Name agents and grants use, for example `github`.
        name: String,
        /// A remote server's URL (Streamable HTTP).
        #[arg(long, conflicts_with = "command")]
        url: Option<String>,
        /// A header for a remote server, such as `Authorization: Bearer ${TOKEN}`.
        /// Repeat for several.
        #[arg(long = "header", value_name = "NAME: VALUE", requires = "url")]
        headers: Vec<String>,
        /// An environment variable for a local program. Repeat for several.
        #[arg(long = "env", value_name = "VAR=VALUE", conflicts_with = "url")]
        env: Vec<String>,
        /// The program and its arguments, after `--`.
        #[arg(last = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Copy servers from a Claude Code `.mcp.json` (or `~/.claude.json`).
    Import {
        /// The file.
        file: PathBuf,
    },
    /// List the servers.
    List,
    /// Start a server and list its tools, to check that it works.
    Tools {
        /// Name of the server.
        name: String,
    },
    /// Remove a server. Agents granted it can no longer use it.
    Remove {
        /// Name of the server.
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum ServiceAction {
    /// Register the daemon for this Habitat home and start it: a systemd
    /// user service on Linux, a launchd agent on macOS, a sign-in entry on
    /// Windows. No administrator needed.
    Install {
        /// Copy the model keys set in this terminal (OPENROUTER_API_KEY and
        /// the like) to `env` in Habitat's home, readable only by you, where
        /// the daemon reads them.
        #[arg(long)]
        with_keys: bool,
    },
    /// Stop the daemon and remove the registration.
    Uninstall,
    /// Whether the daemon is registered and running.
    Status,
}

#[derive(Debug, Subcommand)]
enum SecretAction {
    /// Add or replace a secret, read from an environment variable when an
    /// agent runs.
    Set {
        /// Name agents use, for example `github`.
        name: String,
        /// Environment variable holding the value, for example `GITHUB_TOKEN`.
        #[arg(long, value_name = "VAR")]
        env: String,
        /// Domain it may be sent to (and its subdomains). Repeat for several.
        #[arg(long = "domain", value_name = "DOMAIN", required = true)]
        domains: Vec<String>,
    },
    /// List secrets, whether their value is available now, and their domains.
    List,
    /// Remove a secret from the registry.
    Remove {
        /// Name of the secret.
        name: String,
    },
}

/// Stack for the command line. Windows gives the main thread 1 MiB, Linux
/// and macOS 8 MiB; parsing this many commands can need more than 1 MiB in
/// a debug build, so every system gets the same 8 MiB thread.
const STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() -> ExitCode {
    let cli = std::thread::Builder::new()
        .name("habitat".into())
        .stack_size(STACK_BYTES)
        .spawn(run_cli);
    match cli {
        Ok(handle) => handle
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(e) => {
            eprintln!("error: cannot start: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_cli() -> ExitCode {
    let cli = Cli::parse();
    let root = match cli
        .home
        .clone()
        .map(|home| home.join("agents"))
        .or_else(default_root)
    {
        Some(root) => root,
        None => {
            eprintln!("error: cannot find a home directory; pass --home or set HABITAT_HOME");
            return ExitCode::FAILURE;
        }
    };
    match execute(cli.command, &root) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            if let Some(CoreError::NotFound(name)) = err.downcast_ref::<CoreError>() {
                eprintln!("Looked in: {}", root.display());
                eprintln!(
                    "Create it with `habitat create {name} --goal ... --done ...`, or see existing agents with `habitat list`."
                );
                eprintln!(
                    "Agents live in $HABITAT_HOME/agents if HABITAT_HOME is set, otherwise in ~/.habitat/agents."
                );
            }
            ExitCode::FAILURE
        }
    }
}

fn execute(command: Command, root: &std::path::Path) -> Result<ExitCode, Box<dyn Error>> {
    match command {
        Command::Init {
            name,
            mind,
            allow_domains,
            dir,
            force,
        } => {
            habitat_core::history::validate_name(&name)?;
            check_domains(&allow_domains)?;
            if let Some(spec) = &mind {
                Minds::from_spec_with(spec, |_| Some(String::new()))?;
            }
            let path = dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("{name}.md"));
            if path.exists() && !force {
                return Err(format!(
                    "{} already exists; edit it, or pass --force to start over",
                    path.display()
                )
                .into());
            }
            std::fs::write(
                &path,
                starter_definition(&name, mind.as_deref(), &allow_domains),
            )?;
            println!("Wrote {}. Next:", path.display());
            println!("  1. Edit it: the goal, how you check it is done, and the prompt.");
            println!("  2. habitat create --from {}", path.display());
            println!("  3. habitat run {name}");
        }
        Command::Create {
            name,
            from,
            goal,
            done,
            budget,
            ttl_days,
            mind,
            allow_domains,
            inputs,
        } => {
            let spec = NewAgent {
                from,
                text: None,
                goal,
                done,
                budget,
                ttl_days,
                mind,
                allow_domains,
                inputs,
            };
            let made = match prepare_agent(spec, &Defaults::default())? {
                Ok(made) => made,
                Err(usage) => {
                    eprintln!("habitat create: {usage}");
                    return Ok(ExitCode::from(2));
                }
            };
            let Some(name) = name.or(made.def.name.clone()) else {
                eprintln!(
                    "habitat create: give the agent a name, or set `name` in the definition."
                );
                return Ok(ExitCode::from(2));
            };
            let history = make_agent(root, &name, &made)?;
            let manifest = history.manifest()?;
            println!("Created agent `{name}` ({})", manifest.agent_id);
            println!("History: {}", history.dir().display());
            if made.mind.is_none() {
                println!(
                    "Next: give it a mind with `habitat set {name} --mind <provider>/<model>`."
                );
            } else {
                println!("Next: `habitat run {name}`.");
            }
        }
        Command::Review {
            pr,
            incremental,
            actions_state,
            post,
            base,
            head,
            repo,
            mind,
            budget,
            out,
        } => {
            return review::review(
                root,
                review::Request {
                    pr,
                    incremental,
                    actions_state,
                    post,
                    repo,
                    base,
                    head,
                    mind,
                    budget,
                    out,
                },
            );
        }
        Command::Spawn {
            parent,
            name,
            from,
            goal,
            done,
            budget,
            ttl_days,
            mind,
            allow_domains,
            inputs,
            shell,
            browser,
            read,
            write,
            secret,
            mcp,
            files,
            spawn,
            max_children,
            max_depth,
        } => {
            let spec = NewAgent {
                from,
                text: None,
                goal,
                done,
                budget,
                ttl_days,
                mind,
                allow_domains,
                inputs,
            };
            let reach = tree::ChildReach {
                permissions: permissions(shell, browser, &read, &write, &secret, &mcp)?,
                spawn: spawn.then_some((max_children, max_depth)),
                files,
            };
            return tree::spawn(root, &parent, name, spec, reach);
        }
        Command::Wait {
            parent,
            children,
            any,
            timeout,
            sleep,
        } => return wait_command(root, &parent, &children, any, timeout.as_deref(), sleep),
        Command::Result {
            parent,
            children,
            json,
        } => {
            let mut history = History::open(root, &parent)?;
            let _lock = lock_run(&history).map_err(|_| {
                format!("`{parent}` is running right now; read its children's results when it is not running")
            })?;
            let names = if children.is_empty() {
                History::children(root, &parent)?
            } else {
                tree::pick_children(root, &history, &children)?
            };
            if names.is_empty() && !json {
                println!("`{parent}` has no children.");
            }
            let mut results = Vec::new();
            for child in &names {
                results.push(tree::collect(root, &mut history, child)?);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                for result in &results {
                    println!("{}", result.describe(&parent));
                }
            }
        }
        Command::Set {
            name,
            from,
            mind,
            allow_domains,
        } => {
            if mind.is_none() && from.is_none() && allow_domains.is_empty() {
                eprintln!("habitat set: pass --from, --mind and/or --allow-domain.");
                return Ok(ExitCode::from(2));
            }
            check_domains(&allow_domains)?;
            let mut history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            let mut mind = mind;
            if let Some(path) = from {
                let text = read_definition(&path)?;
                let def = AgentDefinition::parse(&text)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let fixed = [
                    (
                        "goal",
                        def.goal
                            .as_deref()
                            .is_some_and(|g| g != manifest.goal.objective),
                    ),
                    (
                        "done_when",
                        def.done_when
                            .as_deref()
                            .is_some_and(|d| d != manifest.goal.done_when),
                    ),
                    (
                        "budget_usd",
                        def.budget_usd
                            .is_some_and(|b| b != manifest.limits.budget_usd),
                    ),
                    (
                        "ttl_days",
                        def.ttl_days.is_some_and(|t| t != manifest.limits.ttl_days),
                    ),
                ];
                if let Some((key, _)) = fixed.iter().find(|(_, changed)| *changed) {
                    return Err(format!(
                        "`{key}` differs from the agent's. Goal, done condition, budget and lifetime are fixed \
                         at creation; create a new agent to change them."
                    )
                    .into());
                }
                let digest = history.set_instructions(&text)?;
                println!("Definition updated ({}).", short_digest(&digest));
                if mind.is_none() && def.mind.is_some() && def.mind != manifest.mind {
                    mind = def.mind;
                }
            }
            if !allow_domains.is_empty() {
                let current = history.instructions()?.unwrap_or_default();
                let text = definition::with_list(&current, "allow_domains", &allow_domains);
                history.set_instructions(&text)?;
                println!("It may reach: {}.", reach(&allow_domains));
            }
            if let Some(spec) = mind {
                Minds::from_spec_with(&spec, |_| Some(String::new()))?;
                history.set_mind(&spec)?;
                println!("Mind set to {spec}.");
            }
        }
        Command::List => tree::print_tree(root)?,
        Command::Status { name } => {
            let history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            let records = history.records()?;
            println!("Agent:    {} ({})", manifest.name, manifest.agent_id);
            println!("State:    {:?}", manifest.state);
            println!("Goal:     {}", manifest.goal.objective);
            println!("Done:     {}", manifest.goal.done_when);
            let days = if manifest.limits.ttl_days == 1 {
                "day"
            } else {
                "days"
            };
            println!(
                "Limits:   ${:.2} budget, {} {days}",
                manifest.limits.budget_usd, manifest.limits.ttl_days
            );
            if let Some(text) = history.instructions()?
                && let Some(domains) = AgentDefinition::parse(&text)?.allow_domains
            {
                println!("Domains:  {}", reach(&domains));
            }
            if !manifest.inputs.is_empty() {
                let list: Vec<String> = manifest
                    .inputs
                    .iter()
                    .map(|(k, v)| format!("{k}={}", clip(v, 40)))
                    .collect();
                println!("Inputs:   {}", list.join(", "));
            }
            if let Some(parent) = &manifest.parent {
                println!("Parent:   {parent}");
            }
            if let Some(waiting) = &manifest.waiting {
                println!(
                    "Waiting:  for {} of {} until {}",
                    if waiting.any { "any" } else { "all" },
                    waiting.children.join(", "),
                    manifest.wake_at.as_deref().unwrap_or("?")
                );
            }
            let running =
                manifest.state == LifecycleState::Working && tree::running_now(history.dir());
            if running {
                println!("Running:  now (`habitat log {name}` shows its steps)");
            } else if let Some(halt) = &manifest.halt {
                match (halt.kind, &halt.retry_at) {
                    (HaltKind::Retrying, at) => println!(
                        "Halted:   {}; the daemon tries again at {} (failure {} in a row)",
                        halt.reason,
                        at.as_deref().unwrap_or("its next check"),
                        manifest.failures
                    ),
                    (HaltKind::Blocked, _) => println!(
                        "Blocked:  {}; `habitat wake {name}` lets it go on",
                        halt.reason
                    ),
                }
            }
            let children = History::children(root, &name)?;
            if !children.is_empty() {
                let list: Vec<String> = children
                    .iter()
                    .map(|c| {
                        let state = History::open(root, c)
                            .and_then(|h| h.manifest())
                            .map(|m| format!("{:?}", m.state))
                            .unwrap_or_else(|_| "?".into());
                        format!("{c} ({state})")
                    })
                    .collect();
                println!("Children: {}", list.join(", "));
            }
            if !matches!(
                manifest.state,
                LifecycleState::Retired | LifecycleState::Moving
            ) && let Some(end) =
                when::lifetime_end(&history.lifetime_start()?, manifest.limits.ttl_days)
            {
                println!("Ends:     {}", when::format(end));
            }
            println!("Mind:     {}", manifest.mind.as_deref().unwrap_or("(none)"));
            match history.instructions()? {
                Some(text) => {
                    let def = AgentDefinition::parse(&text).unwrap_or_default();
                    if let Some(preferences) = &def.provider {
                        println!("Provider: {preferences}");
                    }
                    let label = definition_label(&text);
                    let digest = manifest.instructions_digest.as_deref().unwrap_or("");
                    println!(
                        "Def:      {label} ({} chars, {})",
                        text.chars().count(),
                        short_digest(digest)
                    );
                    if let Some(tools) = &def.tools {
                        println!("Tools:    {} + finish", tools.join(", "));
                    }
                    if let Some(checks) = &def.verify {
                        let list: Vec<String> = checks.iter().map(check_label).collect();
                        println!("Verify:   {}", list.join("; "));
                    }
                }
                None => println!("Def:      (none)"),
            }
            let grants = Grants::open(&grants_path(root))?;
            let held: Vec<String> = grants
                .of(&manifest.agent_id.0)
                .iter()
                .map(|g| g.permission.to_string())
                .collect();
            println!(
                "Grants:   {}",
                if held.is_empty() {
                    "none (only its workspace)".to_owned()
                } else {
                    held.join(", ")
                }
            );
            println!("Created:  {}", manifest.created_at);
            let plural = if records.len() == 1 { "" } else { "s" };
            println!("Log:      {} record{plural}", records.len());
            let (calls, spent, unknown, estimated) =
                records
                    .iter()
                    .fold((0, 0.0, 0, 0), |(n, usd, unknown, estimated), r| {
                        match &r.entry {
                            LogEntry::ModelCall { response, .. } => {
                                let guessed = response["cost_estimated"].as_bool() == Some(true);
                                match response["cost_usd"].as_f64() {
                                    Some(cost) => (
                                        n + 1,
                                        usd + cost,
                                        unknown,
                                        estimated + usize::from(guessed),
                                    ),
                                    None => (n + 1, usd, unknown + 1, estimated),
                                }
                            }
                            _ => (n, usd, unknown, estimated),
                        }
                    });
            let mut notes = Vec::new();
            if estimated > 0 {
                notes.push(format!(
                    "{estimated} counted at the default price, as the provider gave none"
                ));
            }
            if unknown > 0 {
                notes.push(format!("{unknown} with unknown cost"));
            }
            let note = if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join("; "))
            };
            println!(
                "Spent:    ${spent:.4} of ${:.2} on {calls} model calls{note}",
                manifest.limits.budget_usd
            );
            let set_aside = habitat_core::history::set_aside_usd(&records);
            if set_aside > 0.0 {
                println!(
                    "Given:    ${set_aside:.2} of its budget to its children (set aside or spent)"
                );
            }
        }
        Command::Memory { name } => {
            let history = History::open(root, &name)?;
            let Recall { facts, summary } = memory::recall(&history.records()?);
            if facts.is_empty() {
                println!("Facts: none saved yet.");
            } else {
                println!("Facts ({}):", facts.len());
                for (key, value) in facts.iter() {
                    println!("  {key}: {value}");
                }
            }
            match summary {
                Some((step, text)) => println!("\nLatest summary (step {step}):\n{text}"),
                None => println!("\nNo summary yet: the conversation has not been compacted."),
            }
        }
        Command::Log { name, json } => {
            let history = History::open(root, &name)?;
            for record in history.records()? {
                if json {
                    match serde_json::to_string(&record) {
                        Ok(line) => println!("{line}"),
                        Err(e) => return Err(CoreError::Corrupt(e.to_string()).into()),
                    }
                } else {
                    println!("{}", summarize(&record));
                }
            }
        }
        Command::Run {
            name,
            mind,
            max_steps,
            reasoning,
            compact_at,
            allow_domains,
            price_in,
            price_out,
            demo,
            crash_after,
            crash_during,
            delay_ms,
            body,
            browser,
            memory,
            cpu,
            ..
        } => {
            if !demo {
                return run_agent(
                    root,
                    &name,
                    mind,
                    price_in,
                    price_out,
                    RunLimits {
                        max_steps,
                        compact_at,
                        reasoning,
                        body,
                        browser,
                        memory,
                        cpu,
                    },
                    allow_domains,
                );
            }
            let mind = mind
                .map(|spec| build_mind(&spec, price_in, price_out))
                .transpose()?;
            let mut runner = Runner::new(History::open(root, &name)?)?;
            let options = demo::DemoOptions {
                crash_after,
                crash_during,
                delay: Duration::from_millis(delay_ms),
                mind: mind.as_ref().map(|m| m as &dyn Mind),
            };
            demo::run(&mut runner, &options)?;
        }
        Command::Sleep {
            name,
            until,
            reason,
        } => {
            let mut history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            refuse_if(
                &manifest,
                &[LifecycleState::Retired, LifecycleState::Moving],
                "sleep",
            )?;
            let at = when::format(when::parse(&until, when::now())?);
            history.sleep(&at, reason.as_deref())?;
            println!("`{name}` sleeps until {at}. `habitat run {name}` continues it after that.");
        }
        Command::Notify {
            webhook,
            command,
            on,
            off,
            test,
        } => {
            let mut settings = notify::Notify::load(root)?;
            if let Some(bad) = on.iter().find(|e| !notify::EVENTS.contains(&e.as_str())) {
                return Err(format!(
                    "--on: `{bad}` is not an event; use {}",
                    notify::EVENTS.join(", ")
                )
                .into());
            }
            if off {
                settings = notify::Notify::default();
                settings.save(root)?;
                println!("Notifications are off.");
                return Ok(ExitCode::SUCCESS);
            }
            let changed = webhook.is_some() || command.is_some() || !on.is_empty();
            if let Some(url) = webhook {
                if !url.starts_with("https://") && !url.starts_with("http://") {
                    return Err(
                        "--webhook: expected an address such as https://hooks.slack.com/...".into(),
                    );
                }
                settings.webhook = Some(url);
            }
            if let Some(command) = command {
                settings.command = Some(command);
            }
            if !on.is_empty() {
                settings.events = on;
            }
            if changed {
                settings.save(root)?;
            }
            if settings.is_off() {
                println!(
                    "Notifications are off. Set one with `habitat notify --webhook URL` or `--command COMMAND`."
                );
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(url) = &settings.webhook {
                // The address is as good as a key: show only where it goes.
                let host = url
                    .split("://")
                    .nth(1)
                    .and_then(|r| r.split('/').next())
                    .unwrap_or(url);
                println!("Webhook:  {host}/...");
            }
            if let Some(command) = &settings.command {
                println!("Command:  {command}");
            }
            println!("Events:   {}", settings.events().join(", "));
            println!("Settings: {}", notify::path(root).display());
            if test {
                let problems = settings.send(
                    settings.events()[0].as_str(),
                    "test",
                    "Habitat test notification: this is where you will hear about your agents.",
                );
                if problems.is_empty() {
                    println!("Sent a test notification.");
                } else {
                    for problem in &problems {
                        eprintln!("habitat notify: {problem}");
                    }
                    return Ok(ExitCode::from(1));
                }
            }
        }
        Command::Wake { name } => {
            let mut history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            if manifest.halt.is_some() && manifest.state == LifecycleState::Working {
                history.release()?;
                println!(
                    "`{name}` may go on: the daemon runs it at its next check, or `habitat run {name}` now."
                );
                return Ok(ExitCode::SUCCESS);
            }
            if manifest.state != LifecycleState::Sleeping {
                eprintln!(
                    "habitat wake: `{name}` is not sleeping ({:?}).",
                    manifest.state
                );
                return Ok(ExitCode::from(2));
            }
            history.wake()?;
            println!("`{name}` is awake. `habitat run {name}` continues it.");
        }
        Command::Mutate {
            name,
            from,
            goal,
            done,
            add_budget,
            ttl_days,
        } => {
            let mut history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            refuse_if(&manifest, &[LifecycleState::Moving], "mutate")?;
            if add_budget.is_some_and(|b| b < 0.0) {
                return Err("--add-budget cannot be negative".into());
            }
            let (text, def) = match &from {
                Some(path) => {
                    let text = read_definition(path)?;
                    let def = AgentDefinition::parse(&text)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    (Some(text), def)
                }
                None => (None, AgentDefinition::default()),
            };
            if from.is_none()
                && goal.is_none()
                && done.is_none()
                && (add_budget.is_some() || ttl_days.is_some())
            {
                // More budget or time for the same goal.
                let limits = Limits {
                    budget_usd: manifest.limits.budget_usd + add_budget.unwrap_or(0.0),
                    ttl_days: ttl_days.unwrap_or(manifest.limits.ttl_days),
                };
                history.set_limits(limits.clone())?;
                println!(
                    "`{name}` keeps its goal. Budget ${:.2}, {} days.",
                    limits.budget_usd, limits.ttl_days
                );
                if manifest
                    .halt
                    .as_ref()
                    .is_some_and(|h| h.kind == HaltKind::Blocked)
                {
                    println!("It is blocked; `habitat wake {name}` lets it go on.");
                }
                return Ok(ExitCode::SUCCESS);
            }
            let (Some(objective), Some(done_when)) =
                (goal.or(def.goal.clone()), done.or(def.done_when.clone()))
            else {
                eprintln!(
                    "habitat mutate: pass --goal and --done, or a definition with `goal` and `done_when`."
                );
                return Ok(ExitCode::from(2));
            };
            if let Some(spec) = &def.mind {
                Minds::from_spec_with(spec, |_| Some(String::new()))?;
            }
            let budget_usd = match (add_budget, def.budget_usd) {
                (Some(add), _) => manifest.limits.budget_usd + add,
                (None, Some(total)) => total,
                (None, None) => manifest.limits.budget_usd,
            };
            let limits = Limits {
                budget_usd,
                ttl_days: ttl_days
                    .or(def.ttl_days)
                    .unwrap_or(manifest.limits.ttl_days),
            };
            let first_step = history.last_step()?.map_or(1, |s| s + 1);
            history.mutate(
                Goal {
                    objective: objective.clone(),
                    done_when,
                },
                limits.clone(),
                first_step,
            )?;
            if let Some(text) = &text {
                history.set_instructions(text)?;
            }
            if let Some(spec) = def.mind.filter(|m| Some(m) != manifest.mind.as_ref()) {
                history.set_mind(&spec)?;
            }
            println!(
                "`{name}` has a new goal from step {first_step}: {objective}\nBudget ${:.2}, {} days. Its memory and files stay.",
                limits.budget_usd, limits.ttl_days
            );
            if text.is_none() && history.instructions()?.is_some() {
                println!(
                    "note: its definition was written for its previous goal and may contradict the new one. \
                     Update both together with `habitat mutate {name} --from <file>`, or the prompt alone with \
                     `habitat set {name} --from <file>`."
                );
            }
        }
        Command::Retire { name, reason } => {
            let mut history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            refuse_if(
                &manifest,
                &[LifecycleState::Retired, LifecycleState::Moving],
                "retire",
            )?;
            let path = tree::retire(
                root,
                &mut history,
                Ending::RetiredByOwner(reason.as_deref()),
            )?;
            println!("`{name}` is retired. Its legacy: {}", path.display());
            for line in
                tree::stop_children(root, &name, &format!("its parent `{name}` was retired"))?
            {
                println!("{line}");
            }
        }
        Command::Move {
            name,
            to,
            install,
            recipients,
            no_encrypt,
        } => {
            if let Some(why) = tree::holds_move(root, &History::open(root, &name)?.manifest()?)? {
                return Err(format!("cannot move `{name}`: {why}").into());
            }
            if let Some(target) = remote::SshTarget::parse(&to) {
                if no_encrypt || !recipients.is_empty() {
                    return Err("over SSH the agent is always sealed to the keys of both machines; drop --recipient and --no-encrypt".into());
                }
                return move_over_ssh(root, &name, &target?, install);
            }
            if install {
                return Err("--install is for moves over SSH (--to ssh://host)".into());
            }
            let to = PathBuf::from(to);
            let mut history = History::open(root, &name)?;
            history.manifest()?;
            let (seal, how) = if no_encrypt {
                (
                    bundle::Seal::Plain,
                    "not encrypted: anyone with the file can read it",
                )
            } else if !recipients.is_empty() {
                (
                    bundle::Seal::Recipients(parse_recipients(&recipients)?),
                    "encrypted to the given public key; the receiving machine opens it with its own key",
                )
            } else {
                (
                    bundle::Seal::Passphrase(read_passphrase(true)?),
                    "locked with your passphrase; it is asked for again on import",
                )
            };
            if to.exists() {
                return Err(format!("{} already exists", to.display()).into());
            }
            let dropped = Grants::open(&grants_path(root))?.revoke(
                &mut history,
                None,
                "moved away: permissions stay with the machine",
            )?;
            let info = bundle::move_out(&mut history, &to, &body_label(), &seal)?;
            print_left_out(&info.left_out);
            if !dropped.is_empty() {
                println!(
                    "Its {} permission(s) on this machine were dropped; grant them again where it lands.",
                    dropped.len()
                );
            }
            println!(
                "`{}` moved out to {} ({how}). It no longer runs here.\nOn the other machine: habitat import {}",
                info.name,
                to.display(),
                to.file_name().and_then(|n| n.to_str()).unwrap_or("<file>")
            );
        }
        Command::Grant {
            name,
            shell,
            browser,
            read,
            write,
            secret,
            mcp,
            spawn,
            max_children,
            max_depth,
        } => {
            let mut history = History::open(root, &name)?;
            let manifest = history.manifest()?;
            refuse_if(
                &manifest,
                &[LifecycleState::Retired, LifecycleState::Moving],
                "grant permissions to",
            )?;
            let registry = Secrets::open(&secrets_path(root))?;
            if let Some(unknown) = secret.iter().find(|s| registry.get(s).is_none()) {
                return Err(format!(
                    "no secret `{unknown}` on this machine; add it with `habitat secret set {unknown} --env VAR --domain DOMAIN`"
                )
                .into());
            }
            let servers = habitat_runtime::mcp::McpConfig::load(&mcp_path(root))?;
            if let Some(unknown) = mcp.iter().find(|m| !servers.servers.contains_key(*m)) {
                return Err(format!(
                    "no MCP server `{unknown}` on this machine; add it with `habitat mcp add {unknown} -- COMMAND` or `habitat mcp import .mcp.json`"
                )
                .into());
            }
            let mut wanted = permissions(shell, browser, &read, &write, &secret, &mcp)?;
            let mut grants = Grants::open(&grants_path(root))?;
            let parent = tree::parent_of(root, &manifest);
            if spawn {
                // A child's defaults are its parent's: as many children, one level less.
                let (children, levels) = parent
                    .as_ref()
                    .and_then(|(_, id)| grants.spawn_of(id))
                    .map_or((tree::DEFAULT_CHILDREN, tree::DEFAULT_DEPTH), |(c, d)| {
                        (c, d.saturating_sub(1))
                    });
                let depth = max_depth.unwrap_or(levels);
                if depth == 0 {
                    return Err(match &parent {
                        Some((p, _)) => format!(
                            "`{name}` cannot get spawn: it works for `{p}`, whose children may not spawn"
                        ),
                        None => "--max-depth must be at least 1".to_owned(),
                    }
                    .into());
                }
                wanted.push(Permission::Spawn {
                    children: max_children.unwrap_or(children),
                    depth,
                });
            }
            if wanted.is_empty() {
                return Err(
                    "say what to grant: --shell, --browser, --read DIR, --write DIR, --secret NAME, --mcp NAME or --spawn".into(),
                );
            }
            if let Some((parent, parent_id)) = &parent
                && let Some(over) = wanted.iter().find(|p| !grants.covers(parent_id, p))
            {
                return Err(format!(
                    "`{name}` cannot get {over}: it works for `{parent}`, and a child never holds more than its parent"
                )
                .into());
            }
            if spawn {
                // A new spawn permission replaces the old one.
                let old: Vec<Permission> = grants
                    .of(&manifest.agent_id.0)
                    .iter()
                    .map(|g| g.permission.clone())
                    .filter(|p| matches!(p, Permission::Spawn { .. }) && !wanted.contains(p))
                    .collect();
                if !old.is_empty() {
                    grants.revoke(&mut history, Some(&old), "replaced")?;
                }
            }
            let added = grants.grant(&mut history, &wanted, &host_label())?;
            if added.is_empty() {
                println!("`{name}` already had those permissions.");
            } else {
                for permission in &added {
                    println!("granted  {permission}");
                }
                if added.iter().any(|p| !matches!(p, Permission::Spawn { .. })) {
                    eprintln!(
                        "note: on this machine `{name}` now acts as you for these. Pages and files it reads can try to steer it; grant only what its task needs."
                    );
                }
            }
        }
        Command::Revoke {
            name,
            shell,
            browser,
            read,
            write,
            secret,
            mcp,
            spawn,
        } => {
            let mut history = History::open(root, &name)?;
            let mut wanted = permissions(shell, browser, &read, &write, &secret, &mcp)?;
            let mut grants = Grants::open(&grants_path(root))?;
            if spawn {
                let id = history.manifest()?.agent_id.0;
                if let Some((children, depth)) = grants.spawn_of(&id) {
                    wanted.push(Permission::Spawn { children, depth });
                }
            }
            let which = (!wanted.is_empty()).then_some(wanted.as_slice());
            let removed = grants.revoke(&mut history, which, "revoked by its owner")?;
            if removed.is_empty() {
                println!("`{name}` had none of those permissions.");
            }
            for permission in &removed {
                println!("revoked  {permission}");
            }
            for line in tree::prune(root, &mut grants, &name)? {
                println!("{line}");
            }
        }
        Command::Mcp { action } => mcp_command(root, action)?,
        Command::Secret { action } => {
            let mut registry = Secrets::open(&secrets_path(root))?;
            match action {
                SecretAction::Set { name, env, domains } => {
                    let source = habitat_core::SecretRef::parse(&format!("secret://env/{env}"))?;
                    registry.set(&name, source, domains)?;
                    let spec = registry.get(&name).ok_or("secret not saved")?;
                    println!(
                        "secret `{name}`: from ${env}, only to {}",
                        spec.domains.join(", ")
                    );
                    if spec.value().is_none() {
                        eprintln!(
                            "note: ${env} is not set in this terminal; set it before running agents."
                        );
                    }
                    println!("Give it to an agent with `habitat grant <agent> --secret {name}`.");
                }
                SecretAction::List => {
                    let mut any = false;
                    for (name, spec) in registry.all() {
                        any = true;
                        println!(
                            "{name:<16} {:<28} {:<9} {}",
                            spec.source.0.trim_start_matches("secret://env/").to_owned() + " (env)",
                            if spec.value().is_some() {
                                "set"
                            } else {
                                "not set"
                            },
                            spec.domains.join(", ")
                        );
                    }
                    if !any {
                        println!(
                            "No secrets. Add one with `habitat secret set NAME --env VAR --domain DOMAIN`."
                        );
                    }
                }
                SecretAction::Remove { name } => {
                    if registry.remove(&name)? {
                        println!(
                            "secret `{name}` removed; agents granted it can no longer use it."
                        );
                    } else {
                        println!("no secret `{name}`.");
                    }
                }
            }
        }
        Command::Daemon {
            once,
            interval,
            max_parallel,
            stall_minutes,
            detach,
        } => {
            let home = root.parent().unwrap_or(root).to_owned();
            if detach {
                service::detach(&home, &service::program()?)?;
                println!(
                    "The daemon is running in the background; see {}.",
                    home.join("daemon.log").display()
                );
                return Ok(ExitCode::SUCCESS);
            }
            // One daemon per home: two would start the same agents.
            std::fs::create_dir_all(&home)?;
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(service::daemon_lock_path(&home))?;
            if let Err(std::fs::TryLockError::WouldBlock) = lock.try_lock() {
                println!(
                    "A daemon is already running for {}; nothing to do.",
                    home.display()
                );
                return Ok(ExitCode::SUCCESS);
            }
            let _ = std::fs::write(home.join("daemon.pid"), std::process::id().to_string());
            let env = service::load_env(&home);
            let keys: Vec<String> = env.iter().map(|(k, _)| k.clone()).collect();
            let (budget, total) = daemon::default_budget_mib();
            if !once {
                let memory = match total {
                    Some(total) => {
                        format!("{budget} MiB for agents (half of this machine's {total} MiB)")
                    }
                    None => format!("{budget} MiB for agents"),
                };
                let parallel = max_parallel
                    .map(|n| format!(", at most {n} at once"))
                    .unwrap_or_default();
                let keys = if keys.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; read {} from {}",
                        keys.join(", "),
                        service::env_path(&home).display()
                    )
                };
                daemon_log(
                    root,
                    &format!(
                        "daemon started: checking {} every {interval}s; {memory}{parallel}{keys}",
                        root.display()
                    ),
                );
            }
            let mut supervisor =
                daemon::Supervisor::new(root, daemon::this_program(env), budget, max_parallel);
            supervisor.set_stall(Duration::from_secs(stall_minutes.max(1) * 60));
            supervisor.serve(Duration::from_secs(interval.max(5)), once);
        }
        Command::Service { action } => {
            let home = root.parent().unwrap_or(root).to_owned();
            match action {
                ServiceAction::Install { with_keys } => {
                    if with_keys {
                        let copied = service::save_keys(&home)?;
                        if copied.is_empty() {
                            println!(
                                "No model keys are set in this terminal ({}); nothing copied.",
                                service::KEY_VARS.join(", ")
                            );
                        } else {
                            println!(
                                "Copied {} to {} (readable only by you).",
                                copied.join(", "),
                                service::env_path(&home).display()
                            );
                        }
                    } else if !service::env_path(&home).exists() {
                        println!(
                            "note: the service does not see this terminal's variables. Put the model keys in {} \
                             (`NAME=value` lines), or install again with --with-keys to copy them from here.",
                            service::env_path(&home).display()
                        );
                    }
                    let running_before = service::daemon_running(&home);
                    println!("{}", service::install(&home)?);
                    if running_before {
                        println!(
                            "note: a daemon was already running for this home (in a terminal?), so it keeps the work. \
                             Stop it; the service starts the daemon again at your next login, or now with \
                             `habitat service install` once more."
                        );
                    }
                    println!("What it does: {}", home.join("daemon.log").display());
                }
                ServiceAction::Uninstall => println!("{}", service::uninstall(&home)?),
                ServiceAction::Status => {
                    let status = service::status(&home);
                    println!(
                        "Service:  {}",
                        status
                            .installed
                            .as_deref()
                            .unwrap_or("not installed (`habitat service install`)")
                    );
                    println!(
                        "Daemon:   {}",
                        if service::daemon_running(&home) {
                            "running"
                        } else {
                            "not running"
                        }
                    );
                    let env = service::env_path(&home);
                    println!(
                        "Keys:     {}",
                        if env.exists() {
                            env.display().to_string()
                        } else {
                            "none saved (the daemon sees only its own environment)".to_owned()
                        }
                    );
                    if let Ok(log) = std::fs::read_to_string(home.join("daemon.log")) {
                        let lines: Vec<&str> = log.lines().collect();
                        println!("Last:");
                        for line in &lines[lines.len().saturating_sub(5)..] {
                            println!("  {line}");
                        }
                    }
                }
            }
        }
        Command::Bodies => {
            print_bodies(root);
        }
        Command::Setup { yes } => setup::run(root, yes)?,
        Command::Key => {
            let path = identity_path(root);
            let (identity, created) = keys::load_or_create(&path)?;
            if created {
                eprintln!("Created this machine's key.");
            }
            eprintln!(
                "Secret key: {} (keep it private and back it up: without it, bundles sent to this machine cannot be opened)",
                path.display()
            );
            eprintln!(
                "Public key below. Save it with `habitat key > this-machine.pub`; senders use `habitat move <agent> --to <file> --recipient this-machine.pub`."
            );
            println!("{}", keys::public_key(&identity));
        }
        Command::Import { file, identity } => {
            // A bundle sent over SSH arrives on standard input.
            let piped = file.as_os_str() == "-";
            let file = if piped {
                let path = root
                    .parent()
                    .unwrap_or(root)
                    .join("inbox")
                    .join("ssh.habitat");
                std::fs::create_dir_all(path.parent().ok_or("no inbox folder")?)?;
                let mut out = std::fs::File::create(&path)?;
                std::io::copy(&mut std::io::stdin().lock(), &mut out)?;
                path
            } else {
                file
            };
            let imported = import_bundle(root, &file, identity);
            // Done with it: a piped bundle, or one a failed move left in the outbox.
            let outbox = root.parent().unwrap_or(root).join("outbox");
            let leftover =
                file.parent().and_then(|d| d.canonicalize().ok()) == outbox.canonicalize().ok();
            if piped || (imported.is_ok() && leftover) {
                let _ = std::fs::remove_file(&file);
            }
            imported?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `habitat move NAME --to ssh://HOST`: makes sure Habitat runs there, seals
/// the agent to that machine's key and this one's, sends it over SSH and
/// imports it there. If sending fails, the bundle stays in `outbox/`, and
/// `habitat import` brings the agent back here (it is sealed to this machine
/// too) or anywhere it is copied to.
fn move_over_ssh(
    root: &std::path::Path,
    name: &str,
    target: &remote::SshTarget,
    install: bool,
) -> Result<ExitCode, Box<dyn Error>> {
    let mut history = History::open(root, name)?;
    history.manifest()?;
    let place = target.label();

    eprintln!("Checking Habitat on {place}...");
    let version = match target.version()? {
        Some(version) => version,
        None if install => {
            eprintln!("Installing Habitat on {place}...");
            let status = target.shell(remote::INSTALL).status()?;
            if !status.success() {
                return Err(format!("installing Habitat on {place} failed").into());
            }
            target
                .version()?
                .ok_or_else(|| format!("Habitat is still not found on {place} after installing"))?
        }
        None => {
            return Err(format!(
                "Habitat is not installed on {place}. Install it there and try again, or add --install:\n  ssh {}{} '{}'",
                target.port.map(|p| format!("-p {p} ")).unwrap_or_default(),
                target.dest,
                remote::INSTALL
            )
            .into());
        }
    };
    let here = env!("CARGO_PKG_VERSION");
    if version != here {
        eprintln!("note: {place} has Habitat {version} and this machine {here}.");
    }

    // Sealed to both machines: there it is opened with that machine's key,
    // and if sending fails it can still be imported back here.
    let theirs = target.public_key()?;
    let (ours, _) = keys::load_or_create(&identity_path(root))?;
    let mut recipients = parse_recipients(&[theirs])?;
    recipients.push(keys::parse_recipient(&keys::public_key(&ours))?);

    let outbox = root.parent().unwrap_or(root).join("outbox");
    std::fs::create_dir_all(&outbox)?;
    let file = outbox.join(format!("{name}.habitat"));
    if file.exists() {
        return Err(format!(
            "{} is left from an earlier move. Import it (`habitat import {}`) or delete it first",
            file.display(),
            file.display()
        )
        .into());
    }
    let dropped = Grants::open(&grants_path(root))?.revoke(
        &mut history,
        None,
        "moved away: permissions stay with the machine",
    )?;
    bundle::move_out(
        &mut history,
        &file,
        &body_label(),
        &bundle::Seal::Recipients(recipients),
    )?;

    eprintln!("Sending `{name}` to {place}...");
    let sent = target
        .habitat(&["import", "-"])
        .stdin(std::fs::File::open(&file)?)
        .status();
    match sent {
        Ok(status) if status.success() => {
            let _ = std::fs::remove_file(&file);
            if !dropped.is_empty() {
                println!(
                    "Its {} permission(s) on this machine were dropped; grant them again there.",
                    dropped.len()
                );
            }
            println!("`{name}` now lives on {place} and no longer runs here.");
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(format!(
            "sending `{name}` to {place} failed. It is not running anywhere; it waits in {}.\nBring it back here with `habitat import {}`, or copy that file there and run `habitat import` on that machine",
            file.display(),
            file.display()
        )
        .into()),
    }
}

/// What `create` and `spawn` make an agent from: flags, a definition, or both.
#[derive(Debug, Default)]
struct NewAgent {
    from: Option<PathBuf>,
    /// A definition's text, when it does not come from a file.
    text: Option<String>,
    goal: Option<String>,
    done: Option<String>,
    budget: Option<f64>,
    ttl_days: Option<u32>,
    mind: Option<String>,
    allow_domains: Vec<String>,
    inputs: Vec<String>,
}

/// What an agent gets when neither its flags nor its definition say.
#[derive(Debug)]
struct Defaults {
    budget_usd: f64,
    ttl_days: u32,
    mind: Option<String>,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            budget_usd: 10.0,
            ttl_days: 30,
            mind: None,
        }
    }
}

/// An agent ready to be created.
#[derive(Debug)]
struct Prepared {
    goal: Goal,
    limits: Limits,
    /// Its definition, inputs filled in and domains saved.
    text: Option<String>,
    /// The definition as it was read, inputs filled in.
    def: AgentDefinition,
    mind: Option<String>,
    inputs: std::collections::BTreeMap<String, String>,
}

/// Reads and checks everything an agent is made from, before anything is
/// created. The inner error is a usage message (exit code 2).
fn prepare_agent(
    spec: NewAgent,
    defaults: &Defaults,
) -> Result<Result<Prepared, String>, Box<dyn Error>> {
    // Check every input before creating anything.
    let values = parse_inputs(&spec.inputs)?;
    let source = match (&spec.from, spec.text) {
        (Some(path), _) => Some((read_definition(path)?, path.display().to_string())),
        (None, Some(text)) => Some((text, "definition".to_owned())),
        (None, None) => None,
    };
    let (text, def) = match source {
        Some((raw, label)) => {
            let declared = AgentDefinition::parse(&raw)
                .map_err(|e| format!("{label}: {e}"))?
                .inputs;
            check_inputs(declared.as_deref(), &values)?;
            let text =
                definition::fill_inputs(&raw, &values).map_err(|e| format!("{label}: {e}"))?;
            let def = AgentDefinition::parse(&text).map_err(|e| format!("{label}: {e}"))?;
            if let Some(schema) = &def.output_schema {
                habitat_runtime::verify::check_schema(schema)
                    .map_err(|e| format!("{label}: {e}"))?;
            }
            (Some(text), def)
        }
        None => (None, AgentDefinition::default()),
    };
    let goal = spec
        .goal
        .map(|g| definition::fill_inputs(&g, &values))
        .transpose()?;
    let done = spec
        .done
        .map(|d| definition::fill_inputs(&d, &values))
        .transpose()?;
    let (Some(objective), Some(done_when)) =
        (goal.or(def.goal.clone()), done.or(def.done_when.clone()))
    else {
        return Ok(Err(
            "an agent needs a goal and a done condition. Pass --goal and --done, \
             or set `goal` and `done_when` in the definition's frontmatter."
                .into(),
        ));
    };
    let mind = spec.mind.or(def.mind.clone()).or(defaults.mind.clone());
    if let Some(spec) = &mind {
        Minds::from_spec_with(spec, |_| Some(String::new()))?;
    }
    let limits = Limits {
        budget_usd: spec
            .budget
            .or(def.budget_usd)
            .unwrap_or(defaults.budget_usd),
        ttl_days: spec.ttl_days.or(def.ttl_days).unwrap_or(defaults.ttl_days),
    };
    let text = if spec.allow_domains.is_empty() {
        text
    } else {
        check_domains(&spec.allow_domains)?;
        Some(definition::with_list(
            text.as_deref().unwrap_or(""),
            "allow_domains",
            &spec.allow_domains,
        ))
    };
    Ok(Ok(Prepared {
        goal: Goal {
            objective,
            done_when,
        },
        limits,
        text,
        def,
        mind,
        inputs: values,
    }))
}

/// Creates the agent: its history, definition, mind and inputs.
fn make_agent(
    root: &std::path::Path,
    name: &str,
    made: &Prepared,
) -> Result<History, Box<dyn Error>> {
    let mut history = History::create(root, name, made.goal.clone(), made.limits.clone())?;
    if let Some(text) = &made.text {
        history.set_instructions(text)?;
    }
    if let Some(spec) = &made.mind {
        history.set_mind(spec)?;
    }
    if !made.inputs.is_empty() {
        history.set_inputs(made.inputs.clone())?;
    }
    Ok(history)
}

/// `name=value` pairs from `--input`, by name.
fn parse_inputs(
    pairs: &[String],
) -> Result<std::collections::BTreeMap<String, String>, Box<dyn Error>> {
    let mut values = std::collections::BTreeMap::new();
    for pair in pairs {
        let Some((name, value)) = pair.split_once('=') else {
            return Err(format!("`{pair}`: write an input as name=value").into());
        };
        let name = name.trim();
        if !definition::valid_input_name(name) {
            return Err(format!("`{name}` cannot name an input: use a-z, 0-9, `_` and `-`").into());
        }
        if values.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err(format!("input `{name}` is given twice").into());
        }
    }
    Ok(values)
}

/// When a definition lists its inputs, every one must be given, and nothing
/// else: a typo is caught before the agent exists.
fn check_inputs(
    declared: Option<&[String]>,
    values: &std::collections::BTreeMap<String, String>,
) -> Result<(), Box<dyn Error>> {
    let Some(declared) = declared else {
        return Ok(());
    };
    let missing: Vec<&String> = declared
        .iter()
        .filter(|d| !values.contains_key(*d))
        .collect();
    if !missing.is_empty() {
        let flags: Vec<String> = missing.iter().map(|m| format!("--input {m}=...")).collect();
        return Err(format!("this definition needs {}", flags.join(" ")).into());
    }
    if let Some(extra) = values.keys().find(|k| !declared.contains(k)) {
        return Err(format!(
            "`{extra}` is not one of this definition's inputs ({})",
            declared.join(", ")
        )
        .into());
    }
    Ok(())
}

/// Refuses domains that are not domains: no scheme, path, port or spaces.
fn check_domains(domains: &[String]) -> Result<(), Box<dyn Error>> {
    for domain in domains {
        let ok = domain == "*"
            || (!domain.is_empty()
                && domain
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'));
        if !ok {
            return Err(format!(
                "`{domain}` is not a domain; write it like `api.example.com` (no https://, path or port), or `*` for any"
            )
            .into());
        }
    }
    Ok(())
}

/// `api.a.com, b.com`, or `any domain`.
fn reach(domains: &[String]) -> String {
    if domains.iter().any(|d| d == "*") {
        "any domain".into()
    } else if domains.is_empty() {
        "no domain".into()
    } else {
        domains.join(", ")
    }
}

/// Lists the links a bundle left out, if any.
fn print_left_out(left_out: &[String]) {
    if left_out.is_empty() {
        return;
    }
    println!(
        "{} link(s) stayed behind: links point at places on this machine, so they do not travel.",
        left_out.len()
    );
    for path in left_out.iter().take(10) {
        println!("  {path}");
    }
    if left_out.len() > 10 {
        println!("  ...");
    }
}

/// What someone importing an agent should know: where it came from, what
/// changed on the way and what stayed with the old machine.
fn arrival_notes(name: &str, arrival: &bundle::Arrival) -> Result<Vec<String>, Box<dyn Error>> {
    let mut notes = Vec::new();
    if let Some(origin) = &arrival.info.origin {
        notes.push(format!(
            "It comes from {} ({}) with Habitat {}.",
            system_name(&origin.os),
            origin.arch,
            origin.habitat
        ));
        if origin.arch != std::env::consts::ARCH {
            notes.push(format!(
                "Programs built there for {} do not run on this {} machine; if its workspace has any, it builds them again.",
                origin.arch,
                std::env::consts::ARCH
            ));
        }
        if newer(&origin.habitat, env!("CARGO_PKG_VERSION")) {
            notes.push(format!(
                "That Habitat is newer than this one ({}); update here if anything fails.",
                env!("CARGO_PKG_VERSION")
            ));
        }
    }
    if !arrival.renamed.is_empty() {
        notes.push(format!(
            "{} file name(s) cannot exist on this system and were renamed:",
            arrival.renamed.len()
        ));
        for (from, to) in arrival.renamed.iter().take(10) {
            notes.push(format!("  {from} -> {to}"));
        }
        if arrival.renamed.len() > 10 {
            notes.push("  ...".into());
        }
    }
    let left_out = &arrival.info.left_out;
    if !left_out.is_empty() {
        notes.push(format!(
            "{} link(s) stayed on the old machine:",
            left_out.len()
        ));
        for path in left_out.iter().take(10) {
            notes.push(format!("  {path}"));
        }
        if left_out.len() > 10 {
            notes.push("  ...".into());
        }
    }
    if let Some(text) = arrival.history.instructions()?
        && let Some(domains) = AgentDefinition::parse(&text)?.allow_domains
    {
        notes.push(format!(
            "It may reach {}, as its definition says (change it with `habitat set {name} --allow-domain`).",
            reach(&domains)
        ));
    }
    let dropped = dropped_on_last_move(&arrival.history)?;
    if !dropped.is_empty() {
        notes.push(
            "Permissions stay with each machine. It had these on the old one; give them again here if it still needs them:"
                .into(),
        );
        for permission in &dropped {
            notes.push(format!("  {}", grant_again(name, permission)));
        }
    }
    notes.push(
        "Only its history and workspace travel: whatever it installed elsewhere in its old body is installed again when it needs it."
            .into(),
    );
    Ok(notes)
}

/// The permissions taken away when the agent last left a machine.
fn dropped_on_last_move(history: &History) -> Result<Vec<String>, Box<dyn Error>> {
    let mut pending = Vec::new();
    let mut last = Vec::new();
    for record in history.records()? {
        match record.entry {
            LogEntry::Revoked { permission, reason } if reason.starts_with("moved away") => {
                pending.push(permission)
            }
            LogEntry::Moved { to_body, .. } if to_body.starts_with("bundle:") => {
                last = std::mem::take(&mut pending);
            }
            _ => {}
        }
    }
    Ok(last)
}

/// The command that gives `permission` (as written in the history) again.
fn grant_again(name: &str, permission: &str) -> String {
    let (kind, value) = permission.split_once(':').unwrap_or((permission, ""));
    match kind {
        "shell" => format!("habitat grant {name} --shell"),
        "browser" => format!("habitat grant {name} --browser"),
        "read" | "write" => {
            format!("habitat grant {name} --{kind} <folder here>   (there: {value})")
        }
        "secret" => format!(
            "habitat secret set {value} --env VAR --domain DOMAIN, then habitat grant {name} --secret {value}"
        ),
        "mcp" => {
            format!("habitat mcp add {value} -- COMMAND, then habitat grant {name} --mcp {value}")
        }
        "spawn" => format!("habitat grant {name} --spawn"),
        _ => format!("{permission} (give it again with `habitat grant`)"),
    }
}

/// `macos` as `macOS`.
fn system_name(os: &str) -> &str {
    match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// Whether version `a` is newer than `b` (`major.minor.patch`).
fn newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.split(['.', '-'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    parse(a) > parse(b)
}

/// Imports the bundle in `file`, opened with `identity` or this machine's key.
fn import_bundle(
    root: &std::path::Path,
    file: &std::path::Path,
    identity: Option<PathBuf>,
) -> Result<(), Box<dyn Error>> {
    let unlock = match bundle::sealing(file)? {
        bundle::Sealing::Plain => {
            eprintln!("note: this bundle is not encrypted.");
            bundle::Unlock::default()
        }
        bundle::Sealing::Passphrase => bundle::Unlock {
            passphrase: Some(read_passphrase(false)?),
            ..bundle::Unlock::default()
        },
        bundle::Sealing::Recipients => {
            let path = identity.unwrap_or_else(|| identity_path(root));
            let key = keys::load(&path)?.ok_or_else(|| {
                format!(
                    "this bundle is encrypted to a public key, and there is no key at {}. Pass --identity, or run `habitat key` here and have the sender encrypt to it",
                    path.display()
                )
            })?;
            bundle::Unlock {
                identities: vec![key],
                ..bundle::Unlock::default()
            }
        }
    };
    let arrival = bundle::move_in(root, file, &body_label(), &unlock)?;
    let history = &arrival.history;
    let manifest = history.manifest()?;
    println!(
        "`{}` ({}) arrived, {:?}. History: {}",
        manifest.name,
        manifest.agent_id,
        manifest.state,
        history.dir().display()
    );
    for line in arrival_notes(&manifest.name, &arrival)? {
        println!("{line}");
    }
    if manifest.state != LifecycleState::Retired {
        println!(
            "`habitat run {}` continues it from its last step.",
            manifest.name
        );
    }
    Ok(())
}

/// Whether a definition's `tools:` list allows `name`: listed exactly, or
/// under a listed prefix (`mcp.github` or `mcp.github.*` for every tool of
/// that server, `mcp` for all MCP tools).
fn tool_allowed(list: &[String], name: &str) -> bool {
    list.iter().any(|entry| {
        let prefix = entry.trim_end_matches(".*");
        name == entry
            || name
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// `habitat mcp ...`.
fn mcp_command(root: &std::path::Path, action: McpAction) -> Result<(), Box<dyn Error>> {
    use habitat_runtime::mcp::{McpConfig, McpServer, ServerConfig, check_name};
    let path = mcp_path(root);
    let mut config = McpConfig::load(&path)?;
    match action {
        McpAction::Add {
            name,
            url,
            headers,
            env,
            command,
        } => {
            check_name(&name)?;
            let server = match url {
                Some(url) => ServerConfig::Http {
                    url,
                    headers: headers
                        .iter()
                        .map(|h| {
                            h.split_once(':')
                                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                                .ok_or_else(|| format!("`{h}` is not `NAME: VALUE`"))
                        })
                        .collect::<Result<_, _>>()?,
                },
                None => {
                    let (program, args) = command.split_first().ok_or(
                        "give the program after `--`, as in `habitat mcp add files -- npx -y @modelcontextprotocol/server-filesystem .`, or a --url",
                    )?;
                    ServerConfig::Stdio {
                        command: program.clone(),
                        args: args.to_vec(),
                        env: env
                            .iter()
                            .map(|e| {
                                e.split_once('=')
                                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                                    .ok_or_else(|| format!("`{e}` is not `VAR=VALUE`"))
                            })
                            .collect::<Result<_, _>>()?,
                    }
                }
            };
            println!("MCP server `{name}`: {}", server.describe());
            config.servers.insert(name.clone(), server);
            config.save(&path)?;
            println!(
                "Check it with `habitat mcp tools {name}`; give it to an agent with `habitat grant <agent> --mcp {name}`."
            );
        }
        McpAction::Import { file } => {
            let found = McpConfig::load(&file)?;
            if found.servers.is_empty() {
                return Err(format!("no `mcpServers` in {}", file.display()).into());
            }
            for (name, server) in found.servers {
                println!("{name:<16} {}", server.describe());
                config.servers.insert(name, server);
            }
            config.save(&path)?;
            println!("Saved in {}.", path.display());
        }
        McpAction::List => {
            if config.servers.is_empty() {
                println!(
                    "No MCP servers. Add one with `habitat mcp add NAME -- COMMAND`, or `habitat mcp import .mcp.json`."
                );
            }
            for (name, server) in &config.servers {
                println!("{name:<16} {}", server.describe());
            }
        }
        McpAction::Tools { name } => {
            let server = config
                .servers
                .get(&name)
                .ok_or_else(|| format!("no MCP server `{name}`"))?;
            let cwd = std::env::current_dir()?;
            let connected = McpServer::connect(&name, server, &cwd)?;
            for tool in connected.tool_list() {
                let read_only = tool["annotations"]["readOnlyHint"].as_bool() == Some(true);
                println!(
                    "{:<40} {:<9} {}",
                    habitat_runtime::mcp::tool_name(&name, tool["name"].as_str().unwrap_or("?")),
                    if read_only { "read" } else { "external" },
                    tool["description"]
                        .as_str()
                        .unwrap_or("")
                        .lines()
                        .next()
                        .unwrap_or("")
                );
            }
        }
        McpAction::Remove { name } => {
            if config.servers.remove(&name).is_some() {
                config.save(&path)?;
                println!("MCP server `{name}` removed; agents granted it can no longer use it.");
            } else {
                println!("no MCP server `{name}`.");
            }
        }
    }
    Ok(())
}

/// Limits for one run of the agent loop.
struct RunLimits {
    max_steps: Option<u64>,
    compact_at: Option<u64>,
    reasoning: Option<String>,
    body: Option<String>,
    browser: Option<String>,
    memory: Option<u32>,
    cpu: Option<u32>,
}

/// Runs the agent loop with a real mind and the built-in tools.
fn run_agent(
    root: &std::path::Path,
    name: &str,
    mind: Option<String>,
    price_in: Option<f64>,
    price_out: Option<f64>,
    limits: RunLimits,
    allow_domains: Vec<String>,
) -> Result<ExitCode, Box<dyn Error>> {
    if end_if_expired(root, name)? {
        let history = History::open(root, name)?;
        println!(
            "`{name}` reached the end of its lifetime and retired. Its legacy: {}\nGive it a new goal (and a new lifetime) with `habitat mutate {name} --goal ... --done ...`.",
            history.dir().join("legacy.md").display()
        );
        return Ok(ExitCode::SUCCESS);
    }
    let history = History::open(root, name)?;
    let _lock = lock_run(&history)?;
    let manifest = history.manifest()?;
    let mut history = history;
    match manifest.state {
        LifecycleState::Retired => {
            println!("`{name}` is retired.");
            if let Some(summary) = finish_summary(&history)? {
                println!("Its summary: {summary}");
            }
            println!(
                "Its legacy: {}\nGive it a new goal with `habitat mutate {name} --goal ... --done ...`.",
                history.dir().join("legacy.md").display()
            );
            return Ok(ExitCode::SUCCESS);
        }
        LifecycleState::Moving => {
            println!(
                "`{name}` has moved away from this machine. It lives wherever its bundle was imported."
            );
            return Ok(ExitCode::from(2));
        }
        LifecycleState::Sleeping => {
            let children_done = manifest
                .waiting
                .as_ref()
                .is_some_and(|w| tree::wait_over(root, w));
            match (&manifest.wake_at, &manifest.waiting) {
                (Some(at), Some(waiting)) if !children_done && !when::has_passed(at) => {
                    println!(
                        "`{name}` waits for {} of its children ({}) until {at}. The daemon wakes it when they end; or wake it now with `habitat wake {name}`.",
                        if waiting.any { "any" } else { "all" },
                        waiting.children.join(", ")
                    );
                    return Ok(ExitCode::SUCCESS);
                }
                (Some(at), None) if !when::has_passed(at) => {
                    println!(
                        "`{name}` is asleep until {at}. Run it after that, or wake it now with `habitat wake {name}`."
                    );
                    return Ok(ExitCode::SUCCESS);
                }
                _ => {
                    history.wake()?;
                    println!("`{name}` wakes up.");
                }
            }
        }
        _ => {}
    }
    if let Some(halt) = &manifest.halt {
        println!(
            "`{name}` was {}: {}. Trying again now.",
            match halt.kind {
                HaltKind::Retrying => "waiting to try again",
                HaltKind::Blocked => "blocked",
            },
            halt.reason
        );
    }
    history.clear_halt()?;
    if let Some(reason) = lifecycle::stop_request(history.dir()) {
        let path = tree::retire(root, &mut history, Ending::Stopped(&reason))?;
        println!(
            "`{name}` was asked to stop: {reason}. It is retired; its legacy: {}",
            path.display()
        );
        stop_tree_below(root, name, "was stopped");
        return Ok(ExitCode::SUCCESS);
    }
    // What its children left while it was away, given before it runs.
    let news = tree::collect_ended(root, &mut history)?;
    if let Some(news) = &news {
        println!("{news}");
    }
    let Some(spec) = mind.or(manifest.mind.clone()) else {
        eprintln!(
            "habitat run: `{name}` has no mind. Pass --mind <provider>/<model>, or set one with `habitat set {name} --mind ...`."
        );
        return Ok(ExitCode::from(2));
    };
    let definition = match history.instructions()? {
        Some(text) => AgentDefinition::parse(&text)?,
        None => AgentDefinition::default(),
    };
    if let Some(schema) = &definition.output_schema
        && let Err(e) = habitat_runtime::verify::check_schema(schema)
    {
        eprintln!("habitat run: `{name}`: {e}");
        return Ok(ExitCode::from(2));
    }
    let mut mind = build_mind(
        &spec,
        price_in.or(definition.price_in),
        price_out.or(definition.price_out),
    )?;
    if let Some(effort) = limits.reasoning.as_ref().or(definition.reasoning.as_ref()) {
        for one in mind.each() {
            if !one.supports_reasoning_effort() {
                eprintln!(
                    "note: --reasoning is not supported for {} yet; it thinks without it.",
                    one.spec()
                );
            }
        }
        mind = mind.map(|one| {
            if one.supports_reasoning_effort() {
                one.with_reasoning_effort(effort.clone())
            } else {
                one
            }
        });
    }
    if let Some(preferences) = &definition.provider {
        for one in mind.each() {
            if one.supports_provider_preferences() || one.is_local() {
                continue;
            }
            match &definition.privacy {
                Some(privacy) => eprintln!(
                    "warning: privacy: {privacy} can't be asked of {}; its own data policy applies to these calls.",
                    one.spec()
                ),
                None => eprintln!(
                    "note: provider preferences are for OpenRouter; {} answers without them.",
                    one.spec()
                ),
            }
        }
        mind = mind.map(|one| {
            if one.supports_provider_preferences() {
                one.with_provider_preferences(preferences.clone())
            } else {
                one
            }
        });
    }
    if mind.each().len() > 1 {
        println!(
            "Minds: {}, in this order; when one fails, the next answers.",
            mind.spec()
        );
    }
    let workspace = history.dir().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let domains = if allow_domains.is_empty() {
        definition.allow_domains.clone().unwrap_or_default()
    } else {
        if definition.allow_domains.as_ref() != Some(&allow_domains) {
            println!(
                "note: --allow-domain is for this run only. To keep it, so it also travels with `{name}`: habitat set {name}{}",
                allow_domains
                    .iter()
                    .map(|d| format!(" --allow-domain {d}"))
                    .collect::<String>()
            );
        }
        allow_domains
    };
    let egress = (!domains.is_empty() && !domains.iter().any(|d| d == "*"))
        .then(|| EgressPolicy::allow(domains.clone()));
    let allowed_tools = definition.tools.clone();
    let kind = limits
        .body
        .clone()
        .or_else(|| definition.runs_in.clone())
        .unwrap_or_else(|| "vm".into());
    let body_fact: String;
    let mut available = Vec::new();
    // Runs the definition's `run:` checks, in the same body as the agent.
    let verify_shell: Option<std::rc::Rc<dyn tools::Tool>>;
    // Kept alive for the whole run; a VM is thrown away when it drops.
    let _vm: Option<std::sync::Arc<habitat_bodies::VmBody>>;
    // Secrets granted to the agent, with their values from this machine.
    let agent_id = history.manifest()?.agent_id.0;
    let registry = Secrets::open(&secrets_path(root))?;
    let mut secrets = Vec::new();
    for name in Grants::open(&grants_path(root))?.secrets_of(&agent_id) {
        match registry.get(&name) {
            Some(spec) => match spec.value() {
                Some(value) => secrets.push(habitat_broker::Secret {
                    name,
                    value,
                    domains: spec.domains.clone(),
                }),
                None => eprintln!(
                    "note: secret `{name}` has no value here ({} is not set); the agent will run without it.",
                    spec.source.0.trim_start_matches("secret://env/")
                ),
            },
            None => eprintln!(
                "note: secret `{name}` is granted but not in this machine's registry (`habitat secret set`)."
            ),
        }
    }
    // The browser it drives, if any: Lightpanda in its VM or a CDP endpoint.
    let browser_choice = limits
        .browser
        .clone()
        .or_else(|| definition.browser.clone());
    let wants_lightpanda = browser_choice.as_deref() == Some("lightpanda");
    let remote_cdp = match browser_choice
        .as_deref()
        .and_then(|b| b.strip_prefix("cdp:"))
    {
        Some(url) => Some(fill_secrets(url, &secrets)?),
        None => None,
    };
    if wants_lightpanda && kind != "vm" {
        return Err("`browser: lightpanda` runs inside the agent's VM; use --body vm, or a `cdp:` browser on the host".into());
    }
    let cpu = limits.cpu.or(definition.cpu);
    if cpu.is_some() && kind != "vm" {
        return Err("cpu only applies to VM agents".into());
    }
    if cpu.is_some_and(|n| !(1..=habitat_core::definition::MAX_VM_CPUS).contains(&n)) {
        return Err("cpu must be from 1 to 64".into());
    }
    let memory = limits.memory.or(definition.memory_mib);
    if memory.is_some() && kind != "vm" {
        return Err("memory is set for the agent's VM; on the host it uses this computer's memory. Use --body vm, or leave memory unset".into());
    }
    let memory_mib = memory.unwrap_or(if wants_lightpanda {
        habitat_bodies::vm::BROWSER_MEMORY_MIB
    } else {
        habitat_bodies::vm::DEFAULT_MEMORY_MIB
    });
    if !(habitat_bodies::vm::MIN_MEMORY_MIB..=habitat_bodies::vm::MAX_MEMORY_MIB)
        .contains(&memory_mib)
    {
        return Err(format!(
            "memory must be from {} to {} MiB",
            habitat_bodies::vm::MIN_MEMORY_MIB,
            habitat_bodies::vm::MAX_MEMORY_MIB
        )
        .into());
    }
    let _proxy: Option<habitat_broker::Proxy>;
    let mut browser_source: Option<habitat_runtime::browser::BrowserSource> = None;
    let mut browser_egress: Option<EgressPolicy> = None;
    if kind == "vm" {
        if !habitat_bodies::vm::ARCH_SUPPORTED {
            return Err(format!(
                "VMs on ARM computers come in a later release. To run on this computer \
                 instead, as you: habitat run {name} --body host"
            )
            .into());
        }
        // Network for the VM: only through the broker, only if the agent has
        // allowed domains, granted secrets or a browser.
        let any_domain = domains.iter().any(|d| d == "*");
        let mut reachable: Vec<String> = domains.iter().filter(|d| *d != "*").cloned().collect();
        for secret in &secrets {
            for d in &secret.domains {
                if !reachable.contains(d) {
                    reachable.push(d.clone());
                }
            }
        }
        _proxy = if any_domain || !reachable.is_empty() || browser_choice.is_some() {
            let policy = if any_domain {
                EgressPolicy::any()
            } else {
                EgressPolicy::allow(reachable.clone())
            };
            let mut config = habitat_broker::ProxyConfig::new(policy);
            config.log = Some(history.dir().join("egress.jsonl"));
            config.secrets = secrets.clone();
            Some(habitat_broker::Proxy::start(config)?)
        } else {
            None
        };
        browser_egress = (!any_domain).then(|| EgressPolicy::allow(reachable.clone()));
        let network = match &_proxy {
            None => "no network: commands inside it cannot reach any host".to_owned(),
            Some(_) if !any_domain && reachable.is_empty() => {
                "no network: its only connection is to its browser".to_owned()
            }
            Some(_) => {
                let to = if any_domain {
                    "any domain".to_owned()
                } else {
                    reachable.join(", ")
                };
                let mut text = format!(
                    "network only through a proxy at http://{} (HTTP_PROXY and HTTPS_PROXY are set), \
                     to {to}; other hosts are refused and every request is logged",
                    habitat_bodies::netmux::GUEST_PROXY
                );
                if !secrets.is_empty() {
                    let list: Vec<String> = secrets
                        .iter()
                        .map(|s| format!("`{}` ({})", s.name, s.domains.join(", ")))
                        .collect();
                    text.push_str(&format!(
                        ". Secrets you can use without seeing them: {}. Write `{{{{secret:NAME}}}}` \
                         in a request header and send the request to http://HOST/... (plain http, \
                         through the proxy); the proxy fills in the value and sends it over HTTPS",
                        list.join(", ")
                    ));
                }
                text
            }
        };
        body_fact = format!(
            "your own Linux VM (Ubuntu with Python, curl and git) with {network}. `shell` runs inside it; \
             `web.fetch` runs outside it, limited to your allowed domains. The VM is discarded \
             after the run; your workspace and history remain."
        );
        let images = images_dir(root);
        if habitat_bodies::image::ensure(&images, |m| println!("{m}"))?
            == habitat_bodies::image::ImageState::Downloaded
        {
            println!(
                "VM image {} saved in {}.",
                habitat_bodies::image::IMAGE_VERSION,
                images.display()
            );
        }
        let config = habitat_bodies::VmConfig::find(&images, history.dir()).map_err(|e| {
            format!("{e}\nTo run on this computer instead, as you: habitat run {name} --body host")
        })?;
        let mut config = config;
        config.network = _proxy.as_ref().map(habitat_broker::Proxy::port);
        config.memory_mib = memory_mib;
        config.cpus = cpu.unwrap_or(config.cpus);
        println!(
            "Starting a VM ({}, {} vCPU, {} MiB, {})...",
            config.accel.name(),
            config.cpus,
            config.memory_mib,
            if config.network.is_some() {
                "network through the broker"
            } else {
                "no network"
            }
        );
        let mut vm = habitat_bodies::VmBody::new(config, &workspace);
        habitat_bodies::Body::start(&mut vm)?;
        let vm = std::sync::Arc::new(vm);
        _vm = Some(vm.clone());
        if wants_lightpanda {
            browser_source = Some(habitat_runtime::browser::BrowserSource::Vm(vm.clone()));
        } else if let Some(url) = &remote_cdp {
            browser_source = Some(habitat_runtime::browser::BrowserSource::Remote {
                url: url.clone(),
                proxy: _proxy.as_ref().map(habitat_broker::Proxy::port),
            });
        }
        available.extend(tools::builtin_with(&workspace, egress.clone(), None));
        verify_shell = Some(std::rc::Rc::new(habitat_runtime::host_tools::Shell {
            body: vm.clone(),
            access: None,
        }));
        // Isolated: the shell needs no grant.
        available.push(Box::new(habitat_runtime::host_tools::Shell {
            body: vm,
            access: None,
        }) as Box<dyn tools::Tool>);
    } else {
        _vm = None;
        _proxy = None;
        if let Some(url) = &remote_cdp {
            browser_source = Some(habitat_runtime::browser::BrowserSource::Remote {
                url: url.clone(),
                proxy: None,
            });
            browser_egress = egress.clone();
        }
        body_fact = format!(
            "the owner's computer ({}), as the owner. Beyond your workspace you can only \
             use what the owner granted on this machine.",
            std::env::consts::OS
        );
        // On the host, the agent reaches beyond its workspace only with grants.
        let access = habitat_runtime::host_tools::HostAccess {
            agent_id: history.manifest()?.agent_id.0,
            grants_path: grants_path(root),
        };
        let body: std::sync::Arc<dyn habitat_bodies::Body + Send + Sync> =
            std::sync::Arc::new(habitat_bodies::HostBody::new(&workspace));
        // On this computer, `run:` checks need the shell grant, as the shell does.
        verify_shell = Some(std::rc::Rc::new(habitat_runtime::host_tools::Shell {
            body: body.clone(),
            access: Some(access.clone()),
        }));
        available.extend(tools::builtin_with(
            &workspace,
            egress.clone(),
            Some(access.clone()),
        ));
        available.extend(habitat_runtime::host_tools::granted(body, &access, egress));
    }
    let mut body_fact = body_fact;
    // Git repositories in granted folders, read at any commit from this
    // machine, whatever the body.
    let repo_access = habitat_runtime::host_tools::HostAccess {
        agent_id: manifest.agent_id.0.clone(),
        grants_path: grants_path(root),
    };
    let repo_tools = habitat_runtime::repo_tools::tools(&repo_access);
    if !repo_tools.is_empty() {
        let repos = habitat_runtime::repo_tools::Repos::new(&repo_access).granted();
        body_fact.push_str(&format!(
            " You can read these git repositories at any commit, without checking them out, with the \
             repo.* tools: {}.",
            repos
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        available.extend(repo_tools);
    }
    if let Some(source) = browser_source {
        body_fact.push_str(&format!(
            " You have a browser: {}; use the browser.* tools for pages that need JavaScript.",
            source.describe()
        ));
        let browser = habitat_runtime::browser::Browser::new(source, browser_egress);
        available.extend(browser.tools());
    }
    // MCP servers the owner granted, running on this machine.
    let granted_mcp: Vec<String> = Grants::open(&grants_path(root))?
        .of(&manifest.agent_id.0)
        .iter()
        .filter_map(|g| match &g.permission {
            Permission::Mcp { name } => Some(name.clone()),
            _ => None,
        })
        .collect();
    if !granted_mcp.is_empty() {
        let servers = habitat_runtime::mcp::McpConfig::load(&mcp_path(root))?;
        let mut reached = Vec::new();
        for name in granted_mcp {
            let Some(config) = servers.servers.get(&name) else {
                eprintln!(
                    "note: MCP server `{name}` is granted but not in this machine's mcp.json (`habitat mcp add`)."
                );
                continue;
            };
            match habitat_runtime::mcp::McpServer::connect(&name, config, &workspace) {
                Ok(server) => {
                    println!("MCP: `{name}` with {} tools.", server.tool_list().len());
                    available.extend(server.tools());
                    reached.push(name);
                }
                Err(e) => eprintln!("note: MCP server `{name}` is not available: {e}"),
            }
        }
        if !reached.is_empty() {
            body_fact.push_str(&format!(
                " MCP servers the owner granted run on this machine for you: {}; their tools are named mcp.SERVER.TOOL.",
                reached.join(", ")
            ));
        }
    }
    let spawn_grant = Grants::open(&grants_path(root))?.spawn_of(&manifest.agent_id.0);
    if let Some((children, depth)) = spawn_grant
        && allowed_tools
            .as_ref()
            .is_none_or(|list| tool_allowed(list, agent_tools::SPAWN))
    {
        available.extend(agent_tools::tools(root, name));
        body_fact.push_str(&format!(
            " You may spawn child agents to share the work (agent.spawn, then agent.wait and \
             agent.result): up to {children} in all, {depth} level{} below you; each gets part of your \
             budget and only permissions you hold.",
            if depth == 1 { "" } else { "s" }
        ));
    }
    let tools: Vec<_> = available
        .into_iter()
        .filter(|t| {
            allowed_tools
                .as_ref()
                .is_none_or(|list| tool_allowed(list, &t.spec().name))
        })
        .collect();
    // AGENTS.md in the workspace is project context, as other agent tools read it.
    let project_context = std::fs::read_to_string(workspace.join("AGENTS.md")).ok();

    let mut runner = Runner::new(history)?;
    // Seconds between tries of a model call that failed for a reason that
    // may pass, as `5,30,120` (the default); empty for none.
    if let Ok(list) = std::env::var("HABITAT_RETRY_DELAYS") {
        let delays: Result<Vec<_>, _> = list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<u64>().map(std::time::Duration::from_secs))
            .collect();
        runner.set_retry_delays(delays.map_err(|_| {
            format!("HABITAT_RETRY_DELAYS: expected seconds such as 5,30,120, got `{list}`")
        })?);
    }
    runner.on_retry(Box::new(|step, err, wait| {
        eprintln!("step {step}: {err}; trying again in {}s", wait.as_secs());
    }));
    if let Some(step) = runner.last_committed_step() {
        println!("Resuming `{name}`: steps 1 to {step} are in the log and will be replayed.");
    } else {
        println!("Starting `{name}` with {spec}.");
    }
    println!("Workspace: {}\n", workspace.display());

    let today = habitat_core::history::now();
    let inputs: Vec<(String, String)> = manifest.inputs.clone().into_iter().collect();
    let spec_view = AgentSpec {
        inputs: &inputs,
        name,
        objective: &manifest.goal.objective,
        done_when: &manifest.goal.done_when,
        instructions: Some(definition.body.as_str()).filter(|b| !b.is_empty()),
        project_context: project_context.as_deref(),
        today: today.get(..10),
        body: Some(body_fact.as_str()),
    };
    let defaults = AgentConfig::default();
    // Asked at most once: for OpenRouter it is a request.
    let limits_cell = std::cell::OnceCell::new();
    let published = || *limits_cell.get_or_init(|| mind.limits());
    let compact_at = match limits.compact_at.or(definition.compact_at) {
        Some(tokens) => {
            println!("Memory: summarizes past ~{tokens} tokens (set for this agent).");
            tokens
        }
        None => match definition.context_window.or_else(|| published().context) {
            Some(context) => {
                let tokens = memory::threshold_for(context);
                println!(
                    "Memory: summarizes past ~{tokens} tokens (a quarter of the model's {context}-token context, at most 128000)."
                );
                tokens
            }
            None => {
                println!(
                    "Memory: summarizes past ~{} tokens (default: this provider does not publish the model's context; set `context_window` in the definition).",
                    defaults.compact_at_tokens
                );
                defaults.compact_at_tokens
            }
        },
    };
    let free = mind
        .each()
        .iter()
        .any(|one| one.is_local() || one.pricing() == Some(habitat_minds::Pricing::FREE));
    let max_steps = match limits
        .max_steps
        .map(MaxSteps::Limit)
        .or(definition.max_steps)
    {
        Some(MaxSteps::Limit(steps)) => Some(steps),
        Some(MaxSteps::Unlimited) if free => {
            println!(
                "Steps: no step limit was set, but this mind costs nothing, so the budget can't stop it: it stops at step {FREE_MIND_STEPS}."
            );
            Some(FREE_MIND_STEPS)
        }
        Some(MaxSteps::Unlimited) => {
            println!("Steps: no step limit; the budget is the limit.");
            None
        }
        None => defaults.max_steps,
    };
    let config = AgentConfig {
        review: runner
            .history()
            .manifest()?
            .parent
            .as_deref()
            .is_some_and(|p| p.starts_with("review-")),
        max_steps,
        compact_at_tokens: compact_at,
        max_tokens: definition
            .max_tokens
            .unwrap_or_else(|| habitat_minds::default_max_tokens(published().max_output)),
        allowed_tools,
        resume_note: resume_note(&runner.history().records()?, kind == "vm", &today),
        news,
        verify: definition
            .verify
            .clone()
            .map(|checks| habitat_runtime::verify::Verify {
                checks,
                attempts: definition
                    .verify_attempts
                    .unwrap_or(habitat_runtime::verify::DEFAULT_ATTEMPTS),
                shell: verify_shell,
                schema: definition.output_schema.clone(),
            }),
        ..defaults
    };
    // Steps replayed from the log are summed up in one line; the full
    // detail stays in `habitat log`.
    let mut replay = Replay::default();
    let mut on_event = |event: AgentEvent<'_>| {
        if replay.absorb(&event) {
            return;
        }
        replay.flush(name);
        print_event(event);
    };
    // Until this run says how it ended, it counts as cut off.
    History::open(root, name)?.mark_running()?;
    let result = agent::run(
        &mut runner,
        &mind,
        &spec_view,
        &tools,
        &config,
        &mut on_event,
    );
    replay.flush(name);
    println!(
        "\nSpent on models: ${:.4} of ${:.2}.",
        runner.spent_usd(),
        runner.budget_usd()
    );
    drop(runner);
    let result = match result {
        Ok(
            end
            @ (AgentEnd::StepLimit { .. } | AgentEnd::Looping { .. } | AgentEnd::Stalled { .. }),
        ) => {
            let (reason, help) = match end {
                AgentEnd::Stalled { step } => (
                    format!("at step {step} the review had 12 actions without new evidence"),
                    "Check the partial findings before retrying.".to_owned(),
                ),
                AgentEnd::Looping { step, call } => (
                    format!(
                        "at step {step} it had made the same call {} times with the same result: {call}",
                        habitat_runtime::agent::REPEATS_TO_STOP
                    ),
                    format!(
                        "See what it was doing with `habitat log {name}`; running it again continues."
                    ),
                ),
                AgentEnd::StepLimit { step } => (
                    format!("it reached step {step}, its step limit (max_steps)"),
                    format!(
                        "Raise `max_steps` in its definition (`habitat set {name} --from FILE`) or run it with a higher --max-steps."
                    ),
                ),
                _ => unreachable!("matched above"),
            };
            History::open(root, name)?.halt(HaltKind::Blocked, &reason, None)?;
            println!("`{name}` is blocked: {reason}. {help}");
            notify::tell(
                root,
                "blocked",
                name,
                &format!("`{name}` is blocked: {reason}. {help}"),
            );
            return Ok(ExitCode::from(3));
        }
        Ok(end) => {
            History::open(root, name)?.recovered()?;
            end
        }
        Err(err) => return halt_after(root, name, err),
    };
    match result {
        AgentEnd::Finished { summary } => {
            if let Some(checks) = &definition.verify {
                let list: Vec<String> = checks.iter().map(check_label).collect();
                println!("Checks passed: {}.", list.join("; "));
            }
            println!(
                "Goal met. `{name}` is now retired.\n{summary}\nLegacy: {}",
                root.join(name).join("legacy.md").display()
            );
            stop_tree_below(root, name, "met its goal");
            notify::tell(
                root,
                "finished",
                name,
                &format!("`{name}` met its goal: {summary}"),
            );
            Ok(ExitCode::SUCCESS)
        }
        AgentEnd::Stopped { reason } => {
            let mut history = History::open(root, name)?;
            let path = tree::retire(root, &mut history, Ending::Stopped(&reason))?;
            println!(
                "`{name}` stopped: {reason}. It is retired; its legacy: {}",
                path.display()
            );
            stop_tree_below(root, name, "was stopped");
            notify::tell(
                root,
                "stopped",
                name,
                &format!("`{name}` stopped: {reason}."),
            );
            Ok(ExitCode::SUCCESS)
        }
        AgentEnd::Sleeping { until } => {
            println!("`{name}` is asleep until {until}. Run it after that time to continue.");
            Ok(ExitCode::SUCCESS)
        }
        AgentEnd::StepLimit { .. } | AgentEnd::Looping { .. } | AgentEnd::Stalled { .. } => {
            unreachable!("handled above")
        }
    }
}

/// `habitat wait`: here until the children end, or `--sleep` to put the
/// parent to sleep until they do.
fn wait_command(
    root: &std::path::Path,
    parent: &str,
    named: &[String],
    any: bool,
    timeout: Option<&str>,
    sleep: bool,
) -> Result<ExitCode, Box<dyn Error>> {
    let mut history = History::open(root, parent)?;
    let manifest = history.manifest()?;
    refuse_if(
        &manifest,
        &[LifecycleState::Retired, LifecycleState::Moving],
        "wait for the children of",
    )?;
    let children = tree::pick_children(root, &history, named)?;
    if children.is_empty() {
        return Err(format!(
            "`{parent}` has no children to wait for (all their results were received; see `habitat result {parent}`)"
        )
        .into());
    }
    let waiting = habitat_core::history::Waiting {
        children: children.clone(),
        any,
    };
    let how = if any { "any" } else { "all" };
    if sleep {
        let _lock = lock_run(&history)?;
        let until = match timeout {
            Some(t) => when::parse(t, when::now())?,
            None => when::lifetime_end(&history.lifetime_start()?, manifest.limits.ttl_days)
                .unwrap_or_else(when::now),
        };
        let until = when::format(until);
        history.wait(&children, any, &until)?;
        println!(
            "`{parent}` sleeps until {how} of {} end, or until {until}. The daemon wakes it then, and it is told what they left.",
            children.join(", ")
        );
        return Ok(ExitCode::SUCCESS);
    }
    let deadline = timeout.map(|t| when::parse(t, when::now())).transpose()?;
    println!(
        "Waiting for {how} of {} (the daemon runs them; Ctrl+C stops waiting, not them).",
        children.join(", ")
    );
    let mut seen = std::collections::BTreeSet::new();
    loop {
        for child in &children {
            if !seen.contains(child) && tree::ended(root, child) {
                seen.insert(child.clone());
                let state = History::open(root, child)
                    .and_then(|h| h.manifest())
                    .map(|m| format!("{:?}", m.state).to_lowercase())
                    .unwrap_or_else(|_| "gone".into());
                println!("`{child}` ended ({state})");
            }
        }
        if tree::wait_over(root, &waiting) {
            println!("Done. What they left: habitat result {parent}");
            return Ok(ExitCode::SUCCESS);
        }
        if deadline.is_some_and(|d| when::now() >= d) {
            println!(
                "Stopped waiting: {} of {} ended. They keep working.",
                seen.len(),
                children.len()
            );
            return Ok(ExitCode::from(3));
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Stops the agents below `name` after it ended (`what`: "met its goal",
/// "was stopped"), printing what happened to each.
fn stop_tree_below(root: &std::path::Path, name: &str, what: &str) {
    match tree::stop_children(root, name, &format!("its parent `{name}` {what}")) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
        }
        Err(e) => eprintln!("warning: could not stop the agents `{name}` spawned: {e}"),
    }
}

/// Replayed steps not printed yet.
#[derive(Default)]
struct Replay {
    first: Option<u64>,
    last: u64,
    errors: u64,
}

impl Replay {
    /// Takes a replayed event; returns false for anything new.
    fn absorb(&mut self, event: &AgentEvent<'_>) -> bool {
        let (step, outcome, failed) = match event {
            AgentEvent::Compacted { step, outcome, .. }
            | AgentEvent::Thought { step, outcome, .. } => (*step, *outcome, false),
            AgentEvent::Acted { step, outcome, .. } => {
                (*step, *outcome, outcome.value().get("error").is_some())
            }
        };
        if !matches!(outcome, Outcome::Replayed(_)) {
            return false;
        }
        self.first.get_or_insert(step);
        self.last = step;
        self.errors += u64::from(failed);
        true
    }

    fn flush(&mut self, name: &str) {
        if let Some(first) = self.first.take() {
            let errors = match self.errors {
                0 => String::new(),
                1 => ", 1 with an error".into(),
                n => format!(", {n} with errors"),
            };
            println!(
                "  steps {first}-{} replayed from the log{errors} (details: habitat log {name})",
                self.last
            );
            self.errors = 0;
        }
    }
}

fn print_event(event: AgentEvent<'_>) {
    match event {
        AgentEvent::Compacted {
            step,
            outcome,
            tokens_before,
            tokens_after,
            cost_usd,
        } => {
            let cost = cost_usd.map(|c| format!(" (${c:.4})")).unwrap_or_default();
            println!(
                "  step {step:<3} {:<12} {:<9} memory summarized: ~{tokens_before} -> ~{tokens_after} tokens{cost}",
                "compact",
                how(outcome)
            );
        }
        AgentEvent::Thought {
            step,
            outcome,
            answer,
        } => {
            let thought = answer
                .text
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            let tools: Vec<&str> = answer.tool_calls.iter().map(|c| c.name.as_str()).collect();
            let next = if tools.is_empty() {
                String::new()
            } else {
                format!(" -> {}", tools.join(", "))
            };
            let cost = answer
                .cost_usd
                .map(|c| format!(" (${c:.4})"))
                .unwrap_or_default();
            println!(
                "  step {step:<3} {:<16} {:<9} {}{next}{cost}",
                "think",
                how(outcome),
                clip(thought, 60)
            );
            for failure in &answer.failed_over {
                println!("           (fell back: {})", clip(failure, 100));
            }
            if !answer.failed_over.is_empty() {
                println!("           answered by {}", answer.model);
            }
        }
        AgentEvent::Acted {
            step,
            call,
            outcome,
        } => {
            let value = outcome.value();
            let error = value.get("error").and_then(|e| e.as_str());
            let detail = if let Some(failed) = value.get("failed_checks").and_then(|f| f.as_array())
            {
                let list: Vec<&str> = failed.iter().filter_map(|f| f["check"].as_str()).collect();
                clip(&format!("checks failed: {}", list.join("; ")), 70)
            } else if let Some(error) = error {
                clip(error, 70)
            } else if call.name.starts_with("agent.") {
                agent_detail(value)
            } else if let Some(command) = call.input.get("command").and_then(|c| c.as_str()) {
                // shell: what ran and how it ended.
                let code = value
                    .get("exit_code")
                    .and_then(|c| c.as_i64())
                    .map_or("killed".to_owned(), |c| format!("exit {c}"));
                format!("{code}: {}", clip(command, 60))
            } else {
                ["url", "path", "key", "until", "summary"]
                    .iter()
                    .find_map(|k| call.input.get(*k).and_then(|v| v.as_str()))
                    // Otherwise what the tool answered, as MCP tools do.
                    .or_else(|| value.get("content").and_then(|v| v.as_str()))
                    .map(|d| clip(&d.replace('\n', " "), 70))
                    .unwrap_or_default()
            };
            // A tool that answered with an error did run, but what matters
            // to the reader is that it did not do what was asked.
            let how = match (outcome, error) {
                (Outcome::Executed(_), Some(_)) => "failed",
                _ => how(outcome),
            };
            println!("  step {step:<3} {:<16} {how:<9} {detail}", call.name);
        }
    }
}

/// One line for an `agent.*` step: who was spawned, waited for or read.
fn agent_detail(value: &serde_json::Value) -> String {
    let names = |key: &str| {
        value[key]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    if let Some(child) = value["spawned"].as_str() {
        let budget = value["budget_usd"].as_f64().unwrap_or(0.0);
        if value["already"].as_bool() == Some(true) {
            format!("{child} (already spawned)")
        } else {
            format!("{child} (${budget:.2})")
        }
    } else if value.get("waiting_for").is_some() {
        format!(
            "waits for {} of {}",
            if value["any"].as_bool() == Some(true) {
                "any"
            } else {
                "all"
            },
            names("waiting_for")
        )
    } else if value.get("already_ended").is_some() {
        format!("already ended: {}", names("already_ended"))
    } else if let Some(children) = value["children"].as_array() {
        let ended = children
            .iter()
            .filter(|c| c["ended"].as_bool() == Some(true))
            .count();
        let back: f64 = children
            .iter()
            .filter_map(|c| c["returned_usd"].as_f64())
            .fold(0.0, |total, usd| total + usd);
        format!("{ended} of {} ended; ${back:.2} back", children.len())
    } else {
        String::new()
    }
}

fn how(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Executed(_) => "executed",
        Outcome::Replayed(_) => "replayed",
        Outcome::Resumed(_) => "resumed",
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        format!("{}...", text.chars().take(max).collect::<String>())
    } else {
        text.to_owned()
    }
}

/// The summary the agent gave when it called `finish`.
fn finish_summary(history: &History) -> Result<Option<String>, CoreError> {
    Ok(history
        .records()?
        .into_iter()
        .rev()
        .find_map(|r| match r.entry {
            LogEntry::ToolCall { tool, result, .. } if tool == tools::FINISH => {
                result["summary"].as_str().map(str::to_owned)
            }
            _ => None,
        }))
}

/// The mind, or minds in order of preference (`a, b`), named by `spec`.
/// `--price-in` and `--price-out` are the first mind's prices.
/// A check in one short line: a long command is cut (the whole command is
/// in the agent's definition).
fn check_label(check: &definition::Check) -> String {
    match check {
        definition::Check::Run(command) if command.chars().count() > 50 => {
            format!(
                "`{}...` passes",
                command.chars().take(47).collect::<String>()
            )
        }
        other => other.to_string(),
    }
}

/// How many runs in a row may fail for a reason that may pass before the
/// agent waits for a person.
const MAX_RETRIES: u32 = 8;
/// The step limit of an agent with `max_steps: none` and a mind that costs
/// nothing: its budget never runs out, so this stops it.
const FREE_MIND_STEPS: u64 = 300;

/// The wait before the daemon tries a failed run again: 1 minute, doubling
/// with each failure in a row, at most an hour.
fn retry_wait(failures: u32) -> u64 {
    (60u64 << failures.saturating_sub(1).min(6)).min(3600)
}

/// Records why a run stopped before its goal, so `status`, `agents` and the
/// daemon know: `retrying` when the model provider failed for a reason that
/// may pass, `blocked` when it needs a person.
fn halt_after(
    root: &std::path::Path,
    name: &str,
    err: RunError,
) -> Result<ExitCode, Box<dyn Error>> {
    let mut history = History::open(root, name)?;
    // Counted when the run started.
    let failures = history.manifest()?.failures.max(1);
    let reason = err.to_string();
    let passing = matches!(&err, RunError::Mind { source, .. } if habitat_minds::transient(source));
    if passing && failures < MAX_RETRIES {
        let wait = retry_wait(failures);
        let at = when::in_seconds(wait);
        history.halt(HaltKind::Retrying, &reason, Some(&at))?;
        eprintln!(
            "habitat run: {reason}\n`{name}` stopped (failure {failures} in a row). The daemon tries again at {at}; or run it now with `habitat run {name}`."
        );
        notify::tell(
            root,
            "retrying",
            name,
            &format!("`{name}` stopped: {reason}. It tries again at {at}."),
        );
        return Ok(ExitCode::from(1));
    }
    let help = match &err {
        RunError::BudgetExhausted { .. } | RunError::OverBudget { .. } => format!(
            "Give it more with `habitat mutate {name} --add-budget USD`, then `habitat wake {name}`."
        ),
        RunError::NotVerified { .. } => format!(
            "See what it did with `habitat log {name}` and its workspace; `habitat wake {name}` gives it more tries, or change the checks with `habitat set {name} --from FILE`."
        ),
        RunError::Mind { .. } if passing => format!(
            "It failed {failures} times in a row; check the provider, then `habitat wake {name}`."
        ),
        RunError::Mind { .. } => format!(
            "Check its mind and key (`habitat set {name} --mind ...`), then `habitat wake {name}`."
        ),
        _ => format!("Fix the cause, then `habitat wake {name}` or `habitat run {name}`."),
    };
    history.halt(HaltKind::Blocked, &reason, None)?;
    eprintln!("habitat run: {reason}\n`{name}` is blocked. {help}");
    notify::tell(
        root,
        "blocked",
        name,
        &format!("`{name}` is blocked: {reason}. {help}"),
    );
    Ok(ExitCode::from(1))
}

fn build_mind(
    spec: &str,
    price_in: Option<f64>,
    price_out: Option<f64>,
) -> Result<Minds, Box<dyn Error>> {
    let mut first = true;
    let minds = Minds::from_spec(spec)?.map(|mut mind| {
        if first && let (Some(input), Some(output)) = (price_in, price_out) {
            mind = mind.with_pricing(Pricing {
                input_per_mtok: input,
                output_per_mtok: output,
            });
        }
        first = false;
        mind
    });
    for left in minds.left_out() {
        eprintln!("note: left out {left}; the other minds answer.");
    }
    for mind in minds.each() {
        if mind.pricing().is_none() && !mind.reports_cost() && !mind.spec().starts_with("ollama/") {
            eprintln!(
                "note: no price for {}; Habitat counts its calls at ${}/${} per million tokens (input/output) so the budget holds. Set price_in and price_out in the definition, or pass --price-in and --price-out (0 for a free local model).",
                mind.spec(),
                habitat_runtime::UNKNOWN_PRICE.input_per_mtok,
                habitat_runtime::UNKNOWN_PRICE.output_per_mtok
            );
        }
    }
    Ok(minds)
}

/// The file `habitat init` writes: every common setting, with what it means.
fn starter_definition(name: &str, mind: Option<&str>, domains: &[String]) -> String {
    let mind = match mind {
        Some(spec) => format!("mind: {spec}\n"),
        None => {
            "# mind: openrouter/<vendor>/<model>   # or anthropic/..., openai/..., ollama/...\n"
                .into()
        }
    };
    let domains = if domains.is_empty() {
        "# allow_domains: [api.example.com]   # sites it may reach; without it its VM is offline\n"
            .into()
    } else {
        format!("allow_domains: [{}]\n", domains.join(", "))
    };
    format!(
        "---\n\
         name: {name}\n\
         description: One line on what {name} does\n\
         {mind}\
         goal: What {name} should achieve\n\
         done_when: How you will check that the goal is met, for example a file it must write\n\
         # verify:            # Habitat checks these before the run ends; until they pass it keeps working\n\
         #   - file: report.md\n\
         #   - run: python3 -m pytest -q\n\
         budget_usd: 1        # it stops when it has spent this much on its mind\n\
         ttl_days: 7          # and retires after this many days\n\
         {domains}\
         # tools: [web.fetch, shell, file.read, file.write, memory.save]   # all if left out\n\
         # max_steps: 60       # default 60; none: only the budget stops it\n\
         ---\n\
         # Role\n\
         \n\
         Write {name}'s prompt here: who it is, how it should work, and what to avoid.\n\
         Habitat adds the facts (date, goal, budget, tools); this part is yours.\n"
    )
}

fn read_definition(path: &std::path::Path) -> Result<String, Box<dyn Error>> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Err(format!("{} is empty", path.display()).into());
    }
    Ok(text)
}

/// A definition in a few words: its description, else the first line of its
/// prompt, else what its settings are.
fn definition_label(text: &str) -> String {
    let def = AgentDefinition::parse(text).unwrap_or_default();
    if let Some(description) = def.description {
        return description.chars().take(60).collect();
    }
    let first = def
        .body
        .lines()
        .map(|l| l.trim_start_matches('#').trim())
        .find(|l| !l.is_empty());
    match first {
        Some(line) => line.chars().take(60).collect(),
        None => {
            let mut settings = Vec::new();
            if let Some(domains) = &def.allow_domains {
                settings.push(format!("domains: {}", reach(domains)));
            }
            if let Some(tools) = &def.tools {
                settings.push(format!("tools: {}", tools.join(", ")));
            }
            if settings.is_empty() {
                "settings only".into()
            } else {
                format!("settings only ({})", settings.join("; "))
            }
        }
    }
}

fn short_digest(digest: &str) -> String {
    digest.chars().take(15).collect()
}

/// One human-readable line per record.
fn summarize(record: &Record) -> String {
    let detail = match &record.entry {
        LogEntry::Born { goal, .. } => format!("born       {}", goal.objective),
        LogEntry::StepIntent { step, description } => {
            format!("intent     step {step}: {description}")
        }
        LogEntry::ModelCall {
            step,
            mind,
            purpose,
            ..
        } => match purpose {
            Some(purpose) => format!("model      step {step}: {mind} ({purpose})"),
            None => format!("model      step {step}: {mind}"),
        },
        LogEntry::ToolCall { step, tool, .. } => format!("tool       step {step}: {tool}"),
        LogEntry::Moved { from_body, to_body } => format!("moved      {from_body} -> {to_body}"),
        LogEntry::State { state } => format!("state      {state:?}"),
        LogEntry::Instructions { digest, text } => format!(
            "instruct   {} ({} chars, {})",
            definition_label(text),
            text.chars().count(),
            &digest[..digest.len().min(15)]
        ),
        LogEntry::Mind { mind } => format!("mind       {mind}"),
        LogEntry::Sleep { until, reason } => match reason {
            Some(reason) => format!("sleep      until {until}: {reason}"),
            None => format!("sleep      until {until}"),
        },
        LogEntry::Mutated {
            goal, first_step, ..
        } => format!("mutated    from step {first_step}: {}", goal.objective),
        LogEntry::Legacy { text } => format!("legacy     {} chars", text.chars().count()),
        LogEntry::Granted { permission, body } => format!("granted    {permission} on {body}"),
        LogEntry::Revoked { permission, reason } => {
            format!("revoked    {permission}: {reason}")
        }
        LogEntry::Spawned {
            child, budget_usd, ..
        } => format!("spawned    `{child}` with ${budget_usd:.2} of its budget"),
        LogEntry::ChildBudget { child, added_usd } => {
            format!("reserved an additional {added_usd:.4} USD for {child}")
        }
        LogEntry::SpawnedBy { parent, .. } => format!("spawned by `{parent}`"),
        LogEntry::Wait {
            children,
            any,
            until,
        } => format!(
            "wait       for {} of {} until {until}",
            if *any { "any" } else { "all" },
            children.join(", ")
        ),
        LogEntry::Collected {
            child,
            returned_usd,
            files,
        } => format!(
            "collected  `{child}`: ${returned_usd:.2} back, {} file(s)",
            files.len()
        ),
        LogEntry::Limits { limits } => format!(
            "limits     budget ${:.2}, {} days",
            limits.budget_usd, limits.ttl_days
        ),
        LogEntry::Halted {
            halt,
            reason,
            retry_at,
        } => match (halt, retry_at) {
            (HaltKind::Retrying, Some(at)) => format!("halted     {reason}; tries again at {at}"),
            (HaltKind::Retrying, None) => format!("halted     {reason}; tries again"),
            (HaltKind::Blocked, _) => format!("blocked    {reason}"),
        },
    };
    format!("{:>5}  {}  {detail}", record.seq, record.at)
}

/// Refuses a command in some states.
fn refuse_if(
    manifest: &habitat_core::history::Manifest,
    states: &[LifecycleState],
    command: &str,
) -> Result<(), Box<dyn Error>> {
    if states.contains(&manifest.state) {
        let why = match manifest.state {
            LifecycleState::Moving => "it has moved away from this machine",
            LifecycleState::Retired => "it is retired; give it a new goal with `habitat mutate`",
            _ => "of its current state",
        };
        return Err(format!("cannot {command} `{}`: {why}", manifest.name).into());
    }
    Ok(())
}

/// Prints a line with the time, and appends it to `daemon.log` in the
/// Habitat home.
fn daemon_log(root: &std::path::Path, message: &str) {
    let line = format!("{}  {message}", when::format(when::now()));
    println!("{line}");
    let path = root.parent().unwrap_or(root).join("daemon.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes());
    }
}

/// Retires the agent if its lifetime (`ttl_days` since birth or its last
/// new goal) is over. Returns whether it did.
fn end_if_expired(root: &std::path::Path, name: &str) -> Result<bool, Box<dyn Error>> {
    let mut history = History::open(root, name)?;
    let manifest = history.manifest()?;
    if matches!(
        manifest.state,
        LifecycleState::Retired | LifecycleState::Moving
    ) {
        return Ok(false);
    }
    let start = history.lifetime_start()?;
    if !when::lifetime_over(&start, manifest.limits.ttl_days, when::now()) {
        return Ok(false);
    }
    let _lock = lock_run(&history)?;
    let legacy = lifecycle::compose_legacy(
        &manifest,
        &history.records()?,
        Ending::LifetimeEnded(manifest.limits.ttl_days),
        &history.dir().join("workspace"),
        &when::format(when::now()),
    );
    history.retire(&legacy)?;
    Grants::open(&grants_path(root))?.revoke(&mut history, None, "its lifetime ended")?;
    for line in tree::stop_children(
        root,
        name,
        &format!("its parent `{name}` reached the end of its lifetime"),
    )? {
        println!("{line}");
    }
    Ok(true)
}

/// What an agent continuing earlier steps should know about its new
/// surroundings: that it runs in a new VM, and whether it moved to another
/// machine since its last step.
fn resume_note(records: &[Record], vm: bool, now: &str) -> Option<String> {
    let mut note = format!("This run continues your earlier steps; it started at {now}.");
    if vm {
        note.push_str(
            " You are in a new VM: what you made outside your workspace in earlier runs \
             (installed packages, files in other folders) is gone; your workspace is as you left it.",
        );
    }
    // The last move, if it came after the last step.
    let last_step = records.iter().rposition(|r| {
        matches!(
            r.entry,
            LogEntry::ModelCall { .. } | LogEntry::ToolCall { .. }
        )
    });
    let mut left = None;
    let mut arrived = None;
    for (i, record) in records.iter().enumerate() {
        if last_step.is_some_and(|s| i < s) {
            continue;
        }
        if let LogEntry::Moved { from_body, to_body } = &record.entry {
            if to_body.starts_with("bundle:") {
                left = Some(from_body.clone());
            } else {
                arrived = Some(to_body.clone());
            }
        }
    }
    if let (Some(from), Some(to)) = (left, arrived) {
        let place = |b: &str| b.strip_prefix("local:").unwrap_or(b).to_owned();
        note.push_str(&format!(
            " Since your last step you moved from the machine {} to {}: programs built in your \
             workspace may not run here, and any file name this system does not allow was renamed.",
            place(&from),
            place(&to)
        ));
    }
    Some(note)
}

/// Holds `run.lock` in the agent's folder while it runs, so a manual run and
/// the daemon never run the same agent at once. The operating system
/// releases the lock if the process dies.
fn lock_run(history: &History) -> Result<std::fs::File, Box<dyn Error>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(history.dir().join("run.lock"))?;
    // Others hold the lock for an instant too: the daemon checking whether a
    // run is going (`tree::running_now`), or a program this process starts
    // that inherits it until it begins. Only a lock still held after a
    // moment is a run.
    let mut tries = 0;
    let locked = loop {
        match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) if tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            other => break other,
        }
    };
    match locked {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!(
            "`{}` is already running (in another terminal or the daemon)",
            history
                .dir()
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("agent")
        )
        .into()),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Fills `{{secret:NAME}}` placeholders in a browser address with granted
/// secrets, only when the address's host is one of the secret's domains.
fn fill_secrets(url: &str, secrets: &[habitat_broker::Secret]) -> Result<String, Box<dyn Error>> {
    let host = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?', ':']).next())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut out = url.to_owned();
    while let Some(start) = out.find("{{secret:") {
        let end = out[start..]
            .find("}}")
            .map(|e| start + e)
            .ok_or("unclosed secret placeholder in the browser address")?;
        let name = out[start + 9..end].trim().to_owned();
        let secret = secrets
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("the browser address uses secret `{name}`, which this agent was not granted or has no value"))?;
        if !EgressPolicy::allow(secret.domains.clone()).permits(&host) {
            return Err(format!("secret `{name}` may not be sent to {host}").into());
        }
        out.replace_range(start..end + 2, &secret.value);
    }
    Ok(out)
}

/// VM images: `images/<arch>` in the Habitat home, such as `images/x86_64`.
/// What `habitat bodies` prints.
fn print_bodies(root: &std::path::Path) {
    use habitat_bodies::Body;
    let host = habitat_bodies::HostBody::new(root);
    let caps = host.capabilities();
    println!(
        "host   ready      {}: runs as you, no isolation ({} cores)",
        host.label(),
        caps.cpus
    );
    for status in habitat_bodies::detect() {
        println!(
            "vm     {:<10} {}: {}",
            if status.ready { "ready" } else { "not ready" },
            status.backend.name(),
            status.detail
        );
        if let Some(fix) = status.fix {
            println!("         to fix: {fix}");
        }
    }
    let images = images_dir(root);
    let has = |f: &str| images.join(f).exists();
    if has("vmlinuz") && (has("rootfs.img") || has("initramfs.cpio.gz")) {
        let version = std::fs::read_to_string(images.join("VERSION"))
            .map(|v| v.trim().to_owned())
            .unwrap_or_else(|_| "built by hand".into());
        println!("image  ready      {} ({version})", images.display());
        match (habitat_bodies::vm::find_guest(), has("rootfs.img")) {
            (Some(guest), true) => {
                println!("guest  this build {}", guest.display())
            }
            (Some(_), false) => println!(
                "guest  the image's: this image is too old to take Habitat's own; the next download will"
            ),
            (None, _) => println!("guest  the image's"),
        }
    } else {
        println!(
            "image  missing    {}\n         downloaded on the first VM run ({})",
            images.display(),
            habitat_bodies::image::IMAGE_VERSION
        );
    }
    println!(
        "\nRun in a VM with `habitat run <agent> --body vm`, or `body: vm` in its definition."
    );
}

fn images_dir(root: &std::path::Path) -> PathBuf {
    root.parent()
        .unwrap_or(root)
        .join("images")
        .join(habitat_bodies::vm::Arch::for_this_machine().name())
}

/// The secret registry: `secrets.json` in the Habitat home.
fn secrets_path(root: &std::path::Path) -> PathBuf {
    root.parent().unwrap_or(root).join("secrets.json")
}

/// This machine's MCP servers: `mcp.json` in the Habitat home.
fn mcp_path(root: &std::path::Path) -> PathBuf {
    root.parent().unwrap_or(root).join("mcp.json")
}

/// Grants on this machine: `grants.json` in the Habitat home, next to `agents`.
fn grants_path(root: &std::path::Path) -> PathBuf {
    root.parent().unwrap_or(root).join("grants.json")
}

/// How this machine is named in grant records.
fn host_label() -> String {
    use habitat_bodies::Body;
    habitat_bodies::HostBody::new(".").label()
}

/// Permissions from `grant` and `revoke` options.
fn permissions(
    shell: bool,
    browser: bool,
    read: &[PathBuf],
    write: &[PathBuf],
    secrets: &[String],
    mcp: &[String],
) -> Result<Vec<Permission>, Box<dyn Error>> {
    let mut list = Vec::new();
    if shell {
        list.push(Permission::Shell);
    }
    if browser {
        list.push(Permission::Browser);
    }
    for dir in read {
        list.push(Permission::folder(dir, false)?);
    }
    for dir in write {
        list.push(Permission::folder(dir, true)?);
    }
    for name in secrets {
        list.push(Permission::Secret { name: name.clone() });
    }
    for name in mcp {
        list.push(Permission::Mcp { name: name.clone() });
    }
    Ok(list)
}

/// This machine's key: `identity.txt` in the Habitat home, next to `agents`.
fn identity_path(root: &std::path::Path) -> PathBuf {
    root.parent().unwrap_or(root).join("identity.txt")
}

/// Public keys given inline (`age1pq1...`) or as files with one key per line.
fn parse_recipients(values: &[String]) -> Result<Vec<KeyRecipient>, Box<dyn Error>> {
    let mut keys = Vec::new();
    for value in values {
        if value.trim().starts_with("age1") {
            keys.push(keys::parse_recipient(value)?);
            continue;
        }
        let bytes = std::fs::read(value)
            .map_err(|e| format!("`{value}` is neither a public key nor a readable file: {e}"))?;
        let text = decode_text(&bytes);
        let before = keys.len();
        for line in text.lines().map(str::trim) {
            if !line.is_empty() && !line.starts_with('#') {
                keys.push(keys::parse_recipient(line)?);
            }
        }
        if keys.len() == before {
            return Err(format!("no public key in {value}").into());
        }
    }
    Ok(keys)
}

/// Text from a file written by any shell: UTF-8, with or without a BOM, or
/// UTF-16 as Windows PowerShell 5 writes `>` redirects.
fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |le: bool| {
        let (pairs, _) = bytes[2..].as_chunks::<2>();
        let units: Vec<u16> = pairs
            .iter()
            .map(|&pair| {
                if le {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, ..] => utf16(true),
        [0xfe, 0xff, ..] => utf16(false),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The passphrase from `HABITAT_PASSPHRASE`, or asked for without echo.
fn read_passphrase(confirm: bool) -> Result<bundle::SecretString, Box<dyn Error>> {
    if let Ok(passphrase) = std::env::var("HABITAT_PASSPHRASE")
        && !passphrase.is_empty()
    {
        return Ok(passphrase.into());
    }
    let first = rpassword::prompt_password("Passphrase: ").map_err(|e| {
        format!("cannot ask for a passphrase ({e}); set HABITAT_PASSPHRASE or use --recipient")
    })?;
    if first.is_empty() {
        return Err("the passphrase is empty".into());
    }
    if confirm {
        if first.chars().count() < 12 {
            eprintln!("warning: a passphrase under 12 characters is easy to guess.");
        }
        let second = rpassword::prompt_password("Repeat passphrase: ")?;
        if first != second {
            return Err("the passphrases do not match".into());
        }
    }
    Ok(first.into())
}

/// How this machine is named in move records.
fn body_label() -> String {
    format!("local:{}", habitat_bodies::machine_name())
}

/// `$HABITAT_HOME/agents`, or `~/.habitat/agents`.
fn default_root() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HABITAT_HOME") {
        return Some(PathBuf::from(home).join("agents"));
    }
    let user_home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(user_home).join(".habitat").join("agents"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn tool_lists_can_name_a_whole_mcp_server() {
        let list = vec![
            "web.fetch".to_owned(),
            "mcp.github".to_owned(),
            "mcp.slack.*".to_owned(),
        ];
        assert!(tool_allowed(&list, "web.fetch"));
        assert!(tool_allowed(&list, "mcp.github.create_issue"));
        assert!(tool_allowed(&list, "mcp.slack.post"));
        assert!(!tool_allowed(&list, "mcp.githubx.anything"));
        assert!(!tool_allowed(&list, "file.write"));
        assert!(tool_allowed(&["mcp".to_owned()], "mcp.anything.at_all"));
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn create_then_status_and_log_work() {
        let root = tempfile::tempdir().unwrap();
        let create = Command::Create {
            name: Some("watcher".into()),
            from: None,
            goal: Some("Track prices".into()),
            done: Some("8 reports".into()),
            budget: Some(30.0),
            ttl_days: Some(90),
            mind: Some("ollama/qwen3".into()),
            allow_domains: Vec::new(),
            inputs: Vec::new(),
        };
        assert_eq!(execute(create, root.path()).unwrap(), ExitCode::SUCCESS);
        let status = Command::Status {
            name: "watcher".into(),
        };
        assert_eq!(execute(status, root.path()).unwrap(), ExitCode::SUCCESS);
        let log = Command::Log {
            name: "watcher".into(),
            json: true,
        };
        assert_eq!(execute(log, root.path()).unwrap(), ExitCode::SUCCESS);
    }

    const DEFINITION: &str = "---\n\
        name: news\n\
        mind: ollama/qwen3\n\
        goal: Summarize the news\n\
        done_when: report.md summarizes 5 stories\n\
        budget_usd: 2\n\
        tools: [web.fetch, file.write]\n\
        ---\n\
        # Role\nYou are a news analyst.\n";

    fn create_from(root: &std::path::Path, file: &std::path::Path, name: Option<&str>) -> ExitCode {
        let create = Command::Create {
            name: name.map(str::to_owned),
            from: Some(file.to_owned()),
            goal: None,
            done: None,
            budget: None,
            ttl_days: None,
            mind: None,
            allow_domains: Vec::new(),
            inputs: Vec::new(),
        };
        execute(create, root).unwrap()
    }

    #[test]
    fn an_agent_can_be_created_from_a_definition_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("news.md");
        std::fs::write(&file, DEFINITION).unwrap();
        assert_eq!(create_from(root.path(), &file, None), ExitCode::SUCCESS);

        let history = History::open(root.path(), "news").unwrap();
        let manifest = history.manifest().unwrap();
        assert_eq!(manifest.goal.objective, "Summarize the news");
        assert_eq!(manifest.limits.budget_usd, 2.0);
        assert_eq!(manifest.mind.as_deref(), Some("ollama/qwen3"));
        assert_eq!(history.instructions().unwrap().as_deref(), Some(DEFINITION));

        // Prompt and tools may change; goal and budget are fixed at creation.
        std::fs::write(
            &file,
            DEFINITION.replace("news analyst", "careful news analyst"),
        )
        .unwrap();
        let set = |root: &std::path::Path| Command::Set {
            name: "news".into(),
            from: Some(root.join("news.md")),
            mind: None,
            allow_domains: Vec::new(),
        };
        assert_eq!(
            execute(set(root.path()), root.path()).unwrap(),
            ExitCode::SUCCESS
        );
        std::fs::write(&file, DEFINITION.replace("budget_usd: 2", "budget_usd: 50")).unwrap();
        let err = execute(set(root.path()), root.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("budget_usd"), "{err}");
    }

    #[test]
    fn a_plain_agents_md_needs_a_name_goal_and_done_condition() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("AGENTS.md");
        std::fs::write(&file, "# Project\nRun tests before finishing.\n").unwrap();
        assert_eq!(
            create_from(root.path(), &file, Some("a")),
            ExitCode::from(2)
        );
        let create = Command::Create {
            name: Some("a".into()),
            from: Some(file),
            goal: Some("g".into()),
            done: Some("d".into()),
            budget: None,
            ttl_days: None,
            mind: None,
            allow_domains: Vec::new(),
            inputs: Vec::new(),
        };
        assert_eq!(execute(create, root.path()).unwrap(), ExitCode::SUCCESS);
        let run = run_agent(
            root.path(),
            "a",
            None,
            None,
            None,
            RunLimits {
                max_steps: Some(10),
                compact_at: None,
                reasoning: None,
                body: None,
                browser: None,
                memory: None,
                cpu: None,
            },
            Vec::new(),
        )
        .unwrap();
        assert_eq!(run, ExitCode::from(2), "no mind yet");
        let bad = Command::Set {
            name: "a".into(),
            from: None,
            mind: Some("nonsense".into()),
            allow_domains: Vec::new(),
        };
        assert!(execute(bad, root.path()).is_err());
    }

    #[test]
    fn browser_addresses_get_secrets_only_on_their_domains() {
        let secrets = vec![habitat_broker::Secret {
            name: "browserbase".into(),
            value: "bb-key".into(),
            domains: vec!["browserbase.com".into()],
        }];
        assert_eq!(
            fill_secrets(
                "wss://connect.browserbase.com?apiKey={{secret:browserbase}}",
                &secrets
            )
            .unwrap(),
            "wss://connect.browserbase.com?apiKey=bb-key"
        );
        let elsewhere =
            fill_secrets("wss://evil.test/?k={{secret:browserbase}}", &secrets).unwrap_err();
        assert!(
            elsewhere.to_string().contains("may not be sent"),
            "{elsewhere}"
        );
        let unknown = fill_secrets("wss://x.test/?k={{secret:kernel}}", &secrets).unwrap_err();
        assert!(unknown.to_string().contains("not granted"), "{unknown}");
        assert_eq!(
            fill_secrets("ws://127.0.0.1:9222/", &secrets).unwrap(),
            "ws://127.0.0.1:9222/"
        );
    }

    #[test]
    fn a_failed_run_says_whether_it_tries_again_or_waits_for_a_person() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let mut history = History::create(
            &root,
            "flaky",
            habitat_core::Goal {
                objective: "o".into(),
                done_when: "d".into(),
            },
            habitat_core::Limits {
                budget_usd: 1.0,
                ttl_days: 30,
            },
        )
        .unwrap();
        history.set_state(LifecycleState::Working).unwrap();
        drop(history);
        let manifest = || History::open(&root, "flaky").unwrap().manifest().unwrap();
        let down = || RunError::Mind {
            step: 2,
            source: habitat_minds::MindError::Provider {
                status: 503,
                provider: "openai",
                message: "down".into(),
            },
        };

        // Each run marks itself as started, as `run_agent` does.
        let start = || {
            History::open(&root, "flaky")
                .unwrap()
                .mark_running()
                .unwrap()
        };
        start();
        assert_eq!(
            halt_after(&root, "flaky", down()).unwrap(),
            ExitCode::from(1)
        );
        let m = manifest();
        let halt = m.halt.expect("halted");
        assert_eq!(halt.kind, HaltKind::Retrying);
        assert!(
            !when::has_passed(halt.retry_at.as_deref().unwrap()),
            "later, not now"
        );
        assert_eq!(m.failures, 1);
        assert_eq!(m.state, LifecycleState::Working);
        assert_eq!(retry_wait(1), 60);
        assert_eq!(retry_wait(3), 240);
        assert_eq!(retry_wait(20), 3600);

        // After too many in a row, it waits for a person.
        for _ in 1..MAX_RETRIES {
            start();
            let _ = halt_after(&root, "flaky", down()).unwrap();
        }
        assert_eq!(manifest().halt.unwrap().kind, HaltKind::Blocked);

        // A person lets it go: the daemon runs it at its next check.
        assert_eq!(
            execute(
                Command::Wake {
                    name: "flaky".into()
                },
                &root
            )
            .unwrap(),
            ExitCode::SUCCESS
        );
        let m = manifest();
        assert_eq!(m.halt.as_ref().unwrap().kind, HaltKind::Retrying);
        assert!(when::has_passed(
            m.halt.unwrap().retry_at.as_deref().unwrap()
        ));
        assert_eq!(m.failures, 0);

        // Spending past the budget waits for a person at once.
        let over = RunError::OverBudget {
            step: 3,
            spent: 0.3,
            budget: 0.25,
        };
        let _ = halt_after(&root, "flaky", over).unwrap();
        let halt = manifest().halt.unwrap();
        assert_eq!(halt.kind, HaltKind::Blocked);
        assert!(halt.reason.contains("not run"), "{}", halt.reason);
        let log = History::open(&root, "flaky").unwrap().records().unwrap();
        assert!(
            log.iter()
                .any(|r| matches!(r.entry, LogEntry::Halted { .. }))
        );
        assert!(summarize(log.last().unwrap()).contains("blocked"));
    }

    #[test]
    fn the_daemon_tries_again_when_the_wait_is_over_and_not_before() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        for (name, at) in [
            ("due", "2000-01-01T00:00:00Z"),
            ("later", "2999-01-01T00:00:00Z"),
        ] {
            let mut history = History::create(
                &root,
                name,
                habitat_core::Goal {
                    objective: "o".into(),
                    done_when: "d".into(),
                },
                habitat_core::Limits {
                    budget_usd: 1.0,
                    ttl_days: 30,
                },
            )
            .unwrap();
            history.set_state(LifecycleState::Working).unwrap();
            history
                .halt(HaltKind::Retrying, "provider down", Some(at))
                .unwrap();
        }
        let mut blocked = History::open(&root, "later").unwrap();
        blocked.clear_halt().unwrap();
        blocked
            .halt(HaltKind::Blocked, "out of budget", None)
            .unwrap();

        let mut supervisor =
            daemon::Supervisor::new(&root, daemon::this_program(Vec::new()), u64::MAX, None);
        supervisor.serve(Duration::from_secs(60), true);
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        assert!(
            log.contains("`due` tries again after 1 failed run"),
            "{log}"
        );
        assert!(!log.contains("`later` tries again"), "{log}");
    }

    #[test]
    fn a_run_cut_off_is_run_again_unless_it_is_running_elsewhere() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        for name in ["cut", "busy"] {
            let mut history = History::create(
                &root,
                name,
                habitat_core::Goal {
                    objective: "o".into(),
                    done_when: "d".into(),
                },
                habitat_core::Limits {
                    budget_usd: 1.0,
                    ttl_days: 30,
                },
            )
            .unwrap();
            history.set_state(LifecycleState::Working).unwrap();
            // A run started and never said how it ended.
            history.mark_running().unwrap();
        }
        let busy = History::open(&root, "busy").unwrap();
        let held = lock_run(&busy).unwrap();
        assert!(tree::running_now(busy.dir()));
        let status = execute(
            Command::Status {
                name: "busy".into(),
            },
            &root,
        );
        assert!(status.is_ok());

        let mut supervisor =
            daemon::Supervisor::new(&root, daemon::this_program(Vec::new()), u64::MAX, None);
        supervisor.serve(Duration::from_secs(60), true);
        drop(held);
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        assert!(
            log.contains("`cut` tries again after 1 failed run"),
            "{log}"
        );
        assert!(!log.contains("`busy`"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn a_run_that_makes_no_progress_is_stopped_and_tried_again_later() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let mut history = History::create(
            &root,
            "stuck",
            habitat_core::Goal {
                objective: "o".into(),
                done_when: "d".into(),
            },
            habitat_core::Limits {
                budget_usd: 1.0,
                ttl_days: 30,
            },
        )
        .unwrap();
        history.set_state(LifecycleState::Working).unwrap();
        history.mark_running().unwrap();
        let hangs: daemon::Launcher = Box::new(|_, _, log| {
            std::process::Command::new("sleep")
                .arg("60")
                .stdout(log)
                .spawn()
        });
        let mut supervisor = daemon::Supervisor::new(&root, hangs, u64::MAX, None);
        supervisor.set_stall(Duration::from_secs(1));
        let started = std::time::Instant::now();
        supervisor.serve(Duration::from_secs(60), true);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "stopped, not waited for"
        );
        let halt = history.manifest().unwrap().halt.unwrap();
        assert_eq!(halt.kind, HaltKind::Retrying);
        assert!(halt.reason.contains("no progress"), "{}", halt.reason);
        assert!(!when::has_passed(halt.retry_at.as_deref().unwrap()));
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        assert!(log.contains("made no progress for 1 minute"), "{log}");
    }

    #[test]
    fn the_daemon_wakes_due_agents_and_ends_lifetimes() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let make = |name: &str, ttl_days: u32| {
            History::create(
                &root,
                name,
                habitat_core::Goal {
                    objective: "o".into(),
                    done_when: "d".into(),
                },
                habitat_core::Limits {
                    budget_usd: 1.0,
                    ttl_days,
                },
            )
            .unwrap()
        };
        let mut due = make("due", 30);
        due.sleep("2000-01-01T00:00:00Z", Some("long ago")).unwrap();
        let mut later = make("later", 30);
        later.sleep("2999-01-01T00:00:00Z", None).unwrap();
        make("old", 0);

        assert_eq!(
            execute(
                Command::Daemon {
                    once: true,
                    interval: 60,
                    max_parallel: None,
                    stall_minutes: 30,
                    detach: false,
                },
                &root
            )
            .unwrap(),
            ExitCode::SUCCESS
        );
        let state = |name: &str| {
            History::open(&root, name)
                .unwrap()
                .manifest()
                .unwrap()
                .state
        };
        // Woken and run; it has no mind, so the run stops right away.
        assert_ne!(state("due"), LifecycleState::Sleeping);
        assert_eq!(state("later"), LifecycleState::Sleeping);
        assert_eq!(state("old"), LifecycleState::Retired);
        let legacy = std::fs::read_to_string(root.join("old/legacy.md")).unwrap();
        assert!(legacy.contains("lifetime ended"), "{legacy}");
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        assert!(
            log.contains("`due` wakes up") && log.contains("`old` retired"),
            "{log}"
        );
    }

    #[test]
    fn the_daemon_runs_agents_side_by_side_and_queues_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        for name in ["a", "b", "c"] {
            let mut history = History::create(
                &root,
                name,
                habitat_core::Goal {
                    objective: "o".into(),
                    done_when: "d".into(),
                },
                habitat_core::Limits {
                    budget_usd: 1.0,
                    ttl_days: 30,
                },
            )
            .unwrap();
            history.sleep("2000-01-01T00:00:00Z", None).unwrap();
        }
        // Room for two VMs of the default size: the third waits for one to end.
        let room = 2 * (u64::from(habitat_bodies::vm::DEFAULT_MEMORY_MIB) + 64);
        let mut supervisor =
            daemon::Supervisor::new(&root, daemon::this_program(Vec::new()), room, None);
        supervisor.serve(Duration::from_secs(60), true);
        assert!(supervisor.idle());
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        for name in ["a", "b", "c"] {
            assert!(log.contains(&format!("`{name}` wakes up")), "{log}");
            assert!(log.contains(&format!("`{name}` finished its run")), "{log}");
            assert!(root.join(name).join("run.log").exists());
        }
        assert!(log.contains("`c` waits: 2 running"), "{log}");
        let started = |name: &str| log.find(&format!("`{name}` wakes up")).unwrap();
        let first_end = log.find("finished its run").unwrap();
        assert!(started("b") < first_end, "a and b run side by side");
        assert!(started("c") > first_end, "c starts when one ends");

        // --max-parallel 1: one at a time.
        let one = tempfile::tempdir().unwrap();
        let root = one.path().join("agents");
        for name in ["x", "y"] {
            let mut history = History::create(
                &root,
                name,
                habitat_core::Goal {
                    objective: "o".into(),
                    done_when: "d".into(),
                },
                habitat_core::Limits {
                    budget_usd: 1.0,
                    ttl_days: 30,
                },
            )
            .unwrap();
            history.sleep("2000-01-01T00:00:00Z", None).unwrap();
        }
        let mut supervisor =
            daemon::Supervisor::new(&root, daemon::this_program(Vec::new()), u64::MAX, Some(1));
        supervisor.serve(Duration::from_secs(60), true);
        let log = std::fs::read_to_string(one.path().join("daemon.log")).unwrap();
        assert!(log.contains("`y` waits: 1 running"), "{log}");
    }

    #[test]
    fn an_agent_never_runs_twice_at_once() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let history = History::create(
            &root,
            "solo",
            habitat_core::Goal {
                objective: "o".into(),
                done_when: "d".into(),
            },
            habitat_core::Limits {
                budget_usd: 1.0,
                ttl_days: 30,
            },
        )
        .unwrap();
        let held = lock_run(&history).unwrap();
        let limits = RunLimits {
            max_steps: None,
            compact_at: None,
            reasoning: None,
            body: None,
            browser: None,
            memory: None,
            cpu: None,
        };
        let err = run_agent(&root, "solo", None, None, None, limits, Vec::new()).unwrap_err();
        assert!(err.to_string().contains("already running"), "{err}");
        drop(held);
        assert!(lock_run(&history).is_ok(), "the lock is released");
    }

    #[test]
    fn secrets_are_registered_then_granted_by_name() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let run = |command: Command| execute(command, &root);
        assert_eq!(
            run(Command::Create {
                name: Some("gh".into()),
                from: None,
                goal: Some("g".into()),
                done: Some("d".into()),
                budget: Some(1.0),
                ttl_days: None,
                mind: None,
                allow_domains: Vec::new(),
                inputs: Vec::new(),
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        let grant = || Command::Grant {
            name: "gh".into(),
            shell: false,
            browser: false,
            read: Vec::new(),
            write: Vec::new(),
            secret: vec!["github".into()],
            mcp: Vec::new(),
            spawn: false,
            max_children: None,
            max_depth: None,
        };
        let err = run(grant()).unwrap_err();
        assert!(
            err.to_string().contains("habitat secret set github"),
            "{err}"
        );
        assert_eq!(
            run(Command::Secret {
                action: SecretAction::Set {
                    name: "github".into(),
                    env: "HABITAT_TEST_NO_SUCH_VAR".into(),
                    domains: vec!["api.github.com".into()],
                },
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        assert_eq!(run(grant()).unwrap(), ExitCode::SUCCESS);
        let id = History::open(&root, "gh")
            .unwrap()
            .manifest()
            .unwrap()
            .agent_id
            .0;
        let grants = Grants::open(&home.path().join("grants.json")).unwrap();
        assert_eq!(grants.secrets_of(&id), ["github"]);
        let text = std::fs::read_to_string(home.path().join("secrets.json")).unwrap();
        assert!(text.contains("secret://env/HABITAT_TEST_NO_SUCH_VAR"));
        assert_eq!(
            run(Command::Secret {
                action: SecretAction::List,
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
    }

    #[test]
    fn grants_are_given_shown_and_dropped_on_move() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let docs = home.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let run = |command: Command| execute(command, &root);
        assert_eq!(
            run(Command::Create {
                name: Some("pa".into()),
                from: None,
                goal: Some("g".into()),
                done: Some("d".into()),
                budget: Some(1.0),
                ttl_days: None,
                mind: None,
                allow_domains: Vec::new(),
                inputs: Vec::new(),
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        let grant = |shell, read: Vec<PathBuf>| Command::Grant {
            name: "pa".into(),
            shell,
            browser: false,
            read,
            write: Vec::new(),
            secret: Vec::new(),
            mcp: Vec::new(),
            spawn: false,
            max_children: None,
            max_depth: None,
        };
        assert!(run(grant(false, Vec::new())).is_err(), "nothing to grant");
        assert!(run(grant(false, vec![home.path().join("missing")])).is_err());
        assert_eq!(
            run(grant(true, vec![docs.clone()])).unwrap(),
            ExitCode::SUCCESS
        );
        let id = History::open(&root, "pa")
            .unwrap()
            .manifest()
            .unwrap()
            .agent_id
            .0;
        let grants = Grants::open(&home.path().join("grants.json")).unwrap();
        assert!(grants.allows(&id, &Permission::Shell));
        assert!(grants.allows_path(&id, &docs.join("a.txt"), false));

        assert_eq!(
            run(Command::Revoke {
                name: "pa".into(),
                shell: true,
                browser: false,
                read: Vec::new(),
                write: Vec::new(),
                secret: Vec::new(),
                mcp: Vec::new(),
                spawn: false,
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        let grants = Grants::open(&home.path().join("grants.json")).unwrap();
        assert!(!grants.allows(&id, &Permission::Shell));
        assert!(grants.allows_path(&id, &docs.join("a.txt"), false));

        assert_eq!(
            run(Command::Move {
                name: "pa".into(),
                to: home.path().join("pa.habitat").display().to_string(),
                install: false,
                recipients: Vec::new(),
                no_encrypt: true,
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        let grants = Grants::open(&home.path().join("grants.json")).unwrap();
        assert!(
            grants.of(&id).is_empty(),
            "permissions stay with the machine"
        );
        let records = History::open(&root, "pa").unwrap().records().unwrap();
        let granted = records
            .iter()
            .filter(|r| matches!(r.entry, LogEntry::Granted { .. }))
            .count();
        let revoked = records
            .iter()
            .filter(|r| matches!(r.entry, LogEntry::Revoked { .. }))
            .count();
        assert_eq!((granted, revoked), (2, 2));

        // On the new machine, the notes say which permissions to give again:
        // the folder it held when it left, not the shell taken away before.
        let other = tempfile::tempdir().unwrap();
        let arrival = bundle::move_in(
            other.path(),
            &home.path().join("pa.habitat"),
            "local:other",
            &bundle::Unlock::default(),
        )
        .unwrap();
        let notes = arrival_notes("pa", &arrival).unwrap().join("\n");
        assert!(
            notes.contains("habitat grant pa --read <folder here>"),
            "{notes}"
        );
        // Where it had it there. Windows may spell the temp folder in its
        // short form (`RUNNER~1`), so only the end is compared.
        assert!(
            notes.contains(&format!("{}docs)", std::path::MAIN_SEPARATOR)),
            "{notes}"
        );
        assert!(!notes.contains("--shell"), "{notes}");
        assert!(notes.contains("It comes from"), "{notes}");
    }

    #[test]
    fn domains_are_saved_and_travel() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let run = |command: Command| execute(command, &root);
        let create = |domains: Vec<String>| Command::Create {
            name: Some("clima".into()),
            from: None,
            goal: Some("g".into()),
            done: Some("d".into()),
            budget: Some(1.0),
            ttl_days: None,
            mind: None,
            allow_domains: domains,
            inputs: Vec::new(),
        };
        assert!(run(create(vec!["https://api.open-meteo.com".into()])).is_err());
        assert!(
            !root.join("clima").exists(),
            "nothing is created on a bad domain"
        );
        assert_eq!(
            run(create(vec!["api.open-meteo.com".into()])).unwrap(),
            ExitCode::SUCCESS
        );
        let saved = |root: &std::path::Path| {
            let text = History::open(root, "clima")
                .unwrap()
                .instructions()
                .unwrap()
                .unwrap();
            AgentDefinition::parse(&text).unwrap().allow_domains
        };
        assert_eq!(saved(&root), Some(vec!["api.open-meteo.com".into()]));

        let set = run(Command::Set {
            name: "clima".into(),
            from: None,
            mind: None,
            allow_domains: vec!["api.open-meteo.com".into(), "wttr.in".into()],
        });
        assert_eq!(set.unwrap(), ExitCode::SUCCESS);
        assert_eq!(
            saved(&root),
            Some(vec!["api.open-meteo.com".into(), "wttr.in".into()])
        );

        let moved = run(Command::Move {
            name: "clima".into(),
            to: home.path().join("clima.habitat").display().to_string(),
            install: false,
            recipients: Vec::new(),
            no_encrypt: true,
        });
        assert_eq!(moved.unwrap(), ExitCode::SUCCESS);
        let other = tempfile::tempdir().unwrap();
        let arrival = bundle::move_in(
            other.path(),
            &home.path().join("clima.habitat"),
            "local:other",
            &bundle::Unlock::default(),
        )
        .unwrap();
        assert_eq!(
            saved(other.path()),
            Some(vec!["api.open-meteo.com".into(), "wttr.in".into()]),
            "the domains travel with the agent"
        );
        let notes = arrival_notes("clima", &arrival).unwrap().join("\n");
        assert!(
            notes.contains("It may reach api.open-meteo.com, wttr.in"),
            "{notes}"
        );
    }

    #[test]
    fn a_resumed_agent_hears_about_its_new_body_and_machine() {
        let record = |entry: LogEntry| Record {
            seq: 0,
            at: String::new(),
            entry,
        };
        let step = || {
            record(LogEntry::StepIntent {
                step: 1,
                description: "think".into(),
            })
        };
        let moved = |from: &str, to: &str| {
            record(LogEntry::Moved {
                from_body: from.into(),
                to_body: to.into(),
            })
        };
        let tool = || {
            record(LogEntry::ToolCall {
                step: 2,
                tool: "shell".into(),
                idempotency_key: "k".into(),
                result: serde_json::json!({}),
            })
        };
        let here = resume_note(&[step(), tool()], true, "now").unwrap();
        assert!(here.contains("new VM") && !here.contains("moved"), "{here}");
        let host = resume_note(&[step(), tool()], false, "now").unwrap();
        assert!(!host.contains("VM"), "{host}");
        let records = [
            step(),
            tool(),
            moved("local:MacBook-Air", "bundle:a.habitat"),
            moved("bundle:a.habitat", "local:DESKTOP-1"),
        ];
        let away = resume_note(&records, true, "now").unwrap();
        assert!(
            away.contains("from the machine MacBook-Air to DESKTOP-1"),
            "{away}"
        );
        // A move before its last step is old news.
        let records = [
            moved("local:MacBook-Air", "bundle:a.habitat"),
            moved("bundle:a.habitat", "local:DESKTOP-1"),
            tool(),
        ];
        assert!(
            !resume_note(&records, true, "now")
                .unwrap()
                .contains("moved")
        );
    }

    #[test]
    fn definitions_are_labelled_in_a_few_words() {
        assert_eq!(definition_label("Be brief.\nAlways."), "Be brief.");
        assert_eq!(
            definition_label("---\ndescription: Weather\n---\nBody"),
            "Weather"
        );
        assert_eq!(definition_label("---\nmind: a/b\n---\n# Role\nX"), "Role");
        assert_eq!(
            definition_label("---\nallow_domains:\n  - 'api.open-meteo.com'\n---\n"),
            "settings only (domains: api.open-meteo.com)"
        );
    }

    #[test]
    fn init_writes_a_definition_that_creates_an_agent() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let init = |force| Command::Init {
            name: "clima".into(),
            mind: Some("openrouter/deepseek/deepseek-v4.1-flash-1017".into()),
            allow_domains: vec!["api.open-meteo.com".into()],
            dir: Some(home.path().to_owned()),
            force,
        };
        assert_eq!(execute(init(false), &root).unwrap(), ExitCode::SUCCESS);
        assert!(
            execute(init(false), &root).is_err(),
            "an existing file is kept"
        );
        assert_eq!(execute(init(true), &root).unwrap(), ExitCode::SUCCESS);
        let file = home.path().join("clima.md");
        let def = AgentDefinition::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(def.name.as_deref(), Some("clima"));
        assert_eq!(def.budget_usd, Some(1.0));
        assert_eq!(def.allow_domains, Some(vec!["api.open-meteo.com".into()]));
        assert_eq!(def.tools, None, "commented settings stay off");
        assert_eq!(create_from(&root, &file, None), ExitCode::SUCCESS);
        let bare = starter_definition("x", None, &[]);
        let def = AgentDefinition::parse(&bare).unwrap();
        assert_eq!((def.mind, def.allow_domains), (None, None));
        assert!(
            execute(
                Command::Init {
                    name: "Bad Name".into(),
                    mind: None,
                    allow_domains: Vec::new(),
                    dir: Some(home.path().to_owned()),
                    force: false,
                },
                &root
            )
            .is_err()
        );
    }

    #[test]
    fn one_definition_makes_one_agent_per_case() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let file = home.path().join("support.md");
        std::fs::write(
            &file,
            "---\n\
             inputs: [ticket, customer]\n\
             goal: Answer ticket {{ticket}} for {{customer}}\n\
             done_when: reply-{{ticket}}.md is written\n\
             ---\n\
             Be kind to {{ customer }}. Keep {{secret:helpdesk}} out of replies.\n",
        )
        .unwrap();
        let create = |name: &str, inputs: &[&str]| Command::Create {
            name: Some(name.into()),
            from: Some(file.clone()),
            goal: None,
            done: None,
            budget: None,
            ttl_days: None,
            mind: None,
            allow_domains: Vec::new(),
            inputs: inputs.iter().map(|i| i.to_string()).collect(),
        };
        let run = |command| execute(command, &root);
        let err = run(create("t1", &["ticket=1"])).unwrap_err().to_string();
        assert!(err.contains("--input customer=..."), "{err}");
        let err = run(create("t1", &["ticket=1", "customer=Acme", "tikcet=2"]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("`tikcet` is not one of"), "{err}");
        assert!(run(create("t1", &["ticket"])).is_err(), "name=value");
        assert!(!root.join("t1").exists(), "nothing is made on a bad input");

        for (name, ticket, customer) in [("t1", "1", "Acme"), ("t2", "2", "Globex")] {
            let given = [format!("ticket={ticket}"), format!("customer={customer}")];
            let given: Vec<&str> = given.iter().map(String::as_str).collect();
            assert_eq!(run(create(name, &given)).unwrap(), ExitCode::SUCCESS);
            let history = History::open(&root, name).unwrap();
            let manifest = history.manifest().unwrap();
            assert_eq!(
                manifest.goal.objective,
                format!("Answer ticket {ticket} for {customer}")
            );
            assert_eq!(
                manifest.goal.done_when,
                format!("reply-{ticket}.md is written")
            );
            assert_eq!(manifest.inputs["customer"], customer);
            let text = history.instructions().unwrap().unwrap();
            assert!(text.contains(&format!("Be kind to {customer}.")), "{text}");
            assert!(
                text.contains("{{secret:helpdesk}}"),
                "secrets are not inputs"
            );
        }

        // Flags fill in too, without a definition.
        let flags = Command::Create {
            name: Some("t3".into()),
            from: None,
            goal: Some("Translate {{file}}".into()),
            done: Some("{{file}}.es exists".into()),
            budget: None,
            ttl_days: None,
            mind: None,
            allow_domains: Vec::new(),
            inputs: vec!["file=notes.md".into()],
        };
        assert_eq!(run(flags).unwrap(), ExitCode::SUCCESS);
        let manifest = History::open(&root, "t3").unwrap().manifest().unwrap();
        assert_eq!(manifest.goal.done_when, "notes.md.es exists");
    }

    #[test]
    fn grants_to_give_again_and_versions() {
        assert_eq!(grant_again("a", "shell"), "habitat grant a --shell");
        assert!(grant_again("a", "mcp:github").ends_with("habitat grant a --mcp github"));
        assert!(grant_again("a", "secret:gh").contains("habitat secret set gh"));
        assert!(newer("0.6.0", "0.5.9"));
        assert!(newer("1.0.0", "0.10.0"));
        assert!(!newer("0.5.0", "0.5.0"));
        assert!(!newer("0.4.2", "0.5.0"));
    }

    #[test]
    fn lifecycle_commands_work_end_to_end() {
        let root = tempfile::tempdir().unwrap();
        let code = |command: Command| execute(command, root.path()).unwrap();
        let ok = |command: Command| assert_eq!(code(command), ExitCode::SUCCESS);
        ok(Command::Create {
            name: Some("life".into()),
            from: None,
            goal: Some("g".into()),
            done: Some("d".into()),
            budget: Some(1.0),
            ttl_days: None,
            mind: None,
            allow_domains: Vec::new(),
            inputs: Vec::new(),
        });
        ok(Command::Sleep {
            name: "life".into(),
            until: "1w".into(),
            reason: Some("waiting".into()),
        });
        let manifest = History::open(root.path(), "life")
            .unwrap()
            .manifest()
            .unwrap();
        assert_eq!(manifest.state, LifecycleState::Sleeping);
        assert!(manifest.wake_at.is_some());
        ok(Command::Wake {
            name: "life".into(),
        });
        assert_eq!(
            code(Command::Wake {
                name: "life".into()
            }),
            ExitCode::from(2),
            "not sleeping"
        );

        ok(Command::Retire {
            name: "life".into(),
            reason: Some("Testing".into()),
        });
        let legacy = std::fs::read_to_string(root.path().join("life/legacy.md")).unwrap();
        assert!(legacy.contains("**Retired by its owner.** Testing"));
        assert!(
            execute(
                Command::Retire {
                    name: "life".into(),
                    reason: None
                },
                root.path()
            )
            .is_err()
        );

        ok(Command::Mutate {
            name: "life".into(),
            from: None,
            goal: Some("g2".into()),
            done: Some("d2".into()),
            add_budget: Some(2.0),
            ttl_days: None,
        });
        let manifest = History::open(root.path(), "life")
            .unwrap()
            .manifest()
            .unwrap();
        assert_eq!(manifest.state, LifecycleState::Working);
        assert_eq!(manifest.limits.budget_usd, 3.0);

        // The receiving machine makes its key; the sender encrypts to it.
        let server = tempfile::tempdir().unwrap();
        let server_root = server.path().join("agents");
        assert_eq!(
            execute(Command::Key, &server_root).unwrap(),
            ExitCode::SUCCESS
        );
        let server_key = keys::load(&server.path().join("identity.txt"))
            .unwrap()
            .expect("habitat key creates the key");
        // Saved the way Windows PowerShell 5 redirects output: UTF-16 with a BOM.
        let pub_file = root.path().join("server.pub");
        let mut utf16 = vec![0xff, 0xfe];
        for unit in format!("{}\r\n", keys::public_key(&server_key)).encode_utf16() {
            utf16.extend(unit.to_le_bytes());
        }
        std::fs::write(&pub_file, utf16).unwrap();
        assert!(
            execute(
                Command::Move {
                    name: "life".into(),
                    to: root.path().join("x.habitat").display().to_string(),
                    install: false,
                    recipients: vec!["age1pq1nope".into()],
                    no_encrypt: false,
                },
                root.path()
            )
            .is_err(),
            "a bad key is refused before anything moves"
        );
        let bundle = root.path().join("life.habitat");
        ok(Command::Move {
            name: "life".into(),
            to: bundle.clone().display().to_string(),
            install: false,
            recipients: vec![pub_file.display().to_string()],
            no_encrypt: false,
        });
        assert!(
            execute(
                Command::Sleep {
                    name: "life".into(),
                    until: "1h".into(),
                    reason: None
                },
                root.path()
            )
            .is_err(),
            "a moved agent does not live here"
        );
        let stranger = tempfile::tempdir().unwrap();
        let err = execute(
            Command::Import {
                file: bundle.clone(),
                identity: None,
            },
            &stranger.path().join("agents"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("no key"), "{err}");
        assert_eq!(
            execute(
                Command::Import {
                    file: bundle,
                    identity: None
                },
                &server_root
            )
            .unwrap(),
            ExitCode::SUCCESS
        );
        let arrived = History::open(&server_root, "life")
            .unwrap()
            .manifest()
            .unwrap();
        assert_eq!(arrived.goal.objective, "g2");
        assert_eq!(arrived.state, LifecycleState::Working);
    }

    #[test]
    fn mutate_from_a_definition_changes_goal_prompt_and_budget_together() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("news.md");
        std::fs::write(&file, DEFINITION).unwrap();
        assert_eq!(create_from(root.path(), &file, None), ExitCode::SUCCESS);

        let next = root.path().join("show.md");
        std::fs::write(
            &next,
            "---\ngoal: Summarize Show HN\ndone_when: report-show.md exists\nbudget_usd: 5\n---\n# Role\nShow HN analyst.\n",
        )
        .unwrap();
        let mutate = Command::Mutate {
            name: "news".into(),
            from: Some(next),
            goal: None,
            done: None,
            add_budget: None,
            ttl_days: None,
        };
        assert_eq!(execute(mutate, root.path()).unwrap(), ExitCode::SUCCESS);
        let history = History::open(root.path(), "news").unwrap();
        let manifest = history.manifest().unwrap();
        assert_eq!(manifest.goal.objective, "Summarize Show HN");
        assert_eq!(manifest.limits.budget_usd, 5.0);
        assert!(
            history
                .instructions()
                .unwrap()
                .unwrap()
                .contains("Show HN analyst.")
        );

        let incomplete = Command::Mutate {
            name: "news".into(),
            from: None,
            goal: Some("Only a goal".into()),
            done: None,
            add_budget: None,
            ttl_days: None,
        };
        assert_eq!(execute(incomplete, root.path()).unwrap(), ExitCode::from(2));
    }

    fn spawn_of(parent: &str, name: Option<&str>, budget: Option<f64>, shell: bool) -> Command {
        Command::Spawn {
            parent: parent.into(),
            name: name.map(Into::into),
            from: None,
            goal: Some("Check one city".into()),
            done: Some("Its weather is in report.md".into()),
            budget,
            ttl_days: None,
            mind: None,
            allow_domains: Vec::new(),
            inputs: Vec::new(),
            shell,
            browser: false,
            read: Vec::new(),
            write: Vec::new(),
            secret: Vec::new(),
            mcp: Vec::new(),
            files: Vec::new(),
            spawn: false,
            max_children: None,
            max_depth: None,
        }
    }

    fn grant_of(name: &str, shell: bool, spawn: bool, max_children: Option<u32>) -> Command {
        Command::Grant {
            name: name.into(),
            shell,
            browser: false,
            read: Vec::new(),
            write: Vec::new(),
            secret: Vec::new(),
            mcp: Vec::new(),
            spawn,
            max_children,
            max_depth: None,
        }
    }

    fn lead(root: &std::path::Path, domains: Vec<String>) {
        let created = execute(
            Command::Create {
                name: Some("lead".into()),
                from: None,
                goal: Some("Report the weather of five cities".into()),
                done: Some("report.md has all five".into()),
                budget: Some(2.0),
                ttl_days: Some(7),
                mind: Some("openrouter/vendor/model".into()),
                allow_domains: domains,
                inputs: Vec::new(),
            },
            root,
        );
        assert_eq!(created.unwrap(), ExitCode::SUCCESS);
    }

    #[test]
    fn a_parent_spawns_children_with_part_of_its_budget_and_no_more_than_it_holds() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let run = |command: Command| execute(command, &root);
        lead(&root, vec!["api.weather.example".into()]);

        let err = run(spawn_of("lead", Some("w1"), Some(0.5), false)).unwrap_err();
        assert!(
            err.to_string().contains("habitat grant lead --spawn"),
            "{err}"
        );
        assert_eq!(
            run(grant_of("lead", false, true, Some(2))).unwrap(),
            ExitCode::SUCCESS
        );

        let err = run(spawn_of("lead", Some("w1"), Some(0.5), true)).unwrap_err();
        assert!(err.to_string().contains("cannot get shell"), "{err}");
        let err = run(spawn_of("lead", Some("w1"), Some(5.0), false)).unwrap_err();
        assert!(err.to_string().contains("$2.00 left"), "{err}");

        assert_eq!(
            run(spawn_of("lead", Some("w1"), Some(0.5), false)).unwrap(),
            ExitCode::SUCCESS
        );
        // Again by name: nothing new, so a script can run twice.
        assert_eq!(
            run(spawn_of("lead", Some("w1"), Some(0.5), false)).unwrap(),
            ExitCode::SUCCESS
        );
        // Without a name or budget: numbered, and $1 by default.
        assert_eq!(
            run(spawn_of("lead", None, None, false)).unwrap(),
            ExitCode::SUCCESS
        );
        let err = run(spawn_of("lead", Some("w3"), None, false)).unwrap_err();
        assert!(err.to_string().contains("the 2 children it may"), "{err}");

        let manifest = |name: &str| History::open(&root, name).unwrap().manifest().unwrap();
        let w1 = History::open(&root, "w1").unwrap();
        assert_eq!(w1.manifest().unwrap().parent.as_deref(), Some("lead"));
        assert_eq!(w1.manifest().unwrap().limits.budget_usd, 0.5);
        assert_eq!(
            w1.manifest().unwrap().limits.ttl_days,
            7,
            "its parent's days left"
        );
        assert_eq!(
            w1.manifest().unwrap().mind.as_deref(),
            Some("openrouter/vendor/model"),
            "its parent's mind"
        );
        let def = AgentDefinition::parse(&w1.instructions().unwrap().unwrap()).unwrap();
        assert_eq!(
            def.allow_domains,
            Some(vec!["api.weather.example".to_owned()]),
            "its parent's domains"
        );
        assert_eq!(manifest("lead-child-2").limits.budget_usd, 1.0);
        assert_eq!(
            habitat_core::history::set_aside_usd(
                &History::open(&root, "lead").unwrap().records().unwrap()
            ),
            1.5
        );

        // A tree moves as a whole or not at all, for now.
        let err = run(Command::Move {
            name: "lead".into(),
            to: home.path().join("lead.habitat").display().to_string(),
            install: false,
            recipients: Vec::new(),
            no_encrypt: true,
        })
        .unwrap_err();
        assert!(
            err.to_string().contains("children that have not ended"),
            "{err}"
        );

        // A running child is asked to stop; the others stop now.
        let running = History::open(&root, "lead-child-2").unwrap();
        let held = lock_run(&running).unwrap();
        assert_eq!(
            run(Command::Retire {
                name: "lead".into(),
                reason: None,
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        assert_eq!(manifest("w1").state, LifecycleState::Retired);
        let legacy = std::fs::read_to_string(root.join("w1").join("legacy.md")).unwrap();
        assert!(
            legacy.contains("**Stopped** before meeting its goal: its parent `lead` was retired"),
            "{legacy}"
        );
        assert_ne!(manifest("lead-child-2").state, LifecycleState::Retired);
        assert_eq!(
            lifecycle::stop_request(running.dir()).as_deref(),
            Some("its parent `lead` was retired")
        );
        drop(held);
    }

    #[test]
    fn permissions_taken_from_a_parent_are_taken_from_its_children() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let run = |command: Command| execute(command, &root);
        lead(&root, Vec::new());
        assert_eq!(
            run(grant_of("lead", true, true, None)).unwrap(),
            ExitCode::SUCCESS
        );
        assert_eq!(
            run(spawn_of("lead", Some("w1"), Some(0.5), true)).unwrap(),
            ExitCode::SUCCESS
        );
        // The owner cannot give a child more than its parent holds.
        let mut browser = grant_of("w1", false, false, None);
        if let Command::Grant { browser: b, .. } = &mut browser {
            *b = true;
        }
        let err = run(browser).unwrap_err();
        assert!(err.to_string().contains("works for `lead`"), "{err}");
        let err = run(grant_of("w1", false, true, Some(50))).unwrap_err();
        assert!(err.to_string().contains("cannot get spawn"), "{err}");
        assert_eq!(
            run(grant_of("w1", false, true, None)).unwrap(),
            ExitCode::SUCCESS,
            "10 children, 1 level: within its parent's"
        );

        let id = |name: &str| {
            History::open(&root, name)
                .unwrap()
                .manifest()
                .unwrap()
                .agent_id
                .0
        };
        let grants = Grants::open(&home.path().join("grants.json")).unwrap();
        assert!(grants.allows(&id("w1"), &Permission::Shell));
        assert_eq!(grants.spawn_of(&id("w1")), Some((10, 1)));

        assert_eq!(
            run(Command::Revoke {
                name: "lead".into(),
                shell: true,
                browser: false,
                read: Vec::new(),
                write: Vec::new(),
                secret: Vec::new(),
                mcp: Vec::new(),
                spawn: false,
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        let grants = Grants::open(&home.path().join("grants.json")).unwrap();
        assert!(!grants.allows(&id("w1"), &Permission::Shell), "pruned");
        assert_eq!(grants.spawn_of(&id("w1")), Some((10, 1)), "still covered");
        let log = History::open(&root, "w1").unwrap().records().unwrap();
        assert!(log.iter().any(|r| matches!(
            &r.entry,
            LogEntry::Revoked { reason, .. } if reason == "its parent `lead` no longer holds it"
        )));
    }

    #[test]
    fn a_child_asked_to_stop_retires_instead_of_running() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        lead(&root, Vec::new());
        assert_eq!(
            execute(grant_of("lead", false, true, None), &root).unwrap(),
            ExitCode::SUCCESS
        );
        assert_eq!(
            execute(spawn_of("lead", Some("w1"), Some(0.5), false), &root).unwrap(),
            ExitCode::SUCCESS
        );
        let history = History::open(&root, "w1").unwrap();
        lifecycle::request_stop(history.dir(), "its parent `lead` was stopped").unwrap();
        let limits = RunLimits {
            max_steps: None,
            compact_at: None,
            reasoning: None,
            body: Some("host".into()),
            browser: None,
            memory: None,
            cpu: None,
        };
        let code = run_agent(&root, "w1", None, None, None, limits, Vec::new()).unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(history.manifest().unwrap().state, LifecycleState::Retired);
        assert!(!history.dir().join(lifecycle::STOP_FILE).exists());
    }

    #[test]
    fn the_daemon_starts_spawned_children_and_not_their_idle_parent() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        lead(&root, Vec::new());
        assert_eq!(
            execute(grant_of("lead", false, true, None), &root).unwrap(),
            ExitCode::SUCCESS
        );
        assert_eq!(
            execute(spawn_of("lead", Some("w1"), Some(0.5), false), &root).unwrap(),
            ExitCode::SUCCESS
        );
        let mut supervisor =
            daemon::Supervisor::new(&root, daemon::this_program(Vec::new()), u64::MAX, None);
        supervisor.serve(Duration::from_secs(60), true);
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        assert!(log.contains("`w1` starts, spawned by `lead`"), "{log}");
        assert!(!log.contains("`lead` wakes"), "{log}");
        let w1 = History::open(&root, "w1").unwrap().manifest().unwrap();
        assert_eq!(w1.state, LifecycleState::Working, "not started again");
    }

    fn retire_of(name: &str) -> Command {
        Command::Retire {
            name: name.into(),
            reason: Some("done here".into()),
        }
    }

    #[test]
    fn a_child_that_ended_gives_back_its_unspent_budget_and_its_files() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let run = |command: Command| execute(command, &root);
        lead(&root, Vec::new());
        assert_eq!(
            run(grant_of("lead", false, true, None)).unwrap(),
            ExitCode::SUCCESS
        );
        let def = home.path().join("city.md");
        std::fs::write(
            &def,
            "---\nname: city\ngoal: Weather of {{city}}\ndone_when: report.md\ninputs: [city]\n\
             budget_usd: 0.5\nexports: [report.md, out/, missing.txt]\n---\nGo.\n",
        )
        .unwrap();
        let mut spawn = spawn_of("lead", Some("w1"), None, false);
        if let Command::Spawn {
            from,
            goal,
            done,
            inputs,
            ..
        } = &mut spawn
        {
            *from = Some(def.clone());
            *goal = None;
            *done = None;
            *inputs = vec!["city=Lima".into()];
        }
        assert_eq!(run(spawn).unwrap(), ExitCode::SUCCESS);

        // It works: spends 10 cents and writes files.
        let mut w1 = History::open(&root, "w1").unwrap();
        w1.append(LogEntry::ModelCall {
            step: 1,
            mind: "openrouter/vendor/model".into(),
            request_digest: "sha256:x".into(),
            response: serde_json::json!({"text": "", "tool_calls": [], "cost_usd": 0.1}),
            purpose: None,
        })
        .unwrap();
        let workspace = w1.dir().join("workspace");
        std::fs::create_dir_all(workspace.join("out")).unwrap();
        std::fs::write(workspace.join("report.md"), "Lima: 19°C").unwrap();
        std::fs::write(workspace.join("out").join("days.csv"), "mon,19").unwrap();
        std::fs::write(workspace.join("scratch.txt"), "not exported").unwrap();

        // Not ended yet: shown, nothing given.
        assert_eq!(
            run(Command::Result {
                parent: "lead".into(),
                children: Vec::new(),
                json: false,
            })
            .unwrap(),
            ExitCode::SUCCESS
        );
        let records = || History::open(&root, "lead").unwrap().records().unwrap();
        assert!(!habitat_core::history::collected(&records(), "w1"));
        assert_eq!(habitat_core::history::set_aside_usd(&records()), 0.5);

        assert_eq!(run(retire_of("w1")).unwrap(), ExitCode::SUCCESS);
        assert_eq!(
            run(Command::Wait {
                parent: "lead".into(),
                children: Vec::new(),
                any: false,
                timeout: Some("1m".into()),
                sleep: false,
            })
            .unwrap(),
            ExitCode::SUCCESS,
            "it already ended"
        );
        for _ in 0..2 {
            let result = run(Command::Result {
                parent: "lead".into(),
                children: vec!["w1".into()],
                json: true,
            });
            assert_eq!(result.unwrap(), ExitCode::SUCCESS);
        }
        let got = root
            .join("lead")
            .join("workspace")
            .join("children")
            .join("w1");
        assert_eq!(
            std::fs::read_to_string(got.join("report.md")).unwrap(),
            "Lima: 19°C"
        );
        assert!(got.join("out").join("days.csv").exists());
        assert!(got.join("legacy.md").exists());
        assert!(!got.join("scratch.txt").exists(), "only what it exports");
        let given: Vec<f64> = records()
            .iter()
            .filter_map(|r| match &r.entry {
                LogEntry::Collected { returned_usd, .. } => Some(*returned_usd),
                _ => None,
            })
            .collect();
        assert_eq!(given.len(), 1, "given once");
        assert!((given[0] - 0.4).abs() < 1e-9);
        // What it spent stays counted against the parent's budget.
        assert!((habitat_core::history::set_aside_usd(&records()) - 0.1).abs() < 1e-9);

        let err = run(Command::Wait {
            parent: "lead".into(),
            children: Vec::new(),
            any: false,
            timeout: None,
            sleep: false,
        })
        .unwrap_err();
        assert!(err.to_string().contains("no children to wait for"), "{err}");
        let err = run(Command::Wait {
            parent: "lead".into(),
            children: vec!["stranger".into()],
            any: false,
            timeout: None,
            sleep: false,
        })
        .unwrap_err();
        assert!(err.to_string().contains("not a child of `lead`"), "{err}");
    }

    #[test]
    fn a_parent_sleeps_until_its_children_end_then_the_daemon_wakes_it() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        let run = |command: Command| execute(command, &root);
        lead(&root, Vec::new());
        assert_eq!(
            run(grant_of("lead", false, true, None)).unwrap(),
            ExitCode::SUCCESS
        );
        for name in ["w1", "w2"] {
            assert_eq!(
                run(spawn_of("lead", Some(name), Some(0.25), false)).unwrap(),
                ExitCode::SUCCESS
            );
        }
        let wait = |any| Command::Wait {
            parent: "lead".into(),
            children: Vec::new(),
            any,
            timeout: Some("3d".into()),
            sleep: true,
        };
        assert_eq!(run(wait(false)).unwrap(), ExitCode::SUCCESS);
        let lead_manifest = || History::open(&root, "lead").unwrap().manifest().unwrap();
        let waiting = lead_manifest().waiting.unwrap();
        assert_eq!(waiting.children, vec!["w1", "w2"]);
        assert!(!tree::wait_over(&root, &waiting));

        // Before they end, running it says it waits.
        let limits = || RunLimits {
            max_steps: None,
            compact_at: None,
            reasoning: None,
            body: Some("host".into()),
            browser: None,
            memory: None,
            cpu: None,
        };
        assert_eq!(
            run_agent(&root, "lead", None, None, None, limits(), Vec::new()).unwrap(),
            ExitCode::SUCCESS
        );
        assert_eq!(lead_manifest().state, LifecycleState::Sleeping);

        assert_eq!(run(retire_of("w1")).unwrap(), ExitCode::SUCCESS);
        assert!(!tree::wait_over(&root, &waiting), "w2 still works");
        assert!(tree::wait_over(
            &root,
            &habitat_core::history::Waiting {
                children: waiting.children.clone(),
                any: true
            }
        ));
        assert_eq!(run(retire_of("w2")).unwrap(), ExitCode::SUCCESS);

        let mut supervisor =
            daemon::Supervisor::new(&root, daemon::this_program(Vec::new()), u64::MAX, None);
        supervisor.serve(Duration::from_secs(60), true);
        let log = std::fs::read_to_string(home.path().join("daemon.log")).unwrap();
        assert!(
            log.contains("`lead` wakes up: the children it waited for ended"),
            "{log}"
        );
        assert_eq!(lead_manifest().state, LifecycleState::Working);
        assert_eq!(lead_manifest().waiting, None);

        // Its next run is told what they left, once.
        let mut history = History::open(&root, "lead").unwrap();
        let news = tree::collect_ended(&root, &mut history).unwrap().unwrap();
        assert!(
            news.contains("- `w1`: Retired by its owner. done here"),
            "{news}"
        );
        assert!(news.contains("$0.50 of the budget"), "{news}");
        assert!(news.contains("children/w2/: legacy.md"), "{news}");
        assert_eq!(tree::collect_ended(&root, &mut history).unwrap(), None);
    }

    #[test]
    fn a_child_gets_the_files_its_parent_gives_it() {
        use habitat_runtime::StepContext;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        lead(&root, Vec::new());
        assert_eq!(
            execute(grant_of("lead", false, true, None), &root).unwrap(),
            ExitCode::SUCCESS
        );
        let workspace = root.join("lead/workspace");
        std::fs::create_dir_all(workspace.join("rules")).unwrap();
        std::fs::write(workspace.join("diff.patch"), "+a").unwrap();
        std::fs::write(workspace.join("rules/style.md"), "short").unwrap();
        std::fs::write(workspace.join("private.md"), "mine").unwrap();
        let tools = agent_tools::tools(&root, "lead");
        let spawn = tools
            .iter()
            .find(|t| t.spec().name == "agent.spawn")
            .unwrap();
        let ctx = StepContext {
            step: 4,
            idempotency_key: "k:4".into(),
            resumed: false,
        };
        let ask = |files: serde_json::Value| {
            serde_json::json!({
                "name": "reviewer",
                "goal": "Review the diff",
                "done_when": "findings.json",
                "budget_usd": 0.2,
                "instructions": "Review diff.patch with rules/.",
                "files": files,
            })
        };

        for (files, expected) in [
            (
                serde_json::json!(["../lead/secret"]),
                "inside your workspace",
            ),
            (serde_json::json!(["/etc/passwd"]), "inside your workspace"),
            (
                serde_json::json!(["missing.md"]),
                "is not in your workspace",
            ),
        ] {
            let err = spawn.call(&ctx, &ask(files)).unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
        assert_eq!(History::list(&root).unwrap().len(), 1, "nothing made");

        let given = spawn
            .call(&ctx, &ask(serde_json::json!(["diff.patch", "rules/"])))
            .unwrap();
        assert_eq!(
            given["files"],
            serde_json::json!(["diff.patch", "rules/style.md"])
        );
        let theirs = root.join("reviewer/workspace");
        assert_eq!(
            std::fs::read_to_string(theirs.join("diff.patch")).unwrap(),
            "+a"
        );
        assert_eq!(
            std::fs::read_to_string(theirs.join("rules/style.md")).unwrap(),
            "short"
        );
        assert!(!theirs.join("private.md").exists());

        // Resumed: the same child, its files not copied again over its work.
        std::fs::write(theirs.join("diff.patch"), "its own").unwrap();
        let again = spawn
            .call(&ctx, &ask(serde_json::json!(["diff.patch", "rules/"])))
            .unwrap();
        assert_eq!(again["spawned"], "reviewer");
        assert_eq!(
            std::fs::read_to_string(theirs.join("diff.patch")).unwrap(),
            "its own"
        );
    }

    #[test]
    fn an_agent_spawns_waits_and_reads_results_with_its_tools_never_twice() {
        use habitat_core::history::{RECORDED, set_aside_usd};
        use habitat_runtime::StepContext;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("agents");
        lead(&root, Vec::new());
        assert_eq!(
            execute(grant_of("lead", false, true, None), &root).unwrap(),
            ExitCode::SUCCESS
        );
        let tools = agent_tools::tools(&root, "lead");
        let tool = |name: &str| tools.iter().find(|t| t.spec().name == name).unwrap();
        let ctx = |step| StepContext {
            step,
            idempotency_key: format!("k:{step}"),
            resumed: false,
        };
        let record = |step, tool: &str, result: &serde_json::Value| {
            History::open(&root, "lead")
                .unwrap()
                .append(LogEntry::ToolCall {
                    step,
                    tool: tool.into(),
                    idempotency_key: format!("k:{step}"),
                    result: result.clone(),
                })
                .unwrap();
        };
        let ask = serde_json::json!({
            "goal": "Weather of Lima",
            "done_when": "report.md",
            "budget_usd": 0.4,
            "instructions": "Write report.md.",
        });

        let mut shell = ask.clone();
        shell["permissions"] = serde_json::json!(["shell"]);
        let err = tool("agent.spawn").call(&ctx(3), &shell).unwrap_err();
        assert!(err.contains("cannot get shell"), "{err}");

        let first = tool("agent.spawn").call(&ctx(3), &ask).unwrap();
        assert_eq!(first["spawned"], "lead-child-3");
        assert_eq!(agent_detail(&first), "lead-child-3 ($0.40)");
        assert!(first[RECORDED].is_array());
        // The parent stopped before recording the step: run again, the same
        // child comes back with its record, and no second child is made.
        let again = tool("agent.spawn").call(&ctx(3), &ask).unwrap();
        assert_eq!(again["spawned"], "lead-child-3");
        assert!(again[RECORDED].is_array());
        assert_eq!(History::list(&root).unwrap().len(), 2);
        record(3, "agent.spawn", &again);
        let third = tool("agent.spawn").call(&ctx(3), &ask).unwrap();
        assert_eq!(third["already"], true);
        assert_eq!(agent_detail(&third), "lead-child-3 (already spawned)");
        assert!(third.get(RECORDED).is_none());
        let lead_records = || History::open(&root, "lead").unwrap().records().unwrap();
        assert!((set_aside_usd(&lead_records()) - 0.4).abs() < 1e-9);
        let child = History::open(&root, "lead-child-3").unwrap();
        assert_eq!(
            child.instructions().unwrap().as_deref(),
            Some("Write report.md.")
        );

        let waiting = tool("agent.wait")
            .call(&ctx(4), &serde_json::json!({}))
            .unwrap();
        assert_eq!(waiting["waiting_for"], serde_json::json!(["lead-child-3"]));
        assert_eq!(agent_detail(&waiting), "waits for all of lead-child-3");
        assert!(waiting["until"].is_string());

        assert_eq!(
            execute(retire_of("lead-child-3"), &root).unwrap(),
            ExitCode::SUCCESS
        );
        let waiting = tool("agent.wait")
            .call(&ctx(5), &serde_json::json!({}))
            .unwrap();
        assert_eq!(
            waiting["already_ended"],
            serde_json::json!(["lead-child-3"])
        );

        let got = tool("agent.result")
            .call(&ctx(6), &serde_json::json!({}))
            .unwrap();
        assert_eq!(got["children"][0]["returned_usd"], 0.4);
        assert_eq!(agent_detail(&got), "1 of 1 ended; $0.40 back");
        assert!(got[RECORDED].is_array());
        record(6, "agent.result", &got);
        let again = tool("agent.result")
            .call(&ctx(7), &serde_json::json!({}))
            .unwrap();
        assert!(again.get(RECORDED).is_none(), "given back once");
        assert!(set_aside_usd(&lead_records()).abs() < 1e-9);
        assert!(
            root.join("lead/workspace/children/lead-child-3/legacy.md")
                .exists()
        );
    }
}
