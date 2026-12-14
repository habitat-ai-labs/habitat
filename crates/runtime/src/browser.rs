//! Browser tools: a real browser the agent drives, whichever one it is.
//!
//! The browser is pluggable. Habitat speaks CDP to it, so the same tools
//! work with:
//!
//! - **Lightpanda inside the agent's VM** (`browser: lightpanda`): light,
//!   runs JavaScript, reaches the web only through the broker;
//! - **any CDP endpoint** (`browser: cdp:wss://...`): a hosted browser such
//!   as Kernel or Browserbase, or a Chromium you run yourself. Its address
//!   may carry a secret placeholder, filled in by Habitat; the agent never
//!   sees it.
//!
//! | Tool | Effect | What it does |
//! | --- | --- | --- |
//! | `browser.navigate` | Read | Open a URL, wait for it, return its text and links |
//! | `browser.read` | Read | The current page's text and links |
//! | `browser.click` | External | Click an element, by CSS selector or visible text |
//! | `browser.type` | External | Type into a field, and optionally submit its form |
//!
//! The browser starts on the first call and lives for the run.

use crate::tools::{MAX_CONTENT_CHARS, Tool, cut, html_to_text};
use crate::{Effect, StepContext};
use habitat_bodies::VmBody;
use habitat_bodies::cdp::{Cdp, CdpError};
use habitat_broker::EgressPolicy;
use habitat_minds::ToolSpec;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where the browser runs.
pub enum BrowserSource {
    /// Lightpanda inside the agent's VM.
    Vm(Arc<VmBody>),
    /// A CDP WebSocket endpoint, secrets already filled in. With `proxy`,
    /// the connection goes through the broker at that port.
    Remote {
        /// `ws://` or `wss://` address.
        url: String,
        /// Broker port.
        proxy: Option<u16>,
    },
}

impl BrowserSource {
    /// How it is described to the agent.
    pub fn describe(&self) -> &'static str {
        match self {
            BrowserSource::Vm(_) => "Lightpanda, a headless browser in your VM (no screenshots)",
            BrowserSource::Remote { .. } => "a remote browser over CDP",
        }
    }
}

/// One browser for the run, shared by the browser tools.
pub struct Browser {
    source: BrowserSource,
    egress: Option<EgressPolicy>,
    page: Mutex<Option<Cdp>>,
}

const LOAD_WAIT: Duration = Duration::from_secs(20);

impl Browser {
    /// A browser that starts on first use.
    pub fn new(source: BrowserSource, egress: Option<EgressPolicy>) -> Arc<Self> {
        Arc::new(Self {
            source,
            egress,
            page: Mutex::new(None),
        })
    }

    /// The four browser tools, sharing this browser.
    pub fn tools(self: &Arc<Self>) -> Vec<Box<dyn Tool>> {
        vec![
            Box::new(Navigate(Arc::clone(self))),
            Box::new(Read(Arc::clone(self))),
            Box::new(Click(Arc::clone(self))),
            Box::new(Type(Arc::clone(self))),
        ]
    }

    fn connect(&self) -> Result<Cdp, String> {
        let mut cdp = match &self.source {
            BrowserSource::Vm(vm) => {
                vm.start_browser().map_err(|e| e.to_string())?;
                let addr = format!("127.0.0.1:{}", habitat_bodies::vm::BROWSER_PORT);
                let stream = vm.connect_inside(&addr).map_err(|e| e.to_string())?;
                Cdp::connect(&format!("ws://{addr}/"), stream)
            }
            BrowserSource::Remote { url, proxy } => {
                let (host, port) = endpoint(url)?;
                let stream = match proxy {
                    Some(proxy) => through_proxy(*proxy, &host, port)?,
                    None => TcpStream::connect((host.as_str(), port))
                        .map_err(|e| format!("cannot reach {host}:{port}: {e}"))?,
                };
                Cdp::connect(url, stream)
            }
        }
        .map_err(|e| e.to_string())?;
        cdp.open_page().map_err(|e| e.to_string())?;
        Ok(cdp)
    }

