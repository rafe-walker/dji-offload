---
id: shots
title: Find the best shots in your footage
group: Video
order: 530
commands: [shots, find]
menu: []
---
# Find the best shots in your footage

The drone writes down **everything it did** while filming: where it was, how fast it flew, which way the camera pointed. That is like a recipe for each video. This reads the recipe and cuts every video into **shots**, without watching a single frame.

Each shot gets a name for the camera move:

- **orbit**: circling around one spot, camera on it.
- **reveal**: flying forward while the camera tilts up.
- **pull-back**: flying backwards and up, away from the subject.
- **top-down**: camera straight down, moving over the ground.
- **pan**: standing still, turning.
- **hover**, **climb**, **descend**, **transit** (just getting somewhere).
- **takeoff** and **landing**: always cut from an edit.

It also notes the height, the speed, how **smooth** it is (0 to 1; jerky turns score low), where the **sun** was (golden hour, blue hour, daylight, harsh midday; and backlit, side-lit or front-lit), whether the camera was **looking into the sun** (sun in the picture, lens flare), and how much of the shot shows your **target** or the parcel.

## How to do it

Make the list for a flight:

```
dji-offload shots ~/Drone/2026-11-28/Flight-1_1541
```

Then search it, in plain words or with options:

```
dji-offload find Flight-1_1541 "smoothest backlit reveal toward the house after 4pm"
dji-offload find Flight-1_1541 --move reveal --light golden --smooth 0.7 --target --top 3
dji-offload find Flight-1_1541 "slow orbit or reveal longer than 4 s"
```

Plain words it understands: the move names, the light, backlit/side-lit/front-lit, smooth or smoothest, **slow** or **fast** (the same words the morning drafts use for a shot's speed), house/target, parcel, after 4pm, before 10:30, morning, afternoon, **longer than 4 s** and **shorter than 10 s**.

Options for `find`: `--move` (orbit, reveal, pull-back, top-down, pan, hover, transit, climb, descend), `--light` (golden, blue, daylight, harsh), `--lit` (backlit, side-lit, front-lit), `--smooth 0.7`, `--target`, `--parcel`, `--min-secs 5`, `--after 4pm`, `--before 10:30`, `--sort` (best, smooth, target, sharp, long, time) and `--top 3`. Add `--json` for a list a program can read.

Camera direction comes from the controller's flight logs, so run `dji-offload logs run` first. The target is the one you picked with `dji-offload target`, or the middle of the parcel.

## What you'll see

A table with one line per shot: its number (clip and shot, like `0042-03`), start time, length, move, how sure it is, height in feet, speed in mph, smoothness, light, sun direction (it says **sun!** when the camera faced the sun for a good part of the shot), and how much shows the target and the parcel. With ffmpeg installed, a sharpness number too.

The list is saved in the flight folder as `.dji-offload/shots.json`, so `find` is instant next time. Lists made by older versions still work; they just do not know about **sun!** until you run `dji-offload shots` again. The automatic picker marks shots that face the sun way down, so they are chosen last.

## If something goes wrong

- **No light or sun direction.** The clip has no GPS or time, or no camera heading. Run `dji-offload logs run`, and check `dji-offload set log-utc-offset`.
- **Target and parcel show "-".** The flight has no parcel and no picked target. Pick one with `dji-offload target`.
- **No sharpness.** ffmpeg is not installed. Run `brew install ffmpeg`.
- **A move is named wrong.** The names come from the numbers, not the picture. Look at the shot with `dji-offload see`.
- **"did not understand" in find.** Use the words listed in the message, or the options above.
- **"No shots match".** The line after it says which part of your search no shot meets, and what the flight does have (for example "no shot starts after 16:00 (the shots start between 12:00 and 12:14)"). Drop or change that part.
- **"leave no time at all".** `after` must be earlier than `before`; a window like after 3:45pm and before 3:40pm can never match.
