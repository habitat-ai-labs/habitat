//! MCP: tools from Model Context Protocol servers.
//!
//! The owner lists servers once per machine in `mcp.json` in the Habitat home,
//! in the same format as Claude Code's `.mcp.json` (`{"mcpServers": {...}}`),
//! and grants each agent the ones it may use (`habitat grant AGENT --mcp
//! NAME`). Servers run on this machine, as the owner, so they are never read
//! from the agent's workspace, where the agent could rewrite them.
//!
//! Two transports: a local program over standard input and output (`command`,
//! `args`, `env`), and a remote server over Streamable HTTP (`"type": "http"`,
//! `url`, `headers`). `${VAR}` in env values, URLs and headers is replaced
//! from the environment, as Claude Code does.
//!
//! Each server tool becomes `mcp.SERVER.TOOL`. Tools the server marks
//! `readOnlyHint` are [`Effect::Read`]; the rest are [`Effect::External`] and
//! are not run again when a call was interrupted (it may have happened).

use crate::tools::{MAX_CONTENT_CHARS, Tool};
use crate::{Effect, StepContext};
use habitat_minds::ToolSpec;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The protocol version Habitat speaks.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// How long a request may take before it fails.
const TIMEOUT: Duration = Duration::from_secs(120);

/// One server in `mcp.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerConfig {
    /// A local program spoken to over its standard input and output.
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    /// A remote server over Streamable HTTP.
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

impl ServerConfig {
    fn from_json(name: &str, value: &Value) -> Result<Self, String> {
        let strings = |key: &str| -> BTreeMap<String, String> {
            value[key]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default()
        };
        let kind = value["type"].as_str().unwrap_or("");
        if let Some(url) = value["url"].as_str() {
            if kind == "sse" {
                return Err(format!(
                    "MCP server `{name}` uses the old SSE transport; Habitat speaks Streamable HTTP (`\"type\": \"http\"`)"
                ));
            }
            return Ok(ServerConfig::Http {
                url: url.to_owned(),
                headers: strings("headers"),
            });
        }
        let command = value["command"]
            .as_str()
            .ok_or_else(|| format!("MCP server `{name}` has neither `command` nor `url`"))?;
        Ok(ServerConfig::Stdio {
            command: command.to_owned(),
            args: value["args"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            env: strings("env"),
        })
    }

    fn to_json(&self) -> Value {
        match self {
            ServerConfig::Stdio { command, args, env } => {
                let mut v = json!({"command": command, "args": args});
                if !env.is_empty() {
                    v["env"] = json!(env);
                }
                v
            }
            ServerConfig::Http { url, headers } => {
                let mut v = json!({"type": "http", "url": url});
                if !headers.is_empty() {
                    v["headers"] = json!(headers);
                }
                v
            }
        }
    }

    /// One line for people: the command or the URL.
    pub fn describe(&self) -> String {
        match self {
            ServerConfig::Stdio { command, args, .. } => std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            ServerConfig::Http { url, .. } => url.clone(),
        }
    }
}

/// The MCP servers listed on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpConfig {
    pub servers: BTreeMap<String, ServerConfig>,
}

impl McpConfig {
    /// Reads `mcp.json` or a Claude Code `.mcp.json` / `~/.claude.json`. A
    /// missing file is an empty list.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Parses `{"mcpServers": {NAME: {...}}}`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut servers = BTreeMap::new();
        if let Some(list) = value["mcpServers"].as_object() {
            for (name, server) in list {
                check_name(name)?;
                servers.insert(name.clone(), ServerConfig::from_json(name, server)?);
            }
        }
        Ok(Self { servers })
    }

    /// Writes it in the same format, readable by Claude Code too.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let servers: Map<String, Value> = self
            .servers
            .iter()
            .map(|(name, s)| (name.clone(), s.to_json()))
            .collect();
        let text = serde_json::to_string_pretty(&json!({"mcpServers": servers}))
            .map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, text + "\n").map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Server names become part of tool names: letters, digits, `-` and `_`.
