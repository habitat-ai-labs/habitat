//! Agent definition files.
//!
//! An agent can be defined in one Markdown file: an optional YAML frontmatter
//! with the settings Habitat enforces, and a body with the author's prompt.
//! A plain `AGENTS.md` (no frontmatter) is a valid definition too: its whole
//! text is the prompt.
//!
//! ```markdown
//! ---
//! name: news
//! mind: openrouter/deepseek/deepseek-v4.1-flash-1017
//! goal: Summarize today's top 5 stories on Hacker News
//! done_when: report.md has a real summary of each story
//! budget_usd: 1
//! tools: [web.fetch, file.write]
//! ---
//! # Role
//! You are a tech news analyst...
//! ```
//!
//! The frontmatter supports the subset of YAML these files need: `key: value`
//! pairs, quoted or plain strings, numbers, inline lists (`[a, b]`), block
//! lists (`- a`), block text (`|` and `>`) and `#` comments.
//!
//! See `docs/architecture/agent-definition.md`.

use crate::CoreError;
use std::collections::BTreeMap;

/// Upper bound for virtual CPUs requested in agent and review definitions.
pub const MAX_VM_CPUS: u32 = 64;

/// How many steps an agent may take in one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxSteps {
    /// Stop after this step number.
    Limit(u64),
    /// No step limit: the budget is the limit.
    Unlimited,
}

/// Settings and prompt read from a definition file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentDefinition {
    /// Agent name.
    pub name: Option<String>,
    /// One-line description, for people browsing agents.
    pub description: Option<String>,
    /// Default mind, `provider/model`.
    pub mind: Option<String>,
    /// What the agent is for.
    pub goal: Option<String>,
    /// How its owner checks that the goal is met.
    pub done_when: Option<String>,
    /// Budget in US dollars.
    pub budget_usd: Option<f64>,
    /// Lifetime in days.
    pub ttl_days: Option<u32>,
    /// Tools the agent may use. `None` means all built-in tools.
    pub tools: Option<Vec<String>>,
    /// Domains `web.fetch` may reach. `None` means any.
    pub allow_domains: Option<Vec<String>>,
    /// Reasoning effort for the mind.
    pub reasoning: Option<String>,
    /// How the provider routes the calls: `provider` merged with what
    /// `privacy` asks, as an OpenRouter `provider` object.
    pub provider: Option<serde_json::Value>,
    /// What `privacy` asked: `zdr` or `no-training`.
    pub privacy: Option<String>,
    /// The browser it drives: `lightpanda` (inside its VM) or
    /// `cdp:ws(s)://...` (any CDP endpoint).
    pub browser: Option<String>,
    /// Memory for its VM in MiB (frontmatter key `memory`).
    pub memory_mib: Option<u32>,
    /// Virtual CPUs assigned to the VM.
    pub cpu: Option<u32>,
    /// Where it runs: `host` or `vm` (frontmatter key `body`).
    pub runs_in: Option<String>,
    /// Summarize older steps past this many tokens.
    pub compact_at: Option<u64>,
    /// The mind's context window in tokens, for providers that do not publish it.
    pub context_window: Option<u64>,
    /// Step limit per run: `max_steps: none` for no limit but the budget.
    pub max_steps: Option<MaxSteps>,
    /// The most tokens one answer may have.
    pub max_tokens: Option<u32>,
    /// The mind's price in US dollars per million input tokens, for models
    /// whose provider does not report what each call cost (0 for a free,
    /// local one). Without it, calls are counted at a high default price.
    pub price_in: Option<f64>,
    /// The same, per million output tokens.
    pub price_out: Option<f64>,
    /// Names of the values it needs when created (`--input name=value`),
    /// written `{{name}}` in its goal, done condition or prompt.
    pub inputs: Option<Vec<String>>,
    /// Files or folders in its workspace that its parent receives when it
    /// ends (`habitat result`), relative to the workspace.
    pub exports: Option<Vec<String>>,
    /// Checks Habitat runs when the agent says its goal is met (`verify`):
    /// the run ends only if they all pass.
    pub verify: Option<Vec<Check>>,
    /// How many times in a row the checks may fail before the agent is
    /// blocked (`verify_attempts`, default 3).
    pub verify_attempts: Option<u32>,
    /// The JSON Schema a `schema:` check holds a file to (`output_schema`).
    /// It lives in the definition, out of the agent's reach.
    pub output_schema: Option<serde_json::Value>,
    /// The author's prompt: everything after the frontmatter.
    pub body: String,
}

