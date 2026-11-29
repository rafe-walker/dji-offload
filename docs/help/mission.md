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

**A parcel in more than one piece.** Some parcels are two or more separate patches of land (a road or a neighbour in between). A grid covers every piece. Whether that is one flight or several depends on size, like errands: two shops next door are one trip, two shops in different towns are two trips.

- **One flight** when every piece is 5 acres or less and no gap between neighbouring pieces is over 100 m. The drone photographs one piece, flies straight across to the next at mission height (a **transit leg**: no photos on it), and photographs that one. The summary says so, for example "1 transit leg over neighbouring land, no capture". The camera is off on the way across, but you are still flying over someone else's land, so keep it short.
- **One flight per piece** otherwise. You get one KMZ (with its own map picture and GeoJSON) per piece, named `-part1`, `-part2` and so on, **largest piece first**. Each part has its own points, time and battery estimate in the summary, and each needs its own placeholder mission in DJI Fly.
- `--merge` always makes one flight; `--split` always makes one per piece.
- Change where the line is with `dji-offload set mission-merge-max-acres 5` (0 to 640; 0 means always split) and `dji-offload set mission-merge-max-gap-m 100` (0 to 1000 metres).

The other kinds (orbit, perimeter, reveal) fly over the largest piece only, and the summary says so.

The target is the parcel centre unless you pass `--target "lat,lon"`, or `--flight FOLDER` to use the target you picked with `dji-offload target`.

**Get the file into DJI Fly.** DJI Fly has no import button, so you swap the file inside a mission it already has:

1. In DJI Fly, make a waypoint mission with any two points. Save and Exit.
2. Copy the mission folder off the controller: `Android/data/dji.go.v5/files/waypoint/` (on a Mac, Android File Transfer; or a microSD card and the controller's file manager). The newest folder is yours. Inside is one `.kmz` named like the folder.
3. Put our KMZ in that folder, with exactly the same file name, replacing the old one. Do not touch the `kmzTemp` folder.
4. Open the mission in DJI Fly again. Check the route on the map, then the height, heading and camera tilt on a few points.
5. Walk the site first. Set Obstacle Avoidance to Bypass or Brake. Keep your hand ready on the controller.

**Matches a real DJI Fly mission.** The file now has the same layout as a mission DJI Fly itself wrote on an RC 2 with a Mavic 4 Pro (confirmed on a Mavic 4 Pro, DJI Fly as of November 2026): same file names, tags, order and number style, and the aircraft written as DJI Fly writes it. You do not need a template any more. If you want to copy a different aircraft or camera, pass a mission DJI Fly wrote with `--template THAT.kmz` (or put the copied waypoint folder in `rc-waypoint` in the tool's data folder and the newest mission there is used); its aircraft, camera and format version replace the defaults.

Look at missions you already have:

```
dji-offload mission list --from ~/Desktop/waypoint
dji-offload mission inspect ~/Desktop/orbit.kmz
```

`list` shows each mission with its point count and height. `inspect` prints every point.

## What you'll see

A plain-English summary: the parcel's size (for a parcel number, the county's acreage, the same number the flight list shows; for a file, the area of every piece of the outline), points, distance, time (a cautious guess that includes climbing and the trip out and back), highest point, speed. Then the warnings (for example when the lowest point is under 60 ft, where trees, power lines and poles can be in the way), then three files beside each other: `orbit.kmz` (for DJI Fly), `orbit.geojson` (open it in any map tool) and `orbit.png` (parcel in gold, route in blue, start green, end red, target ringed).

The tool refuses to write anything when:

- a point is over 400 ft above take-off (the FAA limit is 400 ft above the ground);
- a point or a straight leg between points is outside the parcel (`--buffer-m` allows a margin, `--allow-outside` allows leaving; flying over a neighbour needs their say-so). The one exception is a transit leg between two pieces of the same parcel: it is allowed and named in the summary;
- the speed is over 25 mph, or outside what DJI Fly accepts (0.1 to 15 m/s);
- the trip would use more than 60 percent of the battery time you trust (`--battery-min`, default 25);
- there are more than 200 points (DJI Fly's limit), or any number is broken. These last ones cannot be overridden.

`--i-understand` writes the file anyway after the other checks fail. Use it only when you have read the reasons.

Always remember: **DJI Fly waypoint flights have no promise of avoiding trees, poles or wires.** Heights are measured from the take-off point, not the ground, so take off from the middle and highest spot. This tool does not check airspace or flight restrictions; do that yourself before you fly.

What is certain and what is not:

- Certain (from a real DJI Fly file, Mavic 4 Pro): the layout of the file, the aircraft numbers (68/0), no camera block, heights from the take-off point, the camera tilt set by actions (tilt at the first point, then a smooth tilt along each leg), headings as numbers per point, stop-at-each-point turns.
- Certain (from our research): DJI Fly ignores timed or distance-based photo and video from a file; a broken heading number stops it loading.
- Not certain, because the real file did not use them: the exact photo and record actions (we write them the same way as the tilt actions, one per point), "face the target" heading mode (`--poi-heading`), smooth curved turns for video routes, a heading set on every middle point (DJI Fly set it on the first and last), and several actions on one point (the real file had two at the first point; we write up to three). If DJI Fly drops an action or refuses a route, tell us which; `--poi-heading` or the other way round is the first thing to try.
- Whether a DJI Fly update will stop the file swap from working.
- Not tried yet: pushing the file to the controller by USB. That comes later and will back up the old file first.
- Video routes (orbit, perimeter, reveal) start recording at the first point and stop at the last; turn that off with `--no-record`. The end action is Hover while you are testing; use `--finish rth` once you trust it.

## If something goes wrong

- **A grid only covers part of a parcel in pieces, or you get `-part1` and `-part2` files you did not expect.** Read the "Pieces:" line in the summary: it says how many pieces there are, how big and how far apart, and why it chose one flight or several. Use `--merge` or `--split` to choose yourself.
- **"more than 200 waypoints" after `--merge`.** All the pieces together are too much for one DJI Fly mission. Use `--split`, or fly higher.
- **"REFUSED".** Read the reasons. Shrink the route, lower the height, slow down, or fix the target. `--i-understand` is the last resort.
- **"no parcel ... in the offline database".** Run `dji-offload parcels update`, or give a KML or GeoJSON file instead of the number.
- **DJI Fly says it cannot load the waypoints.** Check that the file name is exactly the old one, reopen the mission, and try `--poi-heading` or the other way round. A heading of exactly 0 is written as 1 on purpose.
- **The mission list still shows the old name or picture.** DJI Fly keeps the placeholder's title. Open it: the real points are inside.
- **The route looks bent on the controller after you edit it.** Straight-line missions can be drawn wrongly after on-screen edits yet fly correctly. Do not edit; replan.
