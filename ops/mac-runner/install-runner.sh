#!/usr/bin/env bash
# Install a GitHub Actions self-hosted runner on this Mac for a PRIVATE repo,
# as a launchd service, labelled `dji-offload-mac`.
#
#   ./install-runner.sh OWNER/REPO          (paste the registration token when asked)
#   echo "$TOKEN" | ./install-runner.sh OWNER/REPO
#
# The token is read from stdin only: it is never an argument, never written to
# a file, and never printed. See README.md (ELI5) before using this.
set -euo pipefail

RUNNER_API="https://api.github.com/repos/actions/runner/releases/latest"
RUNNER_DL="https://github.com/actions/runner/releases/download"
DL=""

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

# Decide from the unauthenticated REST answer for the repo whether it is safe
# to register a runner against it. Arguments: the HTTP status code and the
# response body. Returns 0 only when the repo is private (or unseen without a
# login, which is what a private repo looks like: 404).
# A public repo answers 200 with "private": false.
check_private_repo() {
  local code="$1" body="$2"
  case "$code" in
    200)
      if printf '%s' "$body" | tr -d ' \n\r\t' | grep -q '"private":false'; then
        printf '%s\n' \
          "Refusing: this repository is PUBLIC." \
          "Anyone can open a pull request against a public repository, and a" \
          "self-hosted runner on a public repository can run a stranger's code" \
          "on your Mac. Use a private repository for this runner (see README.md)." >&2
        return 1
      fi
      return 0
      ;;
    404)
      return 0
      ;;
    *)
      printf 'Refusing: could not tell whether the repository is private (HTTP %s).\n' "$code" >&2
      return 1
      ;;
  esac
}

# "v2.329.0" -> "2.329.0"
runner_version() {
  printf '%s' "$1" | tr -d ' \n\r\t' | sed -n 's/.*"tag_name":"v\{0,1\}\([0-9][0-9.]*\)".*/\1/p' | head -n 1
}

# The SHA-256 the release notes publish for the osx-arm64 tarball.
runner_sha() {
  printf '%s' "$1" | tr -d '\r\n' | sed -n 's/.*<!-- BEGIN SHA osx-arm64 -->\([0-9a-fA-F]\{64\}\)<!-- END SHA osx-arm64 -->.*/\1/p' | head -n 1 | tr 'A-F' 'a-f'
}

read_token() {
  local t=""
  if [ -t 0 ]; then
    printf 'Paste the registration token (hidden), then press Return: ' >&2
    IFS= read -r -s t || true
    printf '\n' >&2
  else
    IFS= read -r t || true
  fi
  [ -n "$t" ] || die "no token on stdin"
  printf '%s' "$t"
}

main() {
  [ "$(uname -s)" = "Darwin" ] || die "this installer is for macOS"
  [ "$(uname -m)" = "arm64" ] || die "this installer is for Apple silicon (arm64)"
  [ "$#" -eq 1 ] || die "usage: install-runner.sh OWNER/REPO (token on stdin)"
  local repo="$1"
  [[ "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "repository must look like OWNER/REPO"

  local body code
  body="$(mktemp)"
  code="$(curl -sS -o "$body" -w '%{http_code}' -H 'Accept: application/vnd.github+json' "https://api.github.com/repos/${repo}")" || die "could not reach api.github.com"
  check_private_repo "$code" "$(cat "$body")" || { rm -f "$body"; exit 1; }
  rm -f "$body"

  local rel version sha
  rel="$(curl -fsS -H 'Accept: application/vnd.github+json' "$RUNNER_API")" || die "could not read the runner release"
  version="$(runner_version "$rel")"
  sha="$(runner_sha "$rel")"
  [ -n "$version" ] || die "could not read the runner version"
  [ -n "$sha" ] || die "the release notes have no SHA-256 for osx-arm64; not installing an unchecked download"

  local dir="${HOME}/actions-runner-dji-offload"
  [ ! -e "$dir/.runner" ] || die "a runner is already configured in $dir (run uninstall-runner.sh first)"
  DL="$(mktemp -d)"
  trap 'rm -rf "$DL"' EXIT
  local tarball="actions-runner-osx-arm64-${version}.tar.gz"
  printf 'Downloading runner %s...\n' "$version"
  curl -fsSL -o "$DL/$tarball" "${RUNNER_DL}/v${version}/${tarball}" || die "download failed"
  local got
  got="$(shasum -a 256 "$DL/$tarball" | cut -d' ' -f1)"
  [ "$got" = "$sha" ] || die "SHA-256 mismatch (got $got, release notes say $sha); not installing"
  printf 'SHA-256 matches the release notes.\n'

  mkdir -p "$dir"
  tar -xzf "$DL/$tarball" -C "$dir"

  local token host
  token="$(read_token)"
  host="$(scutil --get LocalHostName 2>/dev/null || hostname -s)"
  # The runner reads ACTIONS_RUNNER_INPUT_* from its own environment: the
  # token is in that one process's environment only, not in its arguments.
  (
    cd "$dir"
    ACTIONS_RUNNER_INPUT_TOKEN="$token" ./config.sh --unattended \
      --url "https://github.com/${repo}" \
      --labels dji-offload-mac \
      --name "${host}-dji-offload" \
      --work _work \
      --replace
  )
  unset token

  (
    cd "$dir"
    ./svc.sh install
    ./svc.sh start
  )
  printf 'Done. Runner "%s-dji-offload" (label dji-offload-mac) is installed as a launchd service.\n' "$host"
}

# Only run when executed, not when sourced (the tests source this file).
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
