---
id: nightly
title: Wake up to drafts (overnight job)
group: Video
order: 570
commands: [nightly]
menu: []
---
# Wake up to drafts (overnight job)

Imagine an assistant who, while you sleep, watches the flights you copied today, picks the best shots, cuts a few short videos, saves a few good still photos, and leaves it all on a tidy page for your morning coffee. That is `nightly`.

For every flight copied since the last good night it:

1. refreshes the shot list (what each part of the footage is: an orbit, a reveal, and so on),
2. draws the contact sheets (`see`),
3. picks shots, stills and captions (Claude if you set up a key and budget, a plain scoring rule if not; it never stops because the AI is not available),
4. cuts a 30-second video (`gbp30`) and a 15-second tall one (`vertical15`), plus a 60-second one (`yt60`) when the flight has at least a minute of good footage,
5. saves the picked stills,
6. writes the morning page.

Nothing is posted or uploaded anywhere. Everything stays on your Mac.

## How to do it

Try it once by hand, to see what it would do (this changes nothing):

```
dji-offload nightly --dry-run
```

Then really run it:

```
dji-offload nightly
```

To have the Mac do it every night (default 2:30 in the morning; if the Mac is asleep then, it runs when it wakes):

```
dji-offload install --nightly
dji-offload install --nightly --at 03:15
dji-offload uninstall --nightly
```

Other choices:

- `nightly --flight Flight-1_1827` does just that flight, even on battery.
- `nightly --force` redoes flights that were already done.
- `dji-offload set drafts-dir ~/Movies/Drafts` moves the Drafts folder (default: a `Drafts` folder inside your Drone folder).

It runs politely: at low priority, so the Mac stays usable. It does **not** run when the Mac is on battery power, or when free disk space is below your `low-space` setting. It just writes a line to the log and tries again the next night.

If you already ran `ai pick` for a flight yourself, that `picks.json` is used as it is (so your hand edits are kept).

## What you'll see

A folder per morning, `~/Drone/Drafts/2026-11-29/`, with `index.html` (open it in any browser; or use **Morning drafts** in the menu-bar app, see `dji-offload how morning-drafts`), and one folder per flight holding `gbp30.mp4`, `vertical15.mp4`, maybe `yt60.mp4`, the overview sheet and a `stills` folder. A notification says "Morning drafts ready: 2 flights".

Each run also leaves a short summary file in `nightly-runs` inside the settings folder, and the schedule's log is `~/Library/Logs/dji-offload-nightly.log`. `dji-offload status` shows whether the nightly job is installed.

## If something goes wrong

- **Nothing happened last night.** Look at the log. "on battery power" or "low disk space" means it skipped on purpose. A Mac that was shut down at that time does not run it.
- **A flight is missing.** Its error is in the log and the run summary. A flight that failed is tried again on the next nights, up to 3 times. `nightly --flight NAME --force` tries it right now.
- **No videos, only a page.** ffmpeg is missing. Run `brew install ffmpeg`.
- **The drafts look wrong.** Run `nightly --flight NAME --force` after fixing the picks (`dji-offload how ai`).
- **It said "Another nightly run is going".** One at a time is the rule; wait for the first to finish.