/// One check of the goal, run by Habitat, not by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// `file: PATH`: a file in the workspace exists and is not empty.
    File(String),
    /// `run: COMMAND`: a command, run in the agent's body from its
    /// workspace, exits with 0.
    Run(String),
    /// `schema: PATH`: a file in the workspace is JSON that matches the
    /// definition's `output_schema`.
    Schema(String),
}

impl Check {
    /// Reads `file: PATH` or `run: COMMAND`.
    pub fn parse(item: &str) -> Result<Self, String> {
        let (kind, arg) = item
            .split_once(':')
            .map(|(k, a)| (k.trim(), a.trim()))
            .ok_or_else(|| format!("`{item}`: expected `file: PATH` or `run: COMMAND`"))?;
        if arg.is_empty() {
            return Err(format!("`{item}`: says what to check after `{kind}:`"));
        }
        match kind {
            "file" | "schema" => {
                // The same rule on every system, wherever the definition was
                // written: `\` is a separator too, and `C:` a drive.
                let outside = arg.starts_with(['/', '\\'])
                    || arg.contains(':')
                    || arg.split(['/', '\\']).any(|part| part == "..");
                if outside {
                    return Err(format!(
                        "`{arg}`: a path inside the workspace, such as report.md"
                    ));
                }
                Ok(if kind == "file" {
                    Check::File(arg.to_owned())
                } else {
                    Check::Schema(arg.to_owned())
                })
            }
            "run" => Ok(Check::Run(arg.to_owned())),
            _ => Err(format!(
                "`{item}`: expected `file: PATH`, `run: COMMAND` or `schema: PATH`"
            )),
        }
    }
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Check::File(path) => write!(f, "{path} exists"),
            Check::Run(command) => write!(f, "`{command}` passes"),
            Check::Schema(path) => write!(f, "{path} matches the output schema"),
        }
    }
}

/// Keys a definition may set.
pub const KEYS: &[&str] = &[
    "name",
    "description",
    "mind",
    "goal",
    "done_when",
    "budget_usd",
    "ttl_days",
    "tools",
    "allow_domains",
    "reasoning",
    "body",
    "browser",
    "memory",
    "cpu",
    "compact_at",
    "context_window",
    "max_steps",
    "max_tokens",
    "price_in",
    "price_out",
    "inputs",
    "exports",
    "verify",
    "verify_attempts",
    "output_schema",
    "provider",
    "privacy",
];

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Text(String),
    List(Vec<String>),
}