    /// Runs `f` on the page, starting the browser if needed. A broken
    /// connection is dropped, so the next call starts again.
    fn with<T>(&self, f: impl FnOnce(&mut Cdp) -> Result<T, CdpError>) -> Result<T, String> {
        let mut page = self.page.lock().unwrap_or_else(|e| e.into_inner());
        if page.is_none() {
            *page = Some(self.connect()?);
        }
        let cdp = page.as_mut().ok_or("no browser")?;
        match f(cdp) {
            Ok(value) => Ok(value),
            Err(e @ CdpError::Connection(_)) => {
                *page = None;
                Err(e.to_string())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn snapshot(cdp: &mut Cdp) -> Result<Value, CdpError> {
        let page = cdp.eval(
            "JSON.stringify({url: location.href, title: document.title, \
             html: document.documentElement ? document.documentElement.outerHTML : ''})",
        )?;
        let page: Value = serde_json::from_str(page.as_str().unwrap_or("{}")).unwrap_or_default();
        let url = page["url"].as_str().unwrap_or("").to_owned();
        let text = html_to_text(page["html"].as_str().unwrap_or(""), Some(&url));
        let (text, truncated) = cut(&text, MAX_CONTENT_CHARS);
        Ok(json!({
            "url": url,
            "title": page["title"],
            "text": text,
            "truncated": truncated,
        }))
    }
}

/// Host and port of a `ws://` or `wss://` URL.
fn endpoint(url: &str) -> Result<(String, u16), String> {
    let (rest, default) = if let Some(r) = url.strip_prefix("wss://") {
        (r, 443)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (r, 80)
    } else {
        return Err("a CDP address starts with ws:// or wss://".into());
    };
    let authority = rest.split(['/', '?']).next().unwrap_or(rest);
    Ok(match authority.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => {
            (host.to_owned(), port.parse().unwrap_or(default))
        }
        _ => (authority.to_owned(), default),
    })
}

/// A tunnel to `host:port` through the broker's proxy (`CONNECT`).
fn through_proxy(proxy: u16, host: &str, port: u16) -> Result<TcpStream, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", proxy)).map_err(|e| e.to_string())?;
    write!(
        stream,
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut status = String::new();
    reader.read_line(&mut status).map_err(|e| e.to_string())?;
    if !status.contains(" 200 ") {
        let mut rest = String::new();
        let _ = std::io::Read::read_to_string(&mut reader, &mut rest);
        return Err(format!(
            "the broker refused {host}: {}",
            rest.lines().last().unwrap_or(status.trim())
        ));
    }
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
    }
    Ok(stream)
}

struct Navigate(Arc<Browser>);
struct Read(Arc<Browser>);
struct Click(Arc<Browser>);
struct Type(Arc<Browser>);

impl Tool for Navigate {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser.navigate".into(),
            description: format!(
                "Open an http(s) URL in your browser ({}), run its JavaScript and return \
                 the page as text with its links. Use it for pages web.fetch cannot read.",
                self.0.source.describe()
            ),
            input_schema: json!({
                "type": "object",
                "properties": {"url": {"type": "string"}},
                "required": ["url"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, input: &Value) -> Result<Value, String> {
        let url = input["url"].as_str().ok_or("`url` is required")?.trim();
        let host = crate::tools::check_url(url)?;
        if let Some(policy) = &self.0.egress
            && !policy.permits(&host)
        {
            return Err(format!("{host} is not in this agent's allowed domains"));
        }
        self.0.with(|cdp| {
            cdp.navigate(url, LOAD_WAIT)?;
            Browser::snapshot(cdp)
        })
    }
}

impl Tool for Read {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser.read".into(),
            description: "Return the current browser page as text with its links, after \
                          clicks or typing changed it."
                .into(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn call(&self, _: &StepContext, _: &Value) -> Result<Value, String> {
        self.0.with(Browser::snapshot)
    }
}

/// Refuses to repeat an action that may already have happened.
fn not_twice(ctx: &StepContext, what: &str) -> Result<(), String> {
    if ctx.resumed {
        return Err(format!(
            "this {what} was interrupted before its result was recorded, so it may or may \
             not have happened. Read the page before trying again."
        ));
    }
    Ok(())
}

impl Tool for Click {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser.click".into(),
            description: "Click an element of the current page, found by CSS `selector` or \
                          by its visible `text` (links, buttons). Returns where the page is \
                          afterwards."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "selector": {"type": "string"},
                    "text": {"type": "string"}
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::External
    }

    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String> {
        not_twice(ctx, "click")?;
        let selector = input["selector"].as_str();
        let text = input["text"].as_str();
        if selector.is_none() && text.is_none() {
            return Err("give a `selector` or a `text`".into());
        }
        let script = format!(
            "(() => {{ const sel = {}; const text = {};
               let el = sel ? document.querySelector(sel) : null;
               if (!el && text) {{
                 const want = text.trim().toLowerCase();
                 el = [...document.querySelectorAll('a, button, input[type=submit], input[type=button], [role=button]')]
                   .find(e => ((e.innerText || e.value || '').trim().toLowerCase()) === want)
                   || [...document.querySelectorAll('a, button, [role=button]')]
                   .find(e => (e.innerText || '').toLowerCase().includes(want));
               }}
               if (!el) return 'not found';
               el.click(); return 'clicked'; }})()",
            serde_json::to_string(&selector).unwrap_or_else(|_| "null".into()),
            serde_json::to_string(&text).unwrap_or_else(|_| "null".into()),
        );
        self.0.with(|cdp| {
            let outcome = cdp.eval(&script)?;
            if outcome.as_str() == Some("not found") {
                return Ok(json!({"clicked": false, "reason": "no matching element"}));
            }
            cdp.settle(LOAD_WAIT)?;
            let page = cdp.eval("JSON.stringify({url: location.href, title: document.title})")?;
            let page: Value =
                serde_json::from_str(page.as_str().unwrap_or("{}")).unwrap_or_default();
            Ok(json!({"clicked": true, "url": page["url"], "title": page["title"]}))
        })
    }
}

