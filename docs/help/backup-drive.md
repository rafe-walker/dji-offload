---
id: backup-drive
title: Back up everything to a drive
group: Drives and your drone
order: 140
commands: [mark-backup, unmark-backup]
menu: [sweep]
---
# Back up everything to a drive

A backup drive is a **safety net for all the drone files already on your Mac**. When it is plugged in, the app looks through the Mac for drone files and copies any that the drive is missing.

It is different from a mirror drive. A mirror gets each new offload as it happens. A backup drive gets a full sweep of what is already on the Mac.

## How to do it

Plug in the drive. Click the menu-bar icon, open **Backup drive**, find the drive, and tick **Back up all drone files here**. Untick it to stop. (This item is greyed out while the drive is a mirror.)

Or in Terminal:

```
dji-offload mark-backup /Volumes/Example
dji-offload unmark-backup /Volumes/Example
```

Marking only chooses the drive. To start a sweep now, see "Back up now".

## What you'll see

A notification says the drive is marked. Each time it is plugged in later, a sweep runs and a notification reports how many files were added.

## If something goes wrong

- **The item is greyed out.** The drive is already a mirror drive. Stop the mirror first.
- **The drive is not listed.** Plug it in and wait for it to appear in Finder.
- **The drive is skipped for lack of room.** Free space on the drive.
