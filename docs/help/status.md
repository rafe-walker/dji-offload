---
id: status
title: Check the settings and drives
group: App and settings
order: 620
commands: [status]
menu: []
---
# Check the settings and drives

Status is the **dashboard for the whole app**: how it starts, where footage goes, which drives are set up, and whether a drone is plugged in right now.

## How to do it

```
dji-offload status
```

In the menu-bar app, the first line of the menu shows what it is doing at the moment.

## What you'll see

- Where the settings file is, and whether the app runs automatically.
- The folders footage is copied to, and any backup drive.
- Free space.
- How flights are split, whether the drone gets cleared, and whether parcel lines and ready-to-edit copies are on.
- How old the parcel data is.
- Which drones are connected now.

## If something goes wrong

- **"Not downloaded."** Run `dji-offload parcels update`.
- **"Not installed."** The app does not start by itself. See "Start at login".
- **"Drones now: none."** Check the cable and that the drone is on.
