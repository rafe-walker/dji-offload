# dji-offload runbook

How the tool works, how to operate it in the field, and how to fix it when
something looks wrong.

## 1. Field procedure

1. Land, power the drone off (or leave it on; both work), and plug it into the
   Mac with a **data** USB-C cable.
2. Within a few seconds a notification says *"Mavic 4 found, copying…"*.
3. Wait for *"done: N files (X GB) copied and verified"*. The drone is ejected
   automatically.
   - If the drone had **nothing new**, it is **not ejected**: it stays mounted
     so you can look at it in Finder ("Nothing new on the drone. It stays
     connected…").
   - If clearing the drone is on and it was cleared, a **"Drone cleared"**
     window ("Deleted N checked files (X GB). Safe to unplug.") stays on screen
     until you click OK. A notification alone was too easy to miss.
   - If the drone could not be ejected (another app is using it), a window
     tells you to eject it in Finder before unplugging.
4. Unplug, swap batteries, fly again. The next plug-in copies only the new
   footage into the next flight folder.

If a notification or window says **"problems"**, do **not** format the drone. Read the
log (section 6), fix the cause, and plug in again. Files that already verified
are not copied again.

By default the tool never deletes anything, on the drone or on the Mac.
Clearing the drone is opt-in (`wipe_after_offload`, section 2).

## 2. How it works

```
mount event (launchd StartOnMount)
  └─ dji-offload run --auto
       ├─ lock (OS file lock: one run at a time, released if a run dies)
       ├─ detect: /Volumes/* with DCIM/DJI_* (or *MEDIA) folders
       │          skip drives carrying .dji-offload-destination
       ├─ scan DCIM → files + capture time
       ├─ ledger: drop files already verified at every destination
       ├─ flights: assign new files to flights (10-min gap rule)
       ├─ place: GPS → parcel + city from the offline database
       ├─ copy: hash-while-copy → re-read → compare → rename
       ├─ space: skip a destination that can't fit the new footage
       ├─ shoot-info.txt per flight folder, per destination
       ├─ low-space warning for any destination under 20 GB
       ├─ wipe (if enabled): delete only files verified on every destination
       ├─ notify, eject (only if something was copied or cleared)
       ├─ per new flight: ask who it's for (client / library / promo / later)
       ├─ field checks: blur/exposure, parcel coverage, map.kml
       ├─ deliverables: client Delivery folder, library samples
       ├─ rebuild flight-log.csv, Library/catalog.csv, Promo/promo.csv
       ├─ backup sweep onto any mounted backup drive
       └─ refresh the parcel data if older than 30 days and online
```

### Detection
Volume names are useless (the Mavic 4 Pro mounts as "Untitled"). A volume
counts as DJI media when `DCIM/` holds a `DJI_###` or `###MEDIA` folder. DJI
drones also leave a model database in `MISC/` (e.g. `mavic4_*.db`), which is
used to name the model in notifications. A drive marked as a backup
destination is never treated as a source.

### Capture time
In order of preference:
1. the DJI file name (`DJI_YYYYMMDDHHMMSS_NNNN_*`),
2. EXIF `DateTimeOriginal`,
3. the file's modified time.

The time is the drone's local clock. Sidecars (`.SRT`) share the video's name,
so they land in the same flight.

### Flights
Files are processed in time order. A file joins an existing flight on the same
date if it falls within 10 minutes (`flight_gap_minutes`) of that flight's
start or end; otherwise it starts the next flight number for that day.

A flight also splits when the drone moves between properties: a geotagged file
joins a flight only if it is within `flight_split_meters` (default 500;
`set split-distance N`, 0 = off) of that flight's position, so a jump of more
than that between consecutive geotagged files starts a new flight. A stored
flight's position is its centre (the mean of its geotagged files). Photos use
EXIF GPS, clips the first fix of their `.SRT`. Files with no GPS (sidecars,
photos without a fix) join the flight of the nearest file in time, within the
gap. Flights and each file's assignment are stored in the ledger, so:
- downloading after every flight gives Flight-1, Flight-2, … rather than duplicates;
- footage still being recorded at the previous plug-in extends its flight;
- a backup drive plugged in later gets the same folder names.

A folder name is fixed when the flight is first seen:
`Flight-<n>_<HHMM>[_APN-<apn>]`, or for a flight with no county parcel
`Flight-<n>_<HHMM>[_<land>][_<T-R-S>]` such as `Flight-1_1536_State-Trust_T16S-R21E-S12`
or `..._BLM_T16S-R21E-S12`. If a later download changes which parcel has
most files, `shoot-info.txt` is updated but the folder name is not.

### Parcel and city tagging
- **GPS:** photo EXIF; for videos, the first non-zero fix in the `.SRT`
  telemetry sidecar. Files with no fix are still copied; they just don't
  contribute to the location.
- **Parcel:** each fix is looked up in an R-tree index of parcel bounding
  boxes, then confirmed with a point-in-polygon test (holes and multi-part
  parcels handled). The parcel with the most fixes names the folder; every
  parcel touched is listed in `shoot-info.txt`.
- **City:** the mean position of the flight is tested against incorporated
  city/town limits. Outside every boundary it reads "Unincorporated Cochise
  County".
- **Address:** the county's situs address. Roughly half of Cochise parcels
  (mostly rural land) have none on file; the APN is always present.

The county's `city` field in the parcel layer is the **owner's mailing city**,
not the parcel's location, so it is deliberately not used.

### Public land and legal location
The county layer holds taxable parcels only, so State Trust and federal land
would come out "no parcel". `parcels update` therefore also downloads four
public layers, only for Cochise County plus a margin, into the same
`parcels.db` (each with its own R-tree, about 6 MB in total):

| Layer | Service | Used for |
| --- | --- | --- |
| State Trust surface parcels | `gisdata.azland.gov` `ASLD/Arizona_State_Trust_Land_Parcels` layer 0 | lease or parcel number |
| BLM Surface Management Agency (AZ) | `gis.blm.gov/azarcgis` `lands/BLM_AZ_SMA` layer 0 | who manages the land (BLM, USFS, NPS, DoD, BOR, FWS, tribal, state, private) |
| BLM field offices | `gis.blm.gov/arcgis` `admin_boundaries/BLM_Natl_AdminUnit_Generalized` layer 3 | "BLM (Tucson Field Office)" |
| BLM PLSS sections (AZ) | `gis.blm.gov/azarcgis` `cadastral/BLM_AZ_PLSS` layer 2 | `T16S R21E Sec 12` |

- **Lookup order**, per GPS fix: county parcel; if none, State Trust; if none,
  SMA. The flight's land manager is the one most fixes landed on. PLSS is read
  at the flight centre. A flight that has a county parcel is named as before.
- **Where it shows:** `shoot-info.txt` ("Land manager", "Legal location"),
  `flight-log.csv` (`land_manager`, `plss`), the Aerial Report facts and
  `parcels lookup LAT LON`.
- **Robust download:** pages are retried; a layer that fails keeps its rows from
  the previous `parcels.db` and the update still succeeds. A failure of the county
  or city layers keeps the whole old copy, as before. An older database without
  these tables still works (no land manager, no PLSS) until the next update.
- The State Trust layer also carries lessee names and billing addresses; the
  downloader never requests those fields.
- Not included yet: USGS PAD-US designations (no simple queryable service).

> **Flying note (reminder, not written to client files):** State Trust land is
> not open to everyone: recreational use generally needs a permit, and trust
> land can be leased (grazing, farming). Federal land can carry its own drone
> rules (national parks, wilderness, military airspace). Check before you fly.

### Copy safety
- The file streams through a BLAKE3 hasher into `.<name>.partial`, then `fsync`.
- The partial file is re-read and hashed. If the hashes differ, the partial
  file is deleted and the error is reported.
- Only a verified file is renamed to its real name. A file that already exists
  with the same hash is accepted; one that exists with **different** content
  is left alone and reported.
- The ledger records `(destination, file name + size) → hash` only after
  verification.

### Free space
Before copying to a destination, the bytes still to copy there are summed
and compared with the space available, keeping 512 MB of head-room. If it
won't fit, nothing is copied to that destination, the offload reports a
problem, and the drone is not wiped. After the offload, any destination
under `low_space_warn_gb` (default 20) gets a "storage low" notification.

### Clearing the drone (`wipe_after_offload`)
- `"never"` (default): nothing is deleted.
- `"ask"`: after a clean offload a dialog asks *Keep on drone* / *Wipe
  drone*. It defaults to keeping, and keeps if nobody answers in two minutes.
- `"always"`: delete without asking.

Change it any time with `dji-offload set wipe never|ask|always`.

A drone file is deleted only when **every destination used in that run** has
a ledger record for it, and the copy on disk re-hashes to the hash taken
while it streamed off the drone. Corrupted, missing or partial copies keep
the original. `.LRF` previews go only together with their verified video.
Only files under `DCIM/` are touched; the drone's `MISC/` index is left for
the drone to rebuild. `dji-offload wipe` shows the plan without `--yes`.

The drone's own *Format* is still the cleanest reset now and then. Use it
after you've confirmed your backups.

### Backup mode
A drive marked with `mark-backup` (marker `.dji-offload-backup`) is never a
source or an offload destination. Whenever one is mounted, and after every
offload:
1. **Find:** walk `backup_scan_roots` (default: your home folder) plus the
   offload destinations for files named `DJI_*` with a media extension (JPG,
   JPEG, DNG, MP4, MOV, SRT). Hidden folders, `~/Library`, app bundles and
   Photos libraries are skipped, as are the backup drive and any connected
   drone.
2. **Match:** index the backup by file name and size, then confirm with
   BLAKE3. Hashes are cached by path, size and modified time, so only new or
   changed files are hashed on later sweeps.
3. **Copy:** missing files are copied with the same verified copy. Footage
   under `~/Drone` (or a mirror drive) keeps its `date/flight` folder; files
   found anywhere else go to `<date>/Found/`. Copies sorted by dji-offload
   are handled first, so a stray duplicate never displaces the sorted one. If
   the backup already has a **different** file under the same name, both are
   kept: the new one goes to `conflicts/<hash>_<name>`.
4. **Report:** a notification shows how many files were checked, copied and
   already present, plus a low-space warning when needed.

macOS may ask once whether `dji-offload` can read your Desktop, Documents or
Downloads during the first sweep. Allow it, or those folders are skipped.

### Field checks (`checks on`)
Run on the Mac copy right after the offload, so the drone can already be
unplugged:
- **Photos:** each JPEG is decoded at reduced size. Sharpness is the variance
  of the Laplacian; exposure is the share of clipped highlights and shadows.
  A photo is flagged *soft* when it is far below the flight's median
  sharpness, *overexposed* or *underexposed* on clipping. Flagged photos are
  listed in `field-checks.txt` and left out of client deliveries (the
  originals stay).
- **Coverage:** reads DJI's XMP (relative altitude, gimbal pitch and yaw) and
  the lens focal length. If the flight is mostly straight-down shots
  (mapping), each photo's ground footprint is laid over the main parcel and
  any part of the parcel left uncovered is named by compass sector. For
  oblique real-estate shots it counts shots from each side (N/E/S/W) and
  names any side with none.
- **Video:** clips (`.MP4`/`.MOV`; `.LRF` proxies are ignored) are counted per
  flight with total length and, when the `moov` box is readable, resolution and
  frame rate (length falls back to the `.SRT`). The `.SRT` track, thinned to
  one sample a second, is laid against the main parcel: with camera headings
  the headline says which sides were filmed ("8 clips, 11 min, filmed N/E/W
  sides"); with positions only it says the drone flew over or around the
  parcel. Notes: a clip under 3 s, a clip with no GPS fix, an `.MP4` with no
  `.SRT`, footage nowhere within 1 km of the parcel. A flight with at least as
  many clips as photos is judged on its video and never gets a photo-coverage
  warning; mixed flights report both. Photo-only flights are unchanged.
- **Map:** `map.kml` holds the parcel outlines, camera positions and the
  flight path, with the coverage summary.

A notification says either *field checks passed* or *check before you
leave*, with what to look at.

### Who a flight is for (`ask-job`)
After each offload a dialog lists *Library (catalog)*, *Promo*, recent
clients and *New client…*. Pick any combination, or *Later*. The answer is
stored in the ledger and drives:

| Use | Output |
| --- | --- |
| Client | `Delivery - <address or APN> - <date>/`: `<address> - Aerial Report.pdf`, `Photos (web)/` (renamed, long edge `delivery_long_edge`, metadata stripped), `Photo index.csv`, `<address> - Map.kml` |
| Library | `Library Sample/`: `library_sample_count` watermarked previews (`watermark_text`): the same distinct views the report features, angled first; a row in `Library/catalog.csv` |
| Promo | a row in `Promo/promo.csv` |

`dji-offload tag <flight folder> --client "Name" --library --promo` sets or
changes it later, and rebuilds that flight's outputs. `--ask` shows the
dialog; `--clear` starts over. Outputs are only ever added; originals are
never changed.

### Parcel lines (`overlay on`)
Optional, off by default. When a client flight has **Parcel lines** switched
on (the fourth toggle next to Client / Library / Promo in the panel, or
`tag --overlay`; `set overlay on` makes it the starting choice for every
flight), the delivery also gets `Parcel lines/<photo name>_parcel.jpg`: the
same web-size photo with the main parcel's outline drawn in the brand accent
colour (`brand-accent`, default `#B08D57`) with a thin dark edge, and a small
`APN 999-12-345A` label just inside the top of the visible outline.

How it is drawn: a pinhole camera from the photo's own position, height above
take-off, gimbal yaw / pitch / roll and focal length; the ground is a flat
plane at take-off height. Each outline edge is clipped at the camera's near
plane, projected, then clipped to the frame.

- Straight-down shots are accurate. Angled shots are close but can drift a
  few metres on sloping ground and with GPS error (1-3 m).
- A photo is skipped (no `_parcel` copy) when it has no height, heading or
  gimbal data, or when the parcel is not in frame. A flight with no parcel
  outline on file gets none. The overlay never fails or delays the rest of
  the delivery; the log line says how many photos got lines.
- Only the client delivery gets them; originals and `Photos (web)/` are never
  changed. Without `Parcel lines` on the flight nothing is written, and a
  terminal `run` takes its answer from `overlay`.

### Client photo names and captions (`rename on`)
Each delivered photo is described from its own position data, so names
mean something to the client and never reveal the camera or aircraft:

- **Where it was taken:** over a part of the parcel ("northwest corner",
  "centre", "south edge"), or how far and in which direction outside it
  ("85 m southwest of the parcel").
- **What kind of shot:** *top-down* (gimbal steeper than 75° down) or
  *aerial*, plus where the camera looked ("looking northeast").
- **Light:** the sun's position is computed for the photo's time and place.
  Frames taken with the sun between −0.8° and 6° are tagged *golden hour*,
  and between −6° and −0.8° *twilight*. Light goes in the names of angled
  shots only; on straight-down mapping frames it adds nothing.

With a target picked (`dji-offload target`, below), photos that show it
are described from it instead: "Aerial of the house from the southeast"
(`aerial-of-house-from-southeast`), "Top-down over the house"
(`top-down-over-house`), "Taken 150 m southeast of the house". The label
comes from `--label` (default "main building").

Examples: `100-Example-Rd_014_aerial-from-sw_looking-ne_golden-hour.jpg`
("Aerial from the southwest, looking northeast") and
`100-Example-Rd_120_top-down-north-edge.jpg`. Underscores separate the
parts; hyphens join words within a part.
Numbers follow capture order. The mapping from delivered names back to the
original files is kept in `delivery-names.csv` in the flight folder, outside
the Delivery folder. Library samples use the same names with a `SAMPLE_`
prefix.

### The client report
`<address> - Aerial Report.pdf`, branded from the `[brand]` settings:
1. **Cover:** the hero photo (your `--cover`, else the sharpest of the
   angled shots that best show the target, golden hour preferred), title, APN · acres · jurisdiction,
   "Prepared for", date, logo, contact links and a QR code to your website.
2. **Site overview:** a vector map of the parcel and its neighbours with the
   flight path, every photo position (featured photos numbered),
   straight-down footprints, a north arrow and scale bar, plus key facts.
3. **Photo pages:** your `--feature` picks, else up to `report_photos`
   photos that show the target. Distinct angled
   views (20 m up or higher; near-repeats from the same spot and heading
   dropped) each get a full-width page; straight-down frames, spread across
   the flight, share pages three at a time. Each has its number, caption,
   direction, height, angle, time, light and delivered file name.
4. **Photo index:** every delivered photo (up to 300) as a numbered
   thumbnail with a short caption, featured ones badged.
5. **Capture & data integrity:** capture window, altitude range, ground
   resolution, coverage, sun position, coordinate system, parcel-data date,
   and an archive fingerprint: a BLAKE3 hash over the verified originals that
   ties the delivery to the archived files.

Nothing in the report or its metadata names the aircraft or camera.

### The target and your picks (`target`, `report`)
A high orbit sees a long way, so many angled photos are mostly the
neighbours' land. Picking the flight's **target** (the house, a barn, a
well site) makes the report about it:

```sh
dji-offload target ~/Drone/2026-04-28/Flight-1_1827 --at 31.91,-110.01 --label house
dji-offload target ~/Drone/2026-04-28/Flight-1_1827 --photo 0042   # where 0042 was aimed
dji-offload target ~/Drone/2026-04-28/Flight-1_1827 --centre       # back to the parcel centre
dji-offload target ~/Drone/2026-04-28/Flight-1_1827                # show it, and how many photos show it
```

`--photo` uses the photo's **look-at point**: where the middle of the frame
meets the ground, from its height above take-off, gimbal pitch and heading
(flat ground at take-off height assumed; a level shot is capped at 500 m, so
use `--at` for those).

**Scoring.** Each photo gets 0–100% for how well it shows the target:
- *In frame:* the direction to the target is compared with the camera's
  field of view (from the lens and frame size). In frame earns full credit,
  dead centre most; just outside the edge earns a little (GPS and heading
  are a few metres / degrees off); behind or well outside earns nothing.
- *Aim point:* the closer the look-at point is to the target, the better
  (half credit at about 60 m).
- *Distance:* the further the camera, the smaller the target (half credit
  at about 600 m).
- *Main parcel:* a look-at point outside the main parcel costs up to 60%.

A photo at 25% or more **shows the target**. Featured photos are picked
from those (best first; of two near-repeats the better view wins; then
spread over the flight for variety), the cover is the sharpest of the
dozen best-scoring angled views (golden hour preferred), and library
samples follow the same rule. If no photo shows it, the old choice is used
rather than an empty report. With no target picked, the parcel centre is
the target and any view of the main parcel counts. The report's site map
marks a picked target with a ringed crosshair.

**Your picks.** `report` rebuilds a flight's client delivery (web photos,
index, map, PDF, library samples) from the files already copied; the drone
is never touched:

```sh
dji-offload report ~/Drone/2026-04-28/Flight-1_1827 --cover 0042
dji-offload report ~/Drone/2026-04-28/Flight-1_1827 --feature 0042,0047,0051 --exclude 0050,0053
dji-offload report ~/Drone/2026-04-28/Flight-1_1827 --reset          # back to automatic picks
```

- `--cover`: the cover photo (`auto` to let it pick).
- `--feature`: exactly the photos given full pages, in capture order.
- `--exclude`: left out of the delivery, report and samples altogether.
- `--client "Name"`: who it is for (needed once if the flight has no client yet).
- Photos can be named by original file name, delivered name or camera
  number (`0042` or `42`).
- Each option replaces what was saved; options left out keep it; `--reset`
  forgets the cover, featured and left-out photos (the target stays).
- Choosing a photo the field checks flagged as the cover or a feature
  delivers it anyway; a photo cannot be both left out and chosen.

Everything is saved in `.dji-offload/choices.json` in the flight folder, so
later rebuilds (after an offload, `tag`, `report`) keep it. A saved photo
that has since gone falls back to the automatic pick, with a note.

**choose.html.** Each `report` also writes `choose.html` in the flight
folder (never in the Delivery folder) with thumbnails in
`.dji-offload/thumbs/`. Open it in a browser, tick Cover / Feature / Leave
out (or show only photos that show the target), then copy the command at the
top and run it. The page is static: no network, no external files.

### Flight logs (`dji-offload logs`)
The RC 2 records every flight in a `FlightRecord_YYYY-MM-DD_[HH-MM-SS].txt`
file (older app versions: `DJIFlightRecord_...`). Version 14 logs are
encrypted; decoding uses the `dji-log-parser` library (pinned in Cargo.toml).

| Step | Command | What it does |
| --- | --- | --- |
| pull | `logs pull` | Lists the controller with the libmtp tools and downloads only logs not already archived |
| import | `logs import [DIR]` | Registers logs by BLAKE3 hash and copies them into the archive and onto marked drives |
| decode | `logs decode` | Fetches keychains (once per log), writes a 10 Hz CSV and a summary |
| match | `logs match` | Matches each log to a flight and rebuilds `flights.csv` |
| all | `logs run` | All of the above; a missing controller is not an error. Prints a hint when logs on the controller are safe to clear |
| clear | `logs clear-controller [--yes]` | Deletes logs from the controller that are verifiably saved. Without `--yes` it only prints the plan |

**Pulling over USB (read-only).** Needs `brew install libmtp`. Plug in the
RC 2, unlock it, and pick file transfer (MTP) on its USB prompt. Close OpenMTP
and Android File Transfer first: only one program can talk to the controller.
The tool runs `mtp-detect` (is a device there?), `mtp-folders` (find the
`FlightRecord` folders), `mtp-files` (list files with their folder and size)
and `mtp-getfile ID PATH` for each new log, then imports them. A download is
kept only if its size matches the listing. Without libmtp, or without a
controller, `logs pull` says so and `logs run` carries on. The manual route:
copy the files off with OpenMTP into `~/Drone/flight-logs/FlightRecord/` and run
`dji-offload logs import`.

**Controller cache reminder.** The same listing pass (no extra USB work)
reads the storage size and free space from `mtp-detect` and adds up everything
under any `MediaCaches` folder (DJI Fly's preview copies, often a couple of GB
on the RC 2). `logs pull`, `logs run` and `logs status` print
`Controller storage: X.X of Y.Y GB free; DJI Fly preview cache Z.Z GB.` and, when the
cache is at or above `rc_cache_warn_gb` (default 1.5), a tip to clear it in DJI
Fly's settings. Change it with `dji-offload set rc-cache-warn 2` (GB; `0` turns
the reminder off). The tool never deletes anything for this; clearing is done
on the controller. If a storage size cannot be read it is left out of the line.
TODO: logs are not wired to the menubar app yet; when they are, send the tip as a
`Warning` event (the `events.rs` contract stays as is).

