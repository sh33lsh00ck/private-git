#!/bin/sh
# Puts git-remote-mero and git-mero on PATH (default ~/.local/bin). Needs python3 and git.
set -e
BIN="${1:-$HOME/.local/bin}"
HERE="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$BIN"
ln -sf "$HERE/git_remote_mero.py" "$BIN/git-remote-mero"
ln -sf "$HERE/git_mero.py" "$BIN/git-mero"
chmod +x "$HERE/git_remote_mero.py" "$HERE/git_mero.py"
echo "installed git-remote-mero and git-mero in $BIN"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "add $BIN to your PATH";; esac
