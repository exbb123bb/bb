"""Exercise the CLI in a real PTY with the isolated Cargo integration fixture."""
import fcntl
import json
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time
from pathlib import Path

cli = sys.argv[1]
scenario = sys.argv[2] if len(sys.argv) > 2 else "all"
home = Path(os.environ["HOME"])
settings = Path.cwd() / ".bb/settings.json"


def state():
    return json.loads(next(Path.cwd().parent.glob(".bb/reviews/*/*/review.json")).read_text())


def findings():
    return json.loads(subprocess.check_output([cli, "findings", "list", "--json"]))["findings"]


def update(*args):
    subprocess.run([cli, "findings", "update", findings()[0]["key"], *args], check=True, capture_output=True)


def rerun(title):
    subprocess.run([cli, "review", "run", "one", "--force"], check=True, capture_output=True,
                   env={**os.environ, "WAIT": "0", "TITLE": title})


record = home / "receipt"

FAKE_HOST_SH = r"""#!/bin/bash
receipt="$HOME/receipt"
write_json_args() {
  {
    printf '['
    sep=''
    for a in "$@"; do
      s="$a"
      s="${s//\\/\\\\}"
      s="${s//\"/\\\"}"
      printf '%s"%s"' "$sep" "$s"
      sep=','
    done
    printf ']'
  } > "$receipt"
}
if [ "$1" = "whoami" ]; then
  printf '{"endpoint":"unix:///local","principal":{"transport":"unix"},"block_id":"B1"}\n'
  exit 0
fi
if [ "$1" = "server" ]; then
  printf '{"core":{"id":"local"},"pid":123}\n'
  exit 0
fi
if [ "$1" = "--autostart=false" ]; then
  shift 3
  if [ "$1" = "session" ] && [ "$2" = "ls" ]; then
    printf '{"sessions":[{"session_id":"test-session"}]}\n'
    exit 0
  fi
  if [ "$1" = "window" ] && [ "$2" = "ls" ]; then
    printf '{"windows":[{"window_id":"test-window","label":"⎇ repo - wt-ui-test","layers":[{"blocks":[{"block_id":"test-block","creator_name":"com.superlogical.terminal"}]}]},{"window_id":"merge-window","label":"⎇ repo - wt-ui-merge","layers":[{"blocks":[{"block_id":"merge-block","creator_name":"com.superlogical.terminal"}]}]}]}\n'
    exit 0
  fi
  if [ "$1" = "block" ] && [ "$2" = "call" ]; then
    IFS= read -r raw < "$receipt"
    cwd=""
    if [[ "$raw" =~ \"--cwd\",\"([^\"]+)\" ]]; then
      cwd="${BASH_REMATCH[1]}"
    fi
    printf '{"foreground":{"cwd":"%s"}}\n' "$cwd"
    exit 0
  fi
  if [ "$1" = "window" ] && [ "$2" = "close" ]; then
    write_json_args "$@"
    exit 0
  fi
  exit 1
fi
write_json_args "$0" "$@"
printf '{"session_id":"test-session"}\n'
"""

for name in ("rex", "hc"):
    tool = home / name
    tool.write_text(FAKE_HOST_SH)
    tool.chmod(0o755)
os.environ.pop("HC_TERMINAL_ID", None)
os.mkdir("nested dir")
os.chdir("nested dir")

master = None
slave = None
child = None
initial = None
stream_buf = b""
vterm_w = 120
vterm_h = 23
vterm_grid = []
vterm_cx = 0
vterm_cy = 0


def vterm_reset(w, h):
    global vterm_w, vterm_h, vterm_grid, vterm_cx, vterm_cy
    vterm_w, vterm_h = w, h
    vterm_grid = [[" "] * w for _ in range(h)]
    vterm_cx, vterm_cy = 0, 0


