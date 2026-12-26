#!/bin/sh
# Fake `claude`: records argv (NUL-separated), environment, cwd, cwd listing, stdin and
# the MCP config into $FAKE_RECORD_DIR, then reports success.
d="$FAKE_RECORD_DIR"
printf '%s\0' "$@" > "$d/argv"
env | sed 's/^ANTHROPIC_API_KEY=.*/ANTHROPIC_API_KEY=redacted/' > "$d/env"
pwd > "$d/cwd"
ls -A > "$d/cwd_listing"
cat > "$d/stdin"
cat ../mcp.json > "$d/mcp.json"
echo '{"type":"result","subtype":"success","is_error":false,"result":"recorded","total_cost_usd":0,"num_turns":1}'
