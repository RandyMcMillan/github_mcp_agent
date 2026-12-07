#!/bin/bash
# Install gnostr-mcp-agent from this checkout onto PATH via cargo.
set -euo pipefail

cargo install --path "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" "$@"
echo "installed: $(command -v gnostr-mcp-agent)"
gnostr-mcp-agent --help >/dev/null && echo "smoke OK"
