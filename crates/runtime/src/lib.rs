//! The runtime runs an agent's steps and resumes it from its log.
//!
//! Every step follows the same rule: **write the intent, act, write the
//! result.** Because of that rule, a body that dies at any moment leaves a log
//! from which a new body can continue:
//!
//! - a step with a recorded result is **replayed**: the result is read from
//!   the log and the action is not repeated (no second model call, no second
//!   email);
//! - a step with an intent but no result was interrupted. A read-only or model
//!   step simply runs again. An external step runs again with
//!   [`StepContext::resumed`] set, and must use its idempotency key to check
//!   whether the effect already happened before repeating it.
//!
//! See `docs/architecture/runner.md`.

use habitat_core::history::{History, Record};
use habitat_core::{CoreError, LifecycleState, LogEntry};
use habitat_minds::{Mind, MindError, ModelRequest, ModelResponse, Pricing, Usage};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub mod agent;
pub mod browser;
pub mod host_tools;
pub mod lifecycle;
pub mod mcp;
pub mod memory;
pub mod repo_tools;
pub mod tools;
pub mod verify;

/// What kind of action a step performs. It decides how the step is resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Reads something and changes nothing outside the agent (fetch a page, read a file).
    Read,
    /// Calls a model. Recorded so that a resumed agent never pays for the same answer twice.
    Model,
    /// Changes something outside the agent (send an email, pay, open a pull request).
    External,
}

/// What the runner did with a step.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The action ran now and its result was recorded.
    Executed(Value),
    /// The result was read from the log; the action did not run again.
    Replayed(Value),
    /// The step had been started and interrupted; the action ran again with
    /// [`StepContext::resumed`] set, and its result was recorded.
    Resumed(Value),
}

impl Outcome {
    /// The step's result, wherever it came from.
    pub fn value(&self) -> &Value {
        match self {
            Outcome::Executed(v) | Outcome::Replayed(v) | Outcome::Resumed(v) => v,
        }
    }

    /// True if the result came from the log.
    pub fn was_replayed(&self) -> bool {
        matches!(self, Outcome::Replayed(_))
    }

    /// True if the step had been interrupted and ran again.
    pub fn was_resumed(&self) -> bool {
        matches!(self, Outcome::Resumed(_))
    }
}

/// Information passed to the code that performs a step.
#[derive(Debug, Clone)]
pub struct StepContext {
    /// Step number.
    pub step: u64,
    /// Stable key for this step. External tools must use it so that the same
    /// effect is never applied twice.
    pub idempotency_key: String,
    /// True if this step was started before and interrupted. An external tool
    /// must check, using the idempotency key, whether its effect already happened.
    pub resumed: bool,
}

/// Errors from running steps.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The history could not be read or written.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// The step's action returned an error. Its intent stays in the log, so
    /// running again retries it.
    #[error("step {step} failed: {message}")]
    StepFailed {
        /// Step number.
        step: u64,
        /// Error reported by the action.
        message: String,
    },
    /// The model step could not be completed.
    #[error("step {step}: {source}")]
    Mind {
        /// Step number.
        step: u64,
        /// Error from the mind.
        source: MindError,
    },
    /// The agent has spent its budget. Raise the budget or retire the agent.
    #[error("budget exhausted: spent ${spent:.4} of ${budget:.2}")]
    BudgetExhausted {
        /// Dollars spent on models so far.
        spent: f64,
        /// The agent's budget.
        budget: f64,
    },
    /// The agent said its goal was met, but the checks failed too many times
    /// in a row. The failed calls are in the log; running again gives it
    /// more tries.
    #[error("step {step}: the goal did not pass its checks after {attempts} tries: {failures}")]
    NotVerified {
        /// Step of the last `finish`.
        step: u64,
        /// Tries in a row.
        attempts: u32,
        /// The checks that failed, the last time.
        failures: String,
    },
    /// A model's answer took spending past the budget. The answer is in the
    /// log (it was paid for), but its actions were not run; with more budget,
    /// running again runs them.
    #[error(
        "step {step}: this answer took spending to ${spent:.4}, past the budget of ${budget:.2}; its actions were not run"
    )]
    OverBudget {
        /// Step of the answer.
        step: u64,
        /// Dollars spent on models, with that answer.
        spent: f64,
        /// The agent's budget, less what it gave its children.
        budget: f64,
    },
    /// The agent asked for a different action than the one recorded for this
    /// step. Replaying would give it a result that does not match.
    #[error(
        "step {step} diverged: the log recorded `{recorded}` but the agent asked for `{requested}`"
    )]
    Divergence {
        /// Step number.
        step: u64,
        /// Tool or model recorded in the log.
        recorded: String,
        /// Tool or model requested now.
        requested: String,
    },
}

