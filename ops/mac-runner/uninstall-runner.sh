#!/usr/bin/env bash
# Remove the runner made by install-runner.sh: stop and delete its launchd
# service, deregister it from GitHub, delete its folder.
#
#   ./uninstall-runner.sh OWNER/REPO       (paste a REMOVAL token when asked)
#
# The removal token is read from stdin only (never an argument or a file).
set -euo pipefail

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

main() {
  [ "$#" -eq 1 ] || die "usage: uninstall-runner.sh OWNER/REPO (removal token on stdin)"
  local repo="$1"
  [[ "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "repository must look like OWNER/REPO"
  local dir="${HOME}/actions-runner-dji-offload"
  [ -d "$dir" ] || die "no runner folder at $dir"

  (
    cd "$dir"
    ./svc.sh stop || true
    ./svc.sh uninstall || true
  )

  local token=""
  if [ -t 0 ]; then
    printf 'Paste the removal token (hidden), then press Return: ' >&2
    IFS= read -r -s token || true
    printf '\n' >&2
  else
    IFS= read -r token || true
  fi
  [ -n "$token" ] || die "no token on stdin"
  (
    cd "$dir"
    ACTIONS_RUNNER_INPUT_TOKEN="$token" ./config.sh remove --unattended
  )
  unset token
  rm -rf "$dir"
  printf 'Runner removed.\n'
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