#### Clearing the controller (`logs clear-controller`)

A log on the controller is cleared only if all of these hold: the ledger knows
it by name and size; the archived file has that size and its BLAKE3 matches the
recorded hash; every mounted marked drive holds a copy with the same hash (with
no drive mounted only the Mac copy is checked, and the plan says so); and the log
was decoded. Everything else is kept and listed with the reason. Only log files
directly in `FlightRecord` folders are considered; `MCDatFlightRecords` and
every other folder are never touched.

`dji-offload logs clear-controller` prints the plan (clearable, kept with
reasons, bytes freed) and deletes nothing. Add `--yes` to delete exactly the
planned files with `mtp-delfile -n <id>` (one retry each), then it re-lists the
controller and reports how many are gone. `mtp-delfile` ships with
`brew install libmtp` and is needed only here. `logs status` also shows
`On controller: N logs, M clearable` when a controller is attached.
Because the controller copy is matched by name and size, not re-read, a log
that was edited on the controller after archiving under the same size would not be noticed.

**Where files go** (under the main destination, `~/Drone` by default):

- `flight-logs/FlightRecord/`: the archived log files (and the same folder under
  `<drive>/Drone/flight-logs/` on each mounted marked drive; a drive plugged in
  later catches up on the next import or run).
- `flight-logs/keychains/<hash>.json`: the cached decryption keychains
  (mode 600, also mirrored to marked drives). With these, a log decodes offline
  and a revoked key cannot strand old logs.
