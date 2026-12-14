//! Built-in tools an agent can use.
//!
//! Each tool declares its [`Effect`], which decides how an interrupted call is
//! resumed (see the crate docs). Tools never fail the run: an error becomes a
//! result the model can read (`{"error": "..."}`), so the model can recover.
//!
//! | Tool | Effect | What it does |
//! | --- | --- | --- |
//! | `web.fetch` | Read | GET a web page and return its text, with links |
//! | `file.read` | Read | Read a file from the agent's workspace |
//! | `file.write` | External | Write a file in the agent's workspace |
//! | `finish` | Read | Declare the goal met (handled by the agent loop) |
//!
//! Tools that reach the owner's computer (`shell`, `browser.show`) are in
//! [`crate::host_tools`].

use crate::host_tools::HostAccess;
use crate::{Effect, StepContext};
use habitat_broker::EgressPolicy;
use habitat_minds::ToolSpec;
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Name of the tool that ends the run.
pub const FINISH: &str = "finish";

/// Name of the tool that puts the agent to sleep.
pub const SLEEP: &str = "sleep";

/// Name of the tool with which an agent sleeps until its children end. It
/// returns `waiting_for` (names), `any` and `until`; the loop then ends the
/// run with the agent asleep, as with `sleep`. Agents that may spawn get it.
pub const WAIT: &str = "agent.wait";

/// Most characters of a page or file returned to the model.
pub const MAX_CONTENT_CHARS: usize = 20_000;

/// Something the agent can do.
pub trait Tool {
    /// Name, description and input schema shown to the model.
    fn spec(&self) -> ToolSpec;
    /// How an interrupted call is resumed.
    fn effect(&self) -> Effect;
    /// Runs the tool. An `Err` is shown to the model as an error result.
    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String>;
}

/// The built-in tools, working in `workspace`.
pub fn builtin(workspace: &Path, egress: Option<EgressPolicy>) -> Vec<Box<dyn Tool>> {
    builtin_with(workspace, egress, None)
}

/// The built-in tools; with `host`, file tools also reach folders the owner
/// granted on this machine.
pub fn builtin_with(
    workspace: &Path,
    egress: Option<EgressPolicy>,
    host: Option<HostAccess>,
) -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(WebFetch { egress }),
        Box::new(FileRead {
            workspace: workspace.to_owned(),
            host: host.clone(),
        }),
        Box::new(FileWrite {
            workspace: workspace.to_owned(),
            host,
        }),
    ]
}

/// The `finish` tool's spec. The agent loop handles it.
pub fn finish_spec() -> ToolSpec {
    ToolSpec {
        name: FINISH.into(),
        description: "Call this once the goal's done condition is met. Explain how it was met; \
                      the run stops after this call."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "summary": {"type": "string", "description": "What was done and how the done condition is met."}
            },
            "required": ["summary"]
        }),
    }
}

/// The `sleep` tool's spec. The agent loop handles it.
pub fn sleep_spec() -> ToolSpec {
    ToolSpec {
        name: SLEEP.into(),
        description:
            "Sleep until a time, holding no machine. The run ends now and continues after \
                      that time with everything you did so far. Use it to wait for something that \
                      happens later. `until`: a time such as 2026-12-05T08:00:00Z, a date, or a \
                      duration such as 2h, 3d or 1w."
                .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "until": {"type": "string"},
                "reason": {"type": "string", "description": "What you are waiting for."}
            },
            "required": ["until"]
        }),
    }
}

/// `web.fetch`: GET a page over HTTP(S) and return its text.
pub struct WebFetch {
    /// Hosts the agent may reach. `None` allows any host.
    pub egress: Option<EgressPolicy>,
}