#[derive(Debug)]
struct Committed {
    tool: String,
    result: Value,
    /// Digest of the model request, for model steps.
    digest: Option<String>,
    /// Purpose of a model step, if it was not to decide the next action.
    purpose: Option<String>,
}

/// Runs steps for one agent, recording each in its history.
#[derive(Debug)]
pub struct Runner {
    history: History,
    agent_id: String,
    committed: HashMap<u64, Committed>,
    pending: HashSet<u64>,
    budget_usd: f64,
    spent_usd: f64,
    set_aside_usd: f64,
    retry_delays: Vec<Duration>,
    on_retry: Option<Notice>,
}

/// A [`RetryNotice`], shown in debug output by its presence only.
struct Notice(RetryNotice);

impl std::fmt::Debug for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RetryNotice")
    }
}

/// Told before waiting to send a request again: the step, the error and
/// how long the wait is.
pub type RetryNotice = Box<dyn FnMut(u64, &MindError, Duration)>;

/// The price Habitat counts a call at when the model's real price is
/// unknown, in US dollars per million tokens: high, so the budget still
/// holds. Set the model's price for exact accounting.
pub const UNKNOWN_PRICE: Pricing = Pricing {
    input_per_mtok: 15.0,
    output_per_mtok: 75.0,
};

/// Waits before sending a request again after an error that may pass: three
/// tries more, about two and a half minutes in all.
pub const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
];

impl Runner {
    /// Prepares an agent to run: indexes its log and marks it as working.
    pub fn new(mut history: History) -> Result<Self, RunError> {
        let manifest = history.manifest()?;
        if manifest.state == LifecycleState::Retired {
            return Err(RunError::StepFailed {
                step: 0,
                message: format!("agent `{}` is retired", manifest.name),
            });
        }
        let records = history.records()?;
        let set_aside_usd = habitat_core::history::set_aside_usd(&records);
        let (committed, pending) = index(&records);
        let spent_usd = committed
            .values()
            .filter(|c| c.digest.is_some())
            .filter_map(|c| c.result["cost_usd"].as_f64())
            .sum();
        if manifest.state != LifecycleState::Working {
            history.set_state(LifecycleState::Working)?;
        }
        Ok(Self {
            history,
            agent_id: manifest.agent_id.0,
            committed,
            pending,
            budget_usd: manifest.limits.budget_usd,
            spent_usd,
            set_aside_usd,
            retry_delays: RETRY_DELAYS.to_vec(),
            on_retry: None,
        })
    }

    /// How long to wait before each new try when the model fails for a
    /// reason that may pass (see [`habitat_minds::transient`]); empty for none.
    pub fn set_retry_delays(&mut self, delays: Vec<Duration>) {
        self.retry_delays = delays;
    }

    /// Calls `notice` before each wait to try again.
    pub fn on_retry(&mut self, notice: RetryNotice) {
        self.on_retry = Some(Notice(notice));
    }

    /// Dollars of its budget the agent gave its children.
    pub fn set_aside_usd(&self) -> f64 {
        self.set_aside_usd
    }

