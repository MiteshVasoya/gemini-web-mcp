<div align="center">

# ♊ Gemini Web MCP

**A standalone local Rust application that drives Google's Gemini Web UI via the Chrome DevTools Protocol, enabling AI agents and IDEs to use Gemini 4 without API keys.**

</div>

<p align="center">
  <a href="https://github.com/MiteshVasoya/gemini-web-mcp/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/MiteshVasoya/gemini-web-mcp?style=for-the-badge&logo=github&color=blue"></a>
  <a href="https://github.com/MiteshVasoya/gemini-web-mcp/blob/main/LICENSE"><img alt="License" src="https://img.shields.io/github/license/MiteshVasoya/gemini-web-mcp?style=for-the-badge&color=blue"></a>
  <a href="https://www.rust-lang.org"><img alt="Rust" src="https://img.shields.io/badge/rust-1.78%2B-orange?style=for-the-badge&logo=rust"></a>
  <a href="#"><img alt="Keys" src="https://img.shields.io/badge/api_keys-ZERO-brightgreen?style=for-the-badge"></a>
</p>


---

## 📖 Table of Contents

* [✨ Features](#-features)
* [🤔 How It Works](#-how-it-works)
* [🚀 Getting Started](#-getting-started)
  * [Prerequisites](#prerequisites)
  * [Installation & First-Time Login](#installation--first-time-login)
* [⚙️ Usage](#️-usage)
  * [MCP Server Mode](#mcp-server-mode)
  * [Command-Line (CLI) Mode](#command-line-cli-mode)
* [⚠️ Limitations & Disclaimers](#️-limitations--disclaimers)

## ✨ Features

* **Zero API Keys:** Uses your existing, authenticated Google session in the Gemini web app.
* **Complete Isolation:** Creates and uses a dedicated Chrome profile, leaving your main browser session untouched.
* **MCP Compliant:** Implements the Model Context Protocol (JSON-RPC 2.0 over stdio) for seamless integration with AI agents like Hermes, Cursor, and Continue.dev.
* **Built-in CLI:** A powerful command-line interface for direct interaction, debugging, and daemon management.
* **Anti-Abuse Guardrails:** Enforces a 20-second cooldown with jitter to prevent your workspace account from being rate-limited.

## 🤔 How It Works

This tool acts as a bridge between a local AI agent and the Gemini web interface. It launches a headless Chrome instance, connects to it via the Chrome DevTools Protocol (CDP), and translates MCP requests into browser automation actions.

```mermaid
graph TD
    A[AI Agent / IDE] -- JSON-RPC (stdio) --> B{Gemini Web MCP};
    B -- Chrome DevTools Protocol --> C[(Headless Chrome)];
    C -- HTTPS --> D[gemini.google.com];
```

## 🚀 Getting Started

### Prerequisites

* **Rust Toolchain:** Install via [rustup](https://rustup.rs/) (`cargo`, `rustc`).
* **Google Chrome** or **Chromium:** Must be installed in a standard location.

### Installation & First-Time Login

> [!IMPORTANT]
> You must log in **once** to grant the tool access to your Gemini session cookies.

1.  **Clone the Repository:**
    ```bash
    git clone https://github.com/MiteshVasoya/gemini-web-mcp.git
    cd gemini-web-mcp
    ```

2.  **Compile the Application:**
    ```bash
    cargo build --release
    ```

3.  **Run the Login Command:**
    This will open a new, visible Chrome window.
    ```bash
    ./target/release/gemini-web-mcp login
    ```

4.  **Sign In:**
    In the new Chrome window, sign in to your Google account. Once you see the Gemini chat interface, you can **close the window.** The session is now saved in the isolated profile.

## ⚙️ Usage

### MCP Server Mode

Configure your AI agent to use the `serve-mcp` subcommand. The binary path should be absolute.

<details>
<summary><strong>Example: Hermes Agent (`~/.hermes/config.yaml`)</strong></summary>

```yaml
mcp:
  servers:
    - name: gemini_web
      command: /path/to/gemini-web-mcp/target/release/gemini-web-mcp
      args: ["serve-mcp"]
      enabled: true
```

</details>

<details>
<summary><strong>Example: Cursor / Continue.dev (`config.json`)</strong></summary>

```json
{
  "customCommands": [
    {
      "name": "gemini",
      "prompt": "{{input}}",
      "description": "Chat with Gemini Web",
      "client": {
        "name": "stdio",
        "path": "/path/to/gemini-web-mcp/target/release/gemini-web-mcp",
        "args": ["chat", "{{input}}"]
      }
    }
  ]
}
```

</details>

### Command-Line (CLI) Mode

First, start the background Chrome daemon:
```bash
./target/release/gemini-web-mcp daemon
```

Then, you can interact with it from your terminal:
```bash
# Send a simple prompt
./target/release/gemini-web-mcp chat "Explain the concept of WebAssembly in one paragraph."

# Use a specific model and thinking level
./target/release/gemini-web-mcp chat "Debug this Rust code" --model carbon --thinking high

# List available models in the web UI
./target/release/gemini-web-mcp models
```

## ⚠️ Limitations & Disclaimers

> [!WARNING]
> **DOM Brittleness:** This tool automates a web UI. If Google engineers change the HTML structure or CSS selectors on `gemini.google.com`, this tool may break. Future updates will be required to adapt to such changes.

> [!CAUTION]
> **Use Responsibly:** This tool uses your personal or workspace web account. While it has built-in cooldowns, excessively aggressive use could still trigger Google's anti-bot measures, including CAPTCHAs or temporary account lockouts.

This is an unofficial, community-driven tool and is not affiliated with, endorsed by, or supported by Google.
