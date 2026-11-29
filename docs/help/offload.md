---
id: offload
title: Copy the drone to your Mac
group: Getting started
order: 10
commands: [run]
menu: []
---
# Copy the drone to your Mac

Think of your drone's memory card as a camera roll. Offloading **copies the whole roll to your Mac, checks every copy, and files it by flight**. The drone is never changed unless you ask (see "Clear the drone").

Most of the time you do nothing. Plug the drone in with its USB cable, wait for the panel, and walk away.

## How to do it

Easiest way: run the menu-bar app (see "The menu-bar app"). When the drone shows up, it starts by itself.

By hand, in Terminal:

```
dji-offload run
```

Useful extras:

- `dji-offload run --dry-run` shows what would be copied and copies nothing.
- `dji-offload run --no-eject` leaves the drone mounted when it is done.
- `dji-offload run --source /Volumes/Untitled` copies from one named drive.

Your footage lands in the Drone folder (`~/Drone` unless you changed it), in a folder per day and a folder per flight.

## What you'll see

The copy shows its progress, then a summary: how many files and gigabytes were verified. A new flight starts when there is a gap of more than 10 minutes between files, or a jump of more than 500 metres (see "How flights are split"). Each flight is named for its address and parcel number (APN, the county's ID for a plot of land), like `100 Example Rd` and `999-12-345A`. A second plug-in only copies what is new.

When it finishes, the drone is ejected, which means it is safe to unplug. If there was nothing new, the drone stays connected so you can look at it in Finder.

## If something goes wrong

- **It says no drone or card was found.** Check the cable and that the drone is on. The drone can show up as a drive called "Untitled"; that is normal.
- **It says there is not enough room.** Free up room on the Mac, or point the copy at a bigger drive with `dji-offload set destination /Volumes/Example/Drone`.
- **A file failed to copy.** Nothing is lost. Run the copy again; files that are already safe are skipped.
- **Another copy is already running.** Wait for it to finish.