impl AgentDefinition {
    /// Parses a definition. Text without a frontmatter is all body.
    pub fn parse(text: &str) -> Result<Self, CoreError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let (front, body) = split(text);
        let mut def = AgentDefinition {
            body: body.trim().to_owned(),
            ..Self::default()
        };
        let Some(front) = front else {
            return Ok(def);
        };
        for (key, value) in parse_frontmatter(front)? {
            let bad = |what: &str| CoreError::Corrupt(format!("frontmatter `{key}`: {what}"));
            let text = || match &value {
                Value::Text(t) => Ok(t.clone()),
                Value::List(_) => Err(bad("expected a value, not a list")),
            };
            let list = || -> Result<Vec<String>, CoreError> {
                Ok(match &value {
                    Value::List(items) => items.clone(),
                    Value::Text(t) if t.is_empty() => Vec::new(),
                    Value::Text(t) => vec![t.clone()],
                })
            };
            match key.as_str() {
                "name" => def.name = Some(text()?),
                "description" => def.description = Some(text()?),
                // One mind, or several in order of preference.
                "mind" => {
                    def.mind = Some(match &value {
                        Value::Text(t) => t.clone(),
                        Value::List(items) => items.join(", "),
                    })
                }
                "goal" => def.goal = Some(text()?),
                "done_when" | "done" => def.done_when = Some(text()?),
                "budget_usd" | "budget" => {
                    def.budget_usd = Some(
                        text()?
                            .trim_start_matches('$')
                            .parse()
                            .map_err(|_| bad("expected a number of dollars"))?,
                    )
                }
                "ttl_days" => {
                    def.ttl_days = Some(text()?.parse().map_err(|_| bad("expected days"))?)
                }
                "tools" => def.tools = Some(list()?),
                "verify" => {
                    let checks = list()?
                        .iter()
                        .map(|item| Check::parse(item))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| bad(&e))?;
                    if checks.is_empty() {
                        return Err(bad(
                            "list at least one check: `- file: PATH` or `- run: COMMAND`",
                        ));
                    }
                    def.verify = Some(checks);
                }
                "output_schema" => {
                    let schema: serde_json::Value = serde_json::from_str(&text()?)
                        .map_err(|e| bad(&format!("expected a JSON Schema in JSON: {e}")))?;
                    if !(schema.is_object() || schema.is_boolean()) {
                        return Err(bad(
                            "expected a JSON Schema: an object such as {\"type\": \"object\"}",
                        ));
                    }
                    def.output_schema = Some(schema);
                }
                "verify_attempts" => {
                    def.verify_attempts = Some(
                        text()?
                            .parse()
                            .ok()
                            .filter(|n| *n >= 1)
                            .ok_or_else(|| bad("expected a number, 1 or more"))?,
                    )
                }
                "allow_domains" => def.allow_domains = Some(list()?),
                "reasoning" => def.reasoning = Some(text()?),
                "provider" => {
                    let given: serde_json::Value = serde_json::from_str(&text()?).map_err(|e| {
                        bad(&format!(
                            "expected a JSON object such as {{\"order\": [\"deepinfra\"]}}: {e}"
                        ))
                    })?;
                    let serde_json::Value::Object(given) = given else {
                        return Err(bad(
                            "expected a JSON object such as {\"order\": [\"deepinfra\"]}",
                        ));
                    };
                    let mut merged = match def.provider.take() {
                        Some(serde_json::Value::Object(asked)) => asked,
                        _ => serde_json::Map::new(),
                    };
                    for (key, value) in given {
                        merged.entry(key).or_insert(value);
                    }
                    def.provider = Some(merged.into());
                }
                "privacy" => {
                    let privacy = text()?;
                    let asked = match privacy.as_str() {
                        "zdr" => serde_json::json!({"zdr": true, "data_collection": "deny"}),
                        "no-training" => serde_json::json!({"data_collection": "deny"}),
                        _ => return Err(bad("expected `zdr` or `no-training`")),
                    };
                    let mut merged = match def.provider.take() {
                        Some(serde_json::Value::Object(given)) => given,
                        _ => serde_json::Map::new(),
                    };
                    if let serde_json::Value::Object(asked) = asked {
                        merged.extend(asked);
                    }
                    def.provider = Some(merged.into());
                    def.privacy = Some(privacy);
                }
                "browser" => {
                    let browser = text()?;
                    if browser != "lightpanda" && !browser.starts_with("cdp:ws") {
                        return Err(bad("expected `lightpanda` or `cdp:wss://...`"));
                    }
                    def.browser = Some(browser);
                }
                "cpu" => {
                    def.cpu = Some(
                        text()?
                            .parse::<u32>()
                            .ok()
                            .filter(|n| (1..=MAX_VM_CPUS).contains(n))
                            .ok_or_else(|| bad("expected cpu between 1 and 64"))?,
                    );
                }
                "memory" => {
                    def.memory_mib = Some(
                        text()?
                            .trim_end_matches("MiB")
                            .trim()
                            .parse()
                            .map_err(|_| bad("expected MiB, for example `memory: 1024`"))?,
                    )
                }
                "body" => {
                    let kind = text()?;
                    if !matches!(kind.as_str(), "host" | "vm") {
                        return Err(bad("expected `host` or `vm`"));
                    }
                    def.runs_in = Some(kind);
                }
                "compact_at" => {
                    def.compact_at = Some(text()?.parse().map_err(|_| bad("expected tokens"))?)
                }
                "context_window" => {
                    def.context_window = Some(text()?.parse().map_err(|_| bad("expected tokens"))?)
                }
                "max_steps" => {
                    let value = text()?;
                    def.max_steps = Some(if value == "none" {
                        MaxSteps::Unlimited
                    } else {
                        MaxSteps::Limit(
                            value
                                .parse()
                                .map_err(|_| bad("expected a number of steps, or none"))?,
                        )
                    })
                }
                "inputs" => {
                    let names = list()?;
                    if let Some(bad) = names.iter().find(|n| !valid_input_name(n)) {
                        return Err(bad_name(bad));
                    }
                    def.inputs = Some(names);
                }
                "exports" => {
                    let paths = list()?;
                    if let Some(path) = paths.iter().find(|p| !valid_export(p)) {
                        return Err(bad(&format!(
                            "`{path}` is not a path inside the workspace; write it relative, without `..`"
                        )));
                    }
                    def.exports = Some(paths);
                }
                "price_in" | "price_out" => {
                    let price = text()?
                        .parse::<f64>()
                        .ok()
                        .filter(|p| p.is_finite() && *p >= 0.0)
                        .ok_or_else(|| bad("expected US dollars per million tokens, 0 or more"))?;
                    if key == "price_in" {
                        def.price_in = Some(price);
                    } else {
                        def.price_out = Some(price);
                    }
                }
                "max_tokens" => {
                    def.max_tokens = Some(
                        text()?
                            .parse()
                            .ok()
                            .filter(|t| *t >= 256)
                            .ok_or_else(|| bad("expected tokens, at least 256"))?,
                    )
                }
                other => {
                    return Err(CoreError::Corrupt(format!(
                        "unknown frontmatter key `{other}`; known keys: {}",
                        KEYS.join(", ")
                    )));
                }
            }
        }
        let wants_schema = def
            .verify
            .iter()
            .flatten()
            .any(|c| matches!(c, Check::Schema(_)));
        if wants_schema && def.output_schema.is_none() {
            return Err(CoreError::Corrupt(
                "frontmatter `verify`: a `schema:` check needs `output_schema`, the JSON Schema the file must match".into(),
            ));
        }
        Ok(def)
    }
}

