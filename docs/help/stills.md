---
id: stills
title: Stills from video
group: Video
order: 510
commands: [stills]
menu: []
---
# Stills from video

A video is a stack of pictures. This **pulls full-quality photos out of a clip** at the moments you choose, like freezing a movie on the exact frame you like.

## How to do it

One time: `brew install ffmpeg`. For position and direction data in the photos, also `brew install exiftool`.

Then:

```
dji-offload stills DJI_0042_D.MP4 --at 0:12.4,1:03
```

`--at` is the times in the clip: seconds (12.4), minutes and seconds (1:03), or hours too (1:02:03). Separate several with commas.

Choose where the pictures go: `--out ~/Pictures/Example`. Without it they go to a `Stills` folder next to the clip.

Colour-flat "D-Log M" clips get a standard colour fix if you set one up: `dji-offload set dlogm-lut ~/Example/dlogm.cube`, or `--lut FILE` for one run.

To pick the moments by watching the video instead, use the Grab stills window in the menu bar app. See "Grab stills and clips from a video".

## What you'll see

One JPEG per time, named for the clip and the moment. With exiftool, they also carry the time, position and direction.

## If something goes wrong

- **It cannot find ffmpeg.** Run `brew install ffmpeg`.
- **A time is past the end of the clip.** That time is skipped with a note. Check the clip's length.
- **Colours look flat and grey.** The clip is D-Log M and no colour fix is set. Set one as above.