impl Tool for WebFetch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web.fetch".into(),
            description:
                "Fetch a web page with HTTP GET and return its readable text. HTML tags are \
                 removed and links are kept as `text (url)`, so you can follow them. Long pages \
                 are cut at 20,000 characters."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"url": {"type": "string", "description": "An http:// or https:// URL."}},
                "required": ["url"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let url = input["url"].as_str().ok_or("`url` is required")?.trim();
        let host = check_url(url)?;
        if let Some(policy) = &self.egress
            && !policy.permits(&host)
        {
            return Err(format!("{host} is not in this agent's allowed domains"));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        let mut response = agent
            .get(url)
            .header(
                "user-agent",
                "HabitatAI/0.0 (+https://github.com/habitat-ai-labs/habitat)",
            )
            .call()
            .map_err(|e| fetch_error(url, &host, &e.to_string()))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let mut raw = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(2_000_000)
            .read_to_end(&mut raw)
            .map_err(|e| format!("cannot read {url}: {e}"))?;
        let body = String::from_utf8_lossy(&raw);
        let text = if content_type.contains("html") || body.trim_start().starts_with('<') {
            html_to_text(&body, Some(url))
        } else {
            body.into_owned()
        };
        let (content, truncated) = cut(&text, MAX_CONTENT_CHARS);
        Ok(json!({"url": url, "status": status, "content": content, "truncated": truncated}))
    }
}

/// `file.read`: read a text file from the workspace.
pub struct FileRead {
    /// The agent's workspace.
    pub workspace: PathBuf,
    /// Grants for absolute paths outside it, on the host.
    pub host: Option<HostAccess>,
}

impl Tool for FileRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "file.read".into(),
            description: "Read a text file. Paths are relative to your workspace, or absolute \
                 inside a folder the owner granted you."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let rel = input["path"].as_str().ok_or("`path` is required")?;
        let path = place(&self.workspace, self.host.as_ref(), rel, false)?;
        let text = fs::read_to_string(&path).map_err(|e| format!("cannot read {rel}: {e}"))?;
        let (content, truncated) = cut(&text, MAX_CONTENT_CHARS);
        Ok(json!({"path": rel, "content": content, "truncated": truncated}))
    }
}

/// `file.write`: write a text file in the workspace.
pub struct FileWrite {
    /// The agent's workspace.
    pub workspace: PathBuf,
    /// Grants for absolute paths outside it, on the host.
    pub host: Option<HostAccess>,
}

impl Tool for FileWrite {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "file.write".into(),
            description: format!(
                "Write a text file, replacing it if it exists, or adding to its end with \
                 `append`: write long files in several calls. Paths are relative to your \
                 workspace, or absolute inside a folder the owner granted you for writing.{}",
                granted_folders(self.host.as_ref())
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                    "append": {"type": "boolean", "description": "Add to the end instead of replacing"}
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        // Writing the same content twice gives the same file, so a resumed
        // write is safe to repeat (an append is not; see `call`). It is
        // still an effect outside the log.
        Effect::External
    }

    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String> {
        let rel = input["path"].as_str().ok_or("`path` is required")?;
        let content = input["content"].as_str().ok_or("`content` is required")?;
        let append = input["append"].as_bool() == Some(true);
        let path = place(&self.workspace, self.host.as_ref(), rel, true)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        if append {
            if ctx.resumed {
                return Err(format!(
                    "this append to {rel} was interrupted before its result was recorded, so \
                     it may or may not have been added. Read the file before writing again."
                ));
            }
            use std::io::Write;
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .and_then(|mut f| f.write_all(content.as_bytes()))
                .map_err(|e| format!("cannot write {rel}: {e}"))?;
        } else {
            fs::write(&path, content).map_err(|e| format!("cannot write {rel}: {e}"))?;
        }
        let total = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Ok(json!({"path": rel, "bytes": content.len(), "file_bytes": total}))
    }
}

/// " Granted folders: ..." for tool descriptions, or nothing.
fn granted_folders(host: Option<&HostAccess>) -> String {
    let folders = host.map(HostAccess::folders).unwrap_or_default();
    if folders.is_empty() {
        String::new()
    } else {
        format!(" Granted folders: {}.", folders.join("; "))
    }
}

/// Where a file tool may act: inside the workspace, or at an absolute path
/// the owner granted (re-checked on every call).
fn place(
    workspace: &Path,
    host: Option<&HostAccess>,
    path: &str,
    write: bool,
) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if !p.is_absolute() {
        return inside(workspace, path);
    }
    match host {
        Some(access) if access.allows_path(p, write) => Ok(p.to_owned()),
        Some(_) => Err(format!(
            "not allowed: `{path}` is outside your workspace and not in a folder granted for {}",
            if write { "writing" } else { "reading" }
        )),
        None => inside(workspace, path),
    }
}

