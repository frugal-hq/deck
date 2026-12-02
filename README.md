<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/deck-mark-amber.svg">
  <img src="docs/brand/deck-mark.svg" alt="Frugal Deck logo" width="72">
</picture>

# Frugal Deck

![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%2F11-0078D4?logo=windows&logoColor=white)
![License: MIT](https://img.shields.io/badge/license-MIT-F5B94A)
![Built with Tauri](https://img.shields.io/badge/built%20with-Tauri%202-24C8DB?logo=tauri&logoColor=white)
![Status: 0.1.0 in development](https://img.shields.io/badge/status-0.1.0%20in%20development-lightgrey)

Open-source desktop client that wraps the official Claude Code CLI. It runs the real terminal and adds what the CLI lacks: session history, attachments, voice, several accounts, usage limits, and automatic handoff with [Frugal](https://github.com/frugal-hq/frugal).

![Frugal Deck with demo sessions grouped by folder](docs/screenshots/sidebar.png)

## Features

| Area | What you get |
|---|---|
| **Terminal and tabs** | The official Claude Code binary in a PTY (xterm), one tab per chat, pinnable tabs, context and usage-limit meters, optional mouse clicks in menus, optional administrator chats |
| **Sessions and history** | Index of every local session with search by title and message, optional AI search, resume, pins, spaces and tags, grouping by folder or topic, archive that never deletes, and the last 7, 30 or 90 days (or all) loaded in the sidebar |
| **Chat history view** | Earlier sessions of a chat show above the terminal as a chat with markdown, plus tasks and commands as system rows |
| **Handoffs** | Offered at the end of a turn and again after a restart. Starts on its own from 150K tokens of context after a delay you set, with an optional note box. Opens in the same tab with session history, replaces the old tab, or opens a new tab |
| **Accounts and limits** | Several Claude accounts switched for every open chat at once, usage limits per account, and delegate accounts for Frugal: Claude, Codex, Grok, Antigravity, API keys, and OpenCode with a multi-model picker |
| **Voice and attachments** | Attach files and folders to the prompt. Dictate with a local whisper.cpp model or with Anthropic's voice mode. Optional screen recorder that sends key frames and speech to a chat |
| **MCP and plugins** | MCP servers per folder, workspace, group, or all chats, with one sign-in shared by your accounts. Plugins and the Frugal plugin managed in Deck |
| **Settings and languages** | Permissions, accent color, performance limits for what chats start, privacy, debug log. 18 locale files covering 14 languages, picked from your system language |
| **Installer and updates** | Styled setup and uninstaller, updates for Deck and for the Frugal plugin |

<details>
<summary>Settings screenshot</summary>

![Settings, Chats section, with the handoff options](docs/screenshots/settings.png)

</details>

Releases do not carry a downloadable installer yet, so build it from source (below).

## Principles

1. **The terminal is the real one.** Deck runs the official Claude Code binary unchanged, in a PTY.
2. **Zero added tokens.** No feature adds to the prompt, MCP servers, or model calls. If it does, it is optional and off.
3. **Deck never touches your Claude login.** Login is the official flow inside the terminal. The one exception: Deck copies the `mcpOAuth` entries of `.credentials.json` between your own accounts on this computer, so one MCP sign-in serves them all.
4. **Nothing is lost.** Archiving never deletes, and Deck keeps its own copy of every session.

## Install

Build `frugal-deck-setup.exe` (see [Build from source](#build-from-source)); it is written to `setup/target/release/`. It is one window in Deck's own design around the NSIS installer, which runs silently inside it. It:

- installs for the current user (no administrator rights) or for all users (Program Files, Windows asks for permission), in the folder you choose
- can show your existing Claude Code and Claude Desktop sessions in Deck without moving them, and offers an import and clean step for plugins, MCP servers, and old sessions, with a backup first
- can install OpenCode so Frugal can delegate light tasks to free models
- opens Deck when it finishes, and updates an existing install in place
- doubles as the uninstaller, with choices for what to keep and an optional backup zip

Deck then checks GitHub releases of `frugal-hq/deck` for newer versions. Releases are not signed.

## Requirements

- Windows 10 or 11, 64-bit
- [Claude Code](https://docs.claude.com/en/docs/claude-code) installed. Deck wraps it and does not bundle it
- WebView2 runtime (the installer downloads it if missing)
- Optional: Node.js and npm for OpenCode, Python for Frugal's delegation, a Frugal plugin install for handoffs

## Build from source

Needs Rust, Node.js, and the Tauri CLI (`cargo install tauri-cli`).

```powershell
npm install

# 1. The app and its NSIS installer
cd src-tauri
cargo tauri build --bundles nsis

# 2. The setup that embeds that installer (frugal-deck-setup.exe)
cd ../setup
cargo build --release

# Checks
cd ..
foreach ($f in Get-ChildItem test\*.check.mjs) { node $f.FullName }
cargo test --manifest-path src-tauri/Cargo.toml
```

## Project layout

| Folder | Content |
|---|---|
| `src/renderer/` | Window UI: `app.js`, styles, markdown, i18n, and `locales/` |
| `src-tauri/` | Rust backend (PTY, index, accounts, MCP, handoff, voice, recorder, updates) and the NSIS installer files |
| `setup/` | Rust source and UI of `frugal-deck-setup.exe` |
| `test/` | Node checks for the renderer (`*.check.mjs`) |
| `docs/` | Requirements, plan, decisions, research, brand marks, screenshots |
| `assets/` | App icon |
| `spikes/` | Throwaway experiments |

## Documents

| File | Content |
|---|---|
| [docs/REQUIREMENTS.md](docs/REQUIREMENTS.md) | Everything requested for the client |
| [docs/PLAN.md](docs/PLAN.md) | Complete 0.1.0 plan, by phases |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Decisions made, reasons, and alternatives |
| [docs/RESEARCH.md](docs/RESEARCH.md) | Verified data, token measurement, competitors, and sources |

## License

MIT. See [LICENSE](https://github.com/frugal-hq/deck/blob/main/LICENSE).
