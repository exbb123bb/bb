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
tool="${0##*/}"
# Strip leading --autostart=false and --timeout <n>
while [ $# -gt 0 ]; do
  case "$1" in
    --autostart=false) shift ;;
    --timeout) shift 2 ;;
    *) break ;;
  esac
done
if [ "$1" = "whoami" ]; then
  [ -n "$FAKE_ENDPOINT" ] || exit 1
  printf '{"endpoint":"%s","principal":{"transport":"unix"}}\n' "$FAKE_ENDPOINT"
  exit 0
fi
if [ "$tool" = "herdr-app" ] && [ "$1" = "ls" ]; then
  printf '{"spaces":[{"id":"local","machine":null,"folder":"%s"},{"id":"remote","machine":"remote-machine","folder":"%s"},{"id":"other","machine":null,"folder":"%s"}]}\n' "$FAKE_TARGET" "$FAKE_TARGET" "$FAKE_OTHER"
  exit 0
fi
if [ "$1" = "session" ] && [ "$2" = "ls" ]; then
  printf '{"sessions":[{"session_id":"repo-session"}]}\n'
  exit 0
fi
if [ "$1" = "window" ] && [ "$2" = "ls" ]; then
  printf '{"windows":[{"window_id":"matched","label":"⎇ close-app - rex-branch","layers":[{"blocks":[{"block_id":"matched","creator_name":"com.superlogical.terminal"}]}]},{"window_id":"unrelated","label":"⎇ close-app - rex-branch","layers":[{"blocks":[{"block_id":"unrelated","creator_name":"com.superlogical.terminal"}]}]}]}\n'
  exit 0
fi
if [ "$1" = "block" ] && [ "$2" = "call" ]; then
  case " $* " in
    *" matched "*) cwd="$FAKE_TARGET" ;;
    *) cwd="$FAKE_OTHER" ;;
  esac
  printf '{"foreground":{"cwd":"%s"}}\n' "$cwd"
  exit 0
fi
exists=false
[ -e "$FAKE_TARGET" ] && exists=true
json_args "$@"
printf '{"tool":"%s","args":%s,"checkoutExists":%s}\n' "$tool" "$json_out" "$exists" >> "$FAKE_RECEIPT"
if [ -n "$FAKE_CLOSE_FAIL" ]; then
  echo "could not close" >&2
  exit 1
fi