def vterm_feed(raw: bytes):
    global vterm_cx, vterm_cy
    text = raw.decode("utf-8", errors="ignore")
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "\x1b":
            if i + 1 < n and text[i + 1] == "[":
                j = i + 2
                while j < n and not ("@" <= text[j] <= "~"):
                    j += 1
                if j < n:
                    params = text[i + 2 : j]
                    cmd = text[j]
                    if cmd in ("H", "f"):
                        parts = params.split(";") if params else []
                        row = int(parts[0]) - 1 if len(parts) >= 1 and parts[0].isdigit() else 0
                        col = int(parts[1]) - 1 if len(parts) >= 2 and parts[1].isdigit() else 0
                        vterm_cy = max(0, min(vterm_h - 1, row))
                        vterm_cx = max(0, min(vterm_w - 1, col))
                    elif cmd == "J" and params in ("", "2", "3"):
                        for r in range(vterm_h):
                            vterm_grid[r] = [" "] * vterm_w
                    elif cmd == "K" and params in ("", "0"):
                        if 0 <= vterm_cy < vterm_h:
                            for c in range(vterm_cx, vterm_w):
                                vterm_grid[vterm_cy][c] = " "
                    i = j + 1
                    continue
            elif i + 1 < n and text[i + 1] == "]":
                # Skip OSC sequence (e.g. OSC 52 clipboard) terminated by BEL or ST.
                j = i + 2
                while j < n:
                    if text[j] == "\x07":
                        j += 1
                        break
                    if text[j] == "\x1b" and j + 1 < n and text[j + 1] == "\\":
                        j += 2
                        break
                    j += 1
                i = j
                continue
            i += 1
            continue
        if ch == "\r":
            vterm_cx = 0
        elif ch == "\n":
            vterm_cy = min(vterm_h - 1, vterm_cy + 1)
        elif ord(ch) >= 0x20:
            if 0 <= vterm_cy < vterm_h and 0 <= vterm_cx < vterm_w:
                vterm_grid[vterm_cy][vterm_cx] = ch
                vterm_cx += 1
        i += 1


def vterm_text():
    return "\n".join("".join(row) for row in vterm_grid)


def resize(width, height=23):
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
    vterm_reset(width, height)


def start():
    global master, slave, child, initial, stream_buf
    stream_buf = b""
    master, slave = pty.openpty()
    resize(120)
    initial = termios.tcgetattr(slave)
    env = {**os.environ, "NO_COLOR": ""}
    child = subprocess.Popen(
        [cli, "ui"], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True
    )
    expect("Local", "\x1b[?2026h", "\x1b[?2026l")


def open_review():
    send("R")
    expect("example.js:1")


def drain(duration=0.12):
    global stream_buf
    data = stream_buf
    stream_buf = b""
    until = time.monotonic() + duration
    while time.monotonic() < until:
        remaining = max(0.0, until - time.monotonic())
        if select.select([master], [], [], remaining)[0]:
            data += os.read(master, 65536)
    if data:
        vterm_feed(data)
    return data


def send(data):
    os.write(master, data.encode())


FIXED_COLOR_RE = re.compile(rb"\x1b\[(?:48;|38;2;)")
PALETTE_RE = re.compile(rb"\x1b\[38;5;(\d+)m")


def expect(*texts, screen_pattern=None):
    global stream_buf
    encoded = [text.encode() for text in texts]
    until = time.monotonic() + 8
    seen = b""

    def matches(frame_bytes, full_seen):
        screen = vterm_text()
        if screen_pattern is not None and not re.search(screen_pattern, screen):
            return False
        for text, enc in zip(texts, encoded):
            if "\x1b" in text:
                if enc not in full_seen:
                    return False
            elif enc not in frame_bytes and enc not in full_seen and text not in screen:
                return False
        return True

    while True:
        # Process complete DEC 2026 frames first so we never mix old and new frames,
        # while still preserving any subsequent frames in stream_buf.
        while b"\x1b[?2026l" in stream_buf:
            idx = stream_buf.index(b"\x1b[?2026l") + len(b"\x1b[?2026l")
            frame = stream_buf[:idx]
            stream_buf = stream_buf[idx:]
            seen += frame
            vterm_feed(frame)
            if matches(frame, seen):
                assert not FIXED_COLOR_RE.search(seen), "fixed terminal colors"
                palette = PALETTE_RE.findall(seen)
                assert all(int(index) <= 15 for index in palette), palette
                return
        # Handle teardown / OSC sequences emitted outside DEC 2026 frames (e.g. \x1b[?1049l, OSC 52).
        # A partial redraw may already contain the expected text. Wait for its frame end.
        outside_frame = stream_buf.partition(b"\x1b[?2026h")[0]
        if screen_pattern is None and outside_frame and all(t in outside_frame for t in encoded):
            end = max(stream_buf.find(t) + len(t) for t in encoded)
            chunk = seen + stream_buf[:end]
            vterm_feed(stream_buf[:end])
            stream_buf = stream_buf[end:]
            assert not FIXED_COLOR_RE.search(chunk), "fixed terminal colors"
            palette = PALETTE_RE.findall(chunk)
            assert all(int(index) <= 15 for index in palette), palette
            return
        remaining = until - time.monotonic()
        if remaining <= 0:
            raise AssertionError((texts, screen_pattern, (seen + stream_buf)[-1800:]))
        if select.select([master], [], [], min(0.05, remaining))[0]:
            stream_buf += os.read(master, 65536)


