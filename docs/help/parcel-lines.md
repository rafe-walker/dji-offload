---
id: parcel-lines
title: Parcel lines on photos
group: Clients and reports
order: 220
commands: []
menu: []
---
# Parcel lines on photos

Parcel lines are the **property boundary drawn right on the photo**, with the parcel number (APN) written beside it. It is like tracing the lot with a marker so the client sees exactly which land is meant.

They are drawn on copies. Your original photos are never changed.

## How to do it

Turn it on for all new client deliveries:

```
dji-offload set overlay on
```

Turn it off with `dji-offload set overlay off`.

For one flight only, add `--overlay` when you tag it:

```
dji-offload tag Flight-1_1827 --client "Example Realty" --overlay
```

## What you'll see

A `Parcel lines` folder inside the client's delivery folder, holding copies of the photos that show the property, with the boundary and APN (for example `999-12-345A`) drawn on.

## If something goes wrong

- **No copies were made.** Parcel data must be downloaded first (see "Parcel data"), and the photo must show the parcel.
- **A line looks a little off.** Drone GPS is accurate to a few metres. Parcel data is for reference and is not a survey.
