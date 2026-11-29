#!/usr/bin/env bash
# End-to-end smoke test of the real binary against a fake drone.
#
#   BIN=target/release/dji-offload tests/e2e/smoke.sh
#
# Everything lives in one temp dir: a fake SD card, the app's state folder
# (DJI_OFFLOAD_HOME), a fake HOME and the destination. At the end it checks
# that nothing was written anywhere else. Needs ffmpeg and exiftool.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${BIN:-$here/../../target/release/dji-offload}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
[ -x "$BIN" ] || { echo "no binary at $BIN (set BIN=...)"; exit 2; }

REAL_HOME="$HOME"
T="$(mktemp -d "${TMPDIR:-/tmp}/dji-e2e.XXXXXX")"
trap 'rm -rf "$T"' EXIT
DRONE="$T/drone"; DEST="$T/dest"; FAKE_HOME="$T/home"; STATE="$T/state"
mkdir -p "$FAKE_HOME"

sum() { if command -v shasum >/dev/null; then shasum -a 256 "$1" | cut -d' ' -f1; else sha256sum "$1" | cut -d' ' -f1; fi; }
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }
# Every call is time-boxed (perl is on every Mac), so a hang names its step.
# DJI_OFFLOAD_NONINTERACTIVE: no dialogs, as on a Mac with nobody at the screen.
dji() { HOME="$FAKE_HOME" DJI_OFFLOAD_HOME="$STATE" DJI_OFFLOAD_NONINTERACTIVE=1 perl -e 'alarm 240; exec @ARGV or die "exec: $!"' "$BIN" "$@"; }

# Things a stray write by the app could touch outside the temp dir.
guarded=(
  "$REAL_HOME/Drone" "$REAL_HOME/Drone Backup" "$REAL_HOME/.local/bin/dji-offload"
  "$REAL_HOME/Library/LaunchAgents" "$REAL_HOME/Library/Application Support/dji-offload"
  "$REAL_HOME/.local/share/dji-offload" "/Applications/Drone Offload.app" "$REAL_HOME/Applications/Drone Offload.app"
  "$REAL_HOME/.zprofile"
)
snapshot() {
  for p in "${guarded[@]}"; do
    if [ -e "$p" ]; then
      echo "$p present"
      find "$p" -type f | sort | while IFS= read -r f; do cksum "$f"; done
    else
      echo "$p absent"
    fi
  done
}
snapshot > "$T/guard.before"

# ---- the fake drone ----
"$here/make_fake_drone.sh" "$DRONE"
find "$DRONE" -type f | sort | while read -r f; do echo "$(sum "$f") ${f#"$DRONE"/}"; done > "$T/drone.sums"
[ "$(wc -l < "$T/drone.sums")" -eq 6 ] || fail "fake drone should have 6 files"

# ---- settings ----
dji set parcels off >/dev/null
dji set eject off >/dev/null
dji set destination "$DEST" >/dev/null
dji set low-space 0 >/dev/null
dji set ask-job never >/dev/null
dji set edit-copies off >/dev/null
dji set firmware-check off >/dev/null
dji set ai off >/dev/null
status="$(dji status)"
case "$status" in *"$DEST"*) ;; *) fail "status does not show the destination";; esac
ok "settings"

# ---- a dry run copies nothing ----
dji run --source "$DRONE" --dry-run --no-eject >/dev/null
[ ! -d "$DEST/2026-11-28" ] || fail "dry run created a flight folder"
ok "dry run writes nothing"

# ---- the real run ----
out="$(dji run --source "$DRONE" --no-eject 2>&1)" || { echo "$out"; fail "run exited non-zero"; }
echo "$out"
echo "$out" | grep -q "copied and verified" || fail "no 'copied and verified' line"
echo "$out" | grep -q "6 files" || fail "expected 6 files copied"

flights=("$DEST"/2026-11-28/Flight-*)
if [ "${#flights[@]}" -ne 1 ] || [ ! -d "${flights[0]}" ]; then fail "expected exactly one dated flight folder, got: ${flights[*]}"; fi
F="${flights[0]}"
case "$(basename "$F")" in Flight-1_15[0-9][0-9]) ;; *) fail "unexpected flight folder name $(basename "$F")";; esac
ok "flight folder $(basename "$F")"