/// Whether `path` names something inside the workspace: relative, with no
/// `..` and no drive.
pub fn valid_export(path: &str) -> bool {
    let path = path.trim();
    !path.is_empty()
        && !path.starts_with(['/', '\\'])
        && !path.contains(':')
        && path.split(['/', '\\']).all(|part| part != "..")
}

/// Whether `name` can name an input: a-z, 0-9, `_` and `-`, up to 64.
pub fn valid_input_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn bad_name(name: &str) -> CoreError {
    CoreError::Corrupt(format!(
        "`{name}` cannot name an input: use a-z, 0-9, `_` and `-`"
    ))
}

/// `text` with every `{{name}}` (or `{{ name }}`) replaced by its value.
/// A placeholder with no value is an error, so an agent never starts with a
/// hole in its goal. Braces around anything that is not an input name, such
/// as `{{secret:github}}`, are left as they are.
pub fn fill_inputs(
    text: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> Result<String, CoreError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut missing = Vec::new();
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = after[..end].trim();
        if valid_input_name(name) {
            match values.get(name) {
                Some(value) => out.push_str(value),
                None => {
                    if !missing.iter().any(|m| m == name) {
                        missing.push(name.to_owned());
                    }
                    out.push_str(&rest[start..start + 2 + end + 2]);
                }
            }
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(CoreError::Corrupt(format!(
            "no value for {}: pass {}",
            missing
                .iter()
                .map(|m| format!("`{{{{{m}}}}}`"))
                .collect::<Vec<_>>()
                .join(", "),
            missing
                .iter()
                .map(|m| format!("--input {m}=..."))
                .collect::<Vec<_>>()
                .join(" ")
        )))
    }
}

