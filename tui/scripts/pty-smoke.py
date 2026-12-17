#!/usr/bin/env python3
"""Real-PTY smoke test for the JLD session picker with synthetic demo data.

Verifies launch typing, Enter → Inspect, Esc → picker, Ctrl+G → migrate confirmation
(a different path), cancellation and clean Ctrl+C exit, with no transcript mutation.
Run from the repository root after `cargo build -p jld-cli`:
    python3 tui/scripts/pty-smoke.py
"""
import fcntl
import hashlib
import json
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
JLD = Path(os.environ.get("JLD_BIN", ROOT / "target/debug/jld"))
if not JLD.exists():
    raise SystemExit(f"missing jld binary at {JLD}; run cargo build -p jld-cli")

sandbox = tempfile.mkdtemp(prefix="jld-tui-pty-")
home = Path(sandbox) / "home"
config = Path(sandbox) / "config"
cache = Path(sandbox) / "cache"
for d in (home, config / "jld-tui", cache):
    d.mkdir(parents=True, exist_ok=True)
env = os.environ.copy()
env.update(
    {
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(config),
        "XDG_CACHE_HOME": str(cache),
        "XDG_DATA_HOME": str(Path(sandbox) / "data"),
        "XDG_STATE_HOME": str(Path(sandbox) / "state"),
        "JLD_BIN": str(JLD),
        "TZ": "UTC",
        "TERM": "xterm-256color",
    }
)
subprocess.run([str(JLD), "demo", "--dir", f"{sandbox}/demo", "--yes"], env=env, check=True, capture_output=True)
pi = Path(sandbox) / "demo/sessions/pi"
cc = Path(sandbox) / "demo/sessions/claude-code"
sources_file = config / "jld-tui/sources.json"
sources_file.write_text(
    json.dumps({"sources": [{"name": "pi", "path": str(pi)}, {"name": "claude", "path": str(cc)}]}) + "\n"
)

def snapshot():
    out = {}
    for base in (pi, cc, config):
        for p in sorted(Path(base).rglob("*")):
            if p.is_file():
                out[str(p)] = hashlib.sha256(p.read_bytes()).hexdigest()
    return out

before = snapshot()
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
tui_bin = os.environ.get("JLD_TUI_BIN")
command = [tui_bin] if tui_bin else ["node", "app.ts"]
proc = subprocess.Popen(
    command,
    cwd=ROOT / "tui",
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    close_fds=True,
    start_new_session=True,
)
os.close(slave)
ansi = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07]*(?:\x07|\x1b\\)|\x1b[()][A-Z0-9]|\x1b[=>]")

def drain(wait: float) -> str:
    end = time.time() + wait
    chunks = []
    while time.time() < end:
        ready, _, _ = select.select([master], [], [], 0.05)
        if ready:
            try:
                data = os.read(master, 65536)
            except OSError:
                break
            if not data:
                break
            chunks.append(data)
    return ansi.sub("", b"".join(chunks).decode("utf-8", "replace")).replace("\r", "\n")

def send(data: str, wait: float) -> str:
    os.write(master, data.encode())
    return drain(wait)

try:
    initial = drain(3.0)
    assert "JLD" in initial and "Sessions" in initial, "picker did not launch"
    typed = send("migration lock", 0.5)
    assert "migration lock" in typed, "typing did not reach the query"
    inspected = send("\r", 0.8)
    assert "Inspect" in inspected, "Enter did not open Inspect"
    assert "Copy session to another agent" not in inspected, "Enter opened migrate"
    back = send("\x1b", 0.5)
    assert "Sessions" in back, "Esc did not return to the picker"
    migrate = send("\x07", 0.7)
    assert "Copy session to another agent" in migrate, "Ctrl+G did not open migrate"
    assert "Inspect ·" not in migrate, "Ctrl+G opened Inspect"
    send("\x1b", 0.4)
    send("\x03", 0.4)
    code = proc.wait(timeout=3)
    assert code == 0, f"app exited with {code}"
    assert snapshot() == before, "browsing or cancelled migration mutated source/config files"
    print("PTY smoke passed: launch → type → Enter Inspect → Esc → Ctrl+G migrate → Esc → Ctrl+C; files unchanged")
finally:
    try:
        os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
    except Exception:
        pass
    try:
        os.close(master)
    except Exception:
        pass