def restored():
    expect("\x1b[?1049l")
    assert child.wait(3) == 0
    assert termios.tcgetattr(slave) == initial
    os.close(slave)
    os.close(master)


def settings_usage():
    tools = home / "quota-tools"
    tools.mkdir()
    provider = tools / "agy"
    provider.write_text(
        """#!/bin/bash
IFS= read -r state < "$HOME/quota-state"
[ "$state" = "unavailable" ] && exit 1
printf '{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini models","buckets":[{"id":"gemini-5h","remaining_fraction":%s,"reset_time":"2000-01-01T00:00:00Z"}]}]}}}\\n' "$state"
"""
    )
    provider.chmod(0o755)
    codex = tools / "codex"
    codex.write_text(
        """#!/bin/bash
[ "$1" = "app-server" ] && [ $# -eq 1 ] || exit 1
IFS= read -r state < "$HOME/quota-state"
[ "$state" = "unavailable" ] && exit 1
while IFS= read -r line; do
  id=""
  if [[ "$line" =~ \\"id\\":([0-9]+) ]]; then
    id="${BASH_REMATCH[1]}"
  fi
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"method":"test-notification"}\\n{"id":%s,"result":{}}\\n' "$id" ;;
    *'"method":"initialized"'*) ;;
    *'"method":"account/read"'*)
      printf '{"method":"test-notification"}\\n{"id":%s,"result":{"account":{"type":"chatgpt"}}}\\n' "$id" ;;
    *'"method":"account/rateLimits/read"'*)
      printf '{"method":"test-notification"}\\n{"id":%s,"result":{"rateLimits":{"secondary":{"usedPercent":80}}}}\\n' "$id"
      exit 0 ;;
  esac
done
"""
    )
    codex.chmod(0o755)
    claude = tools / "claude"
    claude.write_text("#!/bin/sh\nexit 1\n")
    claude.chmod(0o755)

    state = home / "quota-state"
    state.write_text("0.75")
    original_path = os.environ["PATH"]
    os.environ["PATH"] = f"{tools}:{original_path}"
    try:
        start()
    finally:
        os.environ["PATH"] = original_path
    open_review()
    drain(0.02)
    send("U")
    assert drain(0.05) == b""
    send("?")
    expect("Toggle queue")
    send("\x1b")
    expect("example.js:1")
    send("S")
    expect("5-hour (resetting)", "25%")
    resize(80, 21)
    child.send_signal(signal.SIGWINCH)
    expect("Weekly", "80%")
    send("\x1b[6~")  # Page Down scrolls Usage within Settings.
    expect("5-hour (resetting)", "25%")
    send("\x1b[<64;4;17M")  # Wheel up over Usage.
    send("\x1b[5~")  # Page Up returns to the first quota.
    expect("Weekly", "80%")
    send("j\r")
    expect("Settings · Review · Model")
    send("\x1b")
    expect("Weekly", "80%")
    resize(120)
    child.send_signal(signal.SIGWINCH)
    expect("5-hour (resetting)", "25%", "refresh quotas")
    state.write_text("0.60")
    send("u")
    expect("5-hour (resetting)", "40%", "refresh quotas")
    state.write_text("unavailable")
    send("u")
    expect("No quota data available.")
    send("q")
    restored()


