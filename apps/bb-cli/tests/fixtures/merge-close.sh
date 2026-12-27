#!/bin/bash
json_args() {
  json_out='['
  sep=''
  for a in "$@"; do
    esc="${a//\\/\\\\}"
    esc="${esc//\"/\\\"}"
    json_out="${json_out}${sep}\"${esc}\""
    sep=','
  done
  json_out="${json_out}]"
}
while [ $# -gt 0 ]; do
  case "$1" in
    --autostart=false) shift ;;
    --timeout) shift 2 ;;
    *) break ;;
  esac
done
if [ "$1" = "whoami" ]; then exit 1; fi
if [ "$1" = "session" ] && [ "$2" = "ls" ]; then
  printf '{"sessions":[{"session_id":"repo-session"}]}\n'
  exit 0
fi
if [ "$1" = "window" ] && [ "$2" = "ls" ]; then
  printf '{"windows":[{"window_id":"win-merge","label":"⎇ %s - merge-app","layers":[{"blocks":[{"block_id":"blk-merge","creator_name":"com.superlogical.terminal"}]}]}]}\n' "$FAKE_BRANCH"
  exit 0
fi
if [ "$1" = "block" ] && [ "$2" = "call" ]; then
  printf '{"foreground":{"cwd":"%s"}}\n' "$FAKE_TARGET"
  exit 0
fi
exists=false
[ -e "$FAKE_TARGET" ] && exists=true
json_args "$@"
printf '{"tool":"rex","args":%s,"checkoutExists":%s}\n' "$json_out" "$exists" >> "$FAKE_RECEIPT"