pub fn check_name(name: &str) -> Result<(), String> {
    let fine = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if fine {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a valid MCP server name: use up to 32 letters, digits, - and _"
        ))
    }
}

/// `${VAR}` replaced from `env`; a missing variable is an error, so a
/// server never starts with a blank key.
fn expand(text: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find('}')
            .ok_or_else(|| format!("unclosed `${{` in `{text}`"))?;
        let var = &rest[start + 2..start + end];
        let (name, default) = match var.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (var, None),
        };
        match env(name).or_else(|| default.map(str::to_owned)) {
            Some(value) => out.push_str(&value),
            None => return Err(format!("${name} is not set")),
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A way to send JSON-RPC messages to a server.
trait Transport: Send {
    /// Sends a request and waits for the answer with the same id.
    fn request(&mut self, message: Value) -> Result<Value, String>;
    /// Sends a notification, which has no answer.
    fn notify(&mut self, message: Value) -> Result<(), String>;
}

/// A local program over standard input and output, one message per line.
struct StdioTransport {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl StdioTransport {
    fn start(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Path,
    ) -> Result<Self, String> {
        let mut child = Command::new(command)
            .args(args)
            .envs(env)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start `{command}`: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        Ok(Self {
            child,
            stdin,
            lines: read_lines(stdout),
        })
    }
}

/// Lines from `from`, read on a thread so that waiting can time out.
fn read_lines(from: impl Read + Send + 'static) -> Receiver<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(from).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

impl Transport for StdioTransport {
    fn request(&mut self, message: Value) -> Result<Value, String> {
        let id = message["id"].clone();
        self.notify(message)?;
        loop {
            let line = match self.lines.recv_timeout(TIMEOUT) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => return Err("the server did not answer".into()),
                Err(RecvTimeoutError::Disconnected) => return Err("the server stopped".into()),
            };
            let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                continue; // Not a message: a stray log line.
            };
            if reply["id"] == id && reply.get("method").is_none() {
                return Ok(reply);
            }
            if let Some(answer) = answer_server_request(&reply) {
                self.notify(answer)?;
            }
        }
    }

    fn notify(&mut self, message: Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("cannot write to the server: {e}"))
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Answers requests the server sends us: `ping`, and nothing else.
fn answer_server_request(message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let method = message["method"].as_str()?;
    Some(if method == "ping" {
        json!({"jsonrpc": "2.0", "id": id, "result": {}})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not supported"}})
    })
}

/// A remote server over Streamable HTTP: each message is a POST, answered
/// with JSON or with a stream of server-sent events.
struct HttpTransport {
    url: String,
    headers: BTreeMap<String, String>,
    session: Option<String>,
    agent: ureq::Agent,
}

impl HttpTransport {
    fn post(&mut self, message: &Value) -> Result<Option<Value>, String> {
        let mut request = self
            .agent
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("mcp-protocol-version", PROTOCOL_VERSION);
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(session) = &self.session {
            request = request.header("mcp-session-id", session);
        }
        let mut response = request
            .send(message.to_string().as_bytes())
            .map_err(|e| format!("{}: {e}", self.url))?;
        if let Some(session) = response.headers().get("mcp-session-id") {
            self.session = session.to_str().ok().map(str::to_owned);
        }
        let events = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("text/event-stream"));
        let mut body = String::new();
        response
            .body_mut()
            .as_reader()
            .take(16 * 1024 * 1024)
            .read_to_string(&mut body)
            .map_err(|e| format!("{}: {e}", self.url))?;
        if body.trim().is_empty() {
            return Ok(None);
        }
        let id = &message["id"];
        if !events {
            return serde_json::from_str(&body)
                .map(Some)
                .map_err(|e| format!("not JSON from {}: {e}", self.url));
        }
        // Server-sent events: `data:` lines; the answer is the one with our id.
        for event in body.split("\n\n") {
            let data: String = event
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(str::trim_start)
                .collect::<Vec<_>>()
                .join("\n");
            if let Ok(reply) = serde_json::from_str::<Value>(&data)
                && &reply["id"] == id
                && reply.get("method").is_none()
            {
                return Ok(Some(reply));
            }
        }
        Err(format!("no answer in the event stream from {}", self.url))
    }
}

impl Transport for HttpTransport {
    fn request(&mut self, message: Value) -> Result<Value, String> {
        self.post(&message)?
            .ok_or_else(|| format!("empty answer from {}", self.url))
    }

    fn notify(&mut self, message: Value) -> Result<(), String> {
        self.post(&message).map(|_| ())
    }
}

/// A connected server and the tools it offers.
pub struct McpServer {
    name: String,
    transport: Mutex<Box<dyn Transport>>,
    next_id: Mutex<u64>,
    tools: Vec<Value>,
}

impl McpServer {
    /// Starts or reaches the server, says hello and lists its tools. `cwd`
    /// is where a local program runs (the agent's workspace).
    pub fn connect(name: &str, config: &ServerConfig, cwd: &Path) -> Result<Arc<Self>, String> {
        let env = |var: &str| std::env::var(var).ok();
        let transport: Box<dyn Transport> = match config {
            ServerConfig::Stdio {
                command,
                args,
                env: vars,
            } => {
                let vars = vars
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), expand(v, &env)?)))
                    .collect::<Result<BTreeMap<_, _>, String>>()?;
                let args = args
                    .iter()
                    .map(|a| expand(a, &env))
                    .collect::<Result<Vec<_>, _>>()?;
                Box::new(StdioTransport::start(command, &args, &vars, cwd)?)
            }
            ServerConfig::Http { url, headers } => Box::new(HttpTransport {
                url: expand(url, &env)?,
                headers: headers
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), expand(v, &env)?)))
                    .collect::<Result<_, String>>()?,
                session: None,
                agent: ureq::Agent::config_builder()
                    .timeout_global(Some(TIMEOUT))
                    .http_status_as_error(true)
                    .build()
                    .into(),
            }),
        };
        Self::start(name, transport)
    }

    fn start(name: &str, transport: Box<dyn Transport>) -> Result<Arc<Self>, String> {
        let mut server = Self {
            name: name.to_owned(),
            transport: Mutex::new(transport),
            next_id: Mutex::new(0),
            tools: Vec::new(),
        };
        server.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "habitat", "version": env!("CARGO_PKG_VERSION")},
            }),
        )?;
        server
            .transport
            .lock()
            .map_err(|_| "lock")?
            .notify(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let page = server.request("tools/list", params)?;
            if let Some(tools) = page["tools"].as_array() {
                server.tools.extend(tools.iter().cloned());
            }
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(Arc::new(server))
    }

    fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = {
            let mut next = self.next_id.lock().map_err(|_| "lock")?;
            *next += 1;
            *next
        };
        let reply = self.transport.lock().map_err(|_| "lock")?.request(json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))?;
        if let Some(error) = reply.get("error") {
            return Err(format!(
                "MCP server `{}`: {}",
                self.name,
                error["message"].as_str().unwrap_or("error")
            ));
        }
        Ok(reply["result"].clone())
    }

    /// The tools it offers, as raw MCP tool descriptions.
    pub fn tool_list(&self) -> &[Value] {
        &self.tools
    }

    /// Its tools, for an agent.
    pub fn tools(self: &Arc<Self>) -> Vec<Box<dyn Tool>> {
        self.tools
            .iter()
            .filter_map(|t| {
                let name = t["name"].as_str()?.to_owned();
                Some(Box::new(McpTool {
                    server: Arc::clone(self),
                    name,
                    description: t["description"].as_str().unwrap_or("").to_owned(),
                    schema: t
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                    read_only: t["annotations"]["readOnlyHint"].as_bool() == Some(true),
                }) as Box<dyn Tool>)
            })
            .collect()
    }

    /// Calls a tool and turns its result into text for the model.
    fn call(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        let result = self.request("tools/call", json!({"name": tool, "arguments": arguments}))?;
        let mut text = String::new();
        for part in result["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("text") => text.push_str(part["text"].as_str().unwrap_or("")),
                Some("resource") => {
                    text.push_str(part["resource"]["text"].as_str().unwrap_or("[resource]"))
                }
                Some("resource_link") => {
                    text.push_str(&format!("[link: {}]", part["uri"].as_str().unwrap_or("")))
                }
                Some(other) => text.push_str(&format!("[{other} omitted]")),
                None => {}
            }
            text.push('\n');
        }
        let text = cut(text.trim_end());
        if result["isError"].as_bool() == Some(true) {
            return Err(text);
        }
        let mut out = json!({"content": text});
        if let Some(structured) = result.get("structuredContent") {
            out["structured"] = structured.clone();
        }
        Ok(out)
    }
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_CONTENT_CHARS) {
        Some((at, _)) => format!("{}\n[cut at {MAX_CONTENT_CHARS} characters]", &text[..at]),
        None => text.to_owned(),
    }
}

