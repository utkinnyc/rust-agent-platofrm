#!/bin/sh
# Fake `claude`: garbage on stdout, no result event, the MCP config (with the token)
# echoed to stderr, non-zero exit. The runner must report an error and redact the token.
cat > /dev/null
echo 'this is not json'
echo '{"type":"assistant","message":'
echo "crashed; config was $(cat ../mcp.json)" >&2
exit 3
