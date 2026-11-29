---
id: see
title: See a whole clip in one picture
group: Video
order: 540
commands: [see]
menu: []
---
# See a whole clip in one picture

A three-minute video is thousands of pictures. This squeezes it into **one page you can read at a glance**, like the back cover of a DVD.

The page has 24 small frames. They are not taken every few seconds. They are taken **where something changes**: a new shot starts, the camera turns, the view slides by fast. Each frame has a tiny label: the time, the height in feet, the speed, which way the camera faced, how far it tilted down, how sharp it is, and the camera move.

Under the frames are lines that run left to right over the whole clip: speed, camera tilt, jitter (wobble), when the camera looked at the parcel, and coloured blocks for each shot (orbit, reveal and so on).

## How to do it

One time: `brew install ffmpeg`.

For one clip:

```
dji-offload see ~/Drone/2026-11-28/Flight-1_1541/DJI_0042_D.MP4
```

For a whole flight (one page per clip, plus an overview page with one row per clip):

```
dji-offload see ~/Drone/2026-11-28/Flight-1_1541
```

Choose where it goes with `--out ~/Desktop/clip.png`. Use `--no-frames` for the lines only (fast, no ffmpeg needed).

If the Still Grabber has already made a small copy of the clip, the frames come from that copy, which is much faster. Colour-flat "D-Log M" clips get the colour fix you set with `dji-offload set dlogm-lut`.

To have Claude look at it and answer a question, add `--ask`:

```
dji-offload see ~/Drone/2026-11-28/Flight-1_1541/DJI_0042_D.MP4 --ask "Which frames are too soft to use?"
```

This sends the picture to the Anthropic API and prints the answer. It needs an API key (see the `ai` page: `dji-offload how ai`) and costs a fraction of a cent to a few cents. `--model smart` uses the bigger model; the default is the fast one.

## What you'll see

A JPEG 1600 pixels wide, in the flight folder under `.dji-offload/see/`. Next to it is a `.see.json` file with the same numbers, for programs.

The overview is `flight.see.jpg`: one row per clip, 8 frames each, with the shots underneath.

## If something goes wrong

- **The frames are grey boxes.** ffmpeg is not installed. Run `brew install ffmpeg`.
- **No camera direction or tilt in the labels.** Run `dji-offload logs run` so the flight logs can fill them in.
- **Colours look flat and grey.** The clip is D-Log M and no colour fix is set. Set one with `dji-offload set dlogm-lut`.
- **It takes a while.** Each frame is read from the full-size video. Open the clip once in the Still Grabber first; later runs use its small copy.
