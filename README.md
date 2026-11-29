# dji-offload

Plug your DJI drone into your Mac and walk away. Every new photo and video is
copied, **verified byte-for-byte**, and sorted into dated, per-flight folders,
each tagged with the **land parcel (APN), street address and city** it was shot
over. The parcel lookup works **fully offline**, so it still works at a rural
shoot with no signal.

```
~/Drone/
  2026-04-28/
    Flight-1_1827_APN-999-12-345A/
      DJI_20260428182706_0001_D.JPG
      ...
      shoot-info.txt      ← APN, address, acres, city or "Unincorporated", map link
    Flight-2_1905/
```

Built for real-estate and land work in **Cochise County, Arizona**. Parcel
tagging uses the county's own published parcel data; everything else works
for any DJI drone anywhere.

## What it does

- **Detects the drone automatically.** A macOS launchd agent runs on every
  mount. A drive counts as DJI media only if it holds `DCIM/` with a DJI
  folder, so other USB drives are ignored. The Mavic 4 Pro mounts as
  "Untitled"; it is recognised by its contents, not its name.
- **Copies safely.** Each file is hashed (BLAKE3) while it is copied, then the
  copy is read back and hashed again. It only gets its real name once the two
  match. The drone is never written to and nothing is ever deleted.
- **Never copies twice.** A small ledger remembers every verified file, so you
  can plug in after every flight and only the new footage moves.
- **Splits the day into flights.** A gap of more than 10 minutes between files
  (landing, battery swap) starts a new flight folder. So does a jump of more
  than 500 m between consecutive geotagged files (moving to another property
  without a long pause; `set split-distance N`, 0 turns it off). Files without
  GPS, such as `.SRT` sidecars, follow the nearest file in time. Folder names
  and assignments stay stable across downloads.
- **Tags each flight with its parcel.** It reads GPS from photo EXIF and from
  video `.SRT` telemetry, then looks up the parcel and city limits in a local
  copy of the public data. Flights that cross several parcels list them all.
- **Backs up to an external drive too.** Mark a drive once and every offload
  also lands there whenever it is plugged in. A drive plugged in later catches
  up on everything it missed.
- **Can clear the drone for you (opt-in).** Set `wipe_after_offload` to
  `"ask"` (a Keep / Wipe dialog) or `"always"`. A file is deleted only when
  every connected destination holds a copy whose hash, re-read from disk,
  still matches. Anything unverified stays on the drone.
- **Watches free space.** Before copying it checks that the footage fits
  (plus head-room); a destination without room is skipped with a warning
  instead of filling up. After each offload it warns when any destination
  drops below 20 GB free.
- **Backup mode.** Mark a second drive with `mark-backup`. Whenever it is
  plugged in, the Mac is swept for every DJI file (by name), each one is
  matched against the backup by size and BLAKE3 hash, and anything missing is
  copied over, keeping the date/flight folders.
