use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

#[derive(Parser, Clone)]
#[command(name = "gemini-web-mcp", version, about = "Standalone local Rust CDP + MCP server for Gemini Web")]
struct Cli {
    /// Local loopback CDP port for the isolated Chrome instance
    #[arg(long, env = "GEMINI_CDP_PORT", default_value_t = 9333, global = true)]
    port: u16,

    /// Isolated Chrome user-data-dir (defaults to ~/.hermes/gemini-web-chrome)
    #[arg(long, env = "GEMINI_PROFILE_DIR", global = true)]
    profile_dir: Option<PathBuf>,

    /// Explicit path to Chrome/Chromium executable
    #[arg(long, env = "CHROME_BIN", global = true)]
    chrome_bin: Option<PathBuf>,

    /// Run background browser visibly instead of --headless=new
    #[arg(long, env = "GEMINI_WEB_HEADED", default_value_t = false, global = true)]
    headed: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Clone)]
enum Commands {
    /// Launch visible Chrome on the isolated profile so you can sign into gemini.google.com once
    Login,
    /// Start the background Chrome CDP daemon on 127.0.0.1
    Daemon,
    /// List live model options visible in your Gemini Web model picker
    Models,
    /// Send a prompt from the terminal to verify end-to-end operation
    Chat {
        prompt: String,
        #[arg(short, long, default_value = "carbon")]
        model: String,
        #[arg(long)]
        thinking: Option<String>,
        #[arg(long, default_value_t = false)]
        new_chat: bool,
    },
    /// Run JSON-RPC 2.0 MCP server over stdio for Hermes Agent
    ServeMcp,
}

struct CdpSession {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl CdpSession {
    async fn connect(ws_url: &str) -> Result<Self> {
        let (ws, _) = connect_async(ws_url)
            .await
            .with_context(|| format!("Failed connecting to CDP WebSocket at {}", ws_url))?;
        Ok(Self { ws, next_id: 0 })
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let payload = serde_json::to_string(&json!({
            "id": id,
            "method": method,
            "params": params
        }))?;

        self.ws.send(Message::Text(payload)).await?;

        let fut = async {
            while let Some(msg) = self.ws.next().await {
                match msg? {
                    Message::Text(txt) => {
                        let val: Value = serde_json::from_str(&txt)?;
                        if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                            if let Some(err) = val.get("error") {
                                bail!("CDP {} failed: {}", method, err);
                            }
                            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                    Message::Ping(p) => {
                        self.ws.send(Message::Pong(p)).await?;
                    }
                    Message::Close(_) => bail!("CDP WebSocket closed by browser"),
                    _ => {}
                }
            }
            bail!("CDP WebSocket stream ended unexpectedly")
        };

        timeout(Duration::from_secs(30), fut)
            .await
            .with_context(|| format!("CDP call timed out: {}", method))?
    }

    async fn eval_js(&mut self, expression: &str) -> Result<Value> {
        let res = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
            )
            .await?;

        if let Some(exc) = res.get("exceptionDetails") {
            bail!("JS evaluation exception: {}", exc);
        }
        Ok(res["result"]["value"].clone())
    }
}

struct BrowserController {
    http: Client,
    port: u16,
    profile_dir: PathBuf,
    chrome_bin: PathBuf,
    headed: bool,
    turn_lock: Mutex<()>, 
    last_request: Mutex<Option<Instant>>,
    request_history: Mutex<Vec<Instant>>,
}

impl BrowserController {
    fn new(cli: &Cli) -> Result<Self> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .context("Could not resolve HOME directory")?;

        let profile_dir = cli
            .profile_dir
            .clone()
            .unwrap_or_else(|| home.join(".hermes").join("gemini-web-chrome"));

