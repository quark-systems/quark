#!/bin/bash
# Runs on a node or core: dials each "host port expect why" line on stdin
# and prints ok or FAIL for each. Exits 1 if any flow is not as expected.
fail=0
while IFS=$'\t' read -r host port expect why; do
  [ -n "$host" ] || continue
  if timeout 4 bash -c "exec 3<>/dev/tcp/$host/$port" 2>/dev/null; then got=open; else got=closed; fi
  if [ "$got" = "$expect" ]; then
    printf 'ok    %-28s %-5s %-6s %s\n' "$host" "$port" "$got" "$why"
  else
    printf 'FAIL  %-28s %-5s %-6s (want %s) %s\n' "$host" "$port" "$got" "$expect" "$why"
    fail=1
  fi
done
exit $fail
