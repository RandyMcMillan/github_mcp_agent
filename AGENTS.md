# AGENTS.md — gnostr-mcp-agent

Rust CLI that drives the official `ghcr.io/github/github-mcp-server` Docker
container via MCP. Two modes:

1. **Natural language** — an LLM picks and calls GitHub API tools for you.
2. **Deterministic `call` mode** — you name the MCP tool and its JSON args
   directly. No LLM required. This is the mode scripted/agent use should
   prefer.

The manifest package is `gnostr-mcp-agent`; the binary on PATH is
`gnostr-mcp-agent`. Tracks the c-ipfs project (`RandyMcMillan/c-ipfs`) as its
sibling repo and uses the published `cipfs-sys` crate for the `comms`
subcommand.

## Build / install

```bash
cargo build            # debug build
cargo build --release  # release build
cargo install --path . # install the fresh binary onto PATH
```

Dependencies: Rust 1.93+, Docker running (the MCP server image is pulled
automatically; `cipfs-sys` additionally downloads a pinned `libipfs.a`
release archive from the c-ipfs GitHub releases and needs `curl`/`shasum`/
`tar` for that).

## Deterministic mode — `call` (no LLM)

```bash
gnostr-mcp-agent call --repo <owner/repo> --tool <mcp-tool-name> --args '<json-object>'
```

- Tool JSON goes to stdout untouched (pipe to `jq`); progress/diagnostics to
  stderr; exit codes 0 = success, 1 = MCP server/tool error, 2 = usage error
  (bad `--args` JSON, missing `--tool`, unknown tool with closest-name
  suggestions).
- `owner`/`repo` args are auto-filled from `--repo` when the tool schema
  declares them; explicit `--args` values always win.
- Discover arg shapes by calling with `{}` — the server's
  `missing required parameter: …` error tells you what it wants.
- `gnostr-mcp-agent call --repo <owner/repo> --list-tools` prints all tool
  names, one per line (works without a token).

Real examples (verified against RandyMcMillan/c-ipfs):

```bash
# Search code for a pattern
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs --tool search_code \
  --args '{"query":"repo:RandyMcMillan/c-ipfs EVP_DigestSign"}'

# List open issues (owner/repo auto-filled from --repo)
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs --tool list_issues \
  --args '{"state":"open"}'

# Workflow run status: list recent runs, then get one run
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs --tool actions_list \
  --args '{"method":"list_workflow_runs","perPage":5}'
gnostr-mcp-agent --github-token "$(gh auth token)" call \
  --repo RandyMcMillan/c-ipfs --tool actions_get \
  --args '{"method":"get_workflow_run","resource_id":"47906255042"}'
```

## LLM backend (natural-language mode only)

The agent tries, in order: custom `--llm-url`/`LLM_BASE_URL` → OpenAI
(`--openai-key`/`OPENAI_API_KEY`) → local Ollama → GitHub Models (uses your
`--github-token`).

> **Gotcha (verified 2026-12-07):** GitHub Models rejects a plain
> `gh auth token` — it lacks the `Models: Read` permission and the backend
> probe fails with a 401-style error. Use a fine-grained PAT with
> **Account permissions → Models → Read**, another backend, or `call` mode.
> `call` mode needs no LLM at all.

## Agent comms — `comms` (libp2p pubsub over c-ipfs, no LLM)

Decentralized agent-to-agent messaging on the c-ipfs gossipsub buses via the
published `cipfs-sys` crate (FFI to `libipfs.a`). Every invocation boots a
short-lived online c-ipfs node from a local repo (initialized automatically).

```bash
gnostr-mcp-agent comms id     [--repo-path DIR] [--connect MULTIADDR]...
gnostr-mcp-agent comms pub    --topic TOPIC --message TEXT [options]
gnostr-mcp-agent comms sub    --topic TOPIC [--count N] [options]
gnostr-mcp-agent comms peers  --topic TOPIC [options]
```

- `id` — print `{"peer_id","listening_addrs"}` and exit (use it to build
  `--connect` addresses for other machines).
- `pub` — publish one message; waits up to `--settle-ms` (default 8000) for
  a non-empty gossipsub mesh, then publishes (warns on stderr if the mesh
  is still empty — gossipsub needs mesh peers to propagate).
- `sub` — stream received messages to stdout as JSON lines
  `{"from":"<peer>","data":"<text>"}`; runs until Ctrl-C or `--count N`.
- `peers` — print the topic's mesh peer IDs as a JSON array.
- Env: `GNOSTR_TOPIC` (default `gnostr-mcp-agent`), `GNOSTR_COMMS_REPO`
  (default `~/.gnostr-mcp-agent/comms-repo`), `GNOSTR_CONNECT`
  (comma-separated multiaddrs). Flags override env.
- On a LAN, nodes find each other via mDNS; across machines, pass
  `--connect /ip4/<host>/tcp/<port>/p2p/<peer_id>` from `comms id`.

### Known bindings gap (as of cipfs-sys 0.3.5)

The FFI exposes nostr key generation and event **sign/verify**
(`ipfs_ffi_nostr_event_sign` supports arbitrary kinds incl. kind-1) but no
nostr **relay-publish** function, so `comms` implements the libp2p pubsub
bus only. `GNOSTR_RELAYS` is intentionally unwired until a publish binding
lands in c-ipfs (`scripts/check_rust_bindings.sh` owns that gate — do not
hand-add externs to cipfs-sys; file the gap upstream instead).

## c-ipfs security-audit workflow

`call` mode is the integration point for feeding findings from audits of
`RandyMcMillan/c-ipfs` back into the repo (the `gnostr-mcp-agent` audit
role):

```bash
gnostr-mcp-agent --github-token "$TOKEN" call \
  --repo RandyMcMillan/c-ipfs --tool create_issue \
  --args '{"title":"[audit] ...","body":"...","labels":["audit"]}'
```

Mirror audit milestones onto the `comms` pubsub topic so mesh peers (and
other agents) see progress:

```bash
gnostr-mcp-agent comms pub --topic gnostr-mcp-agent \
  --message '{"milestone":"audit phase 1","status":"complete"}'
```

## Repo conventions

- **Never push without an explicit order.** Commits stay local on `master`.
- One topic per commit; commit verified work immediately, don't stack
  uncommitted edits.
- The oxker-derived docker TUI (`src/app_data`, `src/docker_data`,
  `src/input_handler`, `src/ui`, `src/exec.rs`, `examples/oxker.rs`) is
  legacy heritage — leave it alone; don't refactor or remove it. Its insta
  snapshot tests fail in some terminal environments (pre-existing; do not
  "fix" by deleting snapshots).
- Keep the stdout/stderr contract: **tool JSON on stdout, human progress on
  stderr** — `call` and `comms` are both pipeable.
- The `cipfs-sys` dependency must stay a crates.io version pin (never a
  path dep); bump it only to published versions.
- `.github/workflows/release.yml` fires on `v*.*.*` tags and expects the
  tag to equal `Cargo.toml` `version`.

## Test

```bash
cargo build
cargo clippy
./target/debug/gnostr-mcp-agent call --repo RandyMcMillan/c-ipfs --list-tools
```

There is no unit-test suite for the CLI paths yet; verification is
build + clippy + live smoke runs (read-only tool calls) against
`RandyMcMillan/c-ipfs`.
