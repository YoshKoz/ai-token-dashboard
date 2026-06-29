# ai-token-dashboard

Native Rust TUI dashboard showing token usage across AI CLI tools.

## Supported tools

| Tool | Token source | Status |
|------|-------------|--------|
| Claude Code | `~/.claude/projects/**/*.jsonl` + `api/oauth/usage` quota | ✅ Full token + live 5h/7d quota |
| OpenCode | `~/.local/share/opencode/opencode.db` | ✅ Full token data |
| Gemini CLI | `~/.gemini/tmp/**/chats/*.jsonl` + live quota scrape | ✅ Token/quota data when present |
| Codex CLI | `~/.codex/state_5.sqlite` + `/status` scrape | ✅ Token/quota data when present |
| Hermes | `~/.hermes/state.db` (sessions table) | ✅ Full token + cost data |
| llama.cpp | `http://127.0.0.1:8080/props` + `/metrics` | ℹ️ Live server state when running |
| Cursor | `~/.config/Cursor/User/globalStorage/state.vscdb` | ℹ️ Live install/plan state, no local token counters found |

### Desktop group (remote, over SSH)

Tools on a remote `desktop` host (configured in `~/.ssh/config`) appear under a separate
**Desktop (ssh)** bar. One SSH probe per refresh (60s cached) detects installed CLIs and reads
Claude's oauth token; the Claude usage API is then called from the local machine, so the desktop's
5h/7d quota bars are live. Other detected desktop CLIs are listed without remote token data.

## Install

```bash
cargo install --path .
```

## Usage

```bash
ai-token-dashboard              # interactive TUI
ai-token-dashboard --once       # print table and exit
ai-token-dashboard --no-tui     # print on each refresh cycle
ai-token-dashboard --log-level debug  # verbose logging
```

## Config

Auto-created at `~/.config/ai-token-dashboard/config.toml` on first run:

```toml
refresh_seconds = 5

[apps.claude_code]
enabled = true
daily_limit_tokens = 1000000
custom_log_paths = ["~/.claude/projects"]

[apps.opencode]
enabled = true
daily_limit_tokens = 1000000

[apps.hermes]
enabled = true

[apps.llama_cpp]
enabled = true

[apps.cursor]
enabled = true

# Remote desktop group (single SSH probe per refresh). Set enabled = false to hide it.
[apps.desktop]
enabled = true
```

## Keybindings

| Key | Action |
|-----|--------|
| `q` / `Q` / `Ctrl-C` | Quit |
| `r` / `R` | Force refresh |
| `↑` / `k` | Select previous |
| `↓` / `j` | Select next |
