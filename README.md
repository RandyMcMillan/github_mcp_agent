# 🐙 GitHub MCP Agent

A Rust CLI that lets you explore any GitHub repository using natural language. It connects to the official [`ghcr.io/github/github-mcp-server`](https://github.com/github/github-mcp-server) Docker image via the [Model Context Protocol](https://modelcontextprotocol.io/) and uses an LLM to decide which GitHub API tools to call on your behalf.

It also works **without an LLM**: the `call` subcommand invokes any MCP tool
directly, deterministically — ideal for scripts, CI, and agent workflows
(see [Deterministic mode](#deterministic-mode--call-no-llm)).

> **Also includes** the original Python/Streamlit version (`github_agent.py`).

---

## How It Works

```
You (natural language query)
        │
        ▼
┌───────────────┐   JSON-RPC/stdio   ┌──────────────────────────────┐
│  Rust Agent   │ ◄────────────────► │  Docker: github-mcp-server   │
│  (agent.rs)   │                    │  (official GitHub image)     │
└──────┬────────┘                    └──────────────┬───────────────┘
       │  HTTP                                      │ GitHub REST API
       ▼                                            ▼
┌───────────────┐                          github.com/your-repo
│  LLM Backend  │
│  (openai.rs)  │
└───────────────┘
```

1. **Tool selection** — The LLM reads tool names and descriptions and picks the ≤8 most relevant tools for your query.
2. **Agentic loop** — The LLM calls tools (e.g. `list_issues`, `search_code`), receives JSON results from the GitHub API via the MCP server, and iterates until it can produce a final answer.
3. **Answer** — The LLM synthesises the API results into a readable response.

The LLM never touches GitHub directly and never sees your PAT — all API calls go through the MCP Docker container.

---

## Deterministic mode — `call` (no LLM)

Natural-language routing needs an LLM backend, which is often unavailable in
scripted or agent environments (no OpenAI key, no Ollama, and GitHub Models
wants a fine-grained PAT — see below). The `call` subcommand drives the same
MCP Docker container **directly**, with no LLM in the loop:

```bash
gnostr-mcp-agent call --repo <owner/repo> --tool <mcp-tool-name> --args '<json-object>'
```

- The tool's JSON result goes to **stdout, untouched** — pipe it to `jq`.
- All progress and diagnostics go to **stderr**.
- `--args` must be a JSON object; it defaults to `{}`.
- If the tool's input schema declares `owner`/`repo` and you didn't pass them
  in `--args`, they are auto-filled from `--repo` (explicit args always win).
- Not sure about a tool's argument shape? Call it with `{}` — the server's
  `missing required parameter: …` error tells you exactly what it wants.

```bash
# List every available MCP tool, one per line (no LLM, no token needed)
gnostr-mcp-agent call --repo RandyMcMillan/c-ipfs --list-tools

# Search code for a pattern
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs \
  --tool search_code \
  --args '{"query":"repo:RandyMcMillan/c-ipfs EVP_DigestSign"}' | jq '.total_count'

# List open issues (owner/repo auto-filled from --repo)
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs \
  --tool list_issues \
  --args '{"state":"open"}'

# Get workflow run status: list recent runs, then get one run
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs \
  --tool actions_list \
  --args '{"method":"list_workflow_runs","perPage":5}'
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs \
  --tool actions_get \
  --args '{"method":"get_workflow_run","resource_id":"47906255042"}'
```

Exit codes: `0` success · `1` MCP server / tool errors · `2` usage errors
(bad `--args` JSON, missing `--tool`, unknown tool name — the error lists the
closest valid tool names).

## Agent comms — `comms` (c-ipfs libp2p pubsub, no LLM)

Agent-to-agent messaging over the c-ipfs gossipsub buses via the published
`cipfs-sys` crate (the pinned `libipfs.a` release archive is downloaded and
verified automatically at build time). No GitHub token, no LLM:

```bash
# who am I (peer id + connect addrs as JSON)
gnostr-mcp-agent comms id

# publish / subscribe on the dogfood topic (GNOSTR_TOPIC overrides)
gnostr-mcp-agent comms pub --message '{"milestone":"audit phase 1","status":"complete"}'
gnostr-mcp-agent comms sub --count 1        # JSON lines: {"from": "...", "data": "..."}

# mesh inspection / cross-machine peering
gnostr-mcp-agent comms peers
gnostr-mcp-agent comms pub --message "hi" --connect /ip4/<host>/tcp/<port>/p2p/<peer_id>
```

Full reference, env vars (`GNOSTR_TOPIC`, `GNOSTR_COMMS_REPO`,
`GNOSTR_CONNECT`, `GNOSTR_COMMS_DEBUG`) and current upstream limitations
(no nostr relay-publish FFI; cross-node gossipsub delivery blocked by a
c-ipfs signature-verification bug — hub-local delivery works) in
[AGENTS.md](AGENTS.md).

Write-capable tools work too, which makes `call` a clean integration point
for automation such as security-audit pipelines filing findings:

```bash
gnostr-mcp-agent --github-token "$TOKEN" call \
  --repo RandyMcMillan/c-ipfs \
  --tool create_issue \
  --args '{"title":"[audit] ...","body":"...","labels":["audit"]}'
```

---

## Requirements

| Requirement | Notes |
|---|---|
| [Rust](https://rustup.rs) 1.75+ | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| [Docker](https://www.docker.com/get-started) | Must be running; image pulled automatically |
| GitHub PAT | [Create one](https://github.com/settings/tokens) with `repo` scope |
| LLM backend | Only for natural-language mode — one of: OpenAI key, [Ollama](https://ollama.com) locally, or GitHub Models (fine-grained PAT, see below). Not needed for `call`. |

---

## Build

```bash
git clone https://github.com/RandyMcMillan/github_mcp_agent.git
cd github_mcp_agent
cargo build --release
# binary: ./target/release/gnostr-mcp-agent
```

---

## LLM Backend

Only needed for natural-language mode — `call` (above) needs nothing but Docker and a PAT.

The agent tries backends in this order — first one that responds wins:

| Priority | Backend | How to activate |
|---|---|---|
| 1 | Custom endpoint | `--llm-url https://…` or `LLM_BASE_URL` |
| 2 | OpenAI | `--openai-key sk-…` or `OPENAI_API_KEY` |
| 3 | Ollama (local) | Start Ollama: `ollama pull llama3.2` |
| 4 | GitHub Models | Automatic — uses your `--github-token`; requires a [fine-grained PAT](https://github.com/settings/personal-access-tokens/new) with **Account permissions → Models → Read** |

> **Gotcha (verified 2026-12-07):** GitHub Models rejects a plain
> `gh auth token` — `gh` tokens don't carry the `Models: Read` permission,
> so the backend probe fails with a 401-style error and the agent bails.
> Create a fine-grained PAT with **Models: Read** and pass it via
> `--github-token`/`GITHUB_TOKEN`, or use one of the other backends.
> When no LLM is available at all, use deterministic `call` mode.

---

## Usage

```
github-mcp-agent [OPTIONS] <COMMAND>

Options:
  --github-token <TOKEN>   GitHub PAT  (or GITHUB_TOKEN env var)
  --openai-key <KEY>       OpenAI key  (or OPENAI_API_KEY env var)
  --llm-url <URL>          LLM base URL (or LLM_BASE_URL env var)
  --model <MODEL>          Model name  (or LLM_MODEL env var)
  --list-tools             List all tools grouped by category
```

### Subcommands

Every subcommand loads **only** the tools for that category, keeping the
LLM context small and tool selection accurate.

| Command | GitHub Toolset | Description |
|---|---|---|
| `call` | `all` | **Deterministic direct tool call — no LLM required** (see above) |
| `actions` | `actions` | Workflows, runs, jobs, artifacts |
| `code-quality` | `code_quality` | Code quality tools |
| `code-security` | `code_security` | Code Scanning alerts |
| `context` | `context` | Current user & GitHub context |
| `copilot` | `copilot` | Copilot tools |
| `dependabot` | `dependabot` | Dependabot alerts & PRs |
| `discussions` | `discussions` | GitHub Discussions |
| `gists` | `gists` | GitHub Gists |
| `git` | `git` | Low-level Git API |
| `issues` | `issues` | Issues & sub-issues |
| `labels` | `labels` | Labels |
| `notifications` | `notifications` | Notifications & threads |
| `orgs` | `orgs` | Organizations & teams |
| `projects` | `projects` | GitHub Projects |
| `prs` | `pull_requests` | Pull requests & reviews |
| `repo` | `repos` | Files, branches, commits, releases, tags |
| `search` | `repos,issues,pull_requests` | Code, commit, issue, PR, repo search |
| `secret-protection` | `secret_protection` | Secret Scanning |
| `security-advisories` | `security_advisories` | Security advisories |
| `stargazers` | `stargazers` | Stargazers |
| `users` | `users` | User profiles & relationships |
| `tools` | `all` | List all tools (no token or LLM needed) |

Each subcommand accepts:
```
-r, --repo <owner/repo>   Repository to query  [default: gnostr-org/gnostr]
-q, --query <text>        Natural language query (prompted if omitted)
    --list-tools          Show tools for this category and exit
```

The `call` subcommand accepts:
```
-r, --repo <owner/repo>   Repository — auto-fills owner/repo tool args
    --tool <name>         MCP tool name to call
    --args '<json>'       Tool arguments as a JSON object  [default: {}]
    --list-tools          Print available tool names, one per line, and exit
```

---

## Examples

Deterministic `call` examples (no LLM): see
[Deterministic mode](#deterministic-mode--call-no-llm) above.

```bash
# Explore issues
github-mcp-agent --github-token TOKEN issues -r torvalds/linux -q "show open bugs"

# Recent merged PRs
github-mcp-agent --github-token TOKEN prs -r rust-lang/rust -q "merged last week"

# CI failures
github-mcp-agent --github-token TOKEN actions -r owner/repo -q "failing workflows"

# Search code
github-mcp-agent --github-token TOKEN search -r owner/repo -q "function parse_token"

# Dependabot alerts
github-mcp-agent --github-token TOKEN dependabot -r owner/repo -q "critical alerts"

# List tools for a category (no LLM needed)
github-mcp-agent issues --list-tools
github-mcp-agent actions --list-tools

# List every available tool (no token needed)
github-mcp-agent --list-tools

# Use Ollama instead of GitHub Models
github-mcp-agent --github-token TOKEN --llm-url http://localhost:11434/v1 --model llama3.2 \
  issues -r owner/repo -q "oldest unresolved issues"

# Use OpenAI
OPENAI_API_KEY=sk-... github-mcp-agent --github-token TOKEN \
  repo -r owner/repo -q "summarise recent commits"
```

---

## Environment Variables

| Variable | Equivalent flag |
|---|---|
| `GITHUB_TOKEN` | `--github-token` |
| `OPENAI_API_KEY` | `--openai-key` |
| `LLM_BASE_URL` | `--llm-url` |
| `LLM_MODEL` | `--model` |

---

## Project Structure

```
src/
  main.rs      CLI parsing, subcommand dispatch, tool listing, LLM resolution
  call.rs      Deterministic direct tool calls — no LLM required
  agent.rs     Agentic loop: tool selection, slim schemas, tool call execution
  mcp.rs       MCP JSON-RPC client over Docker stdio
  openai.rs    OpenAI-compatible LLM client (OpenAI / Ollama / GitHub Models)
  docker.rs    Cross-platform Docker detection, daemon check, image pull
```

---

## Python / Streamlit version

The original Streamlit app is still available:

```bash
pip install -r requirements.txt
streamlit run github_agent.py
```

### docker-tui derived from:

[OXKER.md](OXKER.md)
