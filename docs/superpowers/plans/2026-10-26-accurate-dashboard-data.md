# Accurate Dashboard Data Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every dashboard value either source-backed and correctly attributed, or explicitly unavailable.

**Architecture:** Keep the existing adapter model. Correct token accounting at the source, remove synthetic quota/cost fallbacks, make local and remote llama.cpp state explicit, and deploy the tested Linux binary to the laptop.

**Tech Stack:** Rust 2024, Tokio, rusqlite, reqwest, ratatui, cargo test, SSH deployment.

**Spec:** User request: “fix all data in this dashboard, make it accurate,” plus the 2026-10-26 21:04:59 dashboard snapshot.

## Global Constraints

- Preserve all existing uncommitted user changes; no reverts or unrelated refactoring.
- Never print or persist credentials in logs, tests, or the plan.
- Show unavailable values as `─` or an explicit status, never invented limits, plans, prices, or period totals.
- Use TDD: each production behavior starts with a failing test that is observed failing.
- Do not commit or push without separate user confirmation.

## Review Focus

- Duplicate Claude message IDs across files must count once, using final usage.
- OpenCode sessions spanning months or providers must be attributed per assistant response.
- llama.cpp counters are cumulative since process start, not today/month totals.
- Free plans and unknown prices must not display paid subscription costs.
- Cached or failed API responses must not masquerade as fresh high-confidence data.

---

### Task 1: Correct Claude token totals

**Files:**
- Modify: `src/adapters/claude_code.rs`
- Test: `tests/claude_code_test.rs`

**Interfaces:**
- Consumes: Claude JSONL `message.id`, timestamp, and final usage fields.
- Produces: Monthly/today `TokenBreakdown` with one final record per message ID.

- [ ] Add a failing test with duplicate IDs in separate files and different partial/final usage; expect only final usage once.
- [ ] Run `cargo test --test claude_code_test duplicate` and confirm the current sum is too large.
- [ ] Deduplicate across all parsed files by message ID, selecting the latest timestamp; retain records without an ID under a unique fallback key.
- [ ] Run the Claude tests and confirm the new and existing tests pass.

### Task 2: Correct OpenCode attribution and free-model classification

**Files:**
- Modify: `src/adapters/opencode_shared.rs`
- Modify: `src/adapters/desktop.rs` remote OpenCode query
- Test: `tests/opencode_test.rs`

**Interfaces:**
- Consumes: `message.time_created` and assistant `data.providerID`, `data.modelID`, `data.tokens`, `data.cost`.
- Produces: Per-response today/month sums for Go, Zen/free, and other providers; DB-derived costs marked approximate.

- [ ] Add failing tests for an old session with a new-month response, a mixed-provider session, and new `*-free` model IDs.
- [ ] Run `cargo test --test opencode_test` and confirm incorrect inclusion/attribution.
- [ ] Replace session-level aggregation with assistant-message aggregation; use `modelID`, suffix-aware free detection, and `cost_exact = false` for estimated DB costs.
- [ ] Apply the same message-based accounting to the remote desktop OpenCode collector.
- [ ] Run OpenCode tests and compare sanitized live totals with direct read-only SQL totals.

### Task 3: Remove invented quotas, plans, and prices

**Files:**
- Modify: `src/model.rs`
- Modify: `src/tui/ui.rs`
- Modify: `src/adapters/antigravity.rs`
- Modify: `src/adapters/cursor.rs`
- Modify: `src/adapters/deepseek.rs`
- Tests: corresponding adapter tests plus model/UI unit tests

**Interfaces:**
- Consumes: Explicit configured limits, real API limits/plans, provider balance strings.
- Produces: No default 100M quota, no unknown-limit Cursor bar, no `AGY` pseudo-plan or unknown `sub` price, normalized DeepSeek balances.

- [ ] Add failing tests for missing daily limit, Cursor `maxRequestUsage = None`, free-plan subscription cost, `--once` remaining-vs-used semantics, DeepSeek `-0.00`, and multiple balance currencies.
- [ ] Run the focused tests and confirm each current defect.
- [ ] Remove synthetic defaults; show usage text when no real quota exists; suppress paid cost on free plans and unknown-cost `sub`; report Cursor request count without a bar when its limit is unknown; sum DeepSeek balances per currency and normalize signed zero.
- [ ] Run focused tests, then the full suite.

### Task 4: Correct llama.cpp and SSH state

**Files:**
- Modify: `src/adapters/llama_cpp.rs`
- Modify: `src/adapters/desktop.rs`
- Tests: `tests/llama_cpp_test.rs` and/or module unit tests

**Interfaces:**
- Consumes: Local router on `127.0.0.1:8028` plus legacy ports; remote `/v1/models`, `/props`, and optional `/metrics` through SSH.
- Produces: Live router/model status; cumulative counters explicitly labeled since process start; no monthly token claim without a monthly source.

- [ ] Add failing tests proving `:8028` is probed and metrics are labeled cumulative rather than daily/monthly.
- [ ] Run the tests and confirm current port/period behavior fails.
- [ ] Add `:8028`; represent metrics only as since-start status text, leaving today/month empty unless a real period source exists.
- [ ] Add remote llama.cpp live probing and preserve explicit SSH/source errors instead of generic “no token source” where a probe failed.
- [ ] Run tests and verify live local `:8028` and SSH desktop output.

### Task 5: Verify and deploy

**Files:**
- Build artifact only: laptop `~/.cargo/bin/ai-token-dashboard` (backup first)
- Modify if needed: `README.md` accuracy/source documentation

- [ ] Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test --all-targets`.
- [ ] Build the laptop binary from the exact reviewed source using the laptop’s Rust toolchain.
- [ ] Back up the October 24 laptop binary, install the new binary, and verify its hash matches the build.
- [ ] Run `ai-token-dashboard --once` on the laptop and inspect every row against source-backed values; then refresh the TUI and confirm `:8028`, corrected totals, and no synthetic values.
- [ ] Review the final diff and test evidence; commit only if the user separately confirms.
