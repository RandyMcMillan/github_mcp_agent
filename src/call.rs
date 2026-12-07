//! Deterministic direct tool calls — no LLM required.
//!
//! `gnostr-mcp-agent call --repo <owner/repo> --tool <name> --args '<json-object>'`
//! boots the same MCP Docker container as the natural-language path and invokes
//! one named tool. The tool's JSON payload goes to stdout untouched (pipe it to
//! `jq`); all progress and diagnostics go to stderr.
//!
//! Exit codes: 0 success, 1 MCP/server/tool errors, 2 usage errors
//! (bad `--args` JSON, missing `--tool`, unknown tool name).

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::mcp::{McpClient, Tool};

/// Activate every toolset so any tool the server exposes can be called.
const TOOLSETS: &str = "all";

/// Process exit codes returned by [`run`].
pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;

/// Entry point for the `call` subcommand. Returns the process exit code.
pub async fn run(
    github_token: &str,
    repo: &str,
    tool: Option<&str>,
    args: Option<&str>,
    list_tools: bool,
) -> Result<i32> {
    if list_tools {
        eprintln!("🔌 Connecting to GitHub MCP server via Docker…");
        let mut mcp = McpClient::new(github_token, TOOLSETS).await?;
        let tools = mcp.list_tools().await?;
        for t in &tools {
            println!("{}", t.name);
        }
        eprintln!("✅ {} tools", tools.len());
        return Ok(EXIT_OK);
    }

    let Some(tool_name) = tool else {
        eprintln!("error: --tool is required (or pass --list-tools)");
        return Ok(EXIT_USAGE);
    };

    if github_token.is_empty() {
        bail!("GitHub token required. Set GITHUB_TOKEN env var or use --github-token");
    }

    let mut arguments: Value = if let Some(raw) = args {
        match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: --args must be a JSON object: {e}");
                return Ok(EXIT_USAGE);
            }
        }
    } else {
        json!({})
    };
    if !arguments.is_object() {
        eprintln!("error: --args must be a JSON object, got {arguments}");
        return Ok(EXIT_USAGE);
    }

    eprintln!("🔌 Connecting to GitHub MCP server via Docker…");
    let mut mcp = McpClient::new(github_token, TOOLSETS).await?;
    let tools = mcp.list_tools().await?;

    let Some(tool_def) = tools.iter().find(|t| t.name == tool_name) else {
        eprintln!("error: unknown tool '{tool_name}'");
        let suggestions = closest_names(tool_name, &tools);
        if !suggestions.is_empty() {
            eprintln!("did you mean:");
            for s in suggestions {
                eprintln!("  {s}");
            }
        }
        eprintln!("\nuse --list-tools to see all {} available tools", tools.len());
        return Ok(EXIT_USAGE);
    };

    fill_owner_repo(&mut arguments, tool_def, repo);

    let preview = serde_json::to_string(&arguments)
        .map(|p| {
            let short: String = p.chars().take(120).collect();
            if p.chars().count() > 120 {
                format!("{short}…")
            } else {
                short
            }
        })
        .unwrap_or_default();
    eprintln!("🔧 {tool_name} {preview}");

    let result = mcp.call_tool_detailed(tool_name, arguments).await?;
    if result.is_error {
        eprintln!("error: tool '{tool_name}' failed:");
        eprintln!("{}", result.text);
        return Ok(EXIT_ERROR);
    }

    println!("{}", result.text);
    Ok(EXIT_OK)
}

/// Split `owner/repo` into its parts.
fn split_repo(repo: &str) -> Option<(&str, &str)> {
    repo.split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty())
}

/// Auto-fill `owner`/`repo` arguments from `--repo` when the tool's input
/// schema declares them and the caller did not provide them explicitly.
/// Explicit `--args` values always win.
fn fill_owner_repo(arguments: &mut Value, tool_def: &Tool, repo: &str) {
    let Some(props) = tool_def.input_schema.get("properties") else {
        return;
    };
    let Some((owner, repo_name)) = split_repo(repo) else {
        eprintln!("note: --repo '{repo}' is not owner/repo — not filling owner/repo arguments");
        return;
    };
    if let Some(obj) = arguments.as_object_mut() {
        for (key, value) in [("owner", owner), ("repo", repo_name)] {
            if props.get(key).is_some() && !obj.contains_key(key) {
                obj.insert(key.to_string(), Value::from(value));
            }
        }
    }
}

/// Up to 5 tool names closest to `name` — substring matches first (cheapest to
/// spot by eye), then Levenshtein distance.
fn closest_names<'a>(name: &str, tools: &'a [Tool]) -> Vec<&'a str> {
    let needle = name.to_lowercase();
    let mut scored: Vec<(usize, &str)> = tools
        .iter()
        .map(|t| {
            let distance = if t.name.to_lowercase().contains(&needle) {
                0
            } else {
                edit_distance(&needle, &t.name.to_lowercase())
            };
            (distance, t.name.as_str())
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(5).map(|(_, n)| n).collect()
}

/// Classic Levenshtein edit distance over chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != cb))
                .min(prev[j + 1] + 1)
                .min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}