    /// True if what was spent is past the budget (by more than a rounding).
    pub fn over_budget(&self) -> bool {
        self.budget_left_usd() < -1e-9
    }

    /// The highest step with a recorded result, if any.
    pub fn last_committed_step(&self) -> Option<u64> {
        self.committed.keys().copied().max()
    }

    /// Steps that were started but have no recorded result, in order.
    pub fn interrupted_steps(&self) -> Vec<u64> {
        let mut steps: Vec<u64> = self.pending.iter().copied().collect();
        steps.sort_unstable();
        steps
    }

    /// The recorded answer of a model step, without checking the request.
    ///
    /// The agent loop uses this: its conversation is rebuilt from the log
    /// itself, so a recorded answer is always the right one to continue from,
    /// even if the instructions changed since.
    pub fn recorded_answer(&self, step: u64) -> Option<Result<ModelResponse, RunError>> {
        self.committed
            .get(&step)
            .filter(|c| c.digest.is_some())
            .map(|c| parse_response(step, &c.result))
    }

    /// The agent's budget, in US dollars.
    pub fn budget_usd(&self) -> f64 {
        self.budget_usd
    }

    /// Why a recorded model step was taken, if it was recorded with a purpose.
    pub fn recorded_purpose(&self, step: u64) -> Option<&str> {
        self.committed.get(&step).and_then(|c| c.purpose.as_deref())
    }

    /// Budget left, in US dollars: what it has not spent nor set aside for
    /// the children it spawned.
    pub fn budget_left_usd(&self) -> f64 {
        self.budget_usd - self.spent_usd - self.set_aside_usd
    }

    /// Retires the agent with its legacy. A retired agent does not run
    /// again unless it is given a new goal.
    pub fn retire(&mut self, legacy: &str) -> Result<std::path::PathBuf, RunError> {
        Ok(self.history.retire(legacy)?)
    }

    /// Puts the agent to sleep until `until` (RFC 3339).
    pub fn sleep(&mut self, until: &str, reason: Option<&str>) -> Result<(), RunError> {
        Ok(self.history.sleep(until, reason)?)
    }

    /// Puts the agent to sleep until its `children` end (all, or `any`), or
    /// until `until` (RFC 3339).
    pub fn wait(&mut self, children: &[String], any: bool, until: &str) -> Result<(), RunError> {
        Ok(self.history.wait(children, any, until)?)
    }

    /// Dollars spent on models, from answers whose cost is known.
    pub fn spent_usd(&self) -> f64 {
        // An empty sum of f64 is -0.0, shown as "$-0.0000"; adding 0.0 makes it 0.
        self.spent_usd + 0.0
    }

    /// The history this runner writes to.
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Asks a mind, or replays its recorded answer.
    ///
    /// The request's digest is recorded with the answer. On replay the mind
    /// may be different (minds are swappable), but the request must be the
    /// same: a changed prompt is a divergence. Before calling, the runner
    /// checks the budget.
    pub fn model_step(
        &mut self,
        step: u64,
        mind: &dyn Mind,
        description: &str,
        request: &ModelRequest,
    ) -> Result<(Outcome, ModelResponse), RunError> {
        self.model_step_for(step, mind, description, request, None)
    }