- `flight-logs/decoded/<name>.csv`: per-log telemetry at about 10 Hz
  (time, position, height, speed, battery, photo/video/warning/RTH flags; no
  serial numbers).
- `flights.csv`: one row per flight with the matched log's start/end (local and
  UTC), minutes, distance, max height, max speed, max distance from home, home
  point, battery start/end % and serial, app version, aircraft model, warning
  and RTH counts, photo/video counts from the log, parcel, client and folder.
  Logs that match no flight get their own row (`match` = `log-only`) with the
  parcel at the track centre. Rebuilt by `logs run`, `logs match`, `logs export`
  and after every offload (a silent no-op until a log has been decoded).

**The DJI app key.** Decoding needs a developer key from developer.dji.com
(CREATE APP, type Open API). Store it once with `dji-offload logs set-key`; the
key is read from stdin (never an argument) and kept in the macOS Keychain as a
generic password, service `dji-log-parser-api-key`. `DJI_API_KEY` in the
environment also works and wins. The key is never printed or written to a log.
Note that the `security` tool receives it as its `-w` value, so it is briefly
visible in the process list on a shared machine.

**Matching.** Log times are UTC; flights are local camera time. The offset comes
from `set log-utc-offset MINUTES` (default -420, Arizona has no daylight
saving), because DJI logs carry no time zone. A log matches a flight when their
time ranges overlap, with 2 minutes of slack. If several flights qualify, the one
whose centre is nearest the log's home point wins, else the larger overlap.
One real flight can be split into several ledger flights (battery swap, time
gap). Every flight whose whole time range lies inside the log's window (same
slack) shares the log: `log_matches` holds one row per part (`method` gets a
`+part` suffix on the non-primary rows) and `flights.csv` gives each part the
whole-flight numbers (not apportioned, so do not sum parts) with the `log_part`
column set to `part i of n` (empty for an unsplit flight).