def tabs_and_files():
    start()
    send("\x1b[<0;26;1M")
    expect("example.js:1")
    send("\x1b[<0;15;1M")
    expect("Staged Changes")
    send("\x1b[<0;38;1M")
    expect("Repository profiles")
    send("R")
    expect("example.js:1")
    icon_fixture = Path("icon.rs")
    icon_fixture.write_text("// automatic preview\n// second line\n")
    send("F")
    expect("\ue5ff")  # Closed folder
    send("\r")
    expect("\ue5fe")  # Open folder
    send("j")
    expect("// automatic preview")  # Tree navigation alone previews the file.
    send("\rjy")
    expect("Ly8gc2Vjb25kIGxpbmU=", "Sent to terminal clipboard")
    send("\t")
    expect("\ue68b")  # Seti Rust
    send("j")
    expect("const")
    drain(0.02)
    send("\x1b[<0;5;6M")
    time.sleep(0.01)
    send("\x1b[<0;5;6m")
    clicked = drain(0.10)
    assert b"// automatic preview" in clicked, clicked[-400:]
    assert b"Loading preview" not in clicked, clicked[-400:]
    assert b"\x1b[2J" not in clicked, clicked[-400:]
    assert clicked.count(b"\x1b[?2026h") == 1, clicked.count(b"\x1b[?2026h")
    send("\x1b[<0;5;7M")
    time.sleep(0.01)
    send("\x1b[<0;5;7m")
    expect("const")
    send("i")
    expect("▪")
    send("i")
    expect("\ue60c")
    send("/EXAMPLE.JS\r\r")
    expect("Tab", "tree")
    send("]vy")
    expect("Y29uc3QgeD0x", "Sent to terminal clipboard")
    prefs = json.loads((Path.cwd().parent / ".bb/files.json").read_text())
    assert prefs["width"] == 43 and not prefs["plain_icons"]
    resize(48)
    child.send_signal(signal.SIGWINCH)
    expect("\x1b[2J", "‹ Files")
    send("\t")
    expect("/ EXAMPLE.JS")
    resize(120)
    child.send_signal(signal.SIGWINCH)
    expect("\x1b[2J", "│")
    send("C")
    expect("Staged Changes")
    send("\x1b[<0;4;1M")
    expect("/ EXAMPLE.JS")
    send("S")
    expect("Repository profiles")
    send("R")
    expect("example.js:1")
    icon_fixture.unlink()
    # Switch directly between Files and Changes without losing the Files filter.
    send("\x1b[<0;15;1M")
    expect("Staged Changes")
    send("F")
    expect("/ EXAMPLE.JS")
    send("C")
    expect("Staged Changes")
    send("?")
    expect("Changes shortcuts")
    send("\x1b")
    expect("Staged Changes")
    send("S")
    expect("Repository profiles")
    send("R")
    expect("example.js:1")
    send("q")
    restored()


def review_notes_fix_settings():
    start()
    open_review()
    send("e")
    expect("+1 | const x=1")
    resize(48)
    child.send_signal(signal.SIGWINCH)
    expect("Actions")
    send("\x1b[<0;3;")
    time.sleep(0.01)
    send("3M")
    expect("Toggle queue")
    send("\x1b")
    expect("Actions")
    send("n")
    expect("Editing")
    update("--mark", "queued")
    send("\x1b[200~qFf中\nline\x1b[201~")
    expect("Saved")
    assert tuple(findings()[0][k] for k in ("note", "mark")) == ("qFf中\nline", "queued")
    send("!")
    expect("Saving…")
    expect("Saved")
    assert tuple(findings()[0][k] for k in ("note", "mark")) == ("qFf中\nline!", "queued")
    send("\x1b")
    expect("queued")
    send("v")
    expect("Launch fix")
    assert not record.exists()
    send("Y")
    expect("test-session")
    send("\x1b")
    expect("Actions")
    send("S")
    expect("Repository profiles")
    send("j\r")
    expect("Settings · Review · Model")
    send("j\r")
    expect("Saved")
    send("j\r")
    expect("Settings · Review · Effort")
    send("jj\r")
    expect("Saved")
    send("j\r")
    expect("Settings · Fix · Runner")
    send("j\r")
    expect("Saved")
    send("j\r")
    expect("Settings · Fix · Model")
    send("j\r")
    expect("Custom model")
    send("My-Custom-Model\r")
    expect("Saved")
    send("\x1b")
    expect("Actions")
    profiles = {role: (p["runner"], p["model"], p["effort"])
                for role, p in json.loads(settings.read_text())["profiles"].items()}
    assert profiles["review"][1] != "" and profiles["review"][2] != "", profiles
    assert profiles["fix"] == ("codex", "My-Custom-Model", ""), profiles
    send("q")
    restored()
    argv = json.loads(record.read_text())
    assert argv[1:6] == ["run", "--block", "B1", "--split", "right"]
    assert argv[argv.index("--cwd") + 1] == str(Path.cwd().parent)
    assert "--queued" not in argv and argv[-1].startswith("one/")
    update("--note", "external")
    result = subprocess.run(argv[argv.index("--") + 1:], capture_output=True, timeout=5)
    assert result.returncode and b"Queue changed" in result.stderr, result
    assert not list(Path.cwd().parent.glob(".bb/reviews/*/*/claim.json"))


