---
id: mirror-drive
title: Copy every offload to a second drive
group: Drives and your drone
order: 130
commands: [mark-drive, unmark-drive]
menu: [mirror]
---
# Copy every offload to a second drive

Two copies are safer than one. A mirror drive is a **second place that gets every offload at the same time**. If the Mac's disk fails, the footage is still on the drive.

## How to do it

Plug in the external drive. Click the menu-bar icon, open **Backup drive**, find the drive's name, and tick **Copy every offload here**. Untick it to stop.

Or in Terminal:

```
dji-offload mark-drive /Volumes/Example
dji-offload unmark-drive /Volumes/Example
```

Every offload is then copied to both places, and the drone is only cleared when both copies check out. A drive that was unplugged during an offload catches up the next time it is plugged in.

## What you'll see

A notification confirms the drive is marked. After that, the panel shows the drive as another destination during each copy.

## If something goes wrong

- **The drive is not in the menu.** It must be plugged in and show up in Finder first.
- **Not enough room.** The drive is skipped with a warning instead of filling up. Free some space.
- **The drone is not cleared.** It only clears when every marked drive holds a checked copy. Plug in the drive and run the copy again.
