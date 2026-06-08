# ai-token-dashboard

Native Rust TUI dashboard showing token usage across AI CLI tools.

## Supported tools

| Tool | Token source | Status |
|------|-------------|--------|
| Claude Code | `~/.claude/projects/**/*.jsonl` | ✅ Full token data |
| OpenCode | `~/.local/share/opencode/opencode.db` | ✅ Full token data |
| Gemini CLI | `~/.gemini/tmp/**/chats/*.jsonl` + live quota scrape | ✅ Token/quota data when present |
| Codex CLI | `~/.codex/state_5.sqlite` + `/status` scrape | ✅ Token/quota data when present |
| Continue.dev | `~/.continue/sessions/*.json` + `~/.continue/dev_data/0.2.0/tokensGenerated.jsonl` | ✅ Local token data when present |
| Qwen Code | VS Code companion / `~/.qwen` | ℹ️ Installed, no local token source found |
| Ollama | `http://127.0.0.1:11434/api/tags` + `/api/ps` | ℹ️ Live local model state |
| Cursor | `~/.config/Cursor/User/globalStorage/state.vscdb` | ℹ️ Live install/plan state, no local token counters found |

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

[apps.ollama]
enabled = true

[apps.cursor]
enabled = true
```

## Keybindings

| Key | Action |
|-----|--------|
| `q` / `Q` / `Ctrl-C` | Quit |
| `r` / `R` | Force refresh |
| `↑` / `k` | Select previous |
| `↓` / `j` | Select next |
