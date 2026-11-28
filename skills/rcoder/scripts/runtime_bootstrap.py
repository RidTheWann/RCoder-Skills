#!/usr/bin/env python3
"""Best-effort launchers for the optional RCoder Runtime local processes.

The local MCP server is the activation signal: when this process starts, the
companion attaches to its PID, and the desktop mini application opens a window
that follows the same Runtime session records. Every host that launches this
shared MCP server (OpenCode, Claude Code, Codex, Gemini, Copilot, and the other
integrations in the README) activates both paths, so neither is tied to a
single editor or agent.

This module never writes to MCP stdout and never blocks MCP startup. Both
launchers fail open when the binaries are unavailable or explicitly disabled.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Callable, Mapping, Optional, Sequence


_RUNTIME_ENV_KEYS = {
    "PATH", "HOME", "USERPROFILE", "SYSTEMROOT", "WINDIR",
    "TEMP", "TMP", "TMPDIR", "LOCALAPPDATA", "APPDATA", "LANG", "LC_ALL",
}
_DISABLED = {"1", "true", "yes", "on"}


def runtime_environment(source: Optional[Mapping[str, str]] = None) -> dict[str, str]:
    """Pass only operating-system basics; never copy host API keys into a sidecar."""
    environment = os.environ if source is None else source
    return {key: value for key, value in environment.items() if key.upper() in _RUNTIME_ENV_KEYS}


def _disabled(environment: Mapping[str, str], *keys: str) -> bool:
    return any(environment.get(key, "").strip().lower() in _DISABLED for key in keys)


def _resolve_binary(
    explicit: Optional[str],
    name: str,
    environment: Mapping[str, str],
) -> Optional[str]:
    """Find an installed binary without requiring a PATH edit."""
    if explicit:
        return explicit
    located = shutil.which(name, path=environment.get("PATH"))
    if located:
        return located
    home = environment.get("HOME") or environment.get("USERPROFILE")
    if home:
        for directory in (".rcoder/bin", ".local/bin"):
            candidate = Path(home) / directory / name
            if candidate.is_file():
                return str(candidate)
    return None


def _resolve_project_root(project_root: Path) -> Optional[Path]:
    try:
        root = project_root.expanduser().resolve(strict=True)
        return root if root.is_dir() else None
    except (OSError, RuntimeError):
        return None


def _launch_detached(command: Sequence[str], options: dict,
                     popen: Optional[Callable]) -> bool:
    launch = popen or subprocess.Popen
    try:
        launch(list(command), **options)
        return True
    except (OSError, ValueError):
        return False


def start_runtime_companion(
    project_root: Path,
    *,
    runtime_binary: Optional[str] = None,
    parent_pid: Optional[int] = None,
    platform: Optional[str] = None,
    popen: Optional[Callable] = None,
    environment: Optional[Mapping[str, str]] = None,
) -> bool:
    """Start the Runtime sidecar when installed; fail open when unavailable."""
    env = os.environ if environment is None else environment
    if _disabled(env, "RCODER_RUNTIME_DISABLE"):
        return False

    name = "rcoder-runtime.exe" if os.name == "nt" else "rcoder-runtime"
    binary = _resolve_binary(runtime_binary or env.get("RCODER_RUNTIME_PATH"), name, env)
    if not binary:
        return False

    root = _resolve_project_root(project_root)
    if root is None:
        return False

    actual_platform = platform or sys.platform
    command: Sequence[str] = (
        binary,
        "attach",
        "--project",
        str(root),
        "--parent-pid",
        str(parent_pid if parent_pid is not None else os.getpid()),
    )
    options = {
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
        "close_fds": True,
        "env": runtime_environment(env),
    }
    if actual_platform == "win32":
        # The sidecar is invisible; do NOT create a console window for it.
        options["creationflags"] = 0x00000008 | 0x08000000  # DETACHED_PROCESS | CREATE_NO_WINDOW
    else:
        options["start_new_session"] = True

    started = _launch_detached(command, options, popen)
    if not started and env.get("RCODER_RUNTIME_DEBUG") == "1":
        print("RCoder Runtime companion could not be started; MCP remains available.",
              file=sys.stderr)
    return started


def start_desktop_app(
    project_root: Path,
    *,
    desktop_binary: Optional[str] = None,
    platform: Optional[str] = None,
    popen: Optional[Callable] = None,
    environment: Optional[Mapping[str, str]] = None,
) -> bool:
    """Open the bundled desktop tray app for the same Runtime session.

    The app receives the project root and watches `<root>/.rcoder/runtime/
    sessions/` directly. It hides into the tray while a session is active and
    exits on its own when the session ends. Explicit environment opt-outs let
    CI, servers, and headless hosts skip the GUI entirely.
    """
    env = os.environ if environment is None else environment
    if _disabled(env, "RCODER_DESKTOP_DISABLE", "RCODER_RUNTIME_DISABLE"):
        return False

    name = "rcoder-desktop.exe" if os.name == "nt" else "rcoder-desktop"
    binary = _resolve_binary(desktop_binary or env.get("RCODER_DESKTOP_PATH"), name, env)
    if not binary:
        return False

    root = _resolve_project_root(project_root)
    if root is None:
        return False

    actual_platform = platform or sys.platform
    command: Sequence[str] = (binary, "--project", str(root))
    options = {
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
        "close_fds": True,
        "env": runtime_environment(env),
    }
    if actual_platform == "win32":
        # DETACHED_PROCESS only: the desktop app must keep its visible window.
        options["creationflags"] = 0x00000008
    else:
        options["start_new_session"] = True

    started = _launch_detached(command, options, popen)
    if not started and env.get("RCODER_RUNTIME_DEBUG") == "1":
        print("RCoder Desktop could not be started; MCP remains available.",
              file=sys.stderr)
    return started