    /// Like [`Runner::model_step`], recording why the model was called (for
    /// example `compact`), so a resumed agent knows what the step was.
    pub fn model_step_for(
        &mut self,
        step: u64,
        mind: &dyn Mind,
        description: &str,
        request: &ModelRequest,
        purpose: Option<&str>,
    ) -> Result<(Outcome, ModelResponse), RunError> {
        let digest = request_digest(request);
        if let Some(done) = self.committed.get(&step) {
            if done.digest.as_deref() != Some(digest.as_str()) {
                return Err(RunError::Divergence {
                    step,
                    recorded: format!("{} (request {})", done.tool, short(done.digest.as_deref())),
                    requested: format!("{} (request {})", mind.spec(), short(Some(&digest))),
                });
            }
            let response = parse_response(step, &done.result)?;
            return Ok((Outcome::Replayed(done.result.clone()), response));
        }
        if self.budget_left_usd() <= 0.0 {
            return Err(RunError::BudgetExhausted {
                spent: self.spent_usd,
                budget: self.budget_usd - self.set_aside_usd,
            });
        }

        let resumed = self.begin(step, description)?;
        let mut waits = self.retry_delays.clone().into_iter();
        let mut response = loop {
            match mind.complete(request) {
                Ok(response) => break response,
                Err(source) if habitat_minds::transient(&source) => match waits.next() {
                    Some(wait) => {
                        if let Some(Notice(notice)) = self.on_retry.as_mut() {
                            notice(step, &source, wait);
                        }
                        std::thread::sleep(wait);
                    }
                    None => return Err(RunError::Mind { step, source }),
                },
                Err(source) => return Err(RunError::Mind { step, source }),
            }
        };
        if response.cost_usd.is_none() {
            // Unknown price: count it high so the budget still holds.
            let usage = if response.usage == Usage::default() {
                Usage {
                    input_tokens: estimate_input_tokens(request),
                    output_tokens: u64::from(request.max_tokens),
                }
            } else {
                response.usage
            };
            response.cost_usd = Some(UNKNOWN_PRICE.cost(usage));
            response.cost_estimated = true;
        }
        let result = serde_json::to_value(&response).expect("a response serializes");
        self.history.append(LogEntry::ModelCall {
            step,
            mind: mind.spec().to_owned(),
            request_digest: digest.clone(),
            response: result.clone(),
            purpose: purpose.map(str::to_owned),
        })?;
        self.spent_usd += response.cost_usd.unwrap_or(0.0);
        self.commit(step, mind.spec(), result.clone(), Some(digest));
        if let Some(done) = self.committed.get_mut(&step) {
            done.purpose = purpose.map(str::to_owned);
        }
        let outcome = if resumed {
            Outcome::Resumed(result)
        } else {
            Outcome::Executed(result)
        };
        Ok((outcome, response))
    }

    /// Writes the intent unless the step was already started. Returns whether
    /// it had been started (and is now being resumed).
    fn begin(&mut self, step: u64, description: &str) -> Result<bool, RunError> {
        let resumed = self.pending.contains(&step);
        if !resumed {
            self.history.append(LogEntry::StepIntent {
                step,
                description: description.to_owned(),
            })?;
            self.pending.insert(step);
        }
        Ok(resumed)
    }

    fn commit(&mut self, step: u64, tool: &str, result: Value, digest: Option<String>) {
        self.pending.remove(&step);
        self.committed.insert(
            step,
            Committed {
                tool: tool.to_owned(),
                result,
                digest,
                purpose: None,
            },
        );
    }

    /// Runs one step, or replays it if its result is already in the log.
    ///
    /// `tool` names the tool or model; `run` performs the action and returns
    /// its result as JSON.
    pub fn step<F>(
        &mut self,
        step: u64,
        tool: &str,
        effect: Effect,
        description: &str,
        run: F,
    ) -> Result<Outcome, RunError>
    where
        F: FnOnce(&StepContext) -> Result<Value, String>,
    {
        if let Some(done) = self.committed.get(&step) {
            if done.tool != tool {
                return Err(RunError::Divergence {
                    step,
                    recorded: done.tool.clone(),
                    requested: tool.to_owned(),
                });
            }
            return Ok(Outcome::Replayed(done.result.clone()));
        }

        let resumed = self.begin(step, description)?;

        let ctx = StepContext {
            step,
            idempotency_key: format!("{}:{step}:{tool}", self.agent_id),
            resumed,
        };
        let result = run(&ctx).map_err(|message| RunError::StepFailed { step, message })?;

        let digest = matches!(effect, Effect::Model).then(String::new);
        let entry = match effect {
            Effect::Model => LogEntry::ModelCall {
                step,
                mind: tool.to_owned(),
                request_digest: String::new(),
                response: result.clone(),
                purpose: None,
            },
            Effect::Read | Effect::External => LogEntry::ToolCall {
                step,
                tool: tool.to_owned(),
                idempotency_key: ctx.idempotency_key,
                result: result.clone(),
            },
        };
        self.history.append(entry)?;
        if result.get(habitat_core::history::RECORDED).is_some() {
            // It spawned a child or got one's budget back.
            self.set_aside_usd = habitat_core::history::set_aside_usd(&self.history.records()?);
        }
        self.commit(step, tool, result.clone(), digest);
        Ok(if resumed {
            Outcome::Resumed(result)
        } else {
            Outcome::Executed(result)
        })
    }
}