def stale_draft_and_herdr_fix():
    update("--mark", "queued", "--note", "external")
    start()
    open_review()
    send("n")
    expect("Editing")
    rerun("new content")
    send("draft")
    expect("Save failed")
    assert (findings()[0]["note"],) == ("external",)
    send("\x07")
    expect("discarded")
    send("v")
    expect("Launch fix")
    send("h")
    expect("Host · Herdr")
    send("Y")
    expect("test-session")
    argv = json.loads(record.read_text())
    assert argv[1:5] == ["run", "--bg", "--outlive-parent", "--no-notify"]
    result = subprocess.run(argv[argv.index("--") + 1:], capture_output=True, timeout=5)
    assert result.returncode == 0, result
    assert (findings()[0]["mark"],) == ("queued",)
    child.terminate()
    restored()


def detached_review_and_delete():
    # Start a slow fake review, leave the UI, reopen and cancel only that job.
    os.environ["WAIT"] = "5000"
    start()
    open_review()
    send("b")
    expect("Run one", "Toggle all")
    send("A")
    expect("Reviewers 0/")
    send("j ")
    expect("Reviewers 1/")
    send("r")
    expect("Run selected · choose comparison")
    send("\x1b")
    expect("Reviewers 1/")
    send("b")
    send("\r")
    expect("Review requested")
    send("q")
    restored()
    # Wait for the detached review to register its job before reopening the UI,
    # avoiding a 950ms wait for the UI's periodic review-tab auto-refresh.
    until = time.monotonic() + 6
    while time.monotonic() < until:
        if state()["jobs"].get("one", {}).get("phase") == "Reviewing":
            break
        time.sleep(0.005)
    else:
        raise AssertionError("detached review did not start")
    start()
    open_review()
    send("bj")
    expect("1 running", screen_pattern=r"[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏] one · Reviewing")
    first = re.search(r"(.) one · Reviewing", vterm_text()).group(1)
    # The active row advances without any input or review status change.
    expect(screen_pattern=rf"(?!{first})[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏] one · Reviewing")
    send("\r")
    expect("Cancelled")
    assert not state()["jobs"]
    send("\x03")
    restored()
    until = time.monotonic() + 6
    while time.monotonic() < until:
        if next(t["message"] for t in json.loads(settings.read_text())["launches"].values() if t["kind"] == "review") != "Running":
            break
        time.sleep(0.005)
    else:
        raise AssertionError("detached review did not finish")

    # Delete finding with D: rejects stale revision, then deletes after refresh.
    start()
    open_review()
    rerun("updated-title")
    send("D")
    expect("Finding changed")
    assert len(findings()) == 1
    send("u")
    expect("updated-title")
    send("D")
    expect("Deleted")
    assert findings() == []
    send("D")
    expect("No selected finding")
    send("q")
    restored()


