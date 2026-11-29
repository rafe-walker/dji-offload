---
id: eject
title: Eject when done
group: Drives and your drone
order: 120
commands: []
menu: [eject]
---
# Eject when done

Ejecting is the "safely remove" step. It tells the Mac to finish with the drone so you can pull the cable without any risk to the files.

## How to do it

Click the menu-bar icon and tick or untick **Eject when done**. It is a switch: a tick means on.

Or in Terminal:

```
dji-offload set eject on
dji-offload set eject off
```

Without the menu-bar app, `dji-offload run --no-eject` skips the eject for one run.

## What you'll see

With the switch on, the drone disappears from Finder at the end of the copy and the panel shows a green check: safe to unplug. With it off, the drone stays mounted until you eject it yourself.

## If something goes wrong

- **Finder says the drone is "in use".** Close any app that has its files open, then eject again.
- **You unplugged too early.** Run the copy again. Files that were already verified are skipped and the rest are copied.
