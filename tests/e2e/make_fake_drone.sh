#!/usr/bin/env bash
# Lay out a fake drone SD card: DCIM/DJI_001 with tiny geotagged JPEGs and short
# MP4s with matching .SRT telemetry. Fictional position near 31.91, -110.01.
# usage: make_fake_drone.sh <dir>
# needs: ffmpeg, exiftool
set -euo pipefail
root="${1:?usage: make_fake_drone.sh <dir>}"
d="$root/DCIM/DJI_001"
mkdir -p "$d"

# Two photos, 40 s apart, a little way from each other.
n=0
for spec in "154001 31.9100 110.0100" "154041 31.9102 110.0098"; do
  read -r stamp lat lon <<<"$spec"
  n=$((n + 1))
  f="$d/DJI_20261128${stamp}_000${n}_D.JPG"
  ffmpeg -v error -y -f lavfi -i "testsrc=size=320x240:rate=1" -frames:v 1 "$f"
  exiftool -q -overwrite_original \
    -DateTimeOriginal="2026:11:28 15:${stamp:2:2}:${stamp:4:2}" \
    -GPSLatitude="$lat" -GPSLatitudeRef=N -GPSLongitude="$lon" -GPSLongitudeRef=W \
    -GPSAltitude=1559 -GPSAltitudeRef=0 "$f"
done

# Two short videos with SRT sidecars (30 fps, 4 s: a slow drift east, camera
# turning, gimbal level then tilting down).
clip() { # name start_hhmmss lat lon
  local base="$d/DJI_20261128$2_$1_D"
  ffmpeg -v error -y -f lavfi -i "testsrc=size=320x240:rate=30" -t 4 -pix_fmt yuv420p -c:v libx264 -preset ultrafast "$base.MP4"
  awk -v lat="$3" -v lon="$4" -v hh="${2:0:2}" -v mm="${2:2:2}" -v ss="${2:4:2}" 'function ts(ms,   s,m,r) {
      s = int(ms / 1000); r = ms % 1000; m = int(s / 60); s = s % 60
      return sprintf("00:%02d:%02d,%03d", m, s, r) }
    BEGIN {
      for (i = 0; i < 120; i++) {
        t = i * 1000 / 30
        printf "%d\n%s --> %s\n<font size=\"28\">FrameCnt: %d, DiffTime: 33ms\n", i + 1, ts(t), ts(t + 33), i + 1
        printf "2026-11-28 %s:%s:%02d.%03d\n", hh, mm, ss + int(t / 1000), t % 1000
        printf "[iso: 100] [shutter: 1/1000.0] [fnum: 2.8] [ev: 0] [color_md: default] [focal_len: 24.00] [latitude: %.6f] [longitude: -%.6f] [rel_alt: %.3f abs_alt: 1559.013] [gb_yaw: %.1f gb_pitch: %.1f gb_roll: 0.0]</font>\n\n", lat, lon + i * 0.000002, 40 + i * 0.05, 90 + i * 0.5, (i < 60 ? 0 : -(i - 60) * 0.5)
      }
    }' > "$base.SRT"
}
clip 0003 154110 31.9101 110.0099
clip 0004 154300 31.9103 110.0097

echo "fake drone at $root: $(find "$d" -type f | wc -l | tr -d ' ') files"