/// `text` with the list `key` set to `values` in its frontmatter: replaced
/// if it was there, added otherwise, with a frontmatter made if there was
/// none. The body and the other keys are kept as they are.
pub fn with_list(text: &str, key: &str, values: &[String]) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut line = format!("{key}:\n");
    for value in values {
        line.push_str(&format!("  - '{}'\n", value.replace('\'', "")));
    }
    let (front, body) = split(text);
    let Some(front) = front else {
        return format!("---\n{line}---\n{text}");
    };
    let mut kept = String::new();
    let mut lines = front.lines().peekable();
    while let Some(l) = lines.next() {
        let is_key = l
            .split_once(':')
            .is_some_and(|(k, _)| !l.starts_with(char::is_whitespace) && k.trim() == key);
        if is_key {
            // Drop its value: the rest of the line and any indented items.
            while lines
                .peek()
                .is_some_and(|n| n.starts_with(char::is_whitespace) || n.trim().is_empty())
            {
                lines.next();
            }
            continue;
        }
        kept.push_str(l);
        kept.push('\n');
    }
    format!("---\n{kept}{line}---\n{body}")
}

/// Splits `---` frontmatter from the body.
fn split(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

fn parse_frontmatter(front: &str) -> Result<BTreeMap<String, Value>, CoreError> {
    let mut out = BTreeMap::new();
    let lines: Vec<&str> = front.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = strip_comment(lines[i]);
        i += 1;
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            return Err(CoreError::Corrupt(format!(
                "frontmatter: unexpected indented line `{}`",
                line.trim()
            )));
        }
        let (key, raw) = line.split_once(':').ok_or_else(|| {
            CoreError::Corrupt(format!("frontmatter: expected `key: value`, got `{line}`"))
        })?;
        let key = key.trim().to_owned();
        let raw = raw.trim();
        let value = if raw == "|" || raw == ">" {
            let mut block = Vec::new();
            while i < lines.len()
                && (lines[i].starts_with(char::is_whitespace) || lines[i].is_empty())
            {
                block.push(lines[i].trim());
                i += 1;
            }
            let joiner = if raw == "|" { "\n" } else { " " };
            Value::Text(block.join(joiner).trim().to_owned())
        } else if raw.is_empty() {
            let mut items = Vec::new();
            while i < lines.len() {
                let item = strip_comment(lines[i]);
                let trimmed = item.trim_start();
                if let Some(rest) = trimmed
                    .strip_prefix("- ")
                    .or_else(|| (trimmed == "-").then_some(""))
                {
                    items.push(unquote(rest.trim()));
                    i += 1;
                } else if item.trim().is_empty() {
                    i += 1;
                } else {
                    break;
                }
            }
            if items.is_empty() {
                Value::Text(String::new())
            } else {
                Value::List(items)
            }
        } else if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            Value::List(
                inner
                    .split(',')
                    .map(|s| unquote(s.trim()))
                    .filter(|s| !s.is_empty())
                    .collect(),
            )
        } else {
            Value::Text(unquote(raw))
        };
        if out.insert(key.clone(), value).is_some() {
            return Err(CoreError::Corrupt(format!(
                "frontmatter: `{key}` is set twice"
            )));
        }
    }
    Ok(out)
}

