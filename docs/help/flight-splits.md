---
id: flight-splits
title: How flights are split
group: Clients and reports
order: 280
commands: []
menu: []
---
# How flights are split

A day of flying is one long stream of files. The app cuts it into flights, like putting a bookmark between chapters, so each flight gets its own folder, address and report.

A new flight starts when:

- there is a **gap of more than 10 minutes** between files (landing, battery swap), or
- the drone is **more than 500 metres** from where the last file was taken (you moved to another property without a long pause).

Files with no GPS, such as `.SRT` files, follow the nearest file in time.

## How to do it

Change the gap, in minutes:

```
dji-offload set gap 15
```

Change the distance, in metres. Zero turns it off:

```
dji-offload set split-distance 800
dji-offload set split-distance 0
```

## What you'll see

At the next offload the day is split by the new rules. Folder names and flight numbers stay the same for footage that was already copied.

## If something goes wrong

- **Two properties ended up in one flight.** Lower the distance, for example 300.
- **One flight was cut in two.** Raise the gap, or turn off distance splitting.
- **An old flight did not change.** The new rules only apply to new footage.