/// Builds the replay index: committed results per step, and steps that were
/// started but not finished.
fn index(records: &[Record]) -> (HashMap<u64, Committed>, HashSet<u64>) {
    let mut committed = HashMap::new();
    let mut pending = HashSet::new();
    for record in records {
        match &record.entry {
            LogEntry::StepIntent { step, .. } => {
                pending.insert(*step);
            }
            LogEntry::ToolCall {
                step, tool, result, ..
            } => {
                pending.remove(step);
                committed.insert(
                    *step,
                    Committed {
                        tool: tool.clone(),
                        result: result.clone(),
                        digest: None,
                        purpose: None,
                    },
                );
            }
            LogEntry::ModelCall {
                step,
                mind,
                request_digest,
                response,
                purpose,
            } => {
                pending.remove(step);
                committed.insert(
                    *step,
                    Committed {
                        tool: mind.clone(),
                        result: response.clone(),
                        digest: Some(request_digest.clone()),
                        purpose: purpose.clone(),
                    },
                );
            }
            _ => {}
        }
    }
    (committed, pending)
}

/// Tokens of a request, roughly (four characters a token), for when the
/// provider does not count them.
fn estimate_input_tokens(request: &ModelRequest) -> u64 {
    let text = serde_json::to_string(request).unwrap_or_default();
    (text.len() as u64).div_ceil(4)
}

