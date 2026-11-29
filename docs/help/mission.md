---
id: mission
title: Plan a waypoint flight
group: Flying
order: 800
commands: [mission plan, mission list, mission inspect]
menu: []
---
# Plan a waypoint flight

A waypoint flight is a **train timetable for the drone**: a list of stops (point, height, which way to face, where to tilt the camera), and the drone follows it by itself while you watch. This writes that timetable for a parcel: a circle around the house, a lap round the boundary, a lawnmower pattern for top-down photos, or a low-to-high "reveal".

It writes a small file that DJI Fly understands, plus a map picture and a GeoJSON file so you can see the route before you trust it.

## How to do it

Plan from a parcel number (needs the parcel database) or from a KML or GeoJSON file holding the outline:

```
dji-offload mission plan 999-12-345A --kind orbit --alt-ft 200 --out ~/Desktop/orbit.kmz
dji-offload mission plan lot.geojson --kind perimeter
dji-offload mission plan 999-12-345A --kind grid --front-overlap 75 --side-overlap 65
dji-offload mission plan 999-12-345A --kind reveal --target "31.9101,-110.0102"
```

The four kinds:

- **orbit**: points on a circle around the target, camera always on it. The circle is sized from the parcel and kept inside it. Change it with `--radius-ft` and `--points`.
- **perimeter**: a lap round the boundary, 25 ft inside it by default (`--offset-ft`), camera looking in.
- **grid**: straight passes over the parcel, camera pointing straight down, one photo per point, spaced from your overlap settings.
- **reveal**: starts about 25 ft up, well back from the target, then climbs and pushes in.

The target is the parcel centre unless you pass `--target "lat,lon"`, or `--flight FOLDER` to use the target you picked with `dji-offload target`.

**Get the file into DJI Fly.** DJI Fly has no import button, so you swap the file inside a mission it already has:

1. In DJI Fly, make a waypoint mission with any two points. Save and Exit.
2. Copy the mission folder off the controller: `Android/data/dji.go.v5/files/waypoint/` (on a Mac, Android File Transfer; or a microSD card and the controller's file manager). The newest folder is yours. Inside is one `.kmz` named like the folder.
3. Put our KMZ in that folder, with exactly the same file name, replacing the old one. Do not touch the `kmzTemp` folder.
4. Open the mission in DJI Fly again. Check the route on the map, then the height, heading and camera tilt on a few points.
5. Walk the site first. Set Obstacle Avoidance to Bypass or Brake. Keep your hand ready on the controller.

**Copy the header from DJI Fly.** The file must say which aircraft and camera it is for. We do not guess that: we copy it from a mission DJI Fly wrote. Pass one with `--template THAT.kmz`, or put the copied waypoint folder in `rc-waypoint` in the tool's data folder and the newest mission there is used.

Look at missions you already have:

```
dji-offload mission list --from ~/Desktop/waypoint
dji-offload mission inspect ~/Desktop/orbit.kmz
```

`list` shows each mission with its point count and height. `inspect` prints every point.

## What you'll see

A plain-English summary: points, distance, time (a cautious guess that includes climbing and the trip out and back), highest point, speed. Then the warnings, then three files beside each other: `orbit.kmz` (for DJI Fly), `orbit.geojson` (open it in any map tool) and `orbit.png` (parcel in gold, route in blue, start green, end red, target ringed).

The tool refuses to write anything when:

- a point is over 400 ft above take-off (the FAA limit is 400 ft above the ground);
- a point or a straight leg between points is outside the parcel (`--buffer-m` allows a margin, `--allow-outside` allows leaving; flying over a neighbour needs their say-so);
- the speed is over 25 mph, or outside what DJI Fly accepts (0.1 to 15 m/s);
- the trip would use more than 60 percent of the battery time you trust (`--battery-min`, default 25);
- there are more than 200 points (DJI Fly's limit), or any number is broken. These last ones cannot be overridden.

`--i-understand` writes the file anyway after the other checks fail. Use it only when you have read the reasons.

Always remember: **DJI Fly waypoint flights have no promise of avoiding trees, poles or wires.** Heights are measured from the take-off point, not the ground, so take off from the middle and highest spot. This tool does not check airspace or flight restrictions; do that yourself before you fly.

What is certain and what is not, from our research:

- Certain: DJI Fly runs missions from these KMZ files; it does one action per point (so camera tilt is a per-point setting and each point has at most one photo or record action); it ignores timed or distance-based photo and video from a file; a broken heading number stops it loading.
- Not certain: the exact aircraft and camera numbers for the Mavic 4 Pro (so they are copied, never guessed); the exact list of tags DJI Fly accepts; whether a DJI Fly update will stop the file swap from working.
- Not tried yet: pushing the file to the controller by USB. That comes later and will back up the old file first.
- Video routes (orbit, perimeter, reveal) start recording at the first point and stop at the last; turn that off with `--no-record`. The end action is Hover while you are testing; use `--finish rth` once you trust it.

## If something goes wrong

- **"REFUSED".** Read the reasons. Shrink the route, lower the height, slow down, or fix the target. `--i-understand` is the last resort.
- **"no parcel ... in the offline database".** Run `dji-offload parcels update`, or give a KML or GeoJSON file instead of the number.
- **Warning: UNVERIFIED FILE HEADER.** No template was found, so DJI Fly may refuse the file. Make a mission in DJI Fly, copy it off the controller, and pass it with `--template`.
- **DJI Fly says it cannot load the waypoints.** Check that the file name is exactly the old one, reopen the mission, and try `--poi-heading` or the other way round. A heading of exactly 0 is written as 1 on purpose.
- **The mission list still shows the old name or picture.** DJI Fly keeps the placeholder's title. Open it: the real points are inside.
- **The route looks bent on the controller after you edit it.** Straight-line missions can be drawn wrongly after on-screen edits yet fly correctly. Do not edit; replan.