**Auto-pull (menu-bar app).** Every 5 s the app reads `ioreg -p IOUSB -l -w0`
(no USB access, nothing opened) and looks for DJI's vendor id `2ca3` with a
product name starting `RC`. A new plug-in starts the same pull as **Pull from
controller** once, when the app is idle; the plug-in ends only after the
controller has been missing for 3 polls (15 s), so a brief re-enumeration does
not repeat the pull. A notification marks the start ("Reading controller…")
and the result ("Controller: 2 new flight logs, decoded, flight log updated" /
"Controller: nothing new" / "Controller: problem: <reason>"). Nothing is ever
deleted on the controller. `dji-offload set controller-auto-pull off` stops the
polling entirely (default on).
`logs status` shows counts and whether the key and tools are present.

**Photo and video counts** come from camera state changes in the log (a photo
is counted each time the photo flag turns on), not from the parser's own photo
count, which over-counts.

**Privacy.** The only network call is the keychain request in `decode`; it sends
the log's encrypted key blocks and your app key to DJI, nothing else. Logs,
keychains, home points and the aircraft serial (kept only in the ledger, never
in a CSV) stay on your machines and marked drives. Do not commit or share
`flight-logs/`: logs contain exact take-off locations. Test fixtures in this
repository are synthetic.

### Stills from video (`dji-offload stills`)

```sh
brew install ffmpeg exiftool        # once; dji-offload calls them, never bundles them
dji-offload stills DJI_20261128154132_0001_D.MP4 --at 0:12.4,1:03
```

Times are seconds (`12.4`), `M:SS` or `H:MM:SS`, comma-separated. Each frame is
decoded at the clip's full resolution (6K is about 20 MP) and written as a
quality-2 JPEG to a `Stills/` folder beside the clip (or `--out DIR`), named
`<clip>_t0012.4.jpg`. The program is found on `PATH`, then `/opt/homebrew/bin`
and `/usr/local/bin`; without ffmpeg the command stops with the install hint,
without exiftool the frames are still exported, just without metadata.

- **Colour.** The clip's `color_md` comes from its `.SRT`. D-Log M clips get
  DJI's official D-Log M to Rec.709 `.cube` (a free download from DJI, not
  shipped here): `dji-offload set dlogm-lut /path/to/file.cube`, or `--lut`
  for one run. Without a LUT the frame is exported flat, with a warning. HLG
  and plain D-Log are exported as-is with a warning.
- **Metadata (exiftool).** GPS latitude, longitude and altitude, capture time
  (`DateTimeOriginal`, camera local clock) and `Software` ("frame from video")
  from the `.SRT` block covering the moment; camera heading and gimbal pitch
  from the matching controller flight log (below). No camera make or model is
  written.
- **A soft-shutter note** appears when the frame was shot slower than 1/100 s.

### Ready-to-edit copies (`edit-copies on`, `dji-offload edit-copies`)

