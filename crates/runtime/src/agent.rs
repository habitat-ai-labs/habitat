//! The agent loop: the mind chooses tools, the runner runs them, until the
//! agent calls `finish`, spends its budget or reaches its step limit.
//!
//! Every model answer and every tool result is a step in the log, so the loop
//! is just another plan for the [`Runner`]: a crash at any point is resumed
//! from the log. The conversation sent to the model is rebuilt from the log
//! step by step, so a resumed agent continues exactly where it stopped.
//!
//! See `docs/architecture/agent-loop.md`.

use crate::lifecycle::{self, Ending};
use crate::memory::{self, Facts};
use crate::tools::{self, FINISH, SLEEP, Tool, WAIT};
use crate::{Effect, Outcome, RunError, Runner};
use habitat_core::when;
use habitat_minds::{Message, Mind, ModelRequest, ModelResponse, Part, ToolCall, ToolSpec};
use serde_json::{Value, json};

/// Settings for one run of the loop.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Track new evidence in code review roles only.
    pub review: bool,
    /// Highest step number the loop may reach. Steps already in the log
    /// count. `None`: no step limit, the budget is the limit.
    pub max_steps: Option<u64>,
    /// Upper bound on each model answer.
    pub max_tokens: u32,
    /// Summarize older steps once the conversation is larger than this many
    /// tokens (estimated).
    pub compact_at_tokens: u64,
    /// Messages always kept as they are when summarizing. More recent
    /// messages are kept too, as long as they fit in half the threshold.
    pub keep_recent: usize,
    /// Tools the agent may use, from its definition. `None` allows all.
    /// `finish` is always allowed.
    pub allowed_tools: Option<Vec<String>>,
    /// Told to the agent once, before its first new step, when this run
    /// continues earlier ones: what changed around it since (a new VM, a
    /// new machine). Not told on a fresh start.
    pub resume_note: Option<String>,
    /// Told to the agent once, before its first new step, whether or not it
    /// ran before: what happened while it waited (its children's results).
    pub news: Option<String>,
    /// Checks run when the agent calls `finish`: the run ends only if they
    /// pass (see [`crate::verify`]).
    pub verify: Option<crate::verify::Verify>,
}

impl AgentConfig {
    /// True if the agent may use the tool named `name`.
    pub fn allowed(&self, name: &str) -> bool {
        name == FINISH
            || self
                .allowed_tools
                .as_ref()
                .is_none_or(|list| list.iter().any(|t| t == name))
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            review: false,
            max_steps: Some(60),
            max_tokens: 8192,
            compact_at_tokens: 24_000,
            keep_recent: 2,
            allowed_tools: None,
            resume_note: None,
            news: None,
            verify: None,
        }
    }
}

/// How a run of the loop ended.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEnd {
    /// The agent called `finish`. It is now retired.
    Finished {
        /// The agent's own account of how the goal was met.
        summary: String,
    },
    /// The agent went to sleep. Running it after `until` continues.
    Sleeping {
        /// When it wakes up, RFC 3339.
        until: String,
    },
    /// The step limit was reached. Running again with a higher limit continues.
    StepLimit {
        /// The last step taken.
        step: u64,
    },
    /// It made the same tool call, with the same result, [`REPEATS_TO_STOP`]
    /// times: it is going in circles. Running it again continues.
    Looping {
        /// The last step taken.
        step: u64,
        /// The call it kept making, in one line.
        call: String,
    },
    /// Review actions stopped returning new evidence.
    Stalled { step: u64 },
    /// It was asked to stop (see [`lifecycle::request_stop`]), for example
    /// because the agent that spawned it stopped. Retiring it is up to the
    /// caller.
    Stopped {
        /// Why.
        reason: String,
    },
}

/// What the loop reports while it works.
#[derive(Debug)]
pub enum AgentEvent<'a> {
    /// The mind answered (or its recorded answer was replayed).
    Thought {
        /// Step number.
        step: u64,
        /// Executed, replayed or resumed.
        outcome: &'a Outcome,
        /// The answer.
        answer: &'a ModelResponse,
    },
    /// Older steps were summarized to keep the conversation small.
    Compacted {
        /// Step number of the summary.
        step: u64,
        /// Executed, replayed or resumed.
        outcome: &'a Outcome,
        /// Estimated tokens before.
        tokens_before: u64,
        /// Estimated tokens after.
        tokens_after: u64,
        /// The summary's cost, when known.
        cost_usd: Option<f64>,
    },
    /// A tool ran (or its recorded result was replayed).
    Acted {
        /// Step number.
        step: u64,
        /// The call the model asked for.
        call: &'a ToolCall,
        /// Executed, replayed or resumed.
        outcome: &'a Outcome,
    },
}

/// Everything the loop needs to know about the agent.
pub struct AgentSpec<'a> {
    /// The agent's name.
    pub name: &'a str,
    /// What the agent is for.
    pub objective: &'a str,
    /// When the goal is met.
    pub done_when: &'a str,
    /// The author's prompt: the body of the agent's definition, used verbatim.
    pub instructions: Option<&'a str>,
    /// Project context from an `AGENTS.md` in the workspace, if there is one.
    pub project_context: Option<&'a str>,
    /// Today's date (UTC), so the agent knows what "today" means.
    pub today: Option<&'a str>,
    /// Where it runs, in one line: the host or a VM, its system, what it reaches.
    pub body: Option<&'a str>,
    /// The values it was created with, by name.
    pub inputs: &'a [(String, String)],
}

/// Builds the system prompt.
///
/// Habitat only states facts about the runtime: the goal and its check, the
/// tools, the budget, and how steps, memory and `finish` work. It gives no
/// advice on how to do the work: that is the agent author's prompt, which
/// follows verbatim.
pub fn system_prompt(
    agent: &AgentSpec<'_>,
    tools: &[ToolSpec],
    budget_usd: f64,
    budget_left_usd: f64,
) -> String {
    let today = agent
        .today
        .map(|d| format!("Today is {d} (UTC).\n"))
        .unwrap_or_default();
    let mut prompt = format!(
        "You are {name}, an agent running on Habitat AI.\n{today}\n\
         ## Goal\n{objective}\n\n\
         ## Done when\n{done_when}\n\n\
         {inputs}\
         ## Runtime\n\
         {body}\
         - Every answer and every tool call is a recorded step. If your machine stops, you \
         continue from your last step.\n\
         - Your workspace is a private folder. File paths are relative to it unless a tool says otherwise.\n\
         - Budget for model use: ${budget_usd:.2}, ${budget_left_usd:.2} left.\n\
         - Older steps may be replaced by a summary to save space.{memory}\n\
         - Call `finish` once the goal is met. The run ends and you are retired.\n\n\
         ## Tools\n",
        name = agent.name,
        body = agent
            .body
            .map(|b| format!("- You run in: {b}\n"))
            .unwrap_or_default(),
        objective = agent.objective,
        done_when = agent.done_when,
        inputs = if agent.inputs.is_empty() {
            String::new()
        } else {
            let lines: String = agent
                .inputs
                .iter()
                .map(|(name, value)| format!("- {name}: {value}\n"))
                .collect();
            format!("## Inputs\nYou were created with these values:\n{lines}\n")
        },
        memory = if tools.iter().any(|t| t.name == memory::SAVE) {
            " Facts you save with `memory.save` stay in this prompt."
        } else {
            ""
        },
    );
    for tool in tools {
        prompt.push_str(&format!("- `{}`: {}\n", tool.name, tool.description));
    }
    if let Some(instructions) = agent.instructions.filter(|i| !i.trim().is_empty()) {
        prompt.push_str("\n## Agent definition\n");
        prompt.push_str(instructions.trim());
        prompt.push('\n');
    }
    if let Some(context) = agent.project_context.filter(|c| !c.trim().is_empty()) {
        prompt.push_str("\n## Project context (AGENTS.md)\n");
        prompt.push_str(context.trim());
        prompt.push('\n');
    }
    prompt
}

