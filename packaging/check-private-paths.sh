#!/usr/bin/env bash
# Fails if any file in the given folders contains a home folder path (and so a
# user name). Run on every build before it is published.
#   ./packaging/check-private-paths.sh <folder> [folder...]
set -euo pipefail
[ $# -gt 0 ] || { echo "usage: $0 <folder> [folder...]" >&2; exit 2; }
for d in "$@"; do
  [ -d "$d" ] || { echo "ERROR: no such folder: $d" >&2; exit 2; }
done
bad=0
report() { # <description> <grep arguments...>
  local what=$1 rc=0 hits; shift
  hits=$(LC_ALL=C grep -rla "$@") || rc=$?
  [ "$rc" -le 1 ] || { echo "ERROR: the check itself failed (grep $rc)" >&2; exit 2; }
  [ -z "$hits" ] || { echo "ERROR: $what found in:" >&2; echo "$hits" >&2; bad=1; }
}
report "a /Users/<name> path" -E '/Users/[A-Za-z0-9._-]+' "$@"
[ -z "${HOME:-}" ] || [ "$HOME" = / ] || report "this account's home folder" -F "$HOME" "$@"
[ "$bad" = 0 ] || exit 1
echo "No personal paths found."