/// SHA-256 of the request, as `sha256:<hex>`.
pub fn request_digest(request: &ModelRequest) -> String {
    let bytes = serde_json::to_vec(request).expect("a request serializes");
    let hash = Sha256::digest(&bytes);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

fn short(digest: Option<&str>) -> String {
    match digest {
        Some(d) if !d.is_empty() => d.chars().take(19).collect(),
        _ => "unknown".into(),
    }
}

fn parse_response(step: u64, value: &Value) -> Result<ModelResponse, RunError> {
    serde_json::from_value(value.clone()).map_err(|e| RunError::StepFailed {
        step,
        message: format!("recorded model answer cannot be read: {e}"),
    })
}

/// Returns the number of the last step that has a recorded result, if any.
pub fn last_committed_step(log: &[LogEntry]) -> Option<u64> {
    log.iter()
        .filter_map(|entry| match entry {
            LogEntry::ModelCall { step, .. } | LogEntry::ToolCall { step, .. } => Some(*step),
            _ => None,
        })
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use habitat_core::{Goal, Limits};
    use serde_json::json;
    use std::cell::Cell;
    use std::path::Path;

    fn new_agent(root: &Path) -> History {
        History::create(
            root,
            "tester",
            Goal {
                objective: "test".into(),
                done_when: "tests pass".into(),
            },
            Limits {
                budget_usd: 1.0,
                ttl_days: 1,
            },
        )
        .unwrap()
    }

    fn reopen(root: &Path) -> Runner {
        Runner::new(History::open(root, "tester").unwrap()).unwrap()
    }

    #[test]
    fn executed_steps_are_replayed_after_restart() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        let first = runner
            .step(1, "web.fetch", Effect::Read, "fetch", |_| Ok(json!(42)))
            .unwrap();
        assert_eq!(first, Outcome::Executed(json!(42)));

        let calls = Cell::new(0);
        let mut runner = reopen(root.path());
        let again = runner
            .step(1, "web.fetch", Effect::Read, "fetch", |_| {
                calls.set(calls.get() + 1);
                Ok(json!(0))
            })
            .unwrap();
        assert_eq!(again, Outcome::Replayed(json!(42)));
        assert_eq!(calls.get(), 0, "a committed step must not run again");
    }

    #[test]
    fn model_answers_are_recorded_and_not_paid_twice() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner
            .step(1, "anthropic/claude", Effect::Model, "plan", |_| {
                Ok(json!("plan A"))
            })
            .unwrap();

        let mut runner = reopen(root.path());
        let outcome = runner
            .step(1, "anthropic/claude", Effect::Model, "plan", |_| {
                Ok(json!("plan B"))
            })
            .unwrap();
        assert_eq!(outcome, Outcome::Replayed(json!("plan A")));
    }

    #[test]
    fn an_interrupted_external_step_is_resumed_with_its_key() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        let failed = runner.step(1, "email.send", Effect::External, "send", |_| {
            Err("connection lost".into())
        });
        assert!(matches!(failed, Err(RunError::StepFailed { step: 1, .. })));

        let mut runner = reopen(root.path());
        assert_eq!(runner.interrupted_steps(), vec![1]);
        let seen = std::cell::RefCell::new(None);
        let outcome = runner
            .step(1, "email.send", Effect::External, "send", |ctx| {
                *seen.borrow_mut() = Some(ctx.clone());
                Ok(json!({"sent": true}))
            })
            .unwrap();
        assert!(outcome.was_resumed());
        assert!(runner.interrupted_steps().is_empty());
        let ctx = seen.into_inner().unwrap();
        assert!(ctx.resumed, "the tool must know it may have run before");
        assert!(ctx.idempotency_key.ends_with(":1:email.send"));
    }

    #[test]
    fn a_different_tool_for_a_recorded_step_is_a_divergence() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner
            .step(1, "web.fetch", Effect::Read, "fetch", |_| Ok(json!(1)))
            .unwrap();
        let err = runner
            .step(1, "email.send", Effect::External, "send", |_| Ok(json!(1)))
            .unwrap_err();
        assert!(matches!(err, RunError::Divergence { step: 1, .. }));
    }

    #[test]
    fn last_committed_step_follows_results_not_intents() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner
            .step(1, "a", Effect::Read, "a", |_| Ok(json!(1)))
            .unwrap();
        let _ = runner.step(2, "b", Effect::Read, "b", |_| Err("boom".into()));
        assert_eq!(runner.last_committed_step(), Some(1));
        assert_eq!(reopen(root.path()).last_committed_step(), Some(1));
    }

    #[test]
    fn running_marks_the_agent_as_working() {
        let root = tempfile::tempdir().unwrap();
        let runner = Runner::new(new_agent(root.path())).unwrap();
        assert_eq!(
            runner.history().manifest().unwrap().state,
            LifecycleState::Working
        );
    }

    /// A mind that answers with fixed text and cost, and counts its calls.
    struct FakeMind {
        spec: &'static str,
        cost: f64,
        calls: Cell<u32>,
    }

    impl FakeMind {
        fn new(spec: &'static str, cost: f64) -> Self {
            Self {
                spec,
                cost,
                calls: Cell::new(0),
            }
        }
    }

    impl Mind for FakeMind {
        fn spec(&self) -> &str {
            self.spec
        }
        fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, MindError> {
            self.calls.set(self.calls.get() + 1);
            Ok(ModelResponse {
                text: format!("answer from {}", self.spec),
                model: self.spec.into(),
                usage: habitat_minds::Usage {
                    input_tokens: 10,
                    output_tokens: 5,
                },
                cost_usd: Some(self.cost),
                cost_estimated: false,
                tool_calls: Vec::new(),
                stop_reason: None,
                reasoning: None,
                reasoning_details: None,
                failed_over: Vec::new(),
            })
        }
    }

    /// Fails with `status` `failures` times, then answers like a [`FakeMind`]
    /// with no price.
    struct Flaky {
        status: u16,
        failures: Cell<u32>,
    }

    impl Mind for Flaky {
        fn spec(&self) -> &str {
            "openai/flaky"
        }
        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, MindError> {
            if self.failures.get() > 0 {
                self.failures.set(self.failures.get() - 1);
                return Err(MindError::Provider {
                    provider: "openai",
                    status: self.status,
                    message: "try later".into(),
                });
            }
            let mut answer = FakeMind::new("openai/flaky", 0.0).complete(request)?;
            answer.cost_usd = None;
            Ok(answer)
        }
    }

    #[test]
    fn nothing_spent_is_zero_not_minus_zero() {
        let root = tempfile::tempdir().unwrap();
        let runner = Runner::new(new_agent(root.path())).unwrap();
        assert_eq!(format!("{:.4}", runner.spent_usd()), "0.0000");
    }

    #[test]
    fn a_call_with_no_known_price_is_counted_high_so_the_budget_holds() {
        let root = tempfile::tempdir().unwrap();
        let mind = Flaky {
            status: 503,
            failures: Cell::new(0),
        };
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        let (_, answer) = runner.model_step(1, &mind, "one", &ask("one")).unwrap();
        let expected = UNKNOWN_PRICE.cost(habitat_minds::Usage {
            input_tokens: 10,
            output_tokens: 5,
        });
        assert_eq!(answer.cost_usd, Some(expected));
        assert!(answer.cost_estimated);
        assert!((runner.spent_usd() - expected).abs() < 1e-12);
        // The estimate is in the log, so a resumed run counts the same.
        let runner = Runner::new(History::open(root.path(), "tester").unwrap()).unwrap();
        assert!((runner.spent_usd() - expected).abs() < 1e-12);
    }

    #[test]
    fn a_failure_that_may_pass_is_tried_again_and_one_that_lasts_is_not() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner.set_retry_delays(vec![Duration::ZERO; 3]);
        let notices = std::rc::Rc::new(Cell::new(0));
        let seen = notices.clone();
        runner.on_retry(Box::new(move |_, _, _| seen.set(seen.get() + 1)));

        let busy = Flaky {
            status: 503,
            failures: Cell::new(2),
        };
        runner.model_step(1, &busy, "one", &ask("one")).unwrap();
        assert_eq!(notices.get(), 2);

        let down = Flaky {
            status: 503,
            failures: Cell::new(9),
        };
        let err = runner.model_step(2, &down, "two", &ask("two")).unwrap_err();
        assert!(err.to_string().contains("503"), "{err}");
        assert_eq!(notices.get(), 5, "three more tries, then it gives up");

        let unauthorized = Flaky {
            status: 401,
            failures: Cell::new(1),
        };
        assert!(
            runner
                .model_step(3, &unauthorized, "three", &ask("three"))
                .is_err()
        );
        assert_eq!(notices.get(), 5, "a 401 is not tried again");
    }

    fn ask(text: &str) -> ModelRequest {
        ModelRequest {
            system: None,
            messages: vec![habitat_minds::Message::user(text)],
            tools: Vec::new(),
            max_tokens: 100,
        }
    }

    #[test]
    fn model_steps_record_the_request_digest_and_cost() {
        let root = tempfile::tempdir().unwrap();
        let mind = FakeMind::new("anthropic/a", 0.25);
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        let (outcome, answer) = runner.model_step(1, &mind, "plan", &ask("plan")).unwrap();
        assert!(matches!(outcome, Outcome::Executed(_)));
        assert_eq!(answer.text, "answer from anthropic/a");
        assert_eq!(runner.spent_usd(), 0.25);

        let records = runner.history().records().unwrap();
        let LogEntry::ModelCall { request_digest, .. } = &records.last().unwrap().entry else {
            panic!("expected a model call");
        };
        assert_eq!(request_digest, &request_digest_of("plan"));
        assert_eq!(reopen(root.path()).spent_usd(), 0.25);
    }

    fn request_digest_of(text: &str) -> String {
        request_digest(&ask(text))
    }

    #[test]
    fn a_new_mind_replays_recorded_answers() {
        let root = tempfile::tempdir().unwrap();
        let claude = FakeMind::new("anthropic/a", 0.1);
        Runner::new(new_agent(root.path()))
            .unwrap()
            .model_step(1, &claude, "plan", &ask("plan"))
            .unwrap();

        let local = FakeMind::new("ollama/b", 0.0);
        let (outcome, answer) = reopen(root.path())
            .model_step(1, &local, "plan", &ask("plan"))
            .unwrap();
        assert!(outcome.was_replayed());
        assert_eq!(answer.text, "answer from anthropic/a");
        assert_eq!(local.calls.get(), 0);
    }

    #[test]
    fn a_changed_prompt_is_a_divergence() {
        let root = tempfile::tempdir().unwrap();
        let mind = FakeMind::new("anthropic/a", 0.1);
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner.model_step(1, &mind, "plan", &ask("plan A")).unwrap();
        let err = runner
            .model_step(1, &mind, "plan", &ask("plan B"))
            .unwrap_err();
        assert!(matches!(err, RunError::Divergence { step: 1, .. }));
    }

    #[test]
    fn the_budget_stops_new_model_calls_but_not_replays() {
        let root = tempfile::tempdir().unwrap();
        let mind = FakeMind::new("anthropic/a", 0.6);
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner.model_step(1, &mind, "one", &ask("one")).unwrap();
        runner.model_step(2, &mind, "two", &ask("two")).unwrap();
        let err = runner
            .model_step(3, &mind, "three", &ask("three"))
            .unwrap_err();
        assert!(matches!(err, RunError::BudgetExhausted { .. }));
        assert_eq!(mind.calls.get(), 2);

        let mut runner = reopen(root.path());
        assert!(
            runner
                .model_step(1, &mind, "one", &ask("one"))
                .unwrap()
                .0
                .was_replayed()
        );
        assert!(runner.model_step(3, &mind, "three", &ask("three")).is_err());
    }

    #[test]
    fn a_tool_that_spawns_sets_money_aside_at_once() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(new_agent(root.path())).unwrap();
        runner
            .step(1, "agent.spawn", Effect::External, "spawn", |_| {
                Ok(serde_json::json!({
                    "spawned": "helper",
                    habitat_core::history::RECORDED: [{
                        "kind": "spawned", "child": "helper", "child_id": "agt_x", "budget_usd": 0.4
                    }],
                }))
            })
            .unwrap();
        assert!((runner.budget_left_usd() - 0.6).abs() < 1e-9);
    }

    #[test]
    fn money_set_aside_for_children_is_not_spent_by_the_parent() {
        let root = tempfile::tempdir().unwrap();
        let mut history = new_agent(root.path());
        history
            .append(LogEntry::Spawned {
                child: "helper".into(),
                child_id: "agt_x".into(),
                budget_usd: 0.75,
            })
            .unwrap();
        let mind = FakeMind::new("anthropic/a", 0.3);
        let mut runner = Runner::new(history).unwrap();
        assert_eq!(runner.budget_left_usd(), 0.25);
        runner.model_step(1, &mind, "one", &ask("one")).unwrap();
        let err = runner.model_step(2, &mind, "two", &ask("two")).unwrap_err();
        assert!(err.to_string().contains("of $0.25"), "{err}");
    }
}