/// The first message of the conversation.
const KICKOFF: &str = "Start working on your goal now.";

/// The first message of a chapter: after a new goal, it carries the
/// previous goal and what the agent left from it.
fn kickoff(chapter: &lifecycle::Chapter) -> String {
    match &chapter.previous {
        None => KICKOFF.to_owned(),
        Some((goal, left)) => format!(
            "{KICKOFF}\n\n## Your previous goal\n{}\n\n## What you left from it\n{}",
            goal.objective, left
        ),
    }
}

/// Sent when the model answers without calling a tool.
const NUDGE: &str = "Continue with your tools, or call `finish` if the goal is met.";

/// Adds `text` for the model to read before its next answer: to the last
/// message if it is the runtime's (after the tool results), else as a new one.
fn tell(messages: &mut Vec<Message>, text: &str) {
    match messages.last_mut() {
        Some(last) if last.role == "user" => last.content.push(Part::Text {
            text: text.to_owned(),
        }),
        _ => messages.push(Message::user(text)),
    }
}

/// Steps left, or the share of the budget left, at which the agent is told
/// once to wrap up.
const WRAP_UP_STEPS: u64 = 10;
const WRAP_UP_BUDGET: f64 = 0.2;
/// Step limits below this are too small for a warning to leave room to work.
const WARN_FROM_LIMIT: u64 = 20;
/// The same call with the same result, this many times: the agent is told
/// it is repeating itself.
pub const REPEATS_TO_WARN: u32 = 3;
/// ... and at this many, the run stops.
pub const REPEATS_TO_STOP: u32 = 5;

/// What the agent is told when its step limit or its budget is near, if it is.
fn wrap_up_note(step: u64, max_steps: Option<u64>, budget: f64, left_usd: f64) -> Option<String> {
    const WRAP: &str = "Each model answer and each tool call is one step, and the run stops \
                        at the limit without your result. Wrap up now: write what you have and \
                        call finish.";
    if let Some(limit) = max_steps.filter(|m| *m >= WARN_FROM_LIMIT) {
        let left = (limit + 1).saturating_sub(step);
        if left <= WRAP_UP_STEPS {
            return Some(format!("Step limit: {left} steps left of {limit}. {WRAP}"));
        }
    }
    if budget > 0.0 && left_usd <= budget * WRAP_UP_BUDGET {
        return Some(format!(
            "Budget: ${left_usd:.4} left of ${budget:.4}. Each model answer costs money, and the \
             run stops when the budget is spent, without your result. Wrap up now: write what \
             you have and call finish."
        ));
    }
    None
}

/// What the agent is told when it repeats a call that keeps giving the same result.
fn repeat_note(description: &str, times: u32) -> String {
    format!(
        "You made the same call {times} times and got the same result each time: {description}. \
         It will not change. Use what you have, try something else, or finish. At \
         {REPEATS_TO_STOP} the run stops."
    )
}

/// A call and its result, as one key: the same key twice is the same call
/// giving the same answer.
fn repeat_key(call: &ToolCall, result: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    call.name.hash(&mut hasher);
    call.input.to_string().hash(&mut hasher);
    result.to_string().hash(&mut hasher);
    hasher.finish()
}

const STALL_NOTE: &str = "Eight actions returned no new evidence. Stop exploring, save your current results and finish. Four more unproductive actions will stop this review.";

/// Count distinct evidence rather than tool arguments. Rebuild from replayed
/// results as well, so restarting a budget-blocked reviewer cannot reset it.
#[derive(Default)]
pub struct ReviewProgress {
    seen: std::collections::HashSet<u64>,
    idle: u32,
}

impl ReviewProgress {
    /// Whether this result added useful information.
    pub fn observe(&mut self, tool: &str, result: &Value) -> bool {
        use std::hash::{Hash, Hasher};
        let mut fresh = false;
        if result.get("error").is_none() && self.seen.len() < 100_000 {
            let mut add = |scope: &str, line: &str| {
                if line.trim().is_empty() || line == "No matches." || self.seen.len() >= 100_000 {
                    return;
                }
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (scope, line).hash(&mut h);
                fresh |= self.seen.insert(h.finish());
            };
            match tool {
                "repo.read" | "repo.grep" | "file.read" => {
                    let scope = result["path"].as_str().unwrap_or("");
                    if let Some(content) = result["content"]
                        .as_str()
                        .or_else(|| result["results"].as_str())
                        .or_else(|| result.as_str())
                    {
                        for line in content.lines() {
                            add(scope, line);
                        }
                    }
                }
                "file.write"
                    if result["path"].as_str().is_some_and(|path| {
                        matches!(
                            path,
                            "findings.json" | "fixes.json" | "verdicts.json" | "regressions.json"
                        )
                    }) =>
                {
                    add(tool, &result.to_string())
                }
                _ if tool.starts_with("repo.") => add(tool, &result.to_string()),
                _ => {}
            }
        }
        self.idle = if fresh {
            0
        } else {
            self.idle.saturating_add(1)
        };
        fresh
    }

    fn warn(&self) -> bool {
        self.idle == 8
    }
    /// Twelve consecutive unproductive actions exhaust the review allowance.
    pub fn stalled(&self) -> bool {
        self.idle >= 12
    }
}

#[test]
fn review_progress_ignores_overlapping_windows_and_empty_searches() {
    let mut p = ReviewProgress::default();
    assert!(p.observe(
        "repo.read",
        &json!({"path":"a","content":"1: a\n2: b\n3: c"})
    ));
    for _ in 0..4 {
        assert!(!p.observe("repo.read", &json!({"path":"a","content":"2: b\n3: c"})));
        assert!(!p.observe("repo.grep", &json!({"results":"No matches."})));
    }
    assert!(p.warn());
    assert!(p.observe("repo.read", &json!({"path":"a","content":"4: d"})));
    for n in 1..=12 {
        p.observe("repo.grep", &json!({"error":format!("bad {n}")}));
        assert_eq!(p.stalled(), n == 12);
    }
}

/// What to tell the model after an answer without tools. An answer cut at
/// the output limit loses its tool call, and the model cannot see why.
fn nudge(answer: &ModelResponse, max_tokens: u32) -> String {
    let cut = matches!(answer.stop_reason.as_deref(), Some("length" | "max_tokens"));
    if cut {
        format!(
            "Your last answer reached the output limit of {max_tokens} tokens and was cut off, \
             so the tool call in it was lost. Keep each answer shorter: write long files in \
             parts with `file.write` and `\"append\": true`."
        )
    } else {
        NUDGE.to_owned()
    }
}

