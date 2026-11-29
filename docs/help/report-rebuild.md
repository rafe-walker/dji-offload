---
id: report-rebuild
title: Rebuild a report
group: Clients and reports
order: 240
commands: [report]
menu: []
---
# Rebuild a report

A report can be rebuilt from the files on your Mac at any time, with **your own picks** for the cover and the featured photos. The drone does not need to be plugged in. It is like re-printing a photo album with the pages you chose.

## How to do it

```
dji-offload report Flight-1_1827 --cover 0042 --feature 0042,0047,0051 --exclude 0050 --client "Example Realty"
```

- `--cover` is the front photo (`auto` lets the app choose).
- `--feature` gives photos a full page each.
- `--exclude` leaves photos out of everything.
- `--reset` forgets the saved picks first.
- `--no-chooser` skips writing the picker page.

Photos are named by the number the camera gave them (0042). Options you leave out keep what was saved.

To pick by eye, open `choose.html` in the flight folder. It shows thumbnails with tick boxes and writes out the exact command to run.

## What you'll see

A line such as "Cover: 0042, featured: 3, left out: 1", then a new delivery folder and PDF. Your picks are kept for every later rebuild.

## If something goes wrong

- **It says to say who the report is for.** Add `--client "Name"`.
- **It says a photo is both left out and chosen.** A photo can't be both. Drop it from one list.
- **It says there are no photos in the folder.** Check the flight folder name.