iMovie cannot apply a LUT, so each video clip shot in D-Log M (`color_md` in
its `.SRT`) gets a colour-corrected copy: `<flight folder>/Ready to edit/<clip>.mov`.
It needs `ffmpeg` and DJI's official "Mavic 4 Pro D-Log M to Rec.709" `.cube`
(free from DJI's downloads): `dji-offload set dlogm-lut /path/to/file.cube`.
Without the LUT one note says where to get it and nothing is made.

- **When.** After an offload has copied, checked, cleared and ejected, so the
  drone never waits. In Terminal it runs after the summary; in the menu-bar
  app on a background thread, with a notification ("3 clips ready to edit in
  Flight 2"). One clip at a time, under `nice`. By hand:
  `dji-offload edit-copies [FLIGHT FOLDER] [--force]` (no folder = the flights
  of the last offload). `set edit-copies off` stops the automatic run.
- **Encoding.** Full resolution, the clip's own frame timing, audio copied,
  HEVC 10-bit tagged `hvc1` (QuickTime and iMovie open it), tagged Rec.709,
  `+faststart`. `hevc_videotoolbox` at 150 Mb/s (main10) when ffmpeg has it,
  otherwise (or if it fails) `libx265` CRF 14, preset fast. The LUT is applied
  in 32-bit float with tetrahedral interpolation, then converted to 10-bit.
- **Skipped.** HLG and plain D-Log clips (no tone mapping; a note says so),
  clips in a normal colour mode (already editable), and copies that are up to
  date (same source size/time and LUT; `--force` redoes them). The copy is
  written under a temporary name and renamed when complete; the original is
  never changed.

#### Gimbal and heading from flight logs

Mavic 4 Pro `.SRT` files have position, height, time and camera settings but
no gimbal pitch or heading. The decoded controller logs do (10 Hz), so a
video frame is joined to the log by time: the `.SRT` timestamp is camera local
time, converted to UTC with `log-utc-offset`, then the log's gimbal pitch,
gimbal yaw and aircraft heading are interpolated at that instant (nearest
sample within 0.5 s, nothing if the log has a gap). The same join fills the
video coverage check, so `field-checks.txt` says "camera heading from the
controller flight log" instead of "position only". The decoded CSVs gained
`utc,gimbal_pitch,gimbal_yaw,heading` columns for this; CSVs decoded before
that have no angles and are ignored, so run `dji-offload logs decode --force`
once to remake them (from cached keychains, offline).

#### Still Grabber window (menu bar: Grab stills…, ⇧⌘G)

The same engine with a player around it. It opens on this run's flights that
have video (panel button "Grab stills from N videos"), on the newest day with
video from the ledger (menu, ⇧⌘G), or on one clip (click a video dot on the
live map). The rail lists each flight's clips; the window is a normal window
of the menu-bar app and closing it never stops a still that is saving.

| Key | Does |
|---|---|
| G or Return | Grab: snap to the sharpest, steadiest frame within ±¼ s (only if it clearly beats the frame on screen; the toast says "snapped +4 frames") |
| ⇧G | Grab exactly the frame on screen |
| Space · J / K / L | Play / pause the preview · shuttle back / pause / forward (L again: 2×, 4×) |
| ← / → (⇧: 1 s) | Step one frame of the original clip |
| [ / ] | Previous / next suggested moment (gold diamond) |
| ↑ / ↓ | Previous / next video |
| ⌫ · ⌘Z | Remove the selected (or newest) still · undo the last grab or removal |
| Esc / ⌘W | Close |

How it works:
- **Preview cache** (`<flight>/.dji-offload/proxy/`, hidden, skipped by the
  backup sweep): per clip a 1280 px H.264 proxy (`-hwaccel videotoolbox`,
  `h264_videotoolbox`, falls back to x264), LUT already applied for D-Log M,
  same frame rate and timestamps, a keyframe every 15 frames; a filmstrip
  sprite (up to 240 frames); the sharpness of every frame (Laplacian
  variance at 320 px, the same measure as the photo checks). Made the first
  time a clip is shown (the clip on screen first, then its neighbours) and
  remade when the original or the LUT changes. A read-only flight folder
  caches under the app's folder instead. `.LRF` files are still not copied.
- **Playback** uses only the proxy, served to the window over a `stills://`
  scheme with HTTP Range (206, 4 MB slices). 6K HEVC is never played in the
  window. The frame on screen comes from `requestVideoFrameCallback`'s
  `mediaTime` × the clip's fps.
- **Paused frames** are decoded from the original by ffmpeg at window size,
  LUT applied, so what you see paused is what gets grabbed. Holding an arrow
  key only decodes the frame you stop on.
- **Exact frames.** ffmpeg keeps the first frame at or after `-ss`, so frame
  n is asked for at (n − ¼)/fps. A CI test grabs numbered frames from a
  synthetic 60p and 59.94p clip and checks each one.
- **Suggested moments**: score = sharpness (relative to the clip's 90th
  percentile) × steadiness (SRT speed, climb rate, camera turn rate) × 0.7
  when the drone is not over the main parcel; the top 5, at least 3 s apart.
- **Saving** runs two at a time: full-resolution frame of the original, LUT,
  then exiftool (GPS, height, time, heading/pitch from the SRT or flight
  log, `ImageDescription` "Frame 4346 of video 0143 at 01:12.43, 6K
  (6016x3384)"). Stills go to `Stills/` inside the flight's
  `Delivery - …` (or `Deliveries`) folder, else `<flight>/Stills/`, named
  `<address-or-APN>_still_<clip>_f<frame>.jpg`. Stills inside a delivery get
  standard EXIF/GPS only: no maker XMP tags, no software name, no make or
  model. A grab within 2 frames of one already in the tray is not saved twice.
- **No ffmpeg**: the window says `brew install ffmpeg`. No exiftool: stills
  are saved without GPS (the tray says so). No `.SRT` or flight log: grabbing
  works, without the GPS / heading chips.

### Shot index (`dji-offload shots`, `find`)
Every clip is cut into shots from telemetry only, no pixels:
- **Series**: the `.SRT` (position, height above take-off, local time) is
  resampled to 10 Hz and joined by time to the decoded flight log (gimbal
  pitch/yaw, aircraft heading, horizontal speed; `log-utc-offset` maps the
  camera clock to UTC). Velocity, climb rate, camera turn and tilt rates come
  from ±0.5 s differences; **jitter** is the 0.2 s turn/tilt rate against its
  2 s median.
- **Moves**: per sample, then a 2 s majority filter, runs under 2 s folded
  into a neighbour, then each run checked as a whole. Take-off/landing: the
  start/end of a clip below 2 m until 5 m. Top-down: moving with the gimbal at
  −75° or lower. Hover/pan/climb/descend: not moving (< 0.7 m/s), pan when
  the camera turns ≥ 5°/s and ≥ 20° in all, climb/descend ≥ 0.6 m/s and
  ≥ 3 m. Orbit: the direction of travel turns ≥ 1.5°/s and a circle fit
  (5–1000 m radius, RMS under 20% of it, ≥ 45° of arc, camera within 45° of
  the centre) holds. Reveal: forward with the gimbal tilting up ≥ 1°/s and
  ≥ 8° overall. Pull-back: backwards and climbing ≥ 3 m. Else transit.
  Confidence is the share of samples agreeing (orbits also by fit quality).
- **Per shot**: mean height and speed, pitch at start/end, turn, smoothness
  `exp(−RMS jitter / 5°/s)` (first/last 0.5 s and worst 5% left out), sun
  elevation/azimuth (NOAA solar position, no network) → light (night < −6°,
  blue hour −6…−4°, golden hour −4…6°, daylight, midday harsh > 50°) and
  backlit / side-lit / front-lit (camera within 60° of the sun / 60–120° /
  sun behind), on-target and on-parcel fractions (the target scoring of
  `target`, sampled once a second), and sharpness (the Still Grabber's
  per-frame cache when present, else three ffmpeg frames at 320 px).
- Saved to `<flight>/.dji-offload/shots.json` (`schema` `dji-offload/shots`,
  `version` 1); `find` reuses it while the clips' names and sizes match.
  `find` filters by move, light, sun direction, smoothness, target, parcel,
  length and time of day, from options or plain words; take-off/landing only
  when asked for.

### One picture per clip (`dji-offload see`)
- 24 frames (6 × 4): one at the start of each shot (longest first, up to 12),
  the rest at even steps of accumulated view change (camera turn + tilt +
  ground flow = speed over height), so busy stretches get more frames.
- Each frame is read with ffmpeg from the Still Grabber proxy when it matches
  the clip and LUT, else the original with the D-Log M LUT; captions: number,
  timecode, move, height ft, speed mph, camera heading, gimbal pitch,
  sharpness. Strips at 2 Hz: speed, gimbal pitch, jitter, on-parcel, shots.
- 1600 px wide JPEG (or PNG with `--out x.png`) in `<flight>/.dji-offload/see/`
  with a `.see.json` sidecar (`dji-offload/see` v1) of the same numbers;
  `see FLIGHT` adds `flight.see.jpg`, one row of 8 frames per clip. Without
  ffmpeg (or with `--no-frames`) the frames are grey and the strips still drawn.

### Spreadsheets
Rebuilt from the ledger after every offload and tag, so they always match:
- `flight-log.csv`: date, flight, start, end, minutes (first to last file),
  APN, address, acres, jurisdiction, photos, videos, GB, client, library,
  promo, package, folder.
- `Library/catalog.csv`: one row per library flight, with the sample folder.
- `Promo/promo.csv`: one row per promo flight.

## 3. Files and settings

| Path | What |
| --- | --- |
| `~/Library/Application Support/dji-offload/config.toml` | Settings (below) |
| `…/dji-offload/ledger.db` | Copied files, flights, file → flight map, flight logs (`flight_logs`, `log_summary`, `log_matches`) |
| `…/dji-offload/parcels.db` | Offline parcels, city limits and public-land layers (≈ 50–100 MB) |
| `…/dji-offload/bin/dji-offload` | Binary used by the agent |
| `~/Library/LaunchAgents/io.github.rafe-walker.dji-offload.plist` | Auto-run agent |
| `~/Library/Logs/dji-offload.log` | Output of every automatic run |
| `<flight folder>/.dji-offload/choices.json` | The flight's target, label, cover, featured and left-out photos |
| `<flight folder>/choose.html`, `.dji-offload/thumbs/` | Photo chooser written by `report` (internal, never delivered) |
| `<flight folder>/.dji-offload/shots.json` | Shot index written by `shots` / `find` |
| `<flight folder>/.dji-offload/see/` | `see` pictures and their `.see.json` sidecars |
| `…/dji-offload/r2-ops.json` | This month's R2 Class A request count for `clips` (`{"month":"YYYY-MM","class_a":N}`) |

`config.toml` keys and defaults:

```toml
destination = "/Users/<you>/Drone"   # main copy
external_folder = "Drone"            # folder created on marked drives
flight_gap_minutes = 10
eject_when_done = true
skip_extensions = ["LRF"]            # DJI low-res previews
parcels = true
parcel_refresh_days = 30
volumes_root = "/Volumes"
wipe_after_offload = "never"         # "never" | "ask" | "always"
low_space_warn_gb = 20.0
backup_scan_roots = ["/Users/<you>"]
backup_folder = "Drone Backup"       # folder created on backup drives
ask_job = "ask"                      # "ask" | "never"
delivery_long_edge = 2560
watermark_text = "SAMPLE"
library_sample_count = 6
field_checks = true
rename_delivery = true
overlay = false                      # parcel lines on client photos (default per flight)
report_photos = 24
rc_cache_warn_gb = 1.5               # controller DJI Fly cache reminder, 0 = off
r2_bucket = ""                       # `clips` bucket; empty = off
r2_cap_gb = 9.0                      # refuse uploads past this bucket size (never above 9.5)
r2_ops_cap = 900000                  # refuse Class A requests past this a month (never above)

[brand]
name = "Example Aerials"
tagline = "Licensed & insured"
url = "https://example.com"
phone = "(555) 555-0100"
email = "hello@example.com"
logo = "…/dji-offload/brand-logo.png"   # set with: dji-offload set brand-logo /path/logo.png
dark = "#1B1F24"
accent = "#B08D57"
```

Common settings can be changed without editing the file:
`dji-offload set wipe ask`, `set ask-job never`, `set watermark "SAMPLE · Your Company"`,
`set checks off`, `set gap 15`, `set low-space 30`, `set rc-cache-warn 2`, `set eject off`,
`set rename off`, `set report-photos 30`, `set brand-name "Example Aerials"`,
`set brand-logo ~/Pictures/logo.png`, `set brand-accent "#B08D57"`.

Set `DJI_OFFLOAD_HOME` to use a different state folder (handy for testing).

## 4. Parcel data

- Source: Cochise County Assessor public ArcGIS feature service
  `Cad_Parcel_TaxInfo` (layer 0). About 123,000 parcels, fetched 2,000 per
  request with `outSR=4326`.
- City limits: Arizona incorporated city boundaries (`CITIES_AGOL`, Arizona
  Department of Revenue via ADEQ).
- `dji-offload parcels update` writes to `parcels.db.partial` and swaps it in
  only when the download completes and holds more than 1,000 parcels. A failed
  refresh never breaks the working copy.
- It refreshes automatically after an offload when the copy is older than
  `parcel_refresh_days` and the Mac is online. Offline, the refresh is skipped
  quietly.

Other counties: the lookup code is generic. Adding a county means adding its
feature-service URL and field names in `src/geo.rs`.

## 5. Install, upgrade, remove

```sh
./dji-offload install      # copy binary into place, register agent, fetch parcels,
                           # add ~/.local/bin/dji-offload shortcut (--no-shortcut to skip)
./dji-offload status       # confirm "Auto-run: installed" and parcel date
./dji-offload uninstall    # remove the agent; footage and settings stay
```

To upgrade, download the new release and run `install` again (or
`install --menubar` in menu-bar mode).

First-run prompts on macOS:
- **Removable volume access:** allow it. Otherwise the agent sees an empty drive.
- **Notifications:** they are posted through AppleScript. If none appear,
  enable notifications for *Script Editor* in System Settings → Notifications.

### Menu-bar app (`install --menubar`)

Two ways to run automatically; exactly one is installed at a time:

| Mode | launchd agent | What runs |
| --- | --- | --- |
| `install` | `io.github.rafe-walker.dji-offload` (StartOnMount) | `run --auto` on every mount; notifications and dialogs |
| `install --menubar` | `io.github.rafe-walker.dji-offload.menubar` (RunAtLoad, restarted after a crash but not after Quit) | `menubar`: panel, menu-bar icon, live map |

Each install removes the other agent; `uninstall` removes both. The
**Start at login** item in the menu switches between them (off goes back to
the mount agent).

How it works:
- A watcher looks under `volumes_root` every 2 s. A new drone mount starts
  one offload (`run --auto` semantics) on a worker thread; the same mount is
  not offloaded again until it goes away. A newly plugged-in backup drive
  (`mark-backup`) starts a backup sweep. If the mount agent is installed the
  app leaves offloads to it.
- The engine reports through the same event contract as the Terminal
  (`src/events.rs`). The panel and map are local web views with no network
  access; a map opened mid-run is replayed the whole run so far.
- Closing the panel while it asks means **Keep** (the drone is not cleared)
  and **decide later** for the flights (`dji-offload tag` any time).
- Only one copy of the app runs (`menubar.lock` in the state folder).
- Output goes to `~/Library/Logs/dji-offload.log` under launchd.

`dji-offload menubar --demo` plays a fictional run (parcels `999-…`) through
the real panel, icon and map, including both questions. It never starts the
engine or touches the drone; the menu's other items are real.

## 6. Troubleshooting

| Symptom | Check |
| --- | --- |
| Nothing happens on plug-in | `dji-offload status`: is the agent installed and the drone listed? Does the drone appear in Finder? Try another USB-C cable (many only charge). |
| "No DJI drone or card found" | `ls /Volumes/*/DCIM`. The drone must show a `DCIM/DJI_###` folder. |
| Drone shows an empty folder to the agent | Removable-volume permission was denied: System Settings → Privacy & Security → Files and Folders. |
| Folder has no `_APN-` | Look at `shoot-info.txt`: no GPS, no parcel database, or outside Cochise County. |
| "problems" notification | `tail -50 ~/Library/Logs/dji-offload.log`, then plug in again. Verified files are skipped. |
| Want to re-copy everything | Delete `ledger.db`. Existing identical files are recognised by hash and not duplicated. |
| "Not enough space" | Free space on that destination, or unplug it so the rest can proceed. The drone is not wiped while any copy is missing. |
| Wipe left files on the drone | `dji-offload wipe` lists each kept file and why (not copied to a destination, copy missing or changed). |
| Backup skipped a folder | Grant the macOS privacy prompt for Desktop/Documents/Downloads, or add the folder to `backup_scan_roots`. |

Manual run with full output:

```sh
dji-offload run --dry-run     # plan only
dji-offload run --no-eject    # copy, keep the drone mounted
```

## 7. Development

```sh
cargo test        # unit + end-to-end tests (synthetic drone, fictional parcels)
cargo clippy
```

CI runs the tests on Linux and macOS. Publishing a GitHub Release (tag `v*`)
builds a universal (arm64 + x86_64) macOS binary, attaches it to the release
and records signed build provenance.

Test fixtures use fictional APNs, addresses and coordinates only.

### A free set to give away (`dji-offload share`)

`dji-offload share FLIGHT|FILES` writes `<flight>/Share/<date>/` for the SPA
free-aerials page, Google Business Profile and social posts.

- Stills: decoded, converted to sRGB, re-encoded (drops all metadata), 1600 and
  2400 px long edge at quality 85 (a size larger than the source is skipped).
  Then only Artist, Copyright (`© <year> Stronghold Precision Aerials. CC BY 4.0`),
  optional ImageDescription and XMP (dc:creator/rights/title/description,
  xmpRights:UsageTerms and WebStatement, cc:license) are written: by exiftool
  when installed (also IPTC), otherwise by a built-in EXIF/XMP writer. GPS only
  with `--keep-gps`.
- Fail closed: the written bytes are read back; a maker word (dji, mavic,
  hasselblad), any EXIF tag outside the allowed set, or unrequested GPS aborts
  that picture.
- Output names are `aerial-NN-<size>.jpg`; the source-name mapping goes to
  `.dji-offload/share-<date>.json`, not into the shareable folder.
- `--clips`: at most 16 s, 1080p H.264, CRF 23 capped at 6 Mbps, no audio, no
  data/subtitle streams, `-map_metadata -1`, handler name `Video`, plus a poster.
  A flight folder uses `picks.json` picks (up to 3, from the colour-fixed copy
  when one exists); clip files take `--clip-start/--clip-secs`.
- Faces, people and possible number plates: a Swift script (Vision face and
  human rectangles, plus letter+digit strings from text recognition) run
  through `/usr/bin/swift` or `xcrun swift`, 180 s timeout, only on macOS.
  Detected images, images the detector skipped, everything when Vision is
  unavailable, and every clip are `needs_review` and absent from
  `auto_approved` in `manifest.json`. A helper, not a guarantee; nothing is
  blurred.
- Captions: `--caption-file` (file name or stem -> text), else the matching
  `stills[].reason` in `picks.json`, else its single `alt_text`.

### Firmware check (`dji-offload firmware`, `set firmware-check weekly|off`, `set firmware-notes-url URL|off`)

Tells you when the aircraft, the RC 2 or DJI Fly is behind.

- **Installed versions.** Aircraft and controller firmware come from the newest
  decoded flight log (dji-log-parser's firmware record; needs the log's cached
  keychain), the DJI Fly version from the log header. If the log has no controller
  version, the `Device version:` line of `mtp-detect` is used when it looks like a
  firmware number. The photo EXIF `Software` tag (for example `10.00.12.21`) is
  shown but never compared: it is not confirmed to be the aircraft firmware.
- **Latest versions.** DJI's Mavic 4 Pro release-notes PDF (aircraft, RC Pro 2,
  RC 2, DJI Fly per dated release). DJI has no feed or public JSON API, and the
  downloads page is drawn by script (and region-gated). Sources, in order:
  1. `firmware-notes-url` (https, spaces encoded): when set it is the only source,
     re-read on every weekly check and right away after the setting changes.
  2. Dated release-notes PDF links on the downloads page, on `*.djicdn.com` or
     `*.dji.com`, including escaped links in script data (`https:\/\/...`).
  3. HEAD probes of the old date-named address
     (`.../mavic-4-pro/YYYYMMDDUM/DJI_Mavic_4_Pro_Release_Notes_en_YYYYMMDD.pdf`;
     403/404 = not there), newest day first, stopping at the first hit. Never more
     than 8 per check (the days since the last look, ending tomorrow). As of
     2026-11 notes after 2026-04-30 are not at this address (they sit on
     `terra-1-g.djicdn.com` under an unguessable folder), so for them use the setting.
  The `firmware` answer names the source ("Found through ..."). Each PDF lists all
  earlier releases, so the newest one is enough. The text is pulled from the PDF's
  plain `Tj`/`TJ` strings; any other layout is reported as unreadable.
- **When.** At most once a week (cached in `firmware.json` in the state folder);
  a failed try waits a day; `--refresh` forces. After an offload the menu-bar app
  runs it on its background thread and shows one notification plus one panel log
  line per new version. Notes older than about 200 days add a caveat.
- **Versions.** `v01.00.0900` (notes) equals `1.0.9.0` (log): a four-digit last part
  is read as two numbers. Fly versions are plain dotted numbers.

## 8. Waypoint missions (`dji-offload mission`)

`mission plan` writes a DJI Fly waypoint mission (KMZ with `wpmz/template.kml`
and `wpmz/waylines.wpml`), a GeoJSON and a PNG map. Phase 1 stops there: the
file reaches the controller by hand. Pushing over USB (`mission push`, design
in `src/mission/mod.rs`) needs the controller plugged in and is not built.

- **Delivery.** DJI Fly has no import. Make a placeholder mission in DJI Fly,
  copy `Android/data/dji.go.v5/files/waypoint/<GUID>/<GUID>.kmz` off the
  controller (Android File Transfer, or microSD), replace the KMZ keeping the
  exact name, reopen the mission. Never touch `kmzTemp`.
- **Header.** `droneInfo`, `payloadInfo` and the `wpml` namespace version are
  copied from a KMZ DJI Fly wrote (`--template`, else the newest KMZ under
  `rc-waypoint/` in the data folder). The Mavic 4 Pro values are not published,
  so without a template they are left out and the plan warns.
- **Safety.** Refuses (override: `--i-understand`) above 400 ft, outside the
  parcel (points and legs), above 25 mph, or when the estimate exceeds 60 % of
  `--battery-min`. Not overridable: over 200 points, speed outside 0.1 to 15 m/s,
  a non-finite number. Heights are above take-off, not ground.
- **Format notes.** One action per waypoint; camera tilt is a per-waypoint
  parameter; headings are always numeric and a literal 0 is written as 1.
- **Not yet confirmed on a real controller:** tag set accepted by DJI Fly, the
  smooth-curve turn mode, `waypointGimbalHeadingParam`, `towardPOI` (`--poi-heading`).
  Diff a written KMZ against one DJI Fly wrote before the first flight.

### Cut a video (`dji-offload cut`)
- Edit list `plan.json` (version 1: `preset`, `width`, `height`, `fps`, `lut`,
  `title`, `end_card`, `clips[{src,in,out,speed,xfade,crop}]`, `audio`),
  validated first (files exist, `in < out` within the clip by ffprobe, sane
  sizes), then rendered by one ffmpeg run: `-ss` before `-i` per clip,
  `setpts` speed (clip audio dropped), `lut3d` for D-Log M originals (not for
  "Ready to edit" copies, which are preferred when present), cover scale or a
  9:16 crop whose x slides linearly between `x_start` and `x_end`, `fps`,
  `xfade` between pieces, title/end cards drawn as PNG (gold #C9A227 on
  #0B0B0C) and faded, optional music (trim, fade out, gain).
- Presets: `gbp30` 1920x1080, 30 s, 75 MB (bitrate ceiling from the size
  budget, one retry smaller); `yt60` 60 s (`--4k` = 3840x2160); `vertical15`
  1080x1920, 15 s. A plan over the preset's length has every clip's `out`
  trimmed by the same factor.
- `--picks <flight>/.dji-offload/picks.json` / `--auto FLIGHT` build the plan
  (order establish, reveal, orbit, detail, hero, closer; least important
  pieces dropped when too long; cards from `brand-name` / `brand-url`).
  `--auto` without a picks.json runs the built-in `heuristic_picks` (src/cut/picks.rs,
  replaceable) on the shot index and saves picks.json. `--plan-only` writes the plan.
- Output: H.264 High yuv420p, `+faststart`, `-map_metadata -1` and bitexact (no
  maker/model); `h264_videotoolbox` on a Mac when available, else libx264
  crf 18; run under `nice`. Default `<flight>/Cuts/<preset>_<timestamp>.mp4`.

### Claude over MCP (`dji-offload mcp`)
- A Model Context Protocol server (src/mcp/): JSON-RPC 2.0, newline-delimited,
  on stdin/stdout, written by hand on serde_json (no SDK). Stdout carries
  protocol messages only; all logs go to stderr. Speaks protocol 2025-11-25
  and also answers clients that ask for 2025-06-18, 2025-03-26 or 2024-11-05;
  any other request gets the latest version back. Capabilities: `tools` only.
  Methods: `initialize`, `ping`, `tools/list`, `tools/call`; notifications
  (`notifications/initialized`, `cancelled`, anything else) are ignored.
  Batches are refused (`-32600`). Calls before `initialize` get `-32002`.
- Error split: unknown tool, missing `name`, non-object `arguments` are JSON-RPC
  `-32602`. Bad tool arguments (checked against the tool's own `inputSchema`:
  required, unknown, type, enum, bounds) and failures while working are
  tool results with `isError: true`, so the model can read them and retry.
- Tools are thin wrappers over library functions, never a shell-out:
  `list_flights`, `index_flight`, `find_shots`, `see` (JPEG image content,
  longest edge 1568, at most 900 KB, base64), `grab_still` (path + image),
  `render_cut`, `pick_shots`, `get_picks` (read-only `picks.json`), `share_set`,
  `plan_mission`, `morning_drafts`, `firmware_status`. `see` and `grab_still`
  take a clip file name or stem, a 4-digit clip number or a shot id
  (`0005-03`; `grab_still` then defaults to the middle of the shot).
  `grab_still` refuses a time past the clip's end and never overwrites: a
  taken name gets `-2`, `-3`... `find_shots` refuses an empty `after`/`before`
  window and, when nothing matches, names the conditions no shot meets.
  `morning_drafts` reports the newest success (newest of `last_success` and the
  per-flight ok times), draft lengths from the MP4 header, and a `stale` list
  (missing files, drafts/stills on disk the review does not list, a
  `picks.json` whose source or pick count differs from the drafts').
- Gating: `render_cut`, `share_set` and an AI `pick_shots` need `confirm: true`;
  without it they return what would happen (the AI pick returns the request
  size and estimated cost via the `ai pick --dry-run` path, also when a
  `picks.json` exists; a non-Claude `model` is refused first). The
  `render_cut` dry run runs `plan::validate` (MP4 header, then ffprobe) and
  lists each clip's in/out and the picks dropped to fit the preset. `share_set`
  lists its files; zero pictures is an error. `plan_mission` is
  dry-run only (summary, safety verdict, preview picture; no KMZ, nothing to the
  controller; the preview PNG goes to `<state dir>/mcp-previews/`).
  `firmware_status` only contacts DJI with `refresh: true`. An existing
  `picks.json` or output video is never replaced silently (`overwrite: true`
  for picks; renders refuse an existing `out`). Shared sets never keep GPS.
- Paths: `..` is refused; the path (or, for a file that does not exist yet, its
  nearest existing folder) is resolved through symlinks and must lie inside
  `destination` or a `--root` folder. This covers flights, plan clip and audio
  sources, `out`, share targets and parcel files.
- Progress: when the call carries `_meta.progressToken`, long tools (index,
  see, render, share, AI pick) send `notifications/progress` ("started", "still
  working (N s)" every 3 s, "done") with increasing `progress`; the reply
  follows. The work itself blocks the connection (one request at a time).
- Setup: `dji-offload mcp --print-config` prints the `claude_desktop_config.json`
  entry and the `claude mcp add dji-offload -- <exe> mcp` command with the
  installed binary's path; `--root DIR` (repeatable) is echoed into both.
- Tests (src/mcp/tests.rs) drive the server through in-memory buffers on
  fixture flights: handshake and version negotiation, schema validity, error
  codes, notification handling, every tool's happy path, confirm gating, path
  traversal and symlink rejection, progress. No network.
## 9. Overnight drafts (`dji-offload nightly`)

Code: `src/nightly/` (`mod.rs` the job, `review.rs` the page, `taste.rs` the
votes), `src/gui/morning.rs` (the window), `macos.rs` (the LaunchAgent).

- **Selection.** The ledger's flights (folder = `destination/<date>/<folder>`)
  that have a video, are not `ok` in `<state>/nightly.json`, and are newer than
  the last finished run (one day of slack); on a first run, the last 7 days.
  Failed flights are retried on later nights (3 tries). `--flight` names one
  flight and ignores the window and the battery/disk checks; `--force` redoes
  flights. `nightly.json` holds `last_success` and per-flight `ok`/`error`,
  attempts and the review date.
- **Per flight** (each step is this binary run under `nice -n 10`, so an error
  stays inside its flight): `shots` (if the index is not current), `see`,
  `ai pick` (falls back to `ai pick --heuristic`; an existing `picks.json` is
  reused unless `--force`), `cut --picks ... --preset gbp30|vertical15` and
  `yt60` when the index has at least 60 s of usable shots (not take-off,
  landing or transit, 3 s or longer), `stills --at T` for up to 6 picked
  stills. Drafts render to `<name>.partial.mp4` and are renamed when done, so
  a killed run leaves nothing half-written and finished files are kept.
- **Skips.** The whole run is skipped, with a log line, on battery power
  (`pmset -g batt`) or when free space on the Drafts or Drone folder is below
  `low-space`; a flight loop also stops if the disk fills mid-run. A skipped
  run does not move `last_success`. A dry run writes nothing.
- **Output.** `<drafts-dir>/<date>/index.html` + `review.json`, and per flight
  `gbp30.mp4`, `vertical15.mp4`, `yt60.mp4`, `overview.jpg`, `stills/`.
  Several runs on one date merge by flight. Per run, a summary in
  `<state>/nightly-runs/<timestamp>.json` (last 30 kept). Estimated AI cost per
  flight is the change in this month's `ai-usage.csv` total around `ai pick`.
  A notification "Morning drafts ready: N flights" follows a run that drafted.
- **Window.** Menu item "Morning drafts…" opens the newest `review.json` on a
  `morning://` scheme: the page, and files only by number from the review's own
  list (`/f/<n>`, Range for video); strict CSP; the page script never builds
  markup. A vote (`{t:"vote", f, k, i, v, note}` by position in the review)
  appends one line to `<state>/taste.md`, which `ai pick` reads; only the short
  flight label (`Flight-1`) is written, never the folder name. The window
  adds `UserEvent::Morning` in `gui/mod.rs`; `events.rs` is untouched.
- **Schedule.** `install --nightly [--at HH:MM]` writes
  `~/Library/LaunchAgents/io.github.rafe-walker.dji-offload.nightly.plist`
  (`StartCalendarInterval`, `Nice 10`, `LowPriorityIO`, `ProcessType
  Background`; log `~/Library/Logs/dji-offload-nightly.log`) and loads it, from
  the binary copied to `<state>/bin`. `uninstall --nightly` removes only it;
  plain `uninstall` removes it too.
- **Self-hosted runner (optional, off by default).** `ops/mac-runner/` has an
  installer for a GitHub Actions runner on the Mac and a workflow template for
  a PRIVATE ops repo that runs `dji-offload nightly` on a schedule. Never
  register it against a public repo; the installer refuses.

### Free set variants, social sizes and checks (`dji-offload share`, part 2)

- **`--set open|partner|area`.** `open` (default) is CC BY 4.0 with the licence
  URL in `cc:license`. `partner` needs `--to "Name"`: free to use with credit by
  that partner only, no redistribution. `area` is free with credit for promoting
  the local area only (`--to` names it, default Cochise County, Arizona). The
  copyright line, XMP UsageTerms and WebStatement carry the matching terms
  (no `cc:license` for the two non-CC sets), and `LICENSE.txt` plus `CREDIT.txt`
  say the same in plain English, marked as Stronghold Precision Aerials' own
  terms and not legal advice. `manifest.json` records `set` and `to`.
- **Social sizes** in `social/aerial-NN-<name>.jpg`: square 1080x1080, portrait
  1080x1350, story 1080x1920 and card 1200x630. The crop is the biggest window of
  that shape, centred on the flight's target (`choices.json`) projected into the
  frame with `Aim::frame_position` using the photo's own pointing data, else the
  image centre. A window smaller than the nominal size is kept as is (never
  upscaled). Each gets a thin brand-gold strip with the credit, drawn with
  `imaging::draw_text`. Review status follows the scanned still.
- **`public.json`** (`free-set-public/1`): the auto-approved stills and social
  copies only, grouped by picture (slug, caption, alt text, credit, licence,
  files with variant, size, bytes, sha256). Clips and posters are not listed.
- **Client and library guards.** The flight's job comes from the ledger
  (matched by folder name and date). A flight with a client is refused unless
  `--client-ok`; a flight tagged `library` (the paid pre-flown catalog) is
  refused unless `--library-ok`. A library flight for a client needs both.
  `promo` flights are fine.
- **`title` and `place` in `public.json`** (added fields, schema unchanged at
  `free-set-public/1`; `manifest.json` gains `place` and per-item `title`).
  `title` is `--title`, else the caption's first sentence cut to 70 characters
  at a word, else "Aerial view near PLACE" / "Aerial view". `place` is
  `--place`, else from the ledger's place for the flight: "TOWN, Arizona" when
  the centre is in an incorporated town, "Cochise County, Arizona" when it fell
  on a county parcel, else null. It is never the situs address, APN or
  position; `--place` with a digit is refused, and titles or places naming the
  maker are refused.
- **Give-away log.** Each finished set appends
  `date,flight,set,recipient,files,output` to `share-log.csv` in the state dir
  (header on first write, CSV-quoted; recipient is `anyone` for open sets).
  A write failure is a note, not an error. `share --log` prints it.
- **`share --check-live URL`.** One GET (no retries, 20 s overall timeout, up to
  5 redirects, body capped at 5 MB, a `dji-offload credit check` user agent);
  a scheme-less URL gets `https://`. Yes/no for the credit name in the page
  text (tags stripped, entities and white space normalised) and for a link to
  the free-aerials page (any scheme, `www.` or JSON-escaped slashes). Non-2xx,
  or either check missing, exits non-zero. Pages rendered by JavaScript or
  behind a login read as missing.
- **`share --check-credits DIR`.** Every JPEG under DIR must still have the
  credit (Artist), a copyright line, XMP UsageTerms and WebStatement, and no
  maker word, unexpected EXIF tag or GPS; `LICENSE.txt` and `CREDIT.txt` must
  exist. Problems are listed and the exit status is non-zero.

## 10. Cloud flight log (`dji-offload cloud`)

- **Code:** `src/cloud.rs` (tests in `src/cloud/tests.rs`). The token item is Keychain service `dji-offload-cloudflare`, account `api-token`, via the shared helpers in `src/ai/key.rs`.
- **API:** `POST https://api.cloudflare.com/client/v4/accounts/{account}/d1/database/{db}/query`, Bearer token, body `{"sql","params"}` or `{"batch":[{"sql","params"}]}`. Every value is a bound parameter sent as text (`NULLIF(?N,'')` makes empty text NULL; D1 converts to the column type). 25 rows per request, 39 bound values per row (D1 allows 100).
- **Table:** `flights(pk TEXT PRIMARY KEY, <36 flights.csv columns, folder = name only>, row_hash TEXT, synced_at TEXT)`. `pk` is `<date>-<flight>`, or `log-<log_start_utc>` for a log with no flight; a repeat gets `~2`.
- **Sync:** reads `pk, row_hash` from D1, upserts only new or changed rows (D1 counts every written row), deletes remote keys no longer in the CSV, and refuses to run on an empty CSV.
- **Auto:** `cloud::auto_sync` runs after `logs run` and `nightly` when account, database and token are all present. It never prompts, and its errors are one warning line.

### Website clips in R2 (`dji-offload clips`)

- **Code:** `src/clips.rs`, SigV4 in `src/clips/sigv4.rs` (tests in `src/clips/tests.rs`: AWS's published SigV4 and S3 examples, caps, the counter, and a local mock S3 server). Credentials: Keychain service `dji-offload-r2`, accounts `access-key-id` and `secret-access-key` (`set r2-credentials`, hidden prompts); both `R2_ACCESS_KEY_ID` and `R2_SECRET_ACCESS_KEY` set in the environment win. Never printed; the access key id does appear inside presigned URLs, as SigV4 requires.
- **API:** S3-compatible, path style, `https://<cloudflare-account>.r2.cloudflarestorage.com/<r2-bucket>/<key>`, SigV4 with region `auto`, service `s3`, signed `x-amz-content-sha256`. ListObjectsV2 (1,000 per page), PUT with `x-amz-storage-class: STANDARD` up to 100 MB, multipart above that in 100 MiB parts (an unfinished upload is aborted), DELETE, HEAD, presigned GET (1–168 h). No ACL, policy, CORS or public-access call exists in the code.
- **Size cap:** every upload first lists the whole bucket and refuses when `used + new > r2_cap_gb` (decimal GB; clamped to 9.5 even if the file says more). A same-name replacement is counted in full.
- **Ops cap:** `r2-ops.json` counts Class A requests per UTC calendar month; each attempt (retries too) is counted before it is sent and refused past `r2_ops_cap` (clamped to 900,000). An upload first checks that the LIST plus all its PUT/part requests fit. A damaged file stops uploads instead of resetting. DELETE, abort, HEAD and presigning are not counted (free or Class B).
- **Web copies:** video via ffmpeg (`clips::video_args`: first video stream, H.264 high, veryfast, CRF 26, maxrate 8M, fit in 1920x1080 / 1080x1920, AAC 128k or `--mute`, `-map_metadata -1`, no data/subtitle streams, faststart, bitexact); photos via `imaging::web_copy` at 2400 px, quality 82, then `share::leak_check`. Default keys are `clips/`, `photos/`, `files/` + a slug of the file name with maker/model words scrubbed; `--name` with such a word is refused.