/// Runs the loop until the agent finishes, hits the step limit, or fails.
pub fn run(
    runner: &mut Runner,
    mind: &dyn Mind,
    agent: &AgentSpec<'_>,
    tools: &[Box<dyn Tool>],
    config: &AgentConfig,
    on_event: &mut dyn FnMut(AgentEvent<'_>),
) -> Result<AgentEnd, RunError> {
    let mut specs: Vec<ToolSpec> = tools.iter().map(|t| t.spec()).collect();
    specs.extend(
        memory::tool_specs()
            .into_iter()
            .filter(|t| config.allowed(&t.name)),
    );
    if config.allowed(SLEEP) {
        specs.push(tools::sleep_spec());
    }
    let mut finish = tools::finish_spec();
    if let Some(verify) = &config.verify {
        finish.description.push_str(&verify.describe());
    }
    specs.push(finish);
    let workspace = runner.history().dir().join("workspace");
    // `finish` calls in a row whose checks failed.
    let mut failed_checks = 0u32;

    // The current chapter: a mutation starts a fresh conversation that
    // carries what was left from the previous goal and the facts saved.
    let chapter = lifecycle::current_chapter(&runner.history().records()?);
    let mut facts: Facts = chapter.facts.clone();
    let mut messages = vec![Message::user(kickoff(&chapter))];
    let mut step = chapter.first_step;
    // Whether this run replayed earlier steps, and has told the agent so.
    let mut replayed_any = false;
    let mut noted = false;
    let mut told_news = config.news.as_deref();
    let mut progress = ReviewProgress::default();
    let mut warned = false;
    let mut repeats: std::collections::HashMap<u64, u32> = std::collections::HashMap::new();

    loop {
        if config.max_steps.is_some_and(|limit| step > limit) {
            return Ok(AgentEnd::StepLimit { step: step - 1 });
        }
        if let Some(reason) = lifecycle::stop_request(runner.history().dir()) {
            return Ok(AgentEnd::Stopped { reason });
        }
        let system = format!(
            "{}{}",
            system_prompt(agent, &specs, runner.budget_usd(), runner.budget_left_usd()),
            facts.prompt_section()
        );

        // Compact: a recorded summary is replayed where it was taken; a new
        // one is taken when the conversation is too large.
        let mut cut =
            memory::split_point(&messages, config.keep_recent, config.compact_at_tokens / 2);
        let compact = match runner.recorded_purpose(step) {
            Some(purpose) => purpose == memory::COMPACT,
            None if runner.recorded_answer(step).is_some() => false,
            None => {
                cut.is_some_and(|c| memory::should_compact(&messages, c, config.compact_at_tokens))
            }
        };
        if compact && cut.is_none() && messages.len() > 1 {
            // Recorded with other settings: still replay it as a summary.
            cut = Some(1);
        }
        if let (true, Some(cut)) = (compact, cut) {
            let tokens_before = memory::estimate_tokens(&messages);
            let (outcome, answer) = match runner.recorded_answer(step) {
                Some(recorded) => {
                    let answer = recorded?;
                    let value = serde_json::to_value(&answer).expect("a response serializes");
                    (Outcome::Replayed(value), answer)
                }
                None => {
                    let request = memory::compact_request(
                        &messages[..cut],
                        &facts,
                        agent.objective,
                        config.max_tokens,
                    );
                    runner.model_step_for(
                        step,
                        mind,
                        "compact memory",
                        &request,
                        Some(memory::COMPACT),
                    )?
                }
            };
            let mut kept = vec![memory::summary_message(KICKOFF, &answer.text)];
            kept.extend_from_slice(&messages[cut..]);
            messages = kept;
            on_event(AgentEvent::Compacted {
                step,
                outcome: &outcome,
                tokens_before,
                tokens_after: memory::estimate_tokens(&messages),
                cost_usd: answer.cost_usd,
            });
            step += 1;
            continue;
        }

        // Think: replay the recorded answer if there is one, otherwise ask.
        let (outcome, answer) = match runner.recorded_answer(step) {
            Some(recorded) => {
                let answer = recorded?;
                let value = serde_json::to_value(&answer).expect("a response serializes");
                replayed_any = true;
                (Outcome::Replayed(value), answer)
            }
            None => {
                if replayed_any
                    && !noted
                    && let Some(note) = &config.resume_note
                {
                    noted = true;
                    tell(&mut messages, note);
                }
                if let Some(news) = told_news.take() {
                    tell(&mut messages, news);
                }
                if !warned
                    && let Some(note) = wrap_up_note(
                        step,
                        config.max_steps,
                        runner.budget_usd() - runner.set_aside_usd(),
                        runner.budget_left_usd(),
                    )
                {
                    warned = true;
                    tell(&mut messages, &note);
                }
                let request = ModelRequest {
                    system: Some(system),
                    messages: messages.clone(),
                    tools: specs.clone(),
                    max_tokens: config.max_tokens,
                };
                runner.model_step(step, mind, "think", &request)?
            }
        };
        on_event(AgentEvent::Thought {
            step,
            outcome: &outcome,
            answer: &answer,
        });
        // An answer that took spending past the budget is paid for and kept,
        // but nothing it asked for runs until the budget is raised.
        if runner.over_budget() {
            return Err(RunError::OverBudget {
                step,
                spent: runner.spent_usd(),
                budget: runner.budget_usd() - runner.set_aside_usd(),
            });
        }
        messages.push(assistant_message(&answer));
        step += 1;

        if answer.tool_calls.is_empty() {
            if config.review {
                progress.observe("", &Value::Null);
                if progress.stalled() && !outcome.was_replayed() {
                    return Ok(AgentEnd::Stalled { step: step - 1 });
                }
                if progress.warn() {
                    tell(&mut messages, STALL_NOTE);
                }
            }
            messages.push(Message::user(nudge(&answer, config.max_tokens)));
            continue;
        }

        // Act: one step per tool call, in order.
        let mut results = Vec::new();
        let mut finished = None;
        let mut asleep = None;
        let mut waiting = None;
        let mut notes = Vec::new();
        let mut looping = None;
        for call in &answer.tool_calls {
            let description = describe(call);
            let outcome = if call.name == FINISH {
                let summary = call.input["summary"]
                    .as_str()
                    .unwrap_or("(no summary)")
                    .to_owned();
                let outcome = runner.step(step, FINISH, Effect::Read, &description, |ctx| {
                    let Some(verify) = &config.verify else {
                        return Ok(json!({"finished": true, "summary": summary}));
                    };
                    let failures = verify.failures(&workspace, ctx);
                    if failures.is_empty() {
                        let passed: Vec<String> =
                            verify.checks.iter().map(ToString::to_string).collect();
                        return Ok(json!({"finished": true, "summary": summary, "verified": passed}));
                    }
                    let list: Vec<String> = failures
                        .iter()
                        .map(|f| {
                            format!(
                                "{}: {}",
                                f["check"].as_str().unwrap_or(""),
                                f["why"].as_str().unwrap_or("")
                            )
                        })
                        .collect();
                    Ok(json!({
                        "error": format!(
                            "not finished: the goal did not pass its checks. {}. Fix this, then call finish again.",
                            list.join(". ")
                        ),
                        "failed_checks": failures,
                    }))
                })?;
                if outcome.value()["finished"].as_bool() == Some(true) {
                    finished = Some(summary);
                    failed_checks = 0;
                } else if outcome.value().get("failed_checks").is_some() {
                    failed_checks += 1;
                    let attempts = config
                        .verify
                        .as_ref()
                        .map_or(crate::verify::DEFAULT_ATTEMPTS, |v| v.attempts);
                    // Only a failure found now stops the run; a replayed one
                    // was counted already, and a person let it go on.
                    if !outcome.was_replayed() && failed_checks.is_multiple_of(attempts) {
                        on_event(AgentEvent::Acted {
                            step,
                            call,
                            outcome: &outcome,
                        });
                        let failures = outcome.value()["failed_checks"]
                            .as_array()
                            .map(|list| {
                                list.iter()
                                    .map(|f| {
                                        format!(
                                            "{} ({})",
                                            f["check"].as_str().unwrap_or(""),
                                            f["why"]
                                                .as_str()
                                                .unwrap_or("")
                                                .lines()
                                                .next()
                                                .unwrap_or("")
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            })
                            .unwrap_or_default();
                        return Err(RunError::NotVerified {
                            step,
                            attempts,
                            failures,
                        });
                    }
                }
                outcome
            } else if call.name == SLEEP && config.allowed(SLEEP) {
                let input = &call.input;
                let outcome = runner.step(step, SLEEP, Effect::Read, &description, |_| {
                    let until = input["until"].as_str().unwrap_or("");
                    Ok(match when::parse(until, when::now()) {
                        Ok(at) => json!({"sleeping_until": when::format(at)}),
                        Err(error) => json!({"error": error.to_string()}),
                    })
                })?;
                // Only a sleep taken now ends the run; a replayed one already happened.
                if !outcome.was_replayed()
                    && let Some(until) = outcome.value()["sleeping_until"].as_str()
                {
                    let reason = input["reason"].as_str().map(str::to_owned);
                    asleep = Some((until.to_owned(), reason));
                }
                outcome
            } else if (call.name == memory::SAVE || call.name == memory::FORGET)
                && config.allowed(&call.name)
            {
                // Memory changes are decided from the input and the facts so
                // far, so replaying the log rebuilds the same facts.
                let key = call.input["key"].as_str().unwrap_or("").to_owned();
                let result = if call.name == memory::SAVE {
                    let value = call.input["value"].as_str().unwrap_or("");
                    match facts.save(&key, value) {
                        Ok(()) => json!({"saved": key, "facts": facts.len()}),
                        Err(error) => json!({"error": error}),
                    }
                } else if facts.forget(&key) {
                    json!({"forgot": key, "facts": facts.len()})
                } else {
                    json!({"error": format!("no fact named `{key}`")})
                };
                runner.step(step, &call.name, Effect::Read, &description, |_| Ok(result))?
            } else {
                let tool = tools.iter().find(|t| t.spec().name == call.name);
                let effect = tool.map_or(Effect::Read, |t| t.effect());
                runner.step(step, &call.name, effect, &description, |ctx| {
                    let result = match tool {
                        Some(tool) => tool.call(ctx, &call.input),
                        None => Err(format!("unknown tool `{}`", call.name)),
                    };
                    // A failed tool is a result the model can read, not a failed run.
                    Ok(result.unwrap_or_else(|error| json!({"error": error})))
                })?
            };
            // A wait taken now ends the run; a replayed one already happened.
            if call.name == WAIT
                && !outcome.was_replayed()
                && let Some(children) = outcome.value()["waiting_for"].as_array()
                && let Some(until) = outcome.value()["until"].as_str()
            {
                let names: Vec<String> = children
                    .iter()
                    .filter_map(|c| c.as_str().map(str::to_owned))
                    .collect();
                let any = outcome.value()["any"].as_bool().unwrap_or(false);
                waiting = Some((names, any, until.to_owned()));
            }
            on_event(AgentEvent::Acted {
                step,
                call,
                outcome: &outcome,
            });
            if ![FINISH, SLEEP, WAIT].contains(&call.name.as_str()) {
                let times = repeats
                    .entry(repeat_key(call, outcome.value()))
                    .and_modify(|n| *n += 1)
                    .or_insert(1);
                if *times >= REPEATS_TO_STOP && !outcome.was_replayed() {
                    looping.get_or_insert((step, description.clone()));
                } else if *times >= REPEATS_TO_WARN {
                    notes.push(repeat_note(&description, *times));
                }
            }
            if config.review && call.name != FINISH {
                progress.observe(&call.name, outcome.value());
                if progress.stalled() && !outcome.was_replayed() {
                    return Ok(AgentEnd::Stalled { step });
                }
                if progress.warn() {
                    notes.push(STALL_NOTE.to_owned());
                }
            }
            results.push(Part::ToolResult {
                tool_use_id: call.id.clone(),
                content: outcome.value().to_string(),
                is_error: outcome.value().get("error").is_some(),
            });
            step += 1;
        }
        messages.push(Message {
            role: "user".into(),
            content: results,
        });
        for note in &notes {
            tell(&mut messages, note);
        }

        if let Some(summary) = finished {
            let manifest = runner.history().manifest()?;
            let records = runner.history().records()?;
            let workspace = runner.history().dir().join("workspace");
            let legacy = lifecycle::compose_legacy(
                &manifest,
                &records,
                Ending::GoalMet(&summary),
                &workspace,
                &when::format(when::now()),
            );
            runner.retire(&legacy)?;
            return Ok(AgentEnd::Finished { summary });
        }
        if let Some((children, any, until)) = waiting {
            runner.wait(&children, any, &until)?;
            return Ok(AgentEnd::Sleeping { until });
        }
        if let Some((until, reason)) = asleep {
            runner.sleep(&until, reason.as_deref())?;
            return Ok(AgentEnd::Sleeping { until });
        }
        if let Some((step, call)) = looping {
            return Ok(AgentEnd::Looping { step, call });
        }
    }
}

fn assistant_message(answer: &ModelResponse) -> Message {
    let mut content = Vec::new();
    if answer.reasoning.is_some() || answer.reasoning_details.is_some() {
        content.push(Part::Reasoning {
            text: answer.reasoning.clone().unwrap_or_default(),
            details: answer.reasoning_details.clone(),
        });
    }
    if !answer.text.is_empty() {
        content.push(Part::Text {
            text: answer.text.clone(),
        });
    }
    for call in &answer.tool_calls {
        content.push(Part::ToolUse {
            id: call.id.clone(),
            name: call.name.clone(),
            input: call.input.clone(),
        });
    }
    if content.iter().all(|p| matches!(p, Part::Reasoning { .. })) {
        content.push(Part::Text {
            text: "(no answer)".into(),
        });
    }
    Message {
        role: "assistant".into(),
        content,
    }
}

/// A short description of a call, for the log.
fn describe(call: &ToolCall) -> String {
    let detail = ["url", "path", "key", "until", "summary"]
        .iter()
        .find_map(|k| call.input.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let detail: String = detail.chars().take(80).collect();
    if detail.is_empty() {
        call.name.clone()
    } else {
        format!("{} {detail}", call.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StepContext;
    use habitat_core::history::History;
    use habitat_core::{Goal, LifecycleState, Limits};
    use habitat_minds::{MindError, Usage};
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::rc::Rc;

    /// A mind that plays a script: one answer per call.
    struct Scripted {
        answers: Vec<Vec<(&'static str, Value)>>,
        calls: Cell<usize>,
        seen: RefCell<Vec<ModelRequest>>,
        fail_at: Option<usize>,
    }

    impl Scripted {
        fn new(answers: Vec<Vec<(&'static str, Value)>>) -> Self {
            Self {
                answers,
                calls: Cell::new(0),
                seen: RefCell::new(Vec::new()),
                fail_at: None,
            }
        }
    }

    impl Mind for Scripted {
        fn spec(&self) -> &str {
            "test/scripted"
        }
        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, MindError> {
            if request.tools.is_empty() {
                // A memory summary, not a turn of the script.
                return Ok(ModelResponse {
                    text: format!(
                        "SUMMARY of {} messages",
                        request.messages[0].text().lines().count()
                    ),
                    model: "scripted".into(),
                    usage: Usage::default(),
                    cost_usd: Some(0.001),
                    cost_estimated: false,
                    tool_calls: Vec::new(),
                    stop_reason: None,
                    reasoning: None,
                    reasoning_details: None,
                    failed_over: Vec::new(),
                });
            }
            let i = self.calls.get();
            self.seen.borrow_mut().push(request.clone());
            if self.fail_at == Some(i) {
                return Err(MindError::Unreachable {
                    url: "test".into(),
                    message: "connection lost".into(),
                });
            }
            self.calls.set(i + 1);
            let calls = self.answers[i]
                .iter()
                .enumerate()
                .map(|(n, (name, input))| ToolCall {
                    id: format!("c{i}_{n}"),
                    name: (*name).into(),
                    input: input.clone(),
                })
                .collect();
            Ok(ModelResponse {
                text: format!("thinking {i}"),
                model: "scripted".into(),
                usage: Usage::default(),
                cost_usd: Some(0.01),
                cost_estimated: false,
                tool_calls: calls,
                stop_reason: None,
                reasoning: None,
                reasoning_details: None,
                failed_over: Vec::new(),
            })
        }
    }

    /// A tool that counts its calls.
    struct Counter(Rc<Cell<u32>>);

    impl Tool for Counter {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "count".into(),
                description: "Counts.".into(),
                input_schema: json!({"type": "object"}),
            }
        }
        fn effect(&self) -> Effect {
            Effect::External
        }
        fn call(&self, _: &StepContext, _: &Value) -> Result<Value, String> {
            self.0.set(self.0.get() + 1);
            // Some bulk, like a real tool result, so memory fills up.
            Ok(json!({"count": self.0.get(), "log": "tick ".repeat(60)}))
        }
    }

    /// A shell for `run:` checks that answers with each exit code in turn.
    struct Exits(RefCell<Vec<i64>>);

    impl Tool for Exits {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "shell".into(),
                description: "Runs.".into(),
                input_schema: json!({"type": "object"}),
            }
        }
        fn effect(&self) -> Effect {
            Effect::External
        }
        fn call(&self, _: &StepContext, _: &Value) -> Result<Value, String> {
            let code = self.0.borrow_mut().remove(0);
            Ok(
                json!({"exit_code": code, "stdout": "", "stderr": "2 tests failed", "timed_out": false}),
            )
        }
    }

    fn checked(
        checks: Vec<habitat_core::definition::Check>,
        shell: Option<Rc<dyn Tool>>,
    ) -> AgentConfig {
        AgentConfig {
            verify: Some(crate::verify::Verify {
                checks,
                attempts: 2,
                shell,
                schema: None,
            }),
            ..AgentConfig::default()
        }
    }

    #[test]
    fn a_file_must_match_the_output_schema() {
        use habitat_core::definition::Check;
        let root = tempfile::tempdir().unwrap();
        let mut config = checked(vec![Check::Schema("findings.json".into())], None);
        config.verify.as_mut().unwrap().schema = Some(json!({
            "type": "object",
            "required": ["findings"],
            "properties": {"findings": {"type": "array", "items": {
                "type": "object",
                "required": ["file", "severity"],
                "properties": {"severity": {"enum": ["high", "medium", "low"]}}
            }}}
        }));
        let finish = || vec![(FINISH, json!({"summary": "done"}))];
        let workspace = root.path().join("worker/workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let write = |text: &str| std::fs::write(workspace.join("findings.json"), text).unwrap();

        write(r#"{"findings": [{"file": "a.rs", "severity": "urgent"}, {"severity": "low"}]}"#);
        let mind = Scripted::new(vec![finish(), finish()]);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let err = run(&mut runner, &mind, &spec(), &[], &config, &mut |_| {}).unwrap_err();
        let why = err.to_string();
        assert!(
            why.contains("findings.json matches the output schema"),
            "{why}"
        );
        assert!(why.contains("/findings/0/severity"), "{why}");
        assert!(
            why.contains("/findings/1") && why.contains("\"file\""),
            "{why}"
        );
        assert!(
            mind.seen.borrow()[0].tools.iter().any(|t| t.name == FINISH
                && t.description.contains("The output schema (JSON Schema): {"))
        );
        drop(runner);

        write("not json");
        let mind = Scripted::new(vec![finish(), finish()]);
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        let err = run(&mut runner, &mind, &spec(), &[], &config, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("not valid JSON"), "{err}");
        drop(runner);

        write(r#"{"findings": [{"file": "a.rs", "severity": "high"}]}"#);
        let mind = Scripted::new(vec![finish()]);
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        let end = run(&mut runner, &mind, &spec(), &[], &config, &mut |_| {}).unwrap();
        assert_eq!(
            end,
            AgentEnd::Finished {
                summary: "done".into()
            }
        );
    }

    #[test]
    fn finish_ends_the_run_only_when_the_checks_pass() {
        use habitat_core::definition::Check;
        let root = tempfile::tempdir().unwrap();
        let config = checked(vec![Check::File("report.md".into())], None);
        let finish = || vec![(FINISH, json!({"summary": "done"}))];

        // The model says it is done twice; there is no report: blocked.
        let mind = Scripted::new(vec![finish(), finish()]);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let err = run(&mut runner, &mind, &spec(), &[], &config, &mut |_| {}).unwrap_err();
        assert!(
            matches!(err, RunError::NotVerified { attempts: 2, .. }),
            "{err}"
        );
        assert!(
            err.to_string().contains("report.md exists (no such file"),
            "{err}"
        );
        let told = mind.seen.borrow()[1].messages.last().unwrap().clone();
        assert!(
            matches!(&told.content[0], Part::ToolResult { is_error: true, content, .. }
                if content.contains("not finished") && content.contains("report.md exists")),
            "{told:?}"
        );
        assert!(mind.seen.borrow()[0].tools.iter().any(
            |t| t.name == FINISH && t.description.contains("Habitat checks: report.md exists")
        ));
        assert_ne!(
            runner.history().manifest().unwrap().state,
            LifecycleState::Retired
        );
        drop(runner);

        // A person lets it go on; it writes the report and finishes.
        let workspace = root.path().join("worker/workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("report.md"), "ok").unwrap();
        let mind = Scripted::new(vec![finish()]);
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        let end = run(&mut runner, &mind, &spec(), &[], &config, &mut |_| {}).unwrap();
        assert_eq!(
            end,
            AgentEnd::Finished {
                summary: "done".into()
            }
        );
        assert_eq!(
            runner.history().manifest().unwrap().state,
            LifecycleState::Retired
        );
    }

    #[test]
    fn a_command_check_must_exit_with_zero() {
        use habitat_core::definition::Check;
        let root = tempfile::tempdir().unwrap();
        let shell: Rc<dyn Tool> = Rc::new(Exits(RefCell::new(vec![1, 0])));
        let config = checked(vec![Check::Run("pytest -q".into())], Some(shell));
        let finish = || vec![(FINISH, json!({"summary": "done"}))];
        let mind = Scripted::new(vec![finish(), finish()]);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let end = run(&mut runner, &mind, &spec(), &[], &config, &mut |_| {}).unwrap();
        assert_eq!(
            end,
            AgentEnd::Finished {
                summary: "done".into()
            }
        );
        let told = mind.seen.borrow()[1].messages.last().unwrap().clone();
        assert!(
            matches!(&told.content[0], Part::ToolResult { content, .. }
                if content.contains("exit 1") && content.contains("2 tests failed")),
            "{told:?}"
        );
    }

    fn agent(root: &Path) -> History {
        History::create(
            root,
            "worker",
            Goal {
                objective: "Count twice".into(),
                done_when: "Counted twice".into(),
            },
            Limits {
                budget_usd: 1.0,
                ttl_days: 1,
            },
        )
        .unwrap()
    }

    fn spec() -> AgentSpec<'static> {
        AgentSpec {
            name: "worker",
            objective: "Count twice",
            done_when: "Counted twice",
            instructions: Some("Use the count tool."),
            project_context: None,
            today: None,
            body: None,
            inputs: &[],
        }
    }

    fn script() -> Vec<Vec<(&'static str, Value)>> {
        vec![
            vec![("count", json!({}))],
            vec![("count", json!({})), ("nope", json!({}))],
            vec![(FINISH, json!({"summary": "counted twice"}))],
        ]
    }

    #[test]
    fn a_cut_answer_is_explained_to_the_model() {
        let mut answer = ModelResponse {
            text: String::new(),
            model: "m".into(),
            usage: Default::default(),
            cost_usd: None,
            cost_estimated: false,
            tool_calls: Vec::new(),
            stop_reason: Some("length".into()),
            reasoning: None,
            reasoning_details: None,
            failed_over: Vec::new(),
        };
        assert!(nudge(&answer, 4096).contains("output limit of 4096 tokens"));
        answer.stop_reason = Some("max_tokens".into());
        assert!(nudge(&answer, 4096).contains("append"));
        answer.stop_reason = Some("stop".into());
        assert_eq!(nudge(&answer, 4096), NUDGE);
    }

    #[test]
    fn the_loop_runs_tools_until_finish_and_retires_the_agent() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new(script());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let end = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            end,
            AgentEnd::Finished {
                summary: "counted twice".into()
            }
        );
        assert_eq!(mind.calls.get(), 3);

        // The second request carries the first tool result back to the model.
        let seen = mind.seen.borrow();
        let second = &seen[1];
        assert!(
            second
                .system
                .as_deref()
                .unwrap()
                .contains("Use the count tool.")
        );
        assert_eq!(second.messages.len(), 3);
        assert!(matches!(
            &second.messages[2].content[0],
            Part::ToolResult { content, .. } if content.contains("\"count\":1")
        ));
        // An unknown tool is an error result the model sees, not a crash.
        let third = &seen[2];
        assert!(matches!(
            &third.messages[4].content[1],
            Part::ToolResult { is_error: true, .. }
        ));

        let manifest = runner.history().manifest().unwrap();
        assert_eq!(manifest.state, LifecycleState::Retired);
    }

    #[test]
    fn a_crash_mid_run_resumes_without_repeating_model_calls_or_tools() {
        let root = tempfile::tempdir().unwrap();
        let count = Rc::new(Cell::new(0));
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(count.clone()))];

        // First body: the second model call fails (the machine "dies").
        let mut mind = Scripted::new(script());
        mind.fail_at = Some(1);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        runner.set_retry_delays(Vec::new());
        let err = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        );
        assert!(matches!(err, Err(RunError::Mind { step: 3, .. })));
        assert_eq!(mind.calls.get(), 1);

        // New body, new mind: steps 1-2 replay, the run continues at step 3.
        let rest = Scripted {
            answers: script(),
            calls: Cell::new(1),
            seen: RefCell::new(Vec::new()),
            fail_at: None,
        };
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        let mut replayed = 0;
        let end = run(
            &mut runner,
            &rest,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |e| {
                let (AgentEvent::Thought { outcome, .. }
                | AgentEvent::Acted { outcome, .. }
                | AgentEvent::Compacted { outcome, .. }) = e;
                if outcome.was_replayed() {
                    replayed += 1;
                }
            },
        )
        .unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }));
        assert_eq!(
            replayed, 2,
            "step 1 (think) and step 2 (count) were replayed"
        );
        assert_eq!(
            rest.calls.get(),
            3,
            "only the two missing answers were asked for"
        );
        // The tool ran once before the crash and once after: never repeated.
        assert_eq!(count.get(), 2);
        // The resumed request is identical to what the first body would have sent.
        let resumed = &rest.seen.borrow()[0];
        assert_eq!(resumed.messages.len(), 3);
    }

    #[test]
    fn a_resumed_agent_is_told_once_what_changed() {
        let root = tempfile::tempdir().unwrap();
        let count = Rc::new(Cell::new(0));
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(count.clone()))];
        let config = AgentConfig {
            resume_note: Some("NOTE: a new VM".into()),
            ..AgentConfig::default()
        };
        let mut mind = Scripted::new(script());
        mind.fail_at = Some(1);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        runner.set_retry_delays(Vec::new());
        assert!(run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).is_err());
        let first = &mind.seen.borrow()[0];
        assert!(
            !first.messages.iter().any(|m| m.text().contains("NOTE")),
            "a fresh start is not a resume"
        );

        let rest = Scripted {
            answers: script(),
            calls: Cell::new(1),
            seen: RefCell::new(Vec::new()),
            fail_at: None,
        };
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        let end = run(&mut runner, &rest, &spec(), &tools, &config, &mut |_| {}).unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }));
        let seen = rest.seen.borrow();
        let last = seen[0].messages.last().unwrap();
        assert_eq!(last.role, "user");
        assert!(
            matches!(last.content.first(), Some(Part::ToolResult { .. })),
            "the note follows the tool results in the same message"
        );
        assert!(last.text().contains("NOTE: a new VM"));
        let told = seen[1]
            .messages
            .iter()
            .filter(|m| m.text().contains("NOTE"))
            .count();
        assert_eq!(told, 1, "told once, and it stays in the conversation");
    }

    #[test]
    fn the_step_limit_stops_the_loop() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new(script());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let config = AgentConfig {
            max_steps: Some(2),
            ..AgentConfig::default()
        };
        let end = run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        assert_eq!(end, AgentEnd::StepLimit { step: 2 });
        assert_eq!(
            runner.history().manifest().unwrap().state,
            LifecycleState::Working
        );
    }

    /// Every text the agent was told in `request`, in order.
    fn told(request: &ModelRequest) -> Vec<String> {
        request
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .flat_map(|m| m.content.iter())
            .filter_map(|part| match part {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn first_told(mind: &Scripted, prefix: &str) -> Option<usize> {
        mind.seen
            .borrow()
            .iter()
            .position(|r| told(r).iter().any(|t| t.starts_with(prefix)))
    }

    #[test]
    fn an_agent_near_its_step_limit_is_told_once_to_wrap_up() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new((0..12).map(|_| vec![("count", json!({}))]).collect());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let config = AgentConfig {
            max_steps: Some(20),
            ..AgentConfig::default()
        };
        let end = run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        assert_eq!(end, AgentEnd::StepLimit { step: 20 });
        // Answers are steps 1, 3, 5...: step 11 is the sixth, with 10 left.
        assert_eq!(first_told(&mind, "Step limit:"), Some(5));
        let seen = mind.seen.borrow();
        assert!(
            told(&seen[5])
                .iter()
                .any(|t| t.contains("10 steps left of 20"))
        );
        for request in seen.iter() {
            let notes = told(request);
            assert!(
                notes
                    .iter()
                    .filter(|t| t.starts_with("Step limit:"))
                    .count()
                    <= 1
            );
            assert!(
                !notes.iter().any(|t| t.contains("same call")),
                "a call with a new result each time is not a loop"
            );
        }
    }

    #[test]
    fn without_a_step_limit_the_budget_is_the_limit_and_is_warned_before() {
        let root = tempfile::tempdir().unwrap();
        let history = History::create(
            root.path(),
            "worker",
            Goal {
                objective: "Count".into(),
                done_when: "Counted".into(),
            },
            // Five answers at $0.01.
            Limits {
                budget_usd: 0.05,
                ttl_days: 1,
            },
        )
        .unwrap();
        let mut runner = Runner::new(history).unwrap();
        let mind = Scripted::new((0..10).map(|_| vec![("count", json!({}))]).collect());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let config = AgentConfig {
            max_steps: None,
            ..AgentConfig::default()
        };
        let err = run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap_err();
        assert!(
            matches!(
                err,
                RunError::BudgetExhausted { .. } | RunError::OverBudget { .. }
            ),
            "{err}"
        );
        // After four answers, $0.01 of $0.05 is left: a fifth of it.
        assert_eq!(first_told(&mind, "Budget:"), Some(4));
    }

    #[test]
    fn an_agent_repeating_a_call_with_the_same_result_is_told_then_stopped() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new((0..8).map(|_| vec![("nope", json!({"x": 1}))]).collect());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let end = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        let AgentEnd::Looping { step, call } = end else {
            panic!("expected a loop, got {end:?}");
        };
        assert_eq!(step, 10, "the fifth call is step 10");
        assert!(call.contains("nope"), "{call}");
        // Told after the third call, before the fourth answer.
        assert_eq!(first_told(&mind, "You made the same call 3 times"), Some(3));

        // Running it again replays the loop without stopping, and goes on.
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        let mind = Scripted::new(vec![vec![(FINISH, json!({"summary": "done"}))]]);
        let end = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }), "{end:?}");
    }

    /// A stand-in for `agent.wait`: always waits for `w1`.
    struct FakeWait;

    impl Tool for FakeWait {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: WAIT.into(),
                description: "Waits.".into(),
                input_schema: json!({"type": "object"}),
            }
        }
        fn effect(&self) -> Effect {
            Effect::Read
        }
        fn call(&self, _: &StepContext, _: &Value) -> Result<Value, String> {
            Ok(json!({"waiting_for": ["w1"], "any": false, "until": "2099-01-01T00:00:00Z"}))
        }
    }

    #[test]
    fn waiting_for_children_ends_the_run_asleep_and_is_not_redone_on_resume() {
        let root = tempfile::tempdir().unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(FakeWait)];
        let config = AgentConfig::default();
        let mind = Scripted::new(vec![
            vec![(WAIT, json!({}))],
            vec![(FINISH, json!({"summary": "done"}))],
        ]);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let end = run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        assert_eq!(
            end,
            AgentEnd::Sleeping {
                until: "2099-01-01T00:00:00Z".into()
            }
        );
        let manifest = runner.history().manifest().unwrap();
        assert_eq!(manifest.state, LifecycleState::Sleeping);
        assert_eq!(manifest.waiting.unwrap().children, vec!["w1"]);

        // Woken, it replays the wait and goes on.
        let mut history = History::open(root.path(), "worker").unwrap();
        history.wake().unwrap();
        let mut runner = Runner::new(history).unwrap();
        let end = run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }));
    }

    #[test]
    fn an_answer_past_the_budget_is_kept_but_its_actions_do_not_run() {
        let root = tempfile::tempdir().unwrap();
        let history = History::create(
            root.path(),
            "worker",
            Goal {
                objective: "Count twice".into(),
                done_when: "Counted twice".into(),
            },
            // Room for one answer at $0.01, not two.
            Limits {
                budget_usd: 0.015,
                ttl_days: 1,
            },
        )
        .unwrap();
        let count = Rc::new(Cell::new(0));
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(count.clone()))];
        let mind = Scripted::new(script());
        let mut runner = Runner::new(history).unwrap();
        let err = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, RunError::OverBudget { step: 3, .. }), "{err}");
        assert!(
            err.to_string().contains("its actions were not run"),
            "{err}"
        );
        assert_eq!(count.get(), 1, "only the first answer's count ran");
        assert_eq!(mind.calls.get(), 2, "the second answer was paid for");
    }

    #[test]
    fn news_is_told_on_a_first_run_too() {
        let root = tempfile::tempdir().unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let config = AgentConfig {
            news: Some("NEWS: `w1` met its goal".into()),
            ..AgentConfig::default()
        };
        let mind = Scripted::new(script());
        let mut runner = Runner::new(agent(root.path())).unwrap();
        run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        let seen = mind.seen.borrow();
        assert!(
            seen[0].messages[0]
                .text()
                .contains("NEWS: `w1` met its goal")
        );
        let told = seen
            .last()
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.text().contains("NEWS"))
            .count();
        assert_eq!(told, 1, "once");
    }

    #[test]
    fn a_stop_request_ends_the_loop_before_the_next_step() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new(script());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        lifecycle::request_stop(runner.history().dir(), "its parent `lead` was retired").unwrap();
        let config = AgentConfig::default();
        let end = run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        assert_eq!(
            end,
            AgentEnd::Stopped {
                reason: "its parent `lead` was retired".into()
            }
        );
        assert_eq!(runner.history().last_step().unwrap(), None, "no step taken");
    }

    fn memory_script() -> Vec<Vec<(&'static str, Value)>> {
        vec![
            vec![("count", json!({}))],
            vec![(
                memory::SAVE,
                json!({"key": "first", "value": "counted once"}),
            )],
            vec![("count", json!({}))],
            vec![("count", json!({}))],
            vec![(FINISH, json!({"summary": "done"}))],
        ]
    }

    fn small_memory() -> AgentConfig {
        AgentConfig {
            compact_at_tokens: 150,
            keep_recent: 2,
            ..AgentConfig::default()
        }
    }

    #[test]
    fn long_conversations_are_summarized_and_facts_survive() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new(memory_script());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let mut compactions = 0;
        let end = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &small_memory(),
            &mut |e| {
                if let AgentEvent::Compacted {
                    tokens_before,
                    tokens_after,
                    ..
                } = e
                {
                    assert!(tokens_after < tokens_before);
                    compactions += 1;
                }
            },
        )
        .unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }));
        assert!(compactions >= 1, "the conversation was summarized");

        let seen = mind.seen.borrow();
        let last = seen.last().unwrap();
        assert!(
            last.messages[0]
                .text()
                .contains("Summary of your work so far")
        );
        assert!(
            last.messages.len() < 2 * seen.len(),
            "old turns were dropped"
        );
        assert!(
            last.system
                .as_deref()
                .unwrap()
                .contains("**first**: counted once"),
            "facts stay in the prompt after a summary"
        );

        let recall = memory::recall(&runner.history().records().unwrap());
        assert_eq!(recall.facts.len(), 1);
        assert!(recall.summary.unwrap().1.starts_with("SUMMARY"));
    }

    #[test]
    fn a_resumed_agent_rebuilds_the_same_memory() {
        let root = tempfile::tempdir().unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];

        // Reference: an uninterrupted run, with its own counter.
        let reference = tempfile::tempdir().unwrap();
        let reference_tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let full = Scripted::new(memory_script());
        let mut runner = Runner::new(agent(reference.path())).unwrap();
        run(
            &mut runner,
            &full,
            &spec(),
            &reference_tools,
            &small_memory(),
            &mut |_| {},
        )
        .unwrap();

        // Same script, but the machine dies before the fourth turn.
        let mut first = Scripted::new(memory_script());
        first.fail_at = Some(3);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        runner.set_retry_delays(Vec::new());
        assert!(
            run(
                &mut runner,
                &first,
                &spec(),
                &tools,
                &small_memory(),
                &mut |_| {}
            )
            .is_err()
        );

        // A summary was taken before the crash, so the resume must replay it.
        let before = History::open(root.path(), "worker")
            .unwrap()
            .records()
            .unwrap();
        assert!(memory::recall(&before).summary.is_some());

        let rest = Scripted {
            answers: memory_script(),
            calls: Cell::new(3),
            seen: RefCell::new(Vec::new()),
            fail_at: None,
        };
        let mut runner = Runner::new(History::open(root.path(), "worker").unwrap()).unwrap();
        run(
            &mut runner,
            &rest,
            &spec(),
            &tools,
            &small_memory(),
            &mut |_| {},
        )
        .unwrap();

        // The resumed body sent exactly what the uninterrupted one sent.
        let resumed = rest.seen.borrow();
        let expected = full.seen.borrow();
        assert_eq!(resumed[0], expected[3]);
        assert_eq!(resumed[1], expected[4]);
        assert!(
            resumed[0].messages[0]
                .text()
                .contains("Summary of your work so far")
        );
    }

    #[test]
    fn the_runtime_prompt_is_neutral_and_the_definition_is_verbatim() {
        let spec = AgentSpec {
            today: Some("2026-12-04"),
            project_context: Some("Run `cargo test` before finishing."),
            body: Some("a Linux VM with no network card"),
            ..spec()
        };
        let prompt = system_prompt(&spec, &[tools::finish_spec()], 1.0, 0.25);
        assert!(prompt.contains("## Runtime\n- You run in: a Linux VM with no network card\n"));
        assert!(prompt.contains("Today is 2026-12-04 (UTC)."));
        assert!(prompt.contains("$1.00, $0.25 left"));
        assert!(prompt.contains("## Agent definition\nUse the count tool."));
        assert!(prompt.contains("## Project context (AGENTS.md)\nRun `cargo test`"));
        assert!(
            prompt.find("## Agent definition") < prompt.find("## Project context"),
            "the author's definition comes before project context"
        );
        assert!(!prompt.contains("professional"), "no advice from Habitat");
        assert!(!prompt.contains("## Inputs"), "no inputs, no section");
        let inputs = [("ticket".to_string(), "1234".to_string())];
        let with_inputs = system_prompt(
            &AgentSpec {
                inputs: &inputs,
                ..self::spec()
            },
            &[],
            1.0,
            1.0,
        );
        assert!(
            with_inputs
                .contains("## Inputs\nYou were created with these values:\n- ticket: 1234\n")
        );
        assert!(with_inputs.find("## Inputs") < with_inputs.find("## Runtime"));
        assert!(
            !prompt.contains("memory.save"),
            "only tools the agent has are mentioned"
        );
    }

    #[test]
    fn tools_outside_the_definition_are_not_offered_or_run() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let mind = Scripted::new(vec![
            vec![(memory::SAVE, json!({"key": "k", "value": "v"}))],
            vec![(FINISH, json!({"summary": "done"}))],
        ]);
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let config = AgentConfig {
            allowed_tools: Some(vec!["count".into()]),
            ..AgentConfig::default()
        };
        run(&mut runner, &mind, &spec(), &tools, &config, &mut |_| {}).unwrap();
        let seen = mind.seen.borrow();
        let offered: Vec<&str> = seen[0].tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(offered, ["count", "finish"]);
        assert!(matches!(
            &seen[1].messages[2].content[0],
            Part::ToolResult { is_error: true, .. }
        ));
        assert!(
            memory::recall(&runner.history().records().unwrap())
                .facts
                .is_empty()
        );
    }

    #[test]
    fn an_agent_can_sleep_and_continue_after_waking() {
        let root = tempfile::tempdir().unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let script = || {
            vec![
                vec![("count", json!({}))],
                vec![(SLEEP, json!({"until": "2h", "reason": "wait for data"}))],
                vec![(FINISH, json!({"summary": "done"}))],
            ]
        };
        let mind = Scripted::new(script());
        let mut runner = Runner::new(agent(root.path())).unwrap();
        let end = run(
            &mut runner,
            &mind,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        let AgentEnd::Sleeping { until } = end else {
            panic!("expected sleep, got {end:?}");
        };
        let manifest = runner.history().manifest().unwrap();
        assert_eq!(manifest.state, LifecycleState::Sleeping);
        assert_eq!(manifest.wake_at.as_deref(), Some(until.as_str()));

        // Woken: the sleep step replays and the agent continues.
        let mut history = History::open(root.path(), "worker").unwrap();
        history.wake().unwrap();
        let rest = Scripted {
            answers: script(),
            calls: Cell::new(2),
            seen: RefCell::new(Vec::new()),
            fail_at: None,
        };
        let mut runner = Runner::new(history).unwrap();
        let end = run(
            &mut runner,
            &rest,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }));
        assert_eq!(
            rest.calls.get(),
            3,
            "only the answer after waking was asked for"
        );
        let woke = &rest.seen.borrow()[0];
        assert!(matches!(
            &woke.messages[4].content[0],
            Part::ToolResult { content, .. } if content.contains("sleeping_until")
        ));
    }

    #[test]
    fn a_new_goal_starts_a_new_chapter_and_finishing_leaves_a_legacy() {
        let root = tempfile::tempdir().unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(Counter(Rc::default()))];
        let first = Scripted::new(vec![
            vec![(memory::SAVE, json!({"key": "first", "value": "learned"}))],
            vec![(FINISH, json!({"summary": "First goal met."}))],
        ]);
        let mut runner = Runner::new(agent(root.path())).unwrap();
        run(
            &mut runner,
            &first,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        let legacy = std::fs::read_to_string(root.path().join("worker/legacy.md")).unwrap();
        assert!(legacy.contains("**Goal met.** First goal met."));
        assert!(legacy.contains("- **first**: learned"));

        let mut history = History::open(root.path(), "worker").unwrap();
        let next = history.last_step().unwrap().unwrap() + 1;
        history
            .mutate(
                habitat_core::Goal {
                    objective: "Count once".into(),
                    done_when: "Counted".into(),
                },
                Limits {
                    budget_usd: 2.0,
                    ttl_days: 1,
                },
                next,
            )
            .unwrap();
        let second = Scripted::new(vec![
            vec![("count", json!({}))],
            vec![(FINISH, json!({"summary": "Counted."}))],
        ]);
        let mut runner = Runner::new(history).unwrap();
        let end = run(
            &mut runner,
            &second,
            &spec(),
            &tools,
            &AgentConfig::default(),
            &mut |_| {},
        )
        .unwrap();
        assert!(matches!(end, AgentEnd::Finished { .. }));
        let request = &second.seen.borrow()[0];
        assert_eq!(
            request.messages.len(),
            1,
            "a new chapter starts a fresh conversation"
        );
        let opening = request.messages[0].text();
        assert!(opening.contains("## Your previous goal\nCount twice"));
        assert!(opening.contains("First goal met."));
        assert!(
            request
                .system
                .as_deref()
                .unwrap()
                .contains("**first**: learned")
        );
    }
}