- **Checks the shoot before you leave.** Right after the offload it flags
  soft or badly exposed photos, and checks coverage of the parcel. For
  mapping grids that means photo footprints over the parcel ("NE corner not
  covered"); for real-estate obliques, which sides of the property were shot
  from. Video flights get their own check: clips, minutes, which sides were
  filmed (from the `.SRT` track), and clips that are too short, have no GPS or
  no `.SRT`; they are never told they are short of photos. Each flight also gets a `map.kml` (photo positions, path, parcel
  outlines) that opens in Google Earth.
- **Knows who a flight is for.** A dialog asks whether a flight is for a
  **client**, the **library** (already-flown catalog), **promo** (your own
  marketing), or any mix. Then:
  - *Client* → `Delivery - <address> - <date>/` with:
    - a branded **Aerial Report** PDF: cover with the best shot, a vector site
      map of the parcel with every photo position, captioned photo pages, a
      photo index and a capture/data-integrity appendix;
    - web-sized photos **renamed by what they show**, e.g.
      `100-Example-Rd_014_aerial-from-sw_looking-ne_golden-hour.jpg`, with
      camera file names and device/location metadata removed;
    - `Photo index.csv` and a Google Earth map;
    - optionally (**Parcel lines** toggle, `set overlay on`), `Parcel lines/`
      copies with the parcel boundary and APN drawn on each photo that shows
      it.
  - *Library* → `Library Sample/` watermarked previews for prospective buyers,
    plus a row in `Library/catalog.csv` (APN, address, acres, jurisdiction,
    date, counts).
  - *Promo* → a row in `Promo/promo.csv`.
  Choose *Later* and tag any time with `dji-offload tag`.
- **Features the photos that show the property.** Pick the flight's main
  target (the house, say) with `dji-offload target FLIGHT --at LAT,LON`
  (or `--photo FILE` to use where a photo was aimed, `--label house`). Every
  photo is scored on whether the target is in its frame, how close to the
  middle, how near the camera's aim point falls and whether it was looking at
  the main parcel, so the cover and featured pages stop showing neighbouring
  plots. Photos that show it are named after it, e.g.
  `100-Example-Rd_007_aerial-of-house-from-southeast.jpg`. Without a target
  the centre of the parcel is used.
- **Lets you pick the report's photos.** `dji-offload report FLIGHT --cover
  0042 --feature 0042,0047,0051 --exclude 0050` rebuilds the delivery and
  PDF from the copied files (the drone is not needed), and writes
  `choose.html` in the flight folder: thumbnails with Cover / Feature /
  Leave out ticks that spell out the exact command to run. Picks are saved
  in the flight folder (`.dji-offload/choices.json`), so every later rebuild
  keeps them.
- **Keeps a flight log.** `flight-log.csv` lists every flight: date, times,
  minutes, parcel, address, counts, GB, client and uses. It's handy for Part
  107 records and invoicing.
- **Tells you when it's done.** A notification shows how many files and GB were
  verified, then the drone is ejected so it's safe to unplug.

## Flight logs

The controller (DJI RC 2) keeps a flight record for every flight. `dji-offload logs`
archives them, decodes them and adds the numbers footage does not have
(true flight time, distance, max height and speed, battery, warnings) to a
running `~/Drone/flights.csv`, one row per flight.

```sh
brew install libmtp          # once, for pulling over USB
dji-offload logs set-key     # once: paste your DJI app key (stored in the macOS Keychain)
dji-offload logs run         # pull, import, decode, match, export
```

Logs are copied (verified) into `~/Drone/flight-logs/FlightRecord/` and onto
every mounted marked drive under `<drive>/Drone/flight-logs/`. Nothing on the
controller or in the source folder is ever changed or deleted. Decoding fetches
each log's keychains from DJI once and caches them in
`~/Drone/flight-logs/keychains/`, so later decodes are offline. Details,
privacy notes and troubleshooting: [docs/RUNBOOK.md](docs/RUNBOOK.md#flight-logs-dji-offload-logs).

## Install (macOS 11+, Apple Silicon or Intel)

```sh
curl -fsSL https://github.com/rafe-walker/dji-offload/releases/latest/download/dji-offload-macos-universal.tar.gz | tar xz
./dji-offload install        # auto-run agent, parcel data, and a `dji-offload` Terminal shortcut
```

`install` adds `~/.local/bin/dji-offload` so you can type `dji-offload`
anywhere (`--no-shortcut` to skip). Then plug in the drone. The first time, macOS asks whether `dji-offload` may
access files on a removable volume: choose **Allow**.

Optional: `dji-offload mark-drive /Volumes/YourBackupDrive` to copy every
offload there as well.

## Menu-bar app

```sh
./dji-offload install --menubar   # start the menu-bar app at login instead of the mount agent
dji-offload menubar --demo        # see it with a made-up run, no drone needed
```

The menu-bar app watches for the drone itself. When one is plugged in, a
floating panel at the top right of the screen shows the copy as it happens
(progress, speed, time left, each flight with its address and APN), then asks
before clearing the drone, then asks what the flights were for. It stays
until you close it. The menu-bar icon turns into a progress ring while
copying, amber when it is waiting for you, and a green check when the drone
is safe to unplug. **Show live map** draws each photo position as it lands,
over the parcel outlines.

**Grab stills & clips…** (⇧⌘G, also a button on the panel when a run had video, and
a click on any video on the live map) opens the Still Grabber: watch a clip,
press **G**, and a full-resolution still with GPS, height and heading lands
in the flight's delivery folder. G snaps to the sharpest, steadiest frame
within a quarter second; ⇧G takes the exact frame. Gold diamonds on the
timeline mark suggested moments (`[` / `]`), ← / → step one real frame,
Space plays a small preview copy (made once with ffmpeg and kept in a hidden
`.dji-offload` folder beside the flight), ⌫ removes a still and ⌘Z undoes.
The same window cuts clips: **C** where a shot starts, **C** again where it
ends (also while it plays), or **I** / **O** to set the ends and drag the gold
band. The clip is cut frame for frame from the original at full size, with
the LUT applied and no audio or camera metadata, into `Clips/` beside
`Stills/` (H.264, or HEVC above 4K). **P** plays the marked clip, **X** lets
go of it. Originals are never changed; removed stills and clips go to
`.removed`, never deleted. Needs `brew install ffmpeg` (and `exiftool` for
GPS in the stills).

The menu also covers the everyday commands: open the Drone folder, back up
now, clear-the-drone and eject settings, which external drive gets a copy
(`mark-drive`) or the backup sweep (`mark-backup`), update parcel data, open
the settings file, and start at login. The app and the mount agent never
both run: `install --menubar` replaces the agent, plain `install` brings it
back, `uninstall` removes both.

## Commands

| Command | What it does |
| --- | --- |
| `dji-offload run` | Offload any connected drone now (`--dry-run` to preview) |
| `dji-offload tag FLIGHT [--client NAME] [--library] [--promo] [--overlay] [--package P] [--ask] [--clear]` | Say who a flight is for and (re)build its deliverables |
| `dji-offload target FLIGHT [--at LAT,LON \| --photo FILE \| --centre] [--label NAME]` | Pick the flight's main target; shows how many photos show it (no option: show the current one) |
| `dji-offload report FLIGHT [--cover FILE] [--feature F,...] [--exclude F,...] [--client NAME] [--reset] [--no-chooser]` | Rebuild the client delivery and report from the copied files with your picks, and write `choose.html` |
| `dji-offload set wipe ask` | Change a setting: `wipe` (never/ask/always), `ask-job` (ask/never), `watermark TEXT`, `checks` (on/off), `rename` (on/off), `overlay` (on/off), `report-photos N`, `brand-name/tagline/url/phone/email/logo/dark/accent`, `gap`, `split-distance` (metres), `low-space`, `rc-cache-warn` (GB, 0 = off), `eject`, `parcels`, `dlogm-lut` (path to a .cube, `off` to clear), `edit-copies` (on/off, default on), `destination`, `mission-merge-max-acres` (default 5), `mission-merge-max-gap-m` (default 100) |
| `dji-offload status` | Settings, destinations, parcel data age, connected drones |
| `dji-offload parcels update` | Refresh the offline parcel, city-limits and public-land (State Trust, BLM, PLSS) data |
| `dji-offload parcels lookup LAT LON` | Look up the parcel, land manager and legal location at a point |
| `dji-offload mark-drive PATH` / `unmark-drive PATH` | Mirror every offload onto an external drive |
| `dji-offload mark-backup PATH` / `unmark-backup PATH` | Backup mode: sweep the Mac onto this drive whenever it is plugged in |
| `dji-offload backup [--to PATH] [--dry-run]` | Run a backup sweep now |
| `dji-offload wipe [--yes]` | Delete files from the drone that are verified on every destination |
| `dji-offload logs run` | Pull from the controller if attached, import, decode, match to flights, rebuild `flights.csv`; reminds you to clear DJI Fly's preview cache on the controller when it gets big |
| `dji-offload logs pull` / `import [DIR]` / `decode` / `match` / `export` / `status` | The same steps one at a time |
| `dji-offload logs clear-controller [--yes]` | Free space on the controller: deletes only logs that are archived, hash-verified, mirrored to every mounted marked drive and decoded (plan only without `--yes`) |
| `dji-offload logs set-key` | Store the DJI app key in the Keychain (reads stdin) |
| `dji-offload edit-copies [FLIGHT] [--force]` | Make `Ready to edit/<clip>.mov` copies of D-Log M clips with DJI's LUT (for iMovie, which cannot apply a LUT). Needs ffmpeg and `set dlogm-lut`; runs by itself after each offload, in the background |
| `dji-offload stills CLIP --at 0:12.4,1:03 [--out DIR] [--lut FILE]` | Pull full-resolution JPEG frames out of a video clip (needs `brew install ffmpeg`; `exiftool` adds GPS, time and heading). D-Log M clips get DJI's official LUT (`set dlogm-lut FILE`) |
| `dji-offload shots FLIGHT [--json] [--no-frames]` | Cut every clip into shots from the telemetry alone (orbit, reveal, pull-back, top-down, pan, hover, transit, climb/descend, take-off/landing) with height, speed, smoothness, sun and light, target/parcel coverage and sharpness; saved to `.dji-offload/shots.json` |
| `dji-offload find FLIGHT ["words"] [--move M] [--light L] [--lit L] [--smooth X] [--target] [--parcel] [--after T] [--before T] [--sort S] [--top N] [--json]` | Search the shot index, e.g. `find Flight-1_1541 "smoothest backlit reveal toward the house after 4pm"` or `"slow orbit longer than 4 s"`; when nothing matches it says which part of the search no shot meets |
| `dji-offload see CLIP\|FLIGHT [--out FILE] [--no-frames]` | One dense 1600-px picture per clip: 24 frames picked where the shot or view changes, captioned with telemetry, over speed/gimbal/jitter/on-parcel/shot strips, plus a `.see.json`; for a flight, an overview with one row per clip (frames need ffmpeg) |
| `dji-offload install` / `uninstall` | Turn the automatic run on or off |
| `dji-offload install --menubar` | Start the menu-bar app at login instead (macOS) |
| `dji-offload menubar [--demo]` | Run the menu-bar app now (`--demo`: replay a made-up run) |
| `dji-offload share FLIGHT\|FILES [--clips] [--caption-file F] [--keep-gps] [--out DIR]` | A public-safe free set in `Share/<date>/`: 1600 and 2400 px sRGB JPEGs with all EXIF/XMP/IPTC removed and only credit, CC BY 4.0 licence and caption written (no GPS unless `--keep-gps`), optional short silent 1080p clips with posters, `manifest.json` (sizes, sha256, review status) and `CREDIT.txt`; faces, people and possible plates (Apple Vision on macOS) are flagged "needs review", never auto-approved. `--set open\|partner\|area [--to NAME]` picks the licence; client and library (paid catalog) flights are refused unless `--client-ok` / `--library-ok`; `public.json` gives each picture a `title` (caption or `--title`) and `place` (town/area only, or `--place`). Every set is appended to the give-away log |
| `dji-offload share --log` | Print the give-away log (`share-log.csv` in the state dir: date, flight, set, recipient, file count, output folder) |
| `dji-offload share --check-live URL` | Fetch one page once (20 s timeout) and say yes/no: does it show the credit and link back to the free-aerials page; exits non-zero when either is missing |
| `dji-offload share --check-credits DIR` | Check every picture in a set still carries the credit and licence and no maker or GPS data |


| `dji-offload mission plan APN\|FILE --kind orbit\|perimeter\|grid\|reveal [--alt-ft 200] [--speed-mph N] [--target LAT,LON] [--out FILE.kmz] [--template FLY.kmz] [--merge\|--split] [--i-understand]` | Plan a DJI Fly waypoint mission over a parcel (APN or KML/KMZ/GeoJSON polygon): writes the KMZ plus a GeoJSON and PNG preview after safety checks (400 ft, stay inside the parcel, speed, battery); the file matches the layout of a real DJI Fly Mavic 4 Pro mission (`--template` overrides the aircraft header). A grid over a parcel in separate pieces is one flight with transit legs (no capture) when the pieces are small and close, else one `-partN` file per piece, largest first; `--merge`/`--split` choose |
| `dji-offload mission list [--from DIR]` / `mission inspect FILE.kmz` | List the missions in a staged copy of the controller's waypoint folder; print a mission's waypoints |
| `dji-offload cut PLAN.json [-o FILE]` / `cut --picks FILE\|--auto FLIGHT --preset gbp30\|yt60\|vertical15 [--4k] [--plan-only]` | Render an edit list (plan.json) with ffmpeg: trims, speed, D-Log M LUT, crossfades, gold title/end cards, optional music, tall 9:16 pan-crop; presets gbp30 (30 s, 75 MB), yt60, vertical15; H.264, no camera metadata; output in `<flight>/Cuts/` |
| `dji-offload set anthropic-key [--remove]` | Store an Anthropic API key in the login Keychain (reads stdin, no echo; `ANTHROPIC_API_KEY` overrides) |
| `dji-offload ai status` | Key present (never shown), models, this month's estimated spend vs budget |
| `dji-offload ai pick FLIGHT [--model M] [--dry-run] [--heuristic] [--batch]` | Claude looks at the `see` sheets and shot table and writes `.dji-offload/picks.json` (shots, stills, captions); heuristic fallback with no key or over budget. Frames, never GPS/parcels, are sent |
| `dji-offload ai batch-status FLIGHT` / `batch-collect FLIGHT` | Check and fetch a half-price Batch API pick |
| `dji-offload see CLIP\|FLIGHT --ask "question"` | Send the sheet(s) to Claude and print the answer |
| `dji-offload mcp [--print-config] [--root DIR]` | A Model Context Protocol server on stdio so Claude (Desktop, Code, or on this Mac) can work on the footage: list_flights, index_flight, find_shots, see (image), grab_still, render_cut, pick_shots, get_picks, share_set, plan_mission (dry run), morning_drafts. Renders, shares and paid AI picks need `confirm: true`; paths must stay inside the destination. `--print-config` prints the Claude Desktop JSON and the `claude mcp add` command |
| `dji-offload nightly [--dry-run] [--flight DIR] [--force]` | Overnight drafts for flights offloaded since the last good run: shot index, `see` sheets, `ai pick` (Claude, or the scoring rule), `cut` drafts gbp30 + vertical15 (+ yt60 with 60 s of usable footage), picked stills, and a review page in `~/Drone/Drafts/<date>/` (setting `drafts-dir`). Skipped on battery or low disk; nothing leaves the Mac |
| `dji-offload install --nightly [--at 02:30]` / `uninstall --nightly` | Add or remove the LaunchAgent that runs `nightly` every night (log: `~/Library/Logs/dji-offload-nightly.log`) |
| `dji-offload share FLIGHT --set open\|partner\|area [--to NAME] [--client-ok]` / `share --check-credits DIR` | Licence variants for a free set (`open` CC BY 4.0; `partner` free with credit for one named partner, no redistribution; `area` free with credit for local-area promotion only) with a matching `LICENSE.txt` and XMP terms; social crops (1080x1080, 1080x1350, 1080x1920, 1200x630 link card, with a brand-gold credit strip, centred on the main target when known, never upscaled); `public.json` of the approved pictures for the website; refuses a client's flight unless `--client-ok`. `--check-credits` re-checks a set's credit, licence and clean metadata and exits non-zero with a list |
| Menu-bar app: Morning drafts… | Window with the latest review: drafts, stills, copy-ready captions, thumbs up/down and a note on each (written into `taste.md` for `ai pick`) |
| `dji-offload cloud status` / `cloud sync [--dry-run]` | Mirror the running flight log (`flights.csv`) into a free Cloudflare D1 database (`flights` table; changed rows only, stale rows removed). Setup: `set cloudflare-account ID`, `set cloudflare-d1 UUID`, `set cloudflare-token` (hidden prompt, login Keychain; `CLOUDFLARE_API_TOKEN` overrides). Runs by itself after `logs run` and `nightly` when all three are set; a failure there is one warning line and never stops the run |
| `dji-offload clips put FILE [--name KEY] [--mute] [--as-is] [--dry-run]` / `clips ls` / `clips rm KEY [--yes]` / `clips status` / `clips url KEY [--hours N]` | The website's own clips, photos and small downloads in a Cloudflare R2 bucket. `put` makes a web copy first (video: H.264 at most 1080p, veryfast CRF 26, `--mute` drops audio; photo: JPEG at most 2400 px; metadata stripped; `--as-is` uploads unchanged). Hard caps: the bucket is listed before every upload and anything that would take it past 9 GB is refused (`set r2-cap-gb`, at most 9.5); Class A requests are counted per month on this Mac and refused past 900,000 (`set r2-ops-cap`). Never public: `url` makes a presigned link (24 h default, 168 h max). Setup: `set cloudflare-account ID`, `set r2-bucket NAME`, `set r2-credentials` (hidden prompts, login Keychain; `R2_ACCESS_KEY_ID` / `R2_SECRET_ACCESS_KEY` override) |

Settings live in `~/Library/Application Support/dji-offload/config.toml`;
`dji-offload set` changes the common ones without editing the file.
How it works, operations and troubleshooting: [docs/RUNBOOK.md](docs/RUNBOOK.md).

## Help

Every feature has a short, plain-language how-to page in [docs/help](docs/help):
what it is (with an everyday comparison), how to do it, what you will see, and
what to try if something goes wrong. The same pages are built into the program:
`dji-offload help-topics` lists them, `dji-offload how offload` prints one, and
the menu-bar app's **Help...** opens a searchable window. **About Drone
Offload** in the same menu shows the version and licences.

## Data sources

- Parcels: Cochise County Assessor, `Cad_Parcel_TaxInfo` public feature
  service. Fields used: APN, situs address, acres.
- City limits: Arizona incorporated city boundaries, published by the Arizona
  Department of Revenue (via ADEQ).

- Land manager: Arizona State Land Department State Trust surface parcels;
  BLM Surface Management Agency and BLM field-office boundaries (for flights
  over State Trust or federal land that have no county parcel).
- Legal location: BLM Arizona PLSS sections (township / range / section).

Parcel data is for reference only and is not a survey.

## Credits

The plug-in-and-walk-away idea was also explored by
[dji-auto-upload](https://github.com/szilvasolutions/dji-auto-upload) (MIT),
which focuses on cloud upload.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
