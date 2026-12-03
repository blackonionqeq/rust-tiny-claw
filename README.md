# rust-tiny-claw

Rust learning project for building a small Agent Harness runtime.

Current runtime state: the harness can run a two-stage ReAct loop, call local
workspace tools, execute same-turn read-only tool batches in parallel, keep
bounded provider request contexts over full per-session history, delegate
read-only exploration to subagents, ask the user for help when blocked, and use
Plan Mode for long-running tasks. It supports the built-in mock provider plus
OpenAI/Claude-compatible HTTP providers.

See [docs/design/architecture.md](docs/design/architecture.md) for the full
module map and architecture diagram.

## Run

Use WSL Ubuntu from the repository root for the full build/check path:

```powershell
wsl -d Ubuntu -- bash -lc "cargo fmt && cargo fmt --check && cargo check && cargo clippy --all-targets --all-features"
```

For a quick type check from Windows PowerShell, `cargo check` is usually enough.

Runtime configuration is loaded from the environment and `.env`. If
`TINY_CLAW_PROVIDER` is unset, the code defaults to `mock`; if `.env` sets a
real provider, `cargo run --bin tiny-claw` will use that provider.

To force the deterministic mock smoke run without an API key:

```powershell
wsl -d Ubuntu -- bash -lc "TINY_CLAW_PROVIDER=mock cargo run --bin tiny-claw"
```

To run a real prompt with the provider configured in `.env`, pass the prompt
after `--`:

```powershell
wsl -d Ubuntu -- bash -lc "cargo run --bin tiny-claw -- 'Read AGENTS.md and summarize the project rules.'"
```

By default, the agent workspace is the current working directory. When running
from this source repository but testing another project, pass the target
workspace explicitly:

```powershell
wsl -d Ubuntu -- bash -lc "cargo run --bin tiny-claw -- --workspace /mnt/d/codes/other-project 'Read AGENTS.md and summarize the project rules.'"
```

The shorter `-C` form is also supported:

```powershell
wsl -d Ubuntu -- bash -lc "cargo run --bin tiny-claw -- -C /mnt/d/codes/other-project 'List the active project rules.'"
```

Plan Mode defaults to `auto`: the CLI enables it for likely long-running tasks
or when the workspace already contains `PLAN.md` or `TODO.md`. In Plan Mode, the
system prompt instructs the model to inspect or create those files, then keep
the checklist updated as it completes work. Add `--plan` or `--plan-mode on` to
force it on:

```powershell
wsl -d Ubuntu -- bash -lc "cargo run --bin tiny-claw -- --plan -C /mnt/d/codes/other-project 'Continue the web server implementation.'"
```

You can also pipe stdin:

```powershell
wsl -d Ubuntu -- bash -lc "printf 'List the registered tools.\n' | cargo run --bin tiny-claw"
```

When no CLI prompt or stdin is provided, the binary falls back to the
deterministic mock smoke prompt. That smoke run creates an indented file, edits
it with `edit_file`, verifies the result, then requests multiple independent
`read_file` and `grep` calls in one turn to exercise parallel read-only tool
dispatch.

To test explicitly enabled skills, create Codex-style skill files such as
`.tiny-claw/skills/rust/SKILL.md` and set `TINY_CLAW_SKILLS`:

```powershell
wsl -d Ubuntu -- bash -lc "TINY_CLAW_SKILLS=rust cargo run --bin tiny-claw -- -C /mnt/d/codes/other-project 'Use the active skill and inspect this repository.'"
```

The built-in `subagents` skill is enabled automatically. Other enabled skills
are advertised to the model as compact metadata first. The model can call
`load_skill` to load the full `SKILL.md` body when relevant. Add
`disable-model-invocation: true` to a skill's frontmatter to keep it out of the
model-visible catalog.

## Benchmark

`tiny-claw-bench` runs an automated evaluation suite: each case seeds an
isolated workspace, lets the engine act, then grades the result with an
objective assertion instead of trusting the model's self-report. It reuses the
engine's telemetry for token counts and tool-failure counts, and reports a
turns-used "smoothness" metric per case.

Two tiers share one runner:

- Deterministic (default): a scripted provider replays fixed model turns so the
  suite exercises real engine/tool mechanics (fuzzy `edit_file`, dispatch,
  recovery) with no network and no API cost. A pass-rate drop here means a
  harness regression. This is the CI gate.
- Live (`--live`): a real provider measures actual agent capability. It costs
  money and is non-deterministic, so it stays opt-in and needs
  `TINY_CLAW_PROVIDER` plus `TINY_CLAW_API_KEY`.

```powershell
wsl -d Ubuntu -- bash -lc "cargo run --bin tiny-claw-bench"
wsl -d Ubuntu -- bash -lc "cargo run --bin tiny-claw-bench -- --json"
wsl -d Ubuntu -- bash -lc "TINY_CLAW_PROVIDER=openai-compatible TINY_CLAW_API_KEY=... cargo run --bin tiny-claw-bench -- --live"
```

`--keep` retains the per-case workspace directories under the system temp dir
for inspecting a failed run. See
[docs/design/benchmark-eval.md](docs/design/benchmark-eval.md) for the design.

## Tool Dispatch

The harness supports parallel tool calling for read-only batches. When
a provider returns multiple read-only tool calls in the same assistant message,
the engine forks those calls onto scoped Rust threads, waits for all of them to
finish, then appends the observations in the original tool-call order. If any
call in the batch may mutate the workspace, the engine keeps the batch
sequential.

This implementation intentionally follows the current design scope: it trusts the
model's same-turn independence assumption for read-only exploration and does
not yet add path-based file locks, async file APIs, or a global concurrency
limit. Those are production hardening topics for later work.

## Subagent Delegation

