"""F3 regression: the mcp optional dependency must be pinned below 2.0.0.

mcp 2.0.0 no longer ships ``mcp.server.fastmcp``, so the unconstrained
``mcp>=1.0.0`` in both extras lets a fresh install silently break the
shipped MCP server (``MCP_AVAILABLE=False``, the ``caveman-mcp`` entry
point exits 1 claiming the SDK is missing while it IS installed).
WP2 audit finding F3 (MEDIUM).

This test asserts the dependency metadata (the pin IS the fix scoped by
the WP5b card); it deliberately does not import the SDK, so it runs in
any environment regardless of which mcp version happens to be installed.
Parsing is line-based on purpose: the repo supports Python 3.10, where
stdlib ``tomllib`` does not exist.

Standalone-runnable without pytest:

    python3 tests/test_pyproject_mcp_pin.py
"""

import re
import sys
from pathlib import Path

PYPROJECT = Path(__file__).resolve().parent.parent / "pyproject.toml"

_MCP_NAME = re.compile(r"^mcp(?=$|[<>=!~; \[])")
_QUOTED = re.compile(r'"([^"]*)"')

EXPECTED_EXTRAS = ["dev", "mcp"]


def mcp_requirements():
    """Return [(extra_name, requirement)] for every mcp requirement in extras."""
    found = []
    in_extras = False
    for raw in PYPROJECT.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line.startswith("[") and line.endswith("]"):
            in_extras = line == "[project.optional-dependencies]"
            continue
        if not in_extras or "=" not in line:
            continue
        extra_name, _, value = line.partition("=")
        extra_name = extra_name.strip().strip('"')
        for req in _QUOTED.findall(value):
            req = req.strip()
            if _MCP_NAME.match(req):
                found.append((extra_name, req))
    return found


def test_mcp_dependency_pinned_below_v2():
    found = mcp_requirements()
    names = sorted(name for name, _ in found)
    assert names == EXPECTED_EXTRAS, (
        f"expected mcp requirement in exactly the {EXPECTED_EXTRAS} extras, "
        f"got {found!r}"
    )
    for extra_name, req in found:
        assert "<2" in req, (
            f"extra {extra_name!r}: mcp requirement has no upper bound <2 "
            f"(mcp 2.0.0 removes mcp.server.fastmcp): {req!r}"
        )
        assert ">=1.0.0" in req, (
            f"extra {extra_name!r}: mcp lower bound changed unexpectedly: {req!r}"
        )


if __name__ == "__main__":
    test_mcp_dependency_pinned_below_v2()
    print("OK: mcp requirement pinned >=1.0.0,<2 in both extras (mcp, dev)")
    sys.exit(0)