/// Resolves `rel` inside `root`, refusing absolute paths and `..`.
fn inside(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel.is_empty()
        || !rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!(
            "`{rel}` must be a relative path inside the workspace, without `..`"
        ));
    }
    Ok(root.join(rel_path))
}

/// The host of `url`, or why it is not a URL `web.fetch` can use, said so a
/// model can fix it.
pub(crate) fn check_url(url: &str) -> Result<String, String> {
    if url.is_empty() {
        return Err("`url` is empty".into());
    }
    if !url.contains("://") {
        let looks_like_host = url
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|h| h.contains('.') && !h.contains(' '));
        return Err(if looks_like_host {
            format!("`{url}` has no scheme: write `https://{url}`")
        } else {
            format!("`{url}` is not a URL: write it like `https://example.com/page`")
        });
    }
    let Some(host) = host_of(url) else {
        let scheme = url.split("://").next().unwrap_or("");
        return Err(
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                format!("`{url}` has no host: write it like `https://example.com/page`")
            } else {
                format!("`{scheme}://` URLs are not fetched; only http:// and https:// are")
            },
        );
    };
    if let Some(bad) = url.chars().find(|c| c.is_whitespace() || c.is_control()) {
        let what = if bad == ' ' {
            "a space".to_owned()
        } else {
            format!("{bad:?}")
        };
        return Err(format!(
            "`{url}` has {what} in it; encode spaces as %20 and remove line breaks"
        ));
    }
    let valid_host = host.starts_with('[')
        || host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || !c.is_ascii());
    if !valid_host || host.starts_with('.') || host.ends_with("..") {
        return Err(format!("`{host}` in `{url}` is not a valid host name"));
    }
    Ok(host)
}

/// A failed request in words a model can act on, with the original reason.
fn fetch_error(url: &str, host: &str, reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    let hint = if lower.contains("dns") || lower.contains("resolve") || lower.contains("lookup") {
        format!("{host} was not found: check the spelling, or the site may not exist")
    } else if lower.contains("timeout") || lower.contains("timed out") {
        format!("{host} did not answer within 30 seconds; try again later")
    } else if lower.contains("refused") {
        format!("{host} refused the connection")
    } else if lower.contains("certificate") || lower.contains("tls") {
        format!("{host} has a TLS (https) problem")
    } else {
        format!("cannot fetch {url}")
    };
    format!("{hint} ({reason})")
}

pub(crate) fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    let host = match hostport.strip_prefix('[') {
        // An IPv6 address: `[::1]:8080`.
        Some(v6) => format!("[{}]", v6.split(']').next()?),
        None => hostport.split(':').next()?.to_owned(),
    };
    (!host.is_empty() && host != "[]").then(|| host.to_ascii_lowercase())
}

pub(crate) fn cut(text: &str, max: usize) -> (String, bool) {
    if text.chars().count() > max {
        (text.chars().take(max).collect(), true)
    } else {
        (text.to_owned(), false)
    }
}