        std::fs::create_dir_all(&profile_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700))?;
        }

        let chrome_bin = match &cli.chrome_bin {
            Some(p) => p.clone(),
            None => detect_chrome_binary()?,
        };

        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;

        Ok(Self {
            http,
            port: cli.port,
            profile_dir,
            chrome_bin,
            headed: cli.headed,
            turn_lock: Mutex::new(()),
            last_request: Mutex::new(None),
            request_history: Mutex::new(Vec::new()),
        })
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    async fn is_cdp_up(&self) -> bool {
        self.http
            .get(format!("{}/json/version", self.base_url()))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    async fn stop_existing_if_needed(&self) {
        if let Ok(resp) = self.http.get(format!("{}/json/list", self.base_url())).send().await {
            if let Ok(tabs) = resp.json::<Vec<Value>>().await {
                if let Some(ws) = tabs.first().and_then(|t| t["webSocketDebuggerUrl"].as_str()) {
                    if let Ok(mut s) = CdpSession::connect(ws).await {
                        let _ = s.call("Browser.close", json!({})).await;
                        sleep(Duration::from_millis(800)).await;
                    }
                }
            }
        }
    }

    async fn spawn_browser(&self, force_visible: bool) -> Result<()> {
        if !force_visible && self.is_cdp_up().await {
            return Ok(());
        }
        if force_visible && self.is_cdp_up().await {
            self.stop_existing_if_needed().await;
        }

        let mut cmd = Command::new(&self.chrome_bin);
        cmd.arg(format!("--user-data-dir={}", self.profile_dir.display()))
            .arg("--remote-debugging-address=127.0.0.1")
            .arg(format!("--remote-debugging-port={}", self.port))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-blink-features=AutomationControlled")
            .arg("--window-size=1360,920");

        if !force_visible && !self.headed {
            cmd.arg("--headless=new");
        }

        cmd.arg("https://gemini.google.com/app")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let _child = cmd
            .spawn()
            .with_context(|| format!("Failed spawning Chrome at {}", self.chrome_bin.display()))?;

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if self.is_cdp_up().await {
                return Ok(());
            }
            sleep(Duration::from_millis(250)).await;
        }
        bail!("Chrome launched, but CDP did not listen on 127.0.0.1:{}", self.port)
    }

    async fn attach_gemini_tab(&self) -> Result<CdpSession> {
        self.spawn_browser(false).await?;

        let tabs: Vec<Value> = self
            .http
            .get(format!("{}/json/list", self.base_url()))
            .send()
            .await?
            .json()
            .await?;

        let existing_ws = tabs
            .iter()
            .find(|t| {
                t["type"].as_str() == Some("page")
                    && t["url"]
                        .as_str()
                        .map(|u| u.starts_with("https://gemini.google.com"))
                        .unwrap_or(false)
            })
            .and_then(|t| t["webSocketDebuggerUrl"].as_str())
            .map(String::from);

        let ws_url = match existing_ws {
            Some(ws) => ws,
            None => {
                let created: Value = self
                    .http
                    .put(format!("{}/json/new?https://gemini.google.com/app", self.base_url()))
                    .send()
                    .await?
                    .json()
                    .await?;
                created["webSocketDebuggerUrl"]
                    .as_str()
                    .map(String::from)
                    .context("Missing webSocketDebuggerUrl on newly opened Gemini tab")?
            }
        };

        let mut session = CdpSession::connect(&ws_url).await?;
        session.call("Page.enable", json!({})).await?;
        session.call("Runtime.enable", json!({})).await?;

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(12) {
            let state = session
                .eval_js(
                    r#"(() => {
                        const host = location.hostname;
                        const composer = document.querySelector('rich-textarea [contenteditable="true"], div.ql-editor[contenteditable="true"], div[role="textbox"][contenteditable="true"]');
                        const signInLink = document.querySelector('a[href*="ServiceLogin"], a[aria-label*="Sign in"]');
                        if (host.includes('accounts.google.com')) return 'AUTH_REQUIRED';
                        if (composer) return 'READY';
                        if (signInLink) return 'AUTH_REQUIRED';
                        return 'LOADING';
                    })()"#,
                )
                .await?;

            match state.as_str() {
                Some("READY") => return Ok(session),
                Some("AUTH_REQUIRED") => {
                    bail!(
                        "Gemini Web profile is not signed in. Run `gemini-web-mcp login` once in your terminal, sign into Google, and close or leave it running."
                    );
                }
                _ => sleep(Duration::from_millis(400)).await,
            }
        }

        bail!("Timed out waiting for Gemini Web composer on https://gemini.google.com/app")
    }

    async fn list_models(&self) -> Result<String> {
        let _guard = self.turn_lock.lock().await;
        let mut s = self.attach_gemini_tab().await?;

        sleep(Duration::from_millis(1000)).await; // Wait for page to load
        let opened = s
            .eval_js(
                r#"(() => {
                    const btn = document.querySelector('[data-test-id="bard-mode-menu-button"]');
                    if (!btn) return false;
                    btn.click();
                    return true;
                })()"#,
            )
            .await?;

        if opened != json!(true) {
            bail!("Could not locate Gemini model switcher button in DOM");
        }
        sleep(Duration::from_millis(500)).await;

        let items = s
            .eval_js(
                r#"(() => {
                    const nodes = Array.from(document.querySelectorAll('gem-menu-item[role="menuitemradio"]'));
                    const labels = nodes.map(n => n.innerText.replace(/\s+/g, ' ').trim()).filter(Boolean);
                    document.body.click();
                    return [...new Set(labels)].join('\n');
                })()"#,
            )
            .await?;

        let _ = s
            .call(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyDown", "key": "Escape", "code": "Escape" }),
            )
            .await;

        Ok(items.as_str().unwrap_or("No menu items detected").to_string())
    }

    async fn select_model(&self, s: &mut CdpSession, target_keyword: &str) -> Result<String> {
        let allowed = ["carbon", "neon", "hydrogen", "auto", "current"];
        let kw = target_keyword.trim().to_lowercase();
        if kw.is_empty() || kw == "current" {
            return Ok("kept-current".to_string());
        }
        if !allowed.contains(&kw.as_str()) {
            bail!("Model '{}' is not allowed. Allowed models: {:?}", kw, allowed);
        }

        let current_pill = s
            .eval_js(
                r#"(() => {
                    const btn = document.querySelector('[data-test-id="bard-mode-menu-button"], bard-mode-switcher button, button.input-area-switch');
                    return btn ? btn.innerText.replace(/\s+/g, ' ').trim() : '';
                })()"#,
            )
            .await?;

        if current_pill
            .as_str()
            .map(|p| p.to_lowercase().contains(&kw))
            .unwrap_or(false)
        {
            return Ok(current_pill.as_str().unwrap_or_default().to_string());
        }

        s.eval_js(
            r#"(() => {
                const btn = document.querySelector('[data-test-id="bard-mode-menu-button"], bard-mode-switcher button, button.input-area-switch');
                if (btn) btn.click();
            })()"#,
        )
        .await?;
        sleep(Duration::from_millis(1000)).await; // Give menu time to animate open

        let script = format!(
            r#"(() => {{{{ 
                const kw = {kw_json};
                let search_text = kw;
                if (kw === 'carbon') search_text = 'code & complex work';
                if (kw === 'neon') search_text = 'deeper analysis';
                if (kw === 'hydrogen') search_text = 'everyday help';
                
                // Try finding any element with role="menuitemradio" or just inside the menu
                const nodes = Array.from(document.querySelectorAll('gem-menu-item, [role="menuitemradio"], [role="menuitem"]'));
                for (const n of nodes) {{{{ 
                    const txt = (n.innerText || '').toLowerCase();
                    if (txt.includes(search_text) || (kw !== 'carbon' && txt.includes(kw))) {{{{ 
                        const label = n.innerText.replace(/\s+/g, ' ').trim();
                        n.click();
                        return {{ matched: true, label }};
                    }}}} 
                }}}}
                const available = nodes.map(n => n.innerText.replace(/\s+/g, ' ').trim()).filter(Boolean);
                return {{ matched: false, available }};
            }}}})()"#,
            kw_json = serde_json::to_string(&kw)?
        );

        let res = s.eval_js(&script).await?;
        if res["matched"] == json!(true) {
            sleep(Duration::from_millis(350)).await;
            Ok(res["label"].as_str().unwrap_or(&kw).to_string())
        } else {
            let _ = s
                .call(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyDown", "key": "Escape", "code": "Escape" }),
                )
                .await;
            bail!(
                "Model matching '{}' not found in web picker. Available options: {}",
                target_keyword, res["available"]
            )
        }
    }

    async fn select_thinking(&self, s: &mut CdpSession, thinking_level: &str) -> Result<()> {
        let lvl = thinking_level.trim().to_lowercase();
        if !["low", "medium", "high"].contains(&lvl.as_str()) {
            bail!("Thinking level must be 'low', 'medium', or 'high'");
        }
        
        s.eval_js(
            r#"(() => {
                const btn = document.querySelector('[data-test-id="bard-mode-menu-button"], bard-mode-switcher button, button.input-area-switch');
                if (btn) btn.click();
            })()"#,
        )
        .await?;
        sleep(Duration::from_millis(1000)).await;

        let script = format!(
            r#"(() => {{{{ 
                const lvl = {lvl_json};
                const nodes = Array.from(document.querySelectorAll('gem-menu-item, [role="menuitemradio"], [role="menuitem"]'));
                for (const n of nodes) {{{{ 
                    const txt = (n.innerText || '').toLowerCase();
                    if (txt === lvl || txt.startsWith(lvl + ' ') || txt.includes(lvl)) {{{{ 
                        n.click();
                        return true;
                    }}}} 
                }}}}
                return false;
            }}}})()"#,
            lvl_json = serde_json::to_string(&lvl)?
        );

        let clicked = s.eval_js(&script).await?;
        if clicked != json!(true) {
            let _ = s.call("Input.dispatchKeyEvent", json!({ "type": "keyDown", "key": "Escape", "code": "Escape" })).await;
            bail!("Could not find thinking level '{}' in the menu", thinking_level);
        }
        sleep(Duration::from_millis(350)).await;
        Ok(())
    }

    async fn start_new_chat_in_tab(s: &mut CdpSession) -> Result<()> {
        s.call(
            "Page.navigate",
            json!({ "url": "https://gemini.google.com/app" }),
        )
        .await?;
        sleep(Duration::from_millis(1800)).await;
        Ok(())
    }

    async fn enforce_rate_limits(&self) -> Result<()> {
        let now = Instant::now();
        let mut history = self.request_history.lock().await;

        // Clean up history older than 1 hour
        history.retain(|&t| now.duration_since(t) < Duration::from_secs(3600));

        if history.len() >= 15 {
            bail!("MCP Rate Limit: Hourly cap of 15 requests reached. Please solve remaining sub-steps locally.");
        }

        let mut last_req = self.last_request.lock().await;
        if let Some(last) = *last_req {
            let elapsed = now.duration_since(last);
            let jitter_secs = (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos() % 5) + 2;
            let required_gap = Duration::from_secs(20 + jitter_secs as u64);

            if elapsed < required_gap {
                let wait_time = required_gap - elapsed;
                sleep(wait_time).await;
            }
        }

        *last_req = Some(Instant::now());
        history.push(Instant::now());
        Ok(())
    }

    async fn chat(
        &self,
        prompt: &str,
        model_keyword: &str,
        thinking: Option<&str>,
        new_chat: bool,
        timeout_secs: u64,
    ) -> Result<String> {
        let _guard = self.turn_lock.lock().await;
        
        self.enforce_rate_limits().await?;

        let mut s = self.attach_gemini_tab().await?;

        if new_chat {
            Self::start_new_chat_in_tab(&mut s).await?;
        }

        let _selected = self.select_model(&mut s, model_keyword).await?;
        if let Some(lvl) = thinking {
            self.select_thinking(&mut s, lvl).await?;
        }

        let prev_count = s
            .eval_js(
                r#"document.querySelectorAll('model-response, .model-response').length"#,
            )
            .await?
            .as_u64()
            .unwrap_or(0);

        let focused = s
            .eval_js(
                r#"(() => {
                    const el = document.querySelector('rich-textarea [contenteditable="true"], div.ql-editor[contenteditable="true"], div[role="textbox"][contenteditable="true"]');
                    if (!el) return false;
                    el.focus();
                    document.execCommand('selectAll', false, null);
                    document.execCommand('delete', false, null);
                    return true;
                })()"#,
            )
            .await?;

        if focused != json!(true) {
            bail!("Could not focus Gemini prompt input box");
        }

        s.call("Input.insertText", json!({ "text": prompt })).await?;
        sleep(Duration::from_millis(300)).await;

        let clicked_send = s
            .eval_js(
                r#"(() => {
                    const btn = document.querySelector('button.send-button:not([disabled]), button[aria-label*="Send"]:not([disabled])');
                    if (btn) { btn.click(); return true; }
                    return false;
                })()"#,
            )
            .await?;

        if clicked_send != json!(true) {
            s.call(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
            )
            .await?;
            s.call(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
            )
            .await?;
        }

        let start = Instant::now();
        let mut last_text = String::new();
        let mut stable_ticks = 0u8;

        while start.elapsed() < Duration::from_secs(timeout_secs) {
            sleep(Duration::from_millis(650)).await;

            let snap = s
                .eval_js(&format!(
                    r#"(() => {{{{ 
                        const responses = document.querySelectorAll('model-response, .model-response');
                        if (responses.length <= {prev_count}) {{{{ 
                            return {{ ready: false, generating: true, text: '' }};
                        }}}}
                        const last = responses[responses.length - 1];
                        const stopBtn = document.querySelector('button[aria-label*="Stop"], .stop-icon');
                        const busy = last.getAttribute('aria-busy') === 'true' || Boolean(stopBtn);

                        const root = last.querySelector('message-content, .model-response-text') || last;
                        const clone = root.cloneNode(true);

                        clone.querySelectorAll('button, mat-icon, .code-block-decoration, header, .buttons').forEach(el => el.remove());

                        clone.querySelectorAll('pre').forEach(pre => {{{{ 
                            const code = pre.innerText.trim();
                            pre.replaceWith('\n```\n' + code + '\n```\n');
                        }}}});

                        const text = (clone.innerText || '').replace(/\n{{3,}}/g, '\n\n').trim();
                        return {{ ready: true, generating: busy, text }};
                    }}}})()"#
                ))
                .await?;

            if snap["ready"] != json!(true) {
                continue;
            }

            let generating = snap["generating"].as_bool().unwrap_or(false);
            let current_text = snap["text"].as_str().unwrap_or("").trim().to_string();

            if !generating && !current_text.is_empty() {
                if current_text == last_text {
                    stable_ticks += 1;
                    if stable_ticks >= 3 {
                        return Ok(current_text);
                    }
                } else {
                    last_text = current_text;
                    stable_ticks = 0;
                }
            } else if !current_text.is_empty() {
                last_text = current_text;
                stable_ticks = 0;
            }
        }

        if !last_text.is_empty() {
            Ok(last_text)
        } else {
            bail!("Timed out after {}s waiting for Gemini Web response", timeout_secs)
        }
    }
}