/// Removes a `#` comment, unless it is inside quotes.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    for (i, c) in line.char_indices() {
        match (c, quote) {
            ('"' | '\'', None) => quote = Some(c),
            (q, Some(open)) if q == open => quote = None,
            ('#', None) if i == 0 || line[..i].ends_with(char::is_whitespace) => return &line[..i],
            _ => {}
        }
    }
    line
}

fn unquote(value: &str) -> String {
    for q in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(q).and_then(|v| v.strip_suffix(q)) {
            return inner.to_owned();
        }
    }
    value.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "---\n\
        name: news # a comment\n\
        mind: openrouter/deepseek/deepseek-v4.1-flash-1017\n\
        goal: \"Summarize today's top 5 stories: Hacker News\"\n\
        done_when: >\n  report.md has a real summary\n  of each story\n\
        budget_usd: $1.50\n\
        ttl_days: 7\n\
        tools: [web.fetch, \"file.write\"]\n\
        allow_domains:\n  - news.ycombinator.com\n  - '*'\n\
        reasoning: medium\n\
        cpu: 3\n\
        memory: 1536\n\
        ---\n\
        # Role\nYou are a tech news analyst.\n";

    #[test]
    fn a_full_definition_is_parsed() {
        let def = AgentDefinition::parse(FULL).unwrap();
        assert_eq!(def.name.as_deref(), Some("news"));
        assert_eq!(
            def.goal.as_deref(),
            Some("Summarize today's top 5 stories: Hacker News")
        );
        assert_eq!(
            def.done_when.as_deref(),
            Some("report.md has a real summary of each story")
        );
        assert_eq!(def.budget_usd, Some(1.5));
        assert_eq!(def.ttl_days, Some(7));
        assert_eq!(def.memory_mib, Some(1536));
        assert_eq!(def.cpu, Some(3));
        for invalid in ["0", "65", "-1", "1.5"] {
            assert!(AgentDefinition::parse(&format!("---\ncpu: {invalid}\n---\n")).is_err());
        }
        assert_eq!(
            def.tools,
            Some(vec!["web.fetch".into(), "file.write".into()])
        );
        assert_eq!(
            def.allow_domains,
            Some(vec!["news.ycombinator.com".into(), "*".into()])
        );
        assert_eq!(def.reasoning.as_deref(), Some("medium"));
        assert_eq!(def.body, "# Role\nYou are a tech news analyst.");
    }

    #[test]
    fn max_steps_is_a_number_or_none() {
        let steps = |value: &str| {
            AgentDefinition::parse(&format!("---\nmax_steps: {value}\n---\n")).map(|d| d.max_steps)
        };
        assert_eq!(steps("80").unwrap(), Some(MaxSteps::Limit(80)));
        assert_eq!(steps("none").unwrap(), Some(MaxSteps::Unlimited));
        assert!(steps("many").is_err());
    }

    #[test]
    fn a_plain_agents_md_is_all_body() {
        let text = "# AGENTS.md\n\n---\nNot frontmatter: it is not at the top.\n";
        let def = AgentDefinition::parse(text).unwrap();
        assert_eq!(def.goal, None);
        assert_eq!(def.body, text.trim());
        let windows = AgentDefinition::parse("\u{feff}---\r\ngoal: g\r\n---\r\nbody\r\n").unwrap();
        assert_eq!(windows.goal.as_deref(), Some("g"));
        assert_eq!(windows.body, "body");
    }

    #[test]
    fn privacy_and_provider_make_one_routing_object() {
        use serde_json::json;
        let def = AgentDefinition::parse(
            "---\nprovider: {\"order\": [\"deepinfra\"], \"zdr\": false}\nprivacy: zdr\n---\n",
        )
        .unwrap();
        assert_eq!(
            def.provider,
            Some(json!({"order": ["deepinfra"], "zdr": true, "data_collection": "deny"}))
        );
        assert_eq!(def.privacy.as_deref(), Some("zdr"));
        let first = AgentDefinition::parse(
            "---\nprivacy: no-training\nprovider: |\n  {\"data_collection\": \"allow\",\n   \"only\": [\"groq\"]}\n---\n",
        )
        .unwrap();
        assert_eq!(
            first.provider,
            Some(json!({"data_collection": "deny", "only": ["groq"]})),
            "privacy wins, whichever comes first"
        );
        for (text, expected) in [
            ("---\nprivacy: secret\n---\n", "`zdr` or `no-training`"),
            ("---\nprovider: deepinfra\n---\n", "a JSON object"),
            ("---\nprovider: \"x\"\n---\n", "a JSON object"),
        ] {
            let err = AgentDefinition::parse(text).unwrap_err().to_string();
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn a_schema_check_holds_a_file_to_the_output_schema() {
        let def = AgentDefinition::parse(
            "---\nverify:\n  - schema: findings.json\noutput_schema: |\n  {\"type\": \"object\",\n   \"required\": [\"findings\"]}\n---\n",
        )
        .unwrap();
        assert_eq!(
            def.verify,
            Some(vec![Check::Schema("findings.json".into())])
        );
        assert_eq!(
            def.output_schema,
            Some(serde_json::json!({"type": "object", "required": ["findings"]}))
        );
        assert_eq!(
            Check::Schema("findings.json".into()).to_string(),
            "findings.json matches the output schema"
        );
        for (text, expected) in [
            (
                "---\nverify:\n  - schema: out.json\n---\n",
                "needs `output_schema`",
            ),
            (
                "---\nverify:\n  - schema: ../out.json\noutput_schema: {}\n---\n",
                "inside the workspace",
            ),
            (
                "---\noutput_schema: {type: object}\n---\n",
                "JSON Schema in JSON",
            ),
            ("---\noutput_schema: 3\n---\n", "an object such as"),
        ] {
            let err = AgentDefinition::parse(text).unwrap_err().to_string();
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn checks_are_files_in_the_workspace_or_commands() {
        let def = AgentDefinition::parse(
            "---\nverify:\n  - file: out/report.md\n  - run: python3 -m pytest -q\nverify_attempts: 5\n---\n",
        )
        .unwrap();
        assert_eq!(
            def.verify,
            Some(vec![
                Check::File("out/report.md".into()),
                Check::Run("python3 -m pytest -q".into())
            ])
        );
        assert_eq!(def.verify_attempts, Some(5));
        assert_eq!(
            def.verify.unwrap()[1].to_string(),
            "`python3 -m pytest -q` passes"
        );
        for (text, expected) in [
            (
                "---\nverify:\n  - file: ../secret\n---\n",
                "inside the workspace",
            ),
            (
                "---\nverify:\n  - file: /etc/passwd\n---\n",
                "inside the workspace",
            ),
            (
                "---\nverify:\n  - file: C:\\x.md\n---\n",
                "inside the workspace",
            ),
            (
                "---\nverify:\n  - file: \\\\server\\x\n---\n",
                "inside the workspace",
            ),
            (
                "---\nverify:\n  - file: out\\..\\..\\x\n---\n",
                "inside the workspace",
            ),
            (
                "---\nverify:\n  - exists report.md\n---\n",
                "expected `file: PATH`",
            ),
            (
                "---\nverify:\n  - url: https://x\n---\n",
                "expected `file: PATH`",
            ),
            ("---\nverify_attempts: 0\n---\n", "1 or more"),
        ] {
            let err = AgentDefinition::parse(text).unwrap_err().to_string();
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn a_price_is_per_million_tokens_and_never_negative() {
        let def = AgentDefinition::parse("---\nprice_in: 0.3\nprice_out: 0\n---\n").unwrap();
        assert_eq!((def.price_in, def.price_out), (Some(0.3), Some(0.0)));
        let err = AgentDefinition::parse("---\nprice_in: -1\n---\n").unwrap_err();
        assert!(err.to_string().contains("per million tokens"), "{err}");
    }

    #[test]
    fn mistakes_are_reported() {
        for (text, expected) in [
            ("---\ngaol: typo\n---\n", "unknown frontmatter key `gaol`"),
            ("---\nbudget_usd: lots\n---\n", "expected a number"),
            ("---\ngoal: a\ngoal: b\n---\n", "set twice"),
            ("---\njust text\n---\n", "expected `key: value`"),
        ] {
            let err = AgentDefinition::parse(text).unwrap_err().to_string();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn a_list_is_set_in_the_frontmatter() {
        let domains = vec!["api.open-meteo.com".to_string(), "*".to_string()];
        let set = with_list(FULL, "allow_domains", &domains[..1]);
        let def = AgentDefinition::parse(&set).unwrap();
        assert_eq!(def.allow_domains, Some(vec!["api.open-meteo.com".into()]));
        assert_eq!(def.name.as_deref(), Some("news"), "other keys stay");
        assert_eq!(def.reasoning.as_deref(), Some("medium"));
        assert_eq!(def.body, "# Role\nYou are a tech news analyst.");

        let bare = with_list("Be brief.", "allow_domains", &domains);
        let def = AgentDefinition::parse(&bare).unwrap();
        assert_eq!(def.allow_domains, Some(domains.clone()));
        assert_eq!(def.body, "Be brief.");

        let flow = "---\nallow_domains: [a.com]\ntools: [web.fetch]\n---\nHi\n";
        let def = AgentDefinition::parse(&with_list(flow, "allow_domains", &[])).unwrap();
        assert_eq!(def.allow_domains, Some(Vec::new()));
        assert_eq!(def.tools, Some(vec!["web.fetch".into()]));
    }

    #[test]
    fn several_minds_are_kept_in_order() {
        let def = AgentDefinition::parse(
            "---\nmind: [openrouter/deepseek/deepseek-v4.1-flash-1017, ollama/qwen3]\n---\n",
        )
        .unwrap();
        assert_eq!(
            def.mind.as_deref(),
            Some("openrouter/deepseek/deepseek-v4.1-flash-1017, ollama/qwen3")
        );
    }

    #[test]
    fn exports_stay_inside_the_workspace() {
        let def = AgentDefinition::parse("---\nexports: [report.md, out/]\n---\n").unwrap();
        assert_eq!(def.exports, Some(vec!["report.md".into(), "out/".into()]));
        for bad in [
            "/etc/passwd",
            "../up",
            "a/../../b",
            "C:\\x",
            "\\\\server\\x",
        ] {
            assert!(!valid_export(bad), "{bad}");
        }
        assert!(AgentDefinition::parse("---\nexports: [../x]\n---\n").is_err());
    }

    #[test]
    fn inputs_are_declared_and_filled() {
        let def = AgentDefinition::parse("---\ninputs: [ticket, customer]\n---\nHi").unwrap();
        assert_eq!(def.inputs, Some(vec!["ticket".into(), "customer".into()]));
        assert!(AgentDefinition::parse("---\ninputs: [Ticket]\n---\n").is_err());

        let values: std::collections::BTreeMap<String, String> =
            [("ticket".to_string(), "1234".to_string())].into();
        assert_eq!(
            fill_inputs("Solve ticket {{ticket}}, then {{ ticket }} again", &values).unwrap(),
            "Solve ticket 1234, then 1234 again"
        );
        assert_eq!(
            fill_inputs("Header {{secret:github}} and {{ }} stay", &values).unwrap(),
            "Header {{secret:github}} and {{ }} stay"
        );
        let err = fill_inputs("For {{customer}} and {{customer}}", &values).unwrap_err();
        assert!(err.to_string().contains("--input customer=..."), "{err}");
        assert_eq!(fill_inputs("open {{ end", &values).unwrap(), "open {{ end");
    }
}
