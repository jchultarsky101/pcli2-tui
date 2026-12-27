#!/usr/bin/env python3
"""Drive the TUI through a PTY and reconstruct the true final screen with pyte.

ratatui renders incrementally (it writes only the cells that changed), so a raw
capture of the byte stream is not a readable screen. This script feeds the same
stream through `pyte`, a terminal emulator, and prints the resulting screen as
it would actually appear. It is a development aid for verifying the TUI without
a real terminal (e.g. in CI or a headless shell).

Requires: ``pip install pyte``

Usage:
    tui_screen.py <bin> [keys...]

`keys` is a sequence of keystrokes to send after the tree loads, e.g.:
    tui_screen.py target/debug/pcli2-tui j j j \\r
Keys are written verbatim, so terminal escape sequences work too (e.g. a
mouse press: $'\\x1b[<0;60;5M').
Env:
    TUI_WAIT  seconds to wait for the tree before sending keys (default 6)
    TUI_COLS  terminal columns (default 120)
    TUI_ROWS  terminal rows (default 40)
"""
import fcntl
import os
import pty
import select
import struct
import subprocess
import sys
import termios
import time

import pyte

BIN = sys.argv[1] if len(sys.argv) > 1 else "target/debug/pcli2-tui"
KEYS = sys.argv[2:]
WAIT_SECS = float(os.environ.get("TUI_WAIT", "6"))
COLS = int(os.environ.get("TUI_COLS", "120"))
ROWS = int(os.environ.get("TUI_ROWS", "40"))


def drain(master, stream, deadline):
    """Read whatever is available and feed it to the emulator."""
    while time.time() < deadline:
        r, _, _ = select.select([master], [], [], 0.1)
        if not r:
            continue
        try:
            chunk = os.read(master, 65536)
        except OSError:
            return
        if not chunk:
            return
        stream.feed(chunk.decode("utf-8", errors="replace"))


def main():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

    proc = subprocess.Popen(
        [BIN], stdin=slave, stdout=slave, stderr=slave, close_fds=True
    )
    os.close(slave)

    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.Stream(screen)

    drain(master, stream, time.time() + WAIT_SECS)
    for key in KEYS:
        try:
            os.write(master, key.encode())
        except OSError:
            break
        drain(master, stream, time.time() + 1.0)
    drain(master, stream, time.time() + 3.0)

    # Ctrl-c quits from every pane and every modal (the input boxes treat `q`
    # as a character to type, so it cannot be the quit key here).
    try:
        os.write(master, b"\x03")
    except OSError:
        pass
    drain(master, stream, time.time() + 0.6)

    proc.wait(timeout=5)
    os.close(master)

    print(f"=== exit code: {proc.returncode} ===")
    print("=== final screen ===")
    for line in screen.display:
        # Keep the line even if it has trailing spaces stripped for readability.
        print(line.rstrip())


if __name__ == "__main__":
    main()