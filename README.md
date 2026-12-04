# ai-token-dashboard

Native Rust TUI dashboard showing token usage across AI CLI tools.

## Supported tools

| Dashboard entry | Source | Data shown |
|-----------------|--------|------------|
| Claude Code | `~/.claude/projects/**/*.jsonl` + Anthropic OAuth usage API | Token totals, plan, live 5h/7d quota |
| OpenCode (Free) | `opencode stats --models --json`, filtered to free model IDs | Free-tier model tokens and provider-reported cost |
| OpenCode Go | OpenCode stats + `https://opencode.ai/inference/go/v1/usage` (Console OAuth fallback) | Go model tokens, plan, live 5h/week/month usage meters |
| OpenCode Zen | OpenCode stats, paid `opencode` models | Zen model tokens and provider-reported cost |
| OpenCode (Other) | OpenCode stats for non-OpenCode providers | Custom/other provider tokens and cost |
| Gemini CLI | `~/.gemini/tmp/**/chats/*.jsonl` + CLI quota/status scrape | Token totals and quota/plan when available |
| Codex CLI | `~/.codex/state_5.sqlite` + Codex app-server | Token totals, account plan and live limits |
| Hermes | `~/.hermes/state.db` sessions | Token totals and reported cost |
| llama.cpp | Local `/props` and optional `/metrics` endpoints (ports 8028, 9091, 8080, 8081, 8787) | Live model/server state; metrics are process-lifetime counters |
| Cursor | Cursor `state.vscdb` + Cursor usage API | Plan and request quota; no local token totals |
| Antigravity | Installed CLI + `~/.gemini/antigravity-cli/log/cli-*.log` | Installation and quota-exhaustion status |
| GitHub Copilot | GitHub Copilot account usage API | Plan and premium-request quota/reset |
| DeepSeek | `https://api.deepseek.com/user/balance` | Prepaid wallet balance |
| ElevenLabs | `https://api.elevenlabs.io/v1/user/subscription` | Plan, monthly character usage and reset |
| Anthropic API | Anthropic `/v1/messages/count_tokens` credit probe | Whether the API key can make requests; balance is not exposed |

### Desktop group (remote, over SSH)

Tools on a remote `desktop` host configured in `~/.ssh/config` appear under a separate **Desktop (ssh)** bar.
One SSH probe per refresh (60s cached) detects Claude Code, OpenCode, Codex, Gemini CLI and llama.cpp;
source-backed aggregate usage is shown where available.

## Install

```bash
cargo install --path .
```

## Usage

```bash
ai-token-dashboard              # interactive TUI
ai-token-dashboard --once       # print usage table and exit
ai-token-dashboard --models     # fetch and print current OpenCode model prices/Go limits
ai-token-dashboard --no-tui     # print on each refresh cycle
ai-token-dashboard --log-level debug  # verbose logging
```

`--models` fetches the public OpenCode Models and OpenCode Go catalogs on demand. It lists current model IDs,
context/output limits, text and media rates (including conditional rates), and Go monthly usage caps. Token prices
are per 1M tokens unless the catalog gives a unit such as image or second. This command does not affect normal
dashboard refreshes.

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
