---
id: firmware
title: Firmware update check
group: App and settings
order: 625
commands: [firmware]
menu: []
---
# Firmware update check

Firmware is the **tiny built-in program inside your drone and controller**, like the software on a TV. DJI fixes things in it now and then. This feature **looks up what DJI's newest version is and compares it with yours**, then tells you in plain words if you are behind, like checking whether your car has a recall notice.

It looks at three things: the drone, the controller (RC 2) and the DJI Fly app.

## How to do it

```
dji-offload firmware
dji-offload firmware --refresh
```

The first one answers from last week's look at DJI's notes (it only asks DJI again once a week). `--refresh` asks DJI again right now.

After each offload the menu-bar app does the weekly look by itself. To turn that off:

```
dji-offload set firmware-check off
dji-offload set firmware-check weekly
```

Your versions are read from the newest flight log you have pulled from the controller. So if it says it can't tell, run `dji-offload logs` once with the controller plugged in.

## Telling it where DJI's newest notes are

DJI does not make its newest release notes easy to find. Its downloads page is drawn by the browser, and newer notes sit at addresses nobody can guess. So the check might only find old notes. If you know where the newest notes are (for example you opened DJI's downloads page in your browser and copied the address of the "Release Notes" PDF), give it that address:

```
dji-offload set firmware-notes-url <the address you copied>
dji-offload set firmware-notes-url off
```

While the address is set, the check **always reads that PDF and nothing else**. Think of it as pinning one page to the fridge. `off` goes back to looking by itself. When DJI publishes newer notes, copy the new address again.

Without the setting, it looks in two polite ways: links on DJI's downloads page, then a quick knock on the usual address for each of the last few days (at most 8 knocks per check, never more).

## What you'll see

Short sentences, one per item, for example:

- "Drone firmware is up to date (v01.00.0900)."
- "An update is out for the drone: v01.00.0900 (you have v01.00.0700, released 2026-10-22). Update it in DJI Fly before your next flight."
- "Couldn't check the controller firmware: no flight log with it yet; ..."

The last line says which notes it used and how it found them, for example "Checked against DJI's release notes dated 2026-11-13. Found through the address in your firmware-notes-url setting."

When an update is out, the app shows **one notification per new version** (it never nags) and a line in the panel. DJI says camera settings reset after an update, so check colour mode and exposure before your next job.

Your photos also carry a camera software number. DJI does not publish that one, so it is shown but not checked.

## If something goes wrong

- **"Couldn't check".** Either your version is unknown (pull the flight logs) or DJI's notes could not be read (no internet, or DJI changed its page). It never says "up to date" without proof. Try `--refresh` later.
- **It says the notes are old.** The newest notes it could find are many months old, so a newer release may exist. Check DJI Fly's update screen, or give it the newest notes' address with `dji-offload set firmware-notes-url`.
- **"reading the release notes at your firmware-notes-url setting" failed.** The address is wrong, moved, or not a PDF. Copy it again, or run `dji-offload set firmware-notes-url off`.
- **You use an RC Pro 2.** The controller line compares with the RC 2 only.