def changes_commit_and_lines():
    # Commit the staged version through the editor, leaving a newer edit on disk.
    start()
    expect("Staged Changes")
    send("u")
    expect("Changes updated")
    assert subprocess.check_output(["git", "ls-files", "--stage", "../example.js"]) == b""
    send("d")
    expect("Delete untracked file")
    send("\x1b")
    expect("example.js")
    assert Path("../example.js").read_text() == "const x=1\n"
    send("s")
    expect("Staged Changes")
    assert subprocess.check_output(["git", "show", ":example.js"]) == b"const x=1\n"
    Path("../example.js").write_text("const x=2\n")
    send("r")
    expect("Staged Changes")
    hooks = home / "hooks"
    hooks.mkdir()
    hook = hooks / "pre-commit"
    hook.write_text("#!/bin/sh\necho 'Commit rejected by a pre-commit hook' >&2\nexit 1\n")
    hook.chmod(0o755)
    subprocess.run(["git", "config", "core.hooksPath", str(hooks)], check=True)
    resize(48)
    child.send_signal(signal.SIGWINCH)
    expect("\x1b[2J", "Staged Changes")
    send("c")
    expect("Ctrl-S")
    send("\x1b[200~WRC commit from the terminal\x1b[201~")
    expect("WRC commit from the terminal")
    send("\x13")
    expect("Commit rejected by a pre-commit hook")
    assert subprocess.check_output(["git", "log", "-1", "--format=%s"]) == b"base\n"
    hook.unlink()
    send("\x13")
    expect("Commit created")
    resize(120)
    child.send_signal(signal.SIGWINCH)
    expect("\x1b[2J", "example.js")
    assert subprocess.check_output(["git", "log", "-1", "--format=%s"]) == b"WRC commit from the terminal\n"
    assert subprocess.check_output(["git", "show", "HEAD:example.js"]) == b"const x=1\n"
    assert Path("../example.js").read_text() == "const x=2\n"
    send("3")
    expect("const x=1")
    send("s1")
    expect("const x=2")
    assert subprocess.check_output(["git", "diff", "--cached"]) == b""
    # In the diff, a header never stages the file. End moves to the added line.
    send("\ts")
    expect("Move to a changed line")
    assert subprocess.check_output(["git", "diff", "--cached"]) == b""
    send("\x1b[Fs")
    expect("Lines staged")
    assert subprocess.check_output(["git", "show", ":example.js"]) == b"const x=1\nconst x=2\n"
    # An explicit selection wins even when the cursor moves onto context.
    send("\x1b[Fk ")
    expect("1 selected")
    send("js")
    expect("Lines staged")
    assert subprocess.check_output(["git", "show", ":example.js"]) == b"const x=2\n"
    # Tapping `s` repeatedly from the file list stages consecutive files without arrow keys.
    Path("../stage-1.txt").write_text("one\n")
    Path("../stage-2.txt").write_text("two\n")
    # Tab moves focus back to the file list without an ambiguous Escape prefix.
    send("\tr")
    expect("stage-1.txt", "stage-2.txt")
    send("jj")
    send("s")
    expect("Changes updated")
    assert subprocess.check_output(["git", "show", ":stage-1.txt"]) == b"one\n"
    send("s")
    expect("Changes updated")
    assert subprocess.check_output(["git", "show", ":stage-2.txt"]) == b"two\n"
    send("q")
    restored()


def review_coverage():
    # Acceptance scenario: one tracked edit (example.js), one untracked source file,
    # and one gitignored secret. Only the source file triggers the warning; staging clears it.
    repo_root = Path("..")
    (repo_root / ".gitignore").write_text(".env\n")
    subprocess.run(["git", "add", "../.gitignore"], check=True)
    subprocess.run(["git", "commit", "-m", "ignore env"], check=True)
    (repo_root / "example.js").write_text("const x=2\n")
    (repo_root / "new_module.js").write_text("export const mod = 1;\n")
    (repo_root / ".env").write_text("SECRET=do-not-leak\n")
    start()
    send("R")
    expect("1 untracked file outside this review", "Show paths")
    # Run mode picker shows untracked count on working-tree comparisons, never on Last commit.
    send("r")
    expect("choose comparison", "1 untracked")
    picker_lines = vterm_text().splitlines()
    assert any("Uncommitted" in line and "1 untracked" in line for line in picker_lines), picker_lines
    assert all(not ("Last commit" in line and "untracked" in line) for line in picker_lines), picker_lines
    send("\x1b")
    expect("1 untracked file outside this review")
    # Open coverage panel, stage while panel is open, and press u to refresh in place.
    send("w")
    expect("Review coverage", "new_module.js", "git add <path>", "commit only")
    assert ".env" not in vterm_text(), vterm_text()
    subprocess.run(["git", "add", "../new_module.js"], check=True)
    send("u")
    expect(screen_pattern=r"Untracked files outside this review \(0\)")
    send("\x1b")
    expect(screen_pattern=r"^(?!.*untracked file outside this review)[\s\S]*example\.js:1")
    send("q")
    restored()


SCENARIOS = {
    "settings_usage": settings_usage,
    "tabs_and_files": tabs_and_files,
    "review_notes_fix_settings": review_notes_fix_settings,
    "stale_draft_and_herdr_fix": stale_draft_and_herdr_fix,
    "detached_review_and_delete": detached_review_and_delete,
    "changes_commit_and_lines": changes_commit_and_lines,
    "review_coverage": review_coverage,
}

try:
    if scenario == "all":
        for fn in SCENARIOS.values():
            fn()
    else:
        SCENARIOS[scenario]()
finally:
    if child is not None and child.poll() is None:
        child.kill()