/// Very small HTML-to-text: drops scripts, styles and tags, keeps links as
/// `text (url)` (resolved against `base`), decodes a few entities and
/// collapses blank space. Good enough for a model to read and follow links.
pub fn html_to_text(html: &str, base: Option<&str>) -> String {
    let mut out = String::with_capacity(html.len() / 3);
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut link: Option<(String, usize)> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            for skip in ["script", "style", "noscript", "svg"] {
                if lower[i + 1..].starts_with(skip) {
                    let close = format!("</{skip}");
                    i = lower[i..].find(&close).map_or(bytes.len(), |p| i + p);
                    break;
                }
            }
            let end = lower[i..].find('>').map_or(bytes.len(), |p| i + p + 1);
            let tag = &lower[i..end];
            if tag.starts_with("<a ") || tag.starts_with("<a\n") {
                link = attribute(&html[i..end], "href")
                    .and_then(|href| resolve(base, &decode(&href)))
                    .map(|url| (url, out.len()));
            } else if tag.starts_with("</a")
                && let Some((url, start)) = link.take()
            {
                let text = out[start..].trim();
                if !text.is_empty() && text != url {
                    out.push_str(&format!(" ({url})"));
                }
            }
            if [
                "<br", "<p", "</p", "<div", "</div", "<li", "<tr", "<h1", "<h2", "<h3", "</h",
            ]
            .iter()
            .any(|t| tag.starts_with(t))
            {
                out.push('\n');
            } else if !tag.starts_with("<a") && !tag.starts_with("</a") {
                out.push(' ');
            }
            i = end;
        } else {
            let next = lower[i..].find('<').map_or(bytes.len(), |p| i + p);
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    let decoded = decode(&out);
    let mut lines = Vec::new();
    for line in decoded.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !line.is_empty() {
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn decode(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

/// The value of `name="..."` (or single-quoted, or bare) inside a tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(name) {
        let start = from + pos;
        from = start + name.len();
        let before_ok = start > 0 && lower.as_bytes()[start - 1].is_ascii_whitespace();
        let rest = lower[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let offset = tag.len() - rest.len() + 1;
        let value = tag[offset..].trim_start();
        return Some(match value.chars().next()? {
            q @ ('"' | '\'') => value[1..].split(q).next()?.to_owned(),
            _ => value
                .split(|c: char| c.is_whitespace() || c == '>')
                .next()?
                .to_owned(),
        });
    }
    None
}

/// Resolves `href` against the page URL. Returns `None` for links a model
/// cannot follow with `web.fetch` (anchors, `javascript:`, `mailto:`, ...).
fn resolve(base: Option<&str>, href: &str) -> Option<String> {
    let href = href.trim();
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_owned());
    }
    if href.is_empty() || href.starts_with('#') || href.contains(':') && !href.starts_with('/') {
        return None;
    }
    let base = base?;
    let (scheme, rest) = base.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let origin = format!("{scheme}://{authority}");
    if let Some(stripped) = href.strip_prefix("//") {
        return Some(format!("{scheme}://{stripped}"));
    }
    if href.starts_with('/') {
        return Some(format!("{origin}{href}"));
    }
    let path = rest[authority.len()..]
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let dir = path.rfind('/').map_or("/", |p| &path[..=p]);
    let dir = if dir.is_empty() { "/" } else { dir };
    Some(format!("{origin}{dir}{href}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> StepContext {
        StepContext {
            step: 1,
            idempotency_key: "k".into(),
            resumed: false,
        }
    }

    #[test]
    fn files_stay_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let write = FileWrite {
            host: None,
            workspace: dir.path().into(),
        };
        let read = FileRead {
            host: None,
            workspace: dir.path().into(),
        };
        write
            .call(&ctx(), &json!({"path": "out/report.md", "content": "hi"}))
            .unwrap();
        let got = read
            .call(&ctx(), &json!({"path": "out/report.md"}))
            .unwrap();
        assert_eq!(got["content"], "hi");
        for bad in ["../x", "/etc/passwd", "a/../../b", ""] {
            assert!(read.call(&ctx(), &json!({"path": bad})).is_err(), "{bad}");
        }
    }

    #[test]
    fn long_files_are_written_in_parts() {
        let dir = tempfile::tempdir().unwrap();
        let write = FileWrite {
            host: None,
            workspace: dir.path().into(),
        };
        write
            .call(&ctx(), &json!({"path": "r.html", "content": "<p>"}))
            .unwrap();
        let out = write
            .call(
                &ctx(),
                &json!({"path": "r.html", "content": "hi</p>", "append": true}),
            )
            .unwrap();
        assert_eq!(out["file_bytes"], 9);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("r.html")).unwrap(),
            "<p>hi</p>"
        );
        let resumed = StepContext {
            resumed: true,
            ..ctx()
        };
        assert!(
            write
                .call(
                    &resumed,
                    &json!({"path": "r.html", "content": "x", "append": true})
                )
                .is_err(),
            "an interrupted append is not repeated blindly"
        );
        assert!(
            write
                .call(&resumed, &json!({"path": "r.html", "content": "x"}))
                .is_ok(),
            "a full write is safe to repeat"
        );
    }

    #[test]
    fn web_fetch_checks_scheme_and_allowed_domains() {
        let tool = WebFetch {
            egress: Some(EgressPolicy::allow(["example.com"])),
        };
        let err = tool
            .call(&ctx(), &json!({"url": "file:///etc/passwd"}))
            .unwrap_err();
        assert!(err.contains("http"));
        let err = tool
            .call(&ctx(), &json!({"url": "https://evil.test/x"}))
            .unwrap_err();
        assert!(err.contains("not in this agent's allowed domains"));
        assert_eq!(
            host_of("https://user@Api.Example.com:8443/p?q").as_deref(),
            Some("api.example.com")
        );
    }

    #[test]
    fn bad_urls_are_explained() {
        let err = |url: &str| check_url(url).unwrap_err();
        assert!(
            err("api.open-meteo.com/v1/forecast").contains("write `https://api.open-meteo.com")
        );
        assert!(err("weather in Madrid").contains("is not a URL"));
        assert!(err("https://").contains("has no host"));
        assert!(err("ftp://example.com/a").contains("only http:// and https://"));
        assert!(err("https://example.com/a b").contains("a space"));
        assert!(err("https://exa mple.com/").contains("a space"));
        assert!(err("https://exa_mple!.com/").contains("not a valid host name"));
        assert!(err("").contains("empty"));
        assert_eq!(
            check_url("https://api.open-meteo.com/v1/forecast?latitude=1&daily=a,b").unwrap(),
            "api.open-meteo.com"
        );
        assert_eq!(check_url("http://[::1]:8080/").unwrap(), "[::1]");
        assert!(
            fetch_error(
                "https://nope.invalid/",
                "nope.invalid",
                "io: failed to lookup address"
            )
            .starts_with("nope.invalid was not found")
        );
    }

    #[test]
    fn html_becomes_readable_text() {
        let html = "<html><head><style>p{}</style><script>alert(1)</script></head>\
                    <body><h1>Prices</h1><p>Acme &amp; Co: <b>$107</b></p></body></html>";
        assert_eq!(html_to_text(html, None), "Prices\nAcme & Co: $107");
    }

    #[test]
    fn links_are_kept_and_resolved() {
        let html = r##"<tr><td><span class="titleline"><a href="https://github.com/x/y">Memtest86 v9.10</a></span>
            <a href="item?id=42">185&nbsp;comments</a> <a href='/user?id=bob'>bob</a>
            <a href="//cdn.example.com/a.js">cdn</a> <a href="#top">top</a>
            <a href="javascript:void(0)">hide</a> <a href="mailto:a@b.c">mail</a>
            <a href="https://x.test/?a=1&amp;b=2">https://x.test/?a=1&b=2</a></td></tr>"##;
        let text = html_to_text(html, Some("https://news.ycombinator.com/news?p=1"));
        assert!(
            text.contains("Memtest86 v9.10 (https://github.com/x/y)"),
            "{text}"
        );
        assert!(
            text.contains("185 comments (https://news.ycombinator.com/item?id=42)"),
            "{text}"
        );
        assert!(
            text.contains("bob (https://news.ycombinator.com/user?id=bob)"),
            "{text}"
        );
        assert!(
            text.contains("cdn (https://cdn.example.com/a.js)"),
            "{text}"
        );
        for unfollowable in ["#top", "javascript", "mailto"] {
            assert!(!text.contains(unfollowable), "{text}");
        }
        assert!(text.contains("top") && text.contains("hide") && text.contains("mail"));
        assert!(
            !text.contains("(https://x.test/?a=1&b=2)"),
            "a link whose text is its url is not repeated"
        );
        assert_eq!(
            resolve(Some("https://a.com/docs/guide/intro.html"), "setup.html").as_deref(),
            Some("https://a.com/docs/guide/setup.html")
        );
        assert_eq!(
            resolve(Some("https://a.com"), "x").as_deref(),
            Some("https://a.com/x")
        );
    }
}
