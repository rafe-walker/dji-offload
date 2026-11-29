---
id: settings
title: Settings
group: App and settings
order: 610
commands: [set]
menu: [settings]
---
# Settings

Settings are the app's **preference switches**. Most of them can be changed with one short command, no editing needed.

## How to do it

```
dji-offload set wipe ask
dji-offload set eject off
dji-offload set gap 10
dji-offload set destination /Volumes/Example/Drone
```

The common ones:

- `wipe` (never, ask, always): clear the drone after a copy.
- `eject` (on, off): eject when done.
- `gap` (minutes) and `split-distance` (metres): where flights are split.
- `low-space` (GB): warn when a drive gets this low.
- `parcels`, `overlay`, `checks`, `rename`, `edit-copies` (on, off).
- `ask-job` (ask, never), `watermark`, `report-photos`, `brand-*`.
- `controller-auto-pull` (on, off): pull flight logs when the controller is plugged in.
- `rc-cache-warn` (GB), `dlogm-lut`, `log-utc-offset`, `destination`.
- `ai` (on, off, auto), `ai-model-fast`, `ai-model-smart`, `ai-monthly-budget` (dollars), `ai-per-run-budget` (dollars): see `dji-offload how ai`. The API key itself is not a setting: `dji-offload set anthropic-key`.
- `drafts-dir` (a folder, or `default`): where the overnight drafts and the morning review go. Default: a `Drafts` folder inside your Drone folder. See `dji-offload how nightly`.
- `mission-merge-max-acres` (acres, default 5, 0 to 640) and `mission-merge-max-gap-m` (metres, default 100, 0 to 1000): a grid over a parcel in separate pieces is one flight only when every piece is that small and no gap is wider; otherwise one flight per piece. See `dji-offload how mission`.
- `cloudflare-account`, `cloudflare-d1` (ids, or `off`): where `cloud sync` copies your flight log. The API token is not a setting: `dji-offload set cloudflare-token`. See `dji-offload how cloud-sync`.
- `r2-bucket` (a bucket name, or `off`), `r2-cap-gb` (GB, at most 9.5; default 9), `r2-ops-cap` (requests a month, at most 900,000): where `clips put` uploads website clips and the hard limits it keeps. The keys are not a setting: `dji-offload set r2-credentials`. See `dji-offload how clips`.

In the menu, **Open settings file** opens the full file in a text editor.

## What you'll see

A one-line confirmation of the new value. The file is `config.toml` in `~/Library/Application Support/dji-offload`.

## If something goes wrong

- **It says the setting is unknown.** The message lists the valid names. Check the spelling.
- **It says to use on or off.** That setting only takes on or off.
- **It says a number must be from ... to ....** Give a plain number in that range, for example `set mission-merge-max-acres 2.5`.
- **A bad edit in the file.** Fix the line it names, or delete the file; a fresh one is written next time.