fn detect_chrome_binary() -> Result<PathBuf> {
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];

    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Ok(p);
        }
    }
    bail!("Could not auto-detect Chrome/Chromium binary. Set CHROME_BIN=/path/to/chrome")
}

#[derive(Deserialize)]
struct RpcRequest {
    #[allow(dead_code)]
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Serialize)]
struct RpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
}

async fn run_mcp_stdio(ctrl: Arc<BrowserController>) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let req: RpcRequest = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[gemini-web-mcp] invalid JSON-RPC frame: {}", e);
                continue;
            }
        };
        let Some(id) = req.id else { continue };

        let resp = match req.method.as_str() {
            "initialize" => RpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "gemini-web-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                })),
                error: None,
            },
            "ping" => RpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({})),
                error: None,
            },
            "tools/list" => RpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "tools": [
                        {
                            "name": "gemini_web_chat",
                            "description": "Send a prompt to Gemini 4 on gemini.google.com using the local isolated Chrome CDP session (zero API keys, zero third-party scrapers).",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "prompt": {
                                        "type": "string",
                                        "description": "Prompt to submit to Gemini Web"
                                    },
                                    "model": {
                                        "type": "string",
                                        "default": "carbon",
                                        "description": "Case-insensitive model keyword to pick in the Gemini web menu (Must be 'carbon', 'neon', 'hydrogen', 'auto', or 'current')"
                                    },
                                    "thinking": {
                                        "type": "string",
                                        "description": "Optional thinking level: 'low', 'medium', or 'high'"
                                    },
                                    "new_chat": {
                                        "type": "boolean",
                                        "default": false,
                                        "description": "Start a fresh Gemini conversation thread before sending"
                                    },
                                    "timeout_secs": {
                                        "type": "integer",
                                        "default": 300
                                    }
                                },
                                "required": ["prompt"]
                            }
                        },
                        {
                            "name": "gemini_web_models",
                            "description": "Inspect the live model options currently unlocked in the logged-in Gemini Web UI picker.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {}
                            }
                        },
                        {
                            "name": "gemini_web_new_chat",
                            "description": "Reset the active Gemini Web tab to a clean conversation.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {}
                            }
                        }
                    ]
                })),
                error: None,
            },
            "tools/call" => {
                let name = req.params["name"].as_str().unwrap_or("");
                let args = &req.params["arguments"];

                let outcome = match name {
                    "gemini_web_models" => ctrl.list_models().await,
                    "gemini_web_new_chat" => {
                        let _guard = ctrl.turn_lock.lock().await;
                        match ctrl.attach_gemini_tab().await {
                            Ok(mut s) => BrowserController::start_new_chat_in_tab(&mut s)
                                .await
                                .map(|_| "Started a fresh Gemini Web chat.".to_string()),
                            Err(e) => Err(e),
                        }
                    }
                    "gemini_web_chat" => {
                        let prompt = args["prompt"].as_str().unwrap_or_default();
                        let model = args["model"].as_str().unwrap_or("carbon");
                        let thinking = args["thinking"].as_str();
                        let new_chat = args["new_chat"].as_bool().unwrap_or(false);
                        let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(300);
                        ctrl.chat(prompt, model, thinking, new_chat, timeout_secs).await
                    }
                    _ => Err(anyhow!("Unknown tool: {}", name)),
                };

                match outcome {
                    Ok(text) => RpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        })),
                        error: None,
                    },
                    Err(e) => RpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({
                            "content": [{ "type": "text", "text": format!("{:#}", e) }],
                            "isError": true
                        })),
                        error: None,
                    },
                }
            }
            _ => RpcResponse {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(json!({ "code": -32601, "message": "Method not found" })),
            },
        };

        let mut raw = serde_json::to_string(&resp)?;
        raw.push('\n');
        stdout.write_all(raw.as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let ctrl = Arc::new(BrowserController::new(&cli)?);

    match &cli.command {
        Commands::Login => {
            ctrl.spawn_browser(true).await?;
            eprintln!(
                "Opened visible Chrome at https://gemini.google.com/app using isolated profile:\n  {}\nSign into your Google account in that window. Once Gemini's chat box loads, close that window (or run `gemini-web-mcp daemon`).",
                ctrl.profile_dir.display()
            );
        }
        Commands::Daemon => {
            ctrl.stop_existing_if_needed().await;
            ctrl.spawn_browser(false).await?;
            let _ = ctrl.attach_gemini_tab().await?;
            println!("Background Gemini Web daemon ready on 127.0.0.1:{}", ctrl.port);
        }
        Commands::Models => {
            println!("{}", ctrl.list_models().await?);
        }
        Commands::Chat {
            prompt,
            model,
            thinking,
            new_chat,
        } => {
            println!("{}", ctrl.chat(prompt, model, thinking.as_deref(), *new_chat, 300).await?);
        }
        Commands::ServeMcp => {
            run_mcp_stdio(ctrl).await?;
        }
    }
    Ok(())
}
