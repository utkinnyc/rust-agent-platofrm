#!/bin/sh
# Fake `claude`: starts a grandchild, prints one event, then hangs. The runner must time
# out and kill the whole process group (grandchild included).
cat > /dev/null
sleep 300 &
echo $! > "$FAKE_RECORD_DIR/grandchild.pid"
echo '{"type":"system","subtype":"init","session_id":"sess-hang","mcp_servers":[]}'
sleep 300