The CLI engine exposes subagent runtime commands alongside normal tool schemas,
but they are dispatched by the engine runtime rather than registered in
`ToolRegistry`:

- `delegate_agent`: starts a subagent from a template and returns an `agent_id`.
- `agent_status`: reports whether the subagent is running, completed, failed, or
  cancelled.
- `join_agent`: waits for completion and returns only the final report.
- `cancel_agent`: requests cooperative cancellation.

The first built-in template is `explorer`, a read-only repository investigation
agent. It receives only `read_file`, `grep`, and `load_skill`, and writes its
isolated records under `.tiny-claw/agents/<agent_id>/`.

Built-in runtime resources live under `resources/`, starting with
`resources/skills/subagents/SKILL.md`. Workspace-local skills can still be added
under `.tiny-claw/skills/`; they may add new ids, but built-in ids take
precedence.

## Tool Set

Registered workspace tools:

- `read_file`: reads a workspace-relative file with optional line ranges.
- `write_file`: creates or fully overwrites a workspace-relative file, creating
  parent directories as needed.
- `bash`: runs a bash command from the workspace, combines stdout/stderr, returns
  non-zero exits as observations for model self-correction, applies a 30-second
  timeout, and truncates long output.
- `edit_file`: replaces one existing text block in a workspace file. It tries
  exact matching first, then conservative formatting fallbacks for newline,
  surrounding whitespace, and indentation differences. Ambiguous matches fail
  and ask the model to provide more context.
- `grep`: searches workspace files with ripgrep-compatible regular expressions,
  optional path narrowing, case sensitivity, context lines, and bounded output.
- `load_skill`: loads the full body for an enabled model-invokable skill from
  built-in resources or `.tiny-claw/skills/<skill-id>/SKILL.md`.
- `request_user_help`: asks the user a concrete blocking question when the
  current prompt, context, and available tools are insufficient to continue.

`read_file`, `write_file`, `edit_file`, `grep`, and `load_skill` reject absolute
paths or ids that escape the workspace. `grep` prefers `rg` in `PATH`, falls
back to system `grep` when `rg` is missing, and reports a clear observation if
neither command is available. The fallback may not follow ripgrep's ignore
rules. `bash` follows a local YOLO execution model, but still binds
execution to the workspace and enforces resource limits.

## Feishu Integration

Feishu mode is compiled only when the `feishu` feature is enabled. Start from
`.env.feishu.example`, keep Feishu credentials in `.env.feishu`, and run the
callback server explicitly:

```powershell
wsl -d Ubuntu -- bash -lc "cargo run --features feishu --bin tiny-claw-feishu"
```

Unlike the CLI, Feishu mode does not use the launch directory as the agent
workspace root by default. It uses `TINY_CLAW_WORKSPACE` when set; otherwise it
creates and uses `.feishu-workspace` under the launch directory. Each Feishu
chat gets its own workspace below that root, keeping gateway deployment files
and different chat sessions separate from the files each agent run can read and
edit.

The first callback endpoint is `POST /feishu/events`. It supports Feishu URL
verification, text message receive events, tenant access token caching, plain
text replies, in-process message deduplication, in-process per-chat sessions,
unsupported-message replies, and interactive approval cards for Feishu tool
calls that match the default `ask` policy. Encrypted callbacks, persistent
deduplication, persistent sessions, and task scheduling are still later
integration work.

For Linux server deployment, nginx reverse proxy setup, and release binary
usage, see `docs/usage/feishu.md`.

## Provider Configuration

Runtime configuration is read from environment variables and `.env` via
`dotenvy`. Start from `.env.example` when using a real provider.

Supported values:

- `TINY_CLAW_PROVIDER=mock` uses the built-in deterministic provider.
- `TINY_CLAW_PROVIDER=openai-compatible` sends chat completion requests to
  `{TINY_CLAW_BASE_URL}/chat/completions`.
- `TINY_CLAW_PROVIDER=claude-compatible` sends Messages API requests to
  `{TINY_CLAW_BASE_URL}/v1/messages`.

Common variables:

- `TINY_CLAW_API_KEY`: required for real providers.
- `TINY_CLAW_BASE_URL`: provider base URL.
- `TINY_CLAW_MODEL`: model name.
- `TINY_CLAW_TIMEOUT_SECONDS`: HTTP timeout, default `60`.
- `TINY_CLAW_STREAM`: `true` by default; set `false` to print complete messages
  after each provider call.
- `TINY_CLAW_SKILLS`: optional comma-separated skill ids loaded from
  `.tiny-claw/skills/<skill-id>/SKILL.md`.
- `TINY_CLAW_TRACE`: optional tracing mode. Supported values are `off`, `json`,
  `debug`, `otlp`, and `both`. `json` and `debug` write trace files under
  `.tiny-claw/traces/`.
- `TINY_CLAW_OTLP_ENDPOINT`: OpenTelemetry Collector base URL for `otlp` or
  `both` tracing modes, for example `http://localhost:4318`. The runtime sends
  traces to `/v1/traces`.
- `LANGFUSE_BASE_URL`, `LANGFUSE_PUBLIC_KEY`, and `LANGFUSE_SECRET_KEY`: when
  all three are present, tracing defaults to `otlp` and sends OTLP/HTTP JSON to
  `{LANGFUSE_BASE_URL}/api/public/otel/v1/traces` with Langfuse Basic Auth.
  Self-hosted Langfuse must be v3.22.0 or newer. Set `TINY_CLAW_TRACE=off` to
  explicitly disable export, or `both` to keep local JSON traces too.

Claude-compatible providers also use:

- `TINY_CLAW_MAX_TOKENS`: maximum response tokens, default `4096`.
- `TINY_CLAW_ANTHROPIC_VERSION`: Anthropic API version header, default
  `2023-06-01`.