/// `mcp.SERVER.TOOL`, with characters providers reject replaced.
pub fn tool_name(server: &str, tool: &str) -> String {
    let tool: String = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("mcp.{server}.{tool}")
}

/// One tool of an MCP server.
struct McpTool {
    server: Arc<McpServer>,
    name: String,
    description: String,
    schema: Value,
    read_only: bool,
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: tool_name(&self.server.name, &self.name),
            description: format!("[MCP server `{}`] {}", self.server.name, self.description),
            input_schema: self.schema.clone(),
        }
    }

    fn effect(&self) -> Effect {
        if self.read_only {
            Effect::Read
        } else {
            Effect::External
        }
    }

    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String> {
        if ctx.resumed && !self.read_only {
            return Err(format!(
                "this call to `{}` was interrupted before its result was recorded, so it may \
                 or may not have happened. Check before calling it again.",
                self.name
            ));
        }
        self.server.call(&self.name, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server in memory: answers each request with `answer`.
    struct Fake {
        answer: Box<dyn FnMut(&Value) -> Value + Send>,
        seen: Arc<Mutex<Vec<Value>>>,
    }

    impl Transport for Fake {
        fn request(&mut self, message: Value) -> Result<Value, String> {
            self.seen.lock().unwrap().push(message.clone());
            let result = (self.answer)(&message);
            Ok(json!({"jsonrpc": "2.0", "id": message["id"], "result": result}))
        }
        fn notify(&mut self, message: Value) -> Result<(), String> {
            self.seen.lock().unwrap().push(message);
            Ok(())
        }
    }

    fn fake() -> (Arc<McpServer>, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let transport = Fake {
            seen: Arc::clone(&seen),
            answer: Box::new(|m| match m["method"].as_str().unwrap() {
                "initialize" => {
                    json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}}})
                }
                "tools/list" if m["params"]["cursor"].is_null() => json!({
                    "tools": [{"name": "search", "description": "Find issues",
                               "inputSchema": {"type": "object"},
                               "annotations": {"readOnlyHint": true}}],
                    "nextCursor": "2",
                }),
                "tools/list" => {
                    json!({"tools": [{"name": "create.issue", "description": "Open an issue"}]})
                }
                "tools/call" if m["params"]["name"] == "search" => {
                    json!({"content": [{"type": "text", "text": "3 issues"}, {"type": "image", "data": "..."}]})
                }
                _ => {
                    json!({"content": [{"type": "text", "text": "no permission"}], "isError": true})
                }
            }),
        };
        (
            McpServer::start("github", Box::new(transport)).unwrap(),
            seen,
        )
    }

    fn ctx(resumed: bool) -> StepContext {
        StepContext {
            step: 1,
            idempotency_key: "k".into(),
            resumed,
        }
    }

    #[test]
    fn tools_from_every_page_become_agent_tools() {
        let (server, seen) = fake();
        let methods: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|m| m["method"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/list"
            ]
        );
        let tools = server.tools();
        let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        assert_eq!(names, ["mcp.github.search", "mcp.github.create_issue"]);
        assert_eq!(tools[0].effect(), Effect::Read);
        assert_eq!(tools[1].effect(), Effect::External, "not marked read-only");
        assert!(tools[1].spec().description.contains("github"));
    }

    #[test]
    fn calls_return_text_and_errors_reach_the_model() {
        let (server, _) = fake();
        let tools = server.tools();
        let found = tools[0].call(&ctx(false), &json!({"q": "bug"})).unwrap();
        assert_eq!(found["content"], "3 issues\n[image omitted]");
        let refused = tools[1].call(&ctx(false), &json!({})).unwrap_err();
        assert_eq!(refused, "no permission");
        let interrupted = tools[1].call(&ctx(true), &json!({})).unwrap_err();
        assert!(interrupted.contains("may or may not have happened"));
        assert!(
            tools[0].call(&ctx(true), &json!({})).is_ok(),
            "reads run again"
        );
    }

    #[test]
    fn claude_code_config_files_are_read_and_written() {
        let config = McpConfig::parse(
            r#"{"mcpServers": {
                "fs": {"command": "npx", "args": ["-y", "server-fs", "."], "env": {"KEY": "${TOKEN}"}},
                "gh": {"type": "http", "url": "https://api.example.com/mcp",
                       "headers": {"Authorization": "Bearer ${GH}"}}
            }}"#,
        )
        .unwrap();
        assert_eq!(config.servers["fs"].describe(), "npx -y server-fs .");
        assert!(matches!(config.servers["gh"], ServerConfig::Http { .. }));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        config.save(&path).unwrap();
        assert_eq!(McpConfig::load(&path).unwrap(), config);
        assert_eq!(
            McpConfig::load(&dir.path().join("none")).unwrap(),
            McpConfig::default()
        );
        assert!(McpConfig::parse(r#"{"mcpServers": {"bad name": {"command": "x"}}}"#).is_err());
        assert!(
            McpConfig::parse(r#"{"mcpServers": {"old": {"type": "sse", "url": "http://x"}}}"#)
                .unwrap_err()
                .contains("Streamable HTTP")
        );
    }

    #[test]
    fn variables_are_filled_from_the_environment() {
        let env = |name: &str| (name == "TOKEN").then(|| "abc".to_owned());
        assert_eq!(expand("Bearer ${TOKEN}", &env).unwrap(), "Bearer abc");
        assert_eq!(expand("${MISSING:-none}", &env).unwrap(), "none");
        assert!(expand("${MISSING}", &env).unwrap_err().contains("MISSING"));
        assert_eq!(expand("plain", &env).unwrap(), "plain");
    }

    #[test]
    fn a_real_program_over_stdio() {
        // A tiny server in the shell that answers initialize and tools/list.
        if cfg!(windows) {
            return;
        }
        let script = r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{}}}" ;;
    *'"tools/list"'*) echo 'not json, a log line'; echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"tools\":[{\"name\":\"echo\"}]}}" ;;
    *'"tools/call"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}" ;;
  esac
done"#;
        let dir = tempfile::tempdir().unwrap();
        let config = ServerConfig::Stdio {
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: BTreeMap::new(),
        };
        let server = McpServer::connect("local", &config, dir.path()).unwrap();
        let tools = server.tools();
        assert_eq!(tools[0].spec().name, "mcp.local.echo");
        assert_eq!(
            tools[0].call(&ctx(false), &json!({})).unwrap()["content"],
            "hi"
        );
    }
}
