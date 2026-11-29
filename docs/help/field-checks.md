---
id: field-checks
title: Field checks
group: Clients and reports
order: 250
commands: []
menu: []
---
# Field checks

Field checks are a quick **look over your shoot before you leave the site**. Think of a co-pilot flipping through your photos and saying "that one is blurry" or "you missed the north side".

## How to do it

They run by themselves right after each offload. To turn them off or on:

```
dji-offload set checks off
dji-offload set checks on
```

## What you'll see

- Photos that look soft (blurry) or badly exposed (too dark or too bright).
- Coverage of the parcel: for mapping flights, which corner was not photographed; for house photos, which sides were shot.
- For video: how many clips, how many minutes, which sides were filmed, and clips that are too short or have no position or no `.SRT` file (the small file next to a video with the flight data).

Each flight also gets a `map.kml` file that opens in Google Earth.

## If something goes wrong

- **A false alarm.** The checks are a guide only. A soft photo of the sky can be fine; judge by eye.
- **No coverage line.** The flight had no parcel or no GPS. See "Parcel data".
- **Too chatty.** Turn them off with `dji-offload set checks off`.
