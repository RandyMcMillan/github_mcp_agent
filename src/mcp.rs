use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
};

use crate::docker;

static REQUEST_ID: AtomicU64 = AtomicU64::new(1);

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Tool {
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

impl McpClient {
    pub async fn new(github_token: &str, toolsets: &str) -> Result<Self> {
        let docker: PathBuf = docker::ensure_ready().await?;

        let mut child = Command::new(&docker)
            .args([
                "run",
                "-i",
                "--rm",
                "-e",
                "GITHUB_PERSONAL_ACCESS_TOKEN",
                "-e",
                "GITHUB_TOOLSETS",
                docker::IMAGE,
            ])
            .env("GITHUB_PERSONAL_ACCESS_TOKEN", github_token)
            .env("GITHUB_TOOLSETS", toolsets)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("Failed to spawn {}", docker.display()))?;

        let stdin = child.stdin.take().context("Failed to get child stdin")?;
        let stdout = child.stdout.take().context("Failed to get child stdout")?;
        let lines = BufReader::new(stdout).lines();

        let mut client = Self {
            child,
            stdin,
            lines,
        };
        client.initialize().await?;
        Ok(client)
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = REQUEST_ID.fetch_add(1, Ordering::SeqCst);
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.write_line(&request).await?;

        // Read until we get the response matching our id (skip notifications)
        loop {
            let line = self
                .lines
                .next_line()
                .await?
                .context("MCP server closed the connection unexpectedly")?;

            if line.trim().is_empty() {
                continue;
            }

            let resp: Value =
                serde_json::from_str(&line).context("Failed to parse MCP server response")?;

            if resp.get("id").is_none() {
                // notification — skip
                continue;
            }

            if resp["id"] == id {
                if let Some(err) = resp.get("error") {
                    bail!("MCP error: {err}");
                }
                return Ok(resp["result"].clone());
            }
        }
    }

    async fn send_notification(&mut self, method: &str) -> Result<()> {
        let notif = json!({ "jsonrpc": "2.0", "method": method });
        self.write_line(&notif).await
    }

    async fn write_line(&mut self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_string(value)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn initialize(&mut self) -> Result<()> {
        self.send_request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "github-mcp-agent-rs", "version": "0.1.0" }
            }),
        )
        .await?;
        self.send_notification("notifications/initialized").await
    }

    pub async fn list_tools(&mut self) -> Result<Vec<Tool>> {
        let result = self.send_request("tools/list", json!({})).await?;
        let tools: Vec<Tool> = serde_json::from_value(result["tools"].clone())
            .context("Failed to parse tools list from MCP server")?;
        Ok(tools)
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        Ok(self.call_tool_detailed(name, arguments).await?.text)
    }

    /// Direct tool call — returns the text payload plus the server's isError
    /// flag so non-LLM callers (the `call` subcommand) can map exit codes and
    /// keep stdout free of progress noise.
    pub async fn call_tool_detailed(&mut self, name: &str, arguments: Value) -> Result<ToolResult> {
        let result = self
            .send_request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Newer MCP servers return `structuredContent` (JSON) alongside text
        // content blocks — prefer it so nothing is lost on direct calls.
        let has_structure = result
            .get("structuredContent")
            .is_some_and(|v| match v {
                Value::Null => false,
                Value::Object(o) => !o.is_empty(),
                _ => true,
            });
        let text = if has_structure {
            serde_json::to_string_pretty(&result["structuredContent"])?
        } else if let Some(content) = result["content"].as_array() {
            let extracted = content
                .iter()
                .filter_map(|item| {
                    if item["type"] == "text" {
                        item["text"].as_str().map(str::to_owned)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            if extracted.is_empty() && !content.is_empty() {
                // Non-text content blocks only — keep the full envelope.
                serde_json::to_string_pretty(&result)?
            } else {
                extracted
            }
        } else {
            serde_json::to_string_pretty(&result)?
        };
        Ok(ToolResult { is_error, text })
    }
}

/// Outcome of a `tools/call` request: the payload text and whether the server
/// flagged it as an error (tool-level failure vs transport-level failure).
pub struct ToolResult {
    pub is_error: bool,
    pub text: String,
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}
