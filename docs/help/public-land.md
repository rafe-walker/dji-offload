---
id: public-land
title: Public land
group: Parcels and land
order: 330
commands: []
menu: []
---
# Public land

Not all land belongs to a private owner. Some is **State Trust land** or **BLM** land (the federal Bureau of Land Management). Flying over it can have different rules, so the app marks it.

## How to do it

Nothing to set up. Public-land data comes with the parcel data:

```
dji-offload parcels update
```

To check a spot, use `dji-offload parcels lookup LAT LON`.

## What you'll see

On a lookup, a **Land** line names the manager, for example State Trust or BLM, and a **PLSS** line gives the legal location (township, range, section). For a flight over public land with no county parcel, the flight is labelled by that land instead. Client reports carry a short note about it.

## If something goes wrong

- **No Land line.** The data is not downloaded, or the spot is private land.
- **It says "State Trust" but you are unsure.** Treat it as a reminder, not legal advice. Check with the land manager before you fly or sell the photos.
- **Old information.** Refresh with `dji-offload parcels update`.