impl Tool for Type {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser.type".into(),
            description: "Type `text` into the field matching CSS `selector` on the current \
                          page; with `submit`, submit its form."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "selector": {"type": "string"},
                    "text": {"type": "string"},
                    "submit": {"type": "boolean"}
                },
                "required": ["selector", "text"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::External
    }

    fn call(&self, ctx: &StepContext, input: &Value) -> Result<Value, String> {
        not_twice(ctx, "typing")?;
        let selector = input["selector"].as_str().ok_or("`selector` is required")?;
        let text = input["text"].as_str().ok_or("`text` is required")?;
        let submit = input["submit"].as_bool().unwrap_or(false);
        let script = format!(
            "(() => {{ const el = document.querySelector({});
               if (!el) return 'not found';
               el.focus(); el.value = {};
               el.dispatchEvent(new Event('input', {{bubbles: true}}));
               el.dispatchEvent(new Event('change', {{bubbles: true}}));
               if ({submit} && el.form) {{
                 if (el.form.requestSubmit) el.form.requestSubmit(); else el.form.submit();
               }}
               return 'typed'; }})()",
            serde_json::to_string(selector).unwrap_or_default(),
            serde_json::to_string(text).unwrap_or_default(),
        );
        self.0.with(|cdp| {
            if cdp.eval(&script)?.as_str() == Some("not found") {
                return Ok(json!({"typed": false, "reason": "no element matches the selector"}));
            }
            if submit {
                cdp.settle(LOAD_WAIT)?;
            }
            let page = cdp.eval("JSON.stringify({url: location.href, title: document.title})")?;
            let page: Value =
                serde_json::from_str(page.as_str().unwrap_or("{}")).unwrap_or_default();
            Ok(json!({"typed": true, "url": page["url"], "title": page["title"]}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use tungstenite::Message;

    /// A fake remote browser whose page is a fixed HTML document.
    fn fake_browser() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            while let Ok(Message::Text(text)) = ws.read() {
                let request: Value = serde_json::from_str(text.as_str()).unwrap();
                let expr = request["params"]["expression"].as_str().unwrap_or("");
                let result = match request["method"].as_str().unwrap() {
                    "Target.createTarget" => json!({"targetId": "T"}),
                    "Target.attachToTarget" => json!({"sessionId": "S"}),
                    "Runtime.evaluate" if expr == "document.readyState" => {
                        json!({"result": {"value": "complete"}})
                    }
                    "Runtime.evaluate" if expr.contains("outerHTML") => json!({"result": {"value":
                        json!({"url": "https://shop.test/", "title": "Shop",
                               "html": "<h1>Deals</h1><a href=\"/cart\">Cart</a>"}).to_string()}}),
                    "Runtime.evaluate" if expr.contains("el.click()") => {
                        json!({"result": {"value": "clicked"}})
                    }
                    "Runtime.evaluate" => json!({"result": {"value":
                        json!({"url": "https://shop.test/cart", "title": "Cart"}).to_string()}}),
                    _ => json!({}),
                };
                ws.send(Message::text(
                    json!({"id": request["id"], "result": result}).to_string(),
                ))
                .unwrap();
            }
        });
        port
    }

    fn ctx(resumed: bool) -> StepContext {
        StepContext {
            step: 1,
            idempotency_key: "k".into(),
            resumed,
        }
    }

    #[test]
    fn the_tools_drive_any_cdp_browser() {
        let port = fake_browser();
        let browser = Browser::new(
            BrowserSource::Remote {
                url: format!("ws://127.0.0.1:{port}/"),
                proxy: None,
            },
            Some(EgressPolicy::allow(["shop.test"])),
        );
        let tools = browser.tools();
        let tool = |name: &str| tools.iter().find(|t| t.spec().name == name).unwrap();

        let page = tool("browser.navigate")
            .call(&ctx(false), &json!({"url": "https://shop.test/"}))
            .unwrap();
        assert_eq!(page["title"], "Shop");
        let text = page["text"].as_str().unwrap();
        assert!(
            text.contains("Deals") && text.contains("https://shop.test/cart"),
            "{text}"
        );

        let blocked = tool("browser.navigate")
            .call(&ctx(false), &json!({"url": "https://evil.test/"}))
            .unwrap_err();
        assert!(blocked.contains("allowed domains"), "{blocked}");

        let clicked = tool("browser.click")
            .call(&ctx(false), &json!({"text": "Cart"}))
            .unwrap();
        assert_eq!(clicked["url"], "https://shop.test/cart");
        let again = tool("browser.click")
            .call(&ctx(true), &json!({"text": "Cart"}))
            .unwrap_err();
        assert!(again.contains("may or may not have happened"));
        assert_eq!(tool("browser.navigate").effect(), Effect::Read);
        assert_eq!(tool("browser.type").effect(), Effect::External);
    }

    #[test]
    fn remote_addresses_are_parsed() {
        assert_eq!(
            endpoint("wss://connect.browserbase.com?apiKey=x").unwrap(),
            ("connect.browserbase.com".into(), 443)
        );
        assert_eq!(
            endpoint("ws://127.0.0.1:9222/").unwrap(),
            ("127.0.0.1".into(), 9222)
        );
        assert!(endpoint("http://x").is_err());
    }
}
