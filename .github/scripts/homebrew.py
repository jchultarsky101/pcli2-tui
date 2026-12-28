"""Adapt cargo-dist's Homebrew installer before publishing it to the tap."""

import re
import sys
from pathlib import Path

# The top-level url/sha256 guard for a single Apple Silicon target: an
# `if OS.mac?` whose only body is `if Hardware::CPU.arm?`. Homebrew's style
# prefers the merged form — which cargo-dist itself uses in `install` — so
# merge the two conditions and dedent the body.
NESTED_MACOS_GUARD = re.compile(
    r"  if OS\.mac\?\n"
    r"    if Hardware::CPU\.arm\?\n"
    r"((?:      .*\n)+)"
    r"    end\n"
    r"  end\n"
)


def merge_nested_guard(source: str) -> str:
    def merged(match: re.Match) -> str:
        body = "".join(
            line[2:] if line.startswith("  ") else line
            for line in match.group(1).splitlines(keepends=True)
        )
        return "  if OS.mac? && Hardware::CPU.arm?\n" + body + "  end\n"

    source, count = NESTED_MACOS_GUARD.subn(merged, source)
    if count > 1:
        raise ValueError("Unexpected repeated macOS guard. Review the formula.")
    # A count of zero means the guard is already merged (or shaped differently
    # than expected); `brew style` below is the final arbiter either way.
    return source


def prepare(source: str) -> str:
    # Only discard the alias helpers while every platform's alias map is empty.
    header, marker, rest = source.partition("  BINARY_ALIASES = {\n")
    aliases, _, install = rest.partition("  def install\n")
    if not marker or not re.fullmatch(
        r'(?:    "[\w-]+": +\{\},?\n)+  \}(?:\.freeze)?', aliases.split("\n\n", 1)[0]
    ):
        raise ValueError("New aliases or changed cargo-dist format. Review the formula.")
    call = "    install_binary_aliases!\n\n"
    if install.count(call) != 1 or not install.endswith("  end\nend\n"):
        raise ValueError("Unexpected cargo-dist install method")
    source = header + "  def install\n" + install.replace(call, "").removesuffix("end\n")
    source += '''
  test do
    assert_equal "pcli2-tui #{version}", shell_output("#{bin}/pcli2-tui --version").strip
  end
end
'''
    return merge_nested_guard(source)


if __name__ == "__main__":
    path = Path(sys.argv[1])
    path.write_text(prepare(path.read_text()))