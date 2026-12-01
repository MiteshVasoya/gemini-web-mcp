# Gemini Web MCP Server

A standalone local Rust application that acts as an MCP (Model Context Protocol) server for Google's Gemini Web interface. 

It uses the Chrome DevTools Protocol (CDP) to drive an isolated local Chrome profile, allowing AI agents (like Claude Desktop, Hermes, or Cursor) to interact with Gemini 4 (Carbon, Neon, Hydrogen) **without requiring API keys or third-party web scrapers**.

## Features

* **Zero API Keys:** Uses your existing logged-in Gemini web session.
* **Isolated Profile:** Creates a separate Chrome user-data-dir (default: `~/.hermes/gemini-web-chrome`) so it doesn't interfere with your main browser.
* **MCP Compliant:** Fully implements the Model Context Protocol (JSON-RPC 2.0 over stdio) for seamless integration with AI IDEs and agents.
* **CLI Built-in:** Includes a built-in terminal CLI for direct chatting and debugging.
* **Anti-Abuse Guardrails:** Includes a built-in 20-second cooldown jitter to prevent automated lockouts on workspace accounts.

## Prerequisites

* **Rust:** Install via [rustup](https://rustup.rs/) (`cargo`).
* **Google Chrome or Chromium:** Must be installed on your system.

## Installation

```bash
git clone https://github.com/<YOUR_USERNAME>/gemini-web-mcp.git
cd gemini-web-mcp
cargo build --release
```

## Setup (First-Time Login)

Before using the tool or connecting an MCP client, you must log in to your Google account within the isolated Chrome profile.

1. Run the login command:
   ```bash
   ./target/release/gemini-web-mcp login
   ```
2. A visible Chrome window will open.
3. Sign in to your Google account and navigate to `https://gemini.google.com/app`.
4. Once you see the Gemini chat interface, **close the browser window**. The session cookies are now saved.

## Usage (MCP Server)

You can configure any MCP-compliant client to use this server. Point the client to the compiled binary and the `serve-mcp` subcommand.

**Example for Claude Desktop (`claude_desktop_config.json`):**
```json
{
  "mcpServers": {
    "gemini_web": {
      "command": "/path/to/gemini-web-mcp/target/release/gemini-web-mcp",
      "args": ["serve-mcp"]
    }
  }
}
```

### Provided MCP Tools
* `gemini_web_chat`: Send a prompt to Gemini. Supports `model` selection (`carbon`, `neon`, `hydrogen`, `current`), `thinking` level (`low`, `medium`, `high`), and `new_chat` toggle.
* `gemini_web_models`: Lists available models in the UI picker.
* `gemini_web_new_chat`: Resets the active tab to a clean conversation.

## Usage (CLI)

You can also use the tool directly from your terminal.

```bash
# Start the background CDP daemon
./target/release/gemini-web-mcp daemon

# Send a chat message (uses current model by default)
./target/release/gemini-web-mcp chat "Write a hello world in Rust"

# Send a message explicitly using Gemini Carbon with High Thinking
./target/release/gemini-web-mcp chat "Solve P vs NP" --model carbon --thinking high
```

## Disclaimer & Limitations

* **DOM Brittleness:** This tool relies on DOM selectors (`document.querySelector`) to interact with the Gemini web app. If Google updates the UI structure of `gemini.google.com`, the selectors in `src/main.rs` will need to be updated.
* **Rate Limits:** This uses your personal or workspace web account. It enforces a local delay to prevent spam, but aggressive automated use could trigger Google's CAPTCHAs or temporary lockouts. Use responsibly as an advisory tool, not a high-throughput worker.
* **Not Affiliated:** This is an unofficial tool and is not affiliated with, endorsed by, or supported by Google.