# Every file landed with the same hash (read back, not trusted from the log).
while read -r hash rel; do
  name="$(basename "$rel")"
  [ -f "$F/$name" ] || fail "$name missing from $F"
  [ "$(sum "$F/$name")" = "$hash" ] || fail "$name differs from the source"
done < "$T/drone.sums"
ok "6 files present and byte-identical"

# The drone is untouched (wipe is off by default).
while read -r hash rel; do [ "$(sum "$DRONE/$rel")" = "$hash" ] || fail "source file $rel changed"; done < "$T/drone.sums"
ok "source untouched"

# Reports and sidecars.
for f in shoot-info.txt field-checks.txt map.kml; do [ -s "$F/$f" ] || fail "$f missing or empty"; done
if ! grep -q "Photos: 2" "$F/shoot-info.txt" || ! grep -q "Videos: 2" "$F/shoot-info.txt"; then fail "shoot-info.txt counts wrong: $(head -3 "$F/shoot-info.txt")"; fi
grep -q "Geotagged files: 4" "$F/shoot-info.txt" || fail "expected 4 geotagged files"
grep -q "31\.910" "$F/shoot-info.txt" || fail "centre should be near 31.91"
grep -q "</kml>" "$F/map.kml" || fail "map.kml is not complete"
! grep -qiE "nan|inf" <(sed -n '/<coordinates>/,/<\/coordinates>/p' "$F/map.kml") || fail "NaN/inf in map.kml"
[ -s "$DEST/flight-log.csv" ] || fail "flight-log.csv missing"
ok "shoot-info, field-checks, map.kml, flight-log.csv"

# ---- a second run finds nothing new and changes nothing ----
find "$DEST" -type f | sort | while IFS= read -r f; do cksum "$f"; done > "$T/dest.after1"
out2="$(dji run --source "$DRONE" --no-eject 2>&1)" || { echo "$out2"; fail "second run exited non-zero"; }
echo "$out2" | grep -qiE "nothing new|already" || fail "second run should say nothing new: $out2"
find "$DEST" -type f | sort | while IFS= read -r f; do cksum "$f"; done > "$T/dest.after2"
diff "$T/dest.after1" "$T/dest.after2" >/dev/null || fail "second run changed the destination"
ok "second run is a no-op"

# ---- shots and see ----
dji shots "$F" --no-frames > "$T/shots.txt"
grep -q "2 shots in 2 clips" "$T/shots.txt" || { cat "$T/shots.txt"; fail "shots should find a shot in each clip"; }
[ -s "$F/.dji-offload/shots.json" ] || fail "shots.json not written"
jq -e '.shots | length >= 2' "$F/.dji-offload/shots.json" >/dev/null 2>&1 || jq -e 'length >= 1' "$F/.dji-offload/shots.json" >/dev/null || fail "shots.json has no shots"
dji shots "$F" --json --no-frames | jq -e . >/dev/null || fail "shots --json is not JSON"
ok "shots"

dji see --no-frames "$F" >/dev/null
[ -s "$F/.dji-offload/see/flight.see.jpg" ] || fail "flight overview image missing"
ok "see --no-frames"
if command -v ffmpeg >/dev/null; then
  dji see "$F/DJI_20261128154110_0003_D.MP4" --out "$T/clip.see.jpg" >/dev/null
  [ -s "$T/clip.see.jpg" ] || fail "see (with frames) wrote no picture"
  ok "see with real frames"
fi

# ---- help pages and version ----
ver="$(dji --version)"
case "$ver" in dji-offload*) ;; *) fail "--version printed: $ver";; esac
dji help-topics >/dev/null
dji how offload >/dev/null
ok "version and help"

# ---- nothing escaped ----
snapshot > "$T/guard.after"
diff "$T/guard.before" "$T/guard.after" || fail "something outside the temp dir changed (diff above)"
leftover="$(find "$FAKE_HOME" -mindepth 1 | head -5)"
[ -z "$leftover" ] || fail "the app wrote into HOME: $leftover"
ok "no writes outside the temp dir"
echo "SMOKE TEST PASSED"
