---
id: cut
title: Cut a short video from your flight
group: Video
order: 560
commands: [cut]
menu: []
---
# Cut a short video from your flight

An **edit list** is a short note that says which pieces of which clips to use, in what order, and how long each one lasts. It is like a recipe card for a video. This tool reads the card and cooks the video with ffmpeg: it trims the pieces, fixes the flat "D-Log M" colours, crossfades from one piece to the next, and adds a title card and an end card in gold on near-black.

You pick one of three **presets**, which are ready-made sizes with the right limits built in:

- **gbp30**: 1920x1080, at most 30 seconds and 75 MB. This is the Google Business Profile video limit.
- **yt60**: 1920x1080 (or 3840x2160 with `--4k`), at most 60 seconds, for YouTube.
- **vertical15**: 1080x1920 tall, at most 15 seconds, for Shorts and Reels. The picture is cropped to a tall window that slowly slides sideways inside the wide frame, so the sharp wide video is not wasted.

If your pieces add up to more than the preset allows, every piece is shortened by the same share until it fits.

## How to do it

One time: `brew install ffmpeg`.

The quick way, for a flight folder (it picks shots by simple rules if nobody has picked yet):

```
dji-offload cut --auto ~/Drone/2026-11-28/Flight-1_1541 --preset gbp30
```

From a list of picks someone already made:

```
dji-offload cut --picks ~/Drone/2026-11-28/Flight-1_1541/.dji-offload/picks.json --preset vertical15
```

To change things by hand first, write the edit list, edit it, then render it:

```
dji-offload cut --auto ~/Drone/2026-11-28/Flight-1_1541 --preset gbp30 --plan-only -o plan.json
dji-offload cut plan.json -o ~/Desktop/my-cut.mp4
```

In `plan.json`, each clip has `in` and `out` (seconds inside the clip), `speed` (2.0 is double speed, sound is dropped), `xfade` (seconds of crossfade from the piece before) and, for tall videos, `crop` with `x_start` and `x_end` (0 is the left edge, 1 the right edge: where the window sits at the start and at the end). `title` and `end_card` hold the card text and seconds; set them to `null` to leave a card out. `audio` can be `null` or `{ "src": "/path/music.m4a", "start": 0, "gain_db": -6, "fade_out": 1.5 }`. The title and end card text come from your `brand-name` and `brand-url` settings. A web address on a card is drawn as just the domain (`example.com`, with no web-address prefix and no slash at the end); your `plan.json` text is left as you wrote it. When the cut is built from picks and the clips have more footage to spare, the pieces are stretched a little so the video fills the preset length (30 seconds for gbp30) without going over. The automatic picker chooses enough shots for the longest preset (60 seconds); a shorter preset keeps the strongest ones. A flight with very little good footage still gets a cut from its steadier transit and short shots.

Clips that have a "Ready to edit" copy use it. Other D-Log M clips get the colour fix you set with `dji-offload set dlogm-lut`.

## What you'll see

A progress percentage while it renders, then the file path, length, size and picture size. Without `-o`, the video goes into the flight folder under `Cuts/`, named like `gbp30_20261128-154500.mp4`. A plan file without `-o` writes next to the plan. The video is H.264 with no camera maker or model in it, safe to share.

## If something goes wrong

- **"ffmpeg is not installed".** Run `brew install ffmpeg`.
- **"the plan has problems".** The message lists each one: a missing file, an `out` past the end of the clip, a size that is not sane. Fix them in `plan.json` and run again.
- **Colours look flat and grey.** The clip is D-Log M and no colour fix is set. Set one with `dji-offload set dlogm-lut`.
- **The gbp30 video is too big.** It retries at a lower quality on its own. If it still cannot fit, shorten the clips.
- **A title or end card is missing.** Set `brand-name` and `brand-url` with `dji-offload set`, or put the text in `plan.json`.
