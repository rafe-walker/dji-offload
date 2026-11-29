---
id: grab-stills
title: Grab stills from a video
group: Video
order: 505
commands: []
menu: [grab, grab_app]
---

# Grab stills from a video

Think of a flip book. Each page is one picture. The Still Grabber lets you
flip through your drone video and pull out the one page you like as a
proper photo.

The photo is full size. It knows where the drone was, how high it was and
which way the camera faced. It goes straight into the flight's delivery
folder.

## How to do it

1. Click the drone icon in the menu bar, then **Grab stills…**. Or press
   **⇧⌘G** while one of the app's windows is in front.
   - After a copy, the panel also has a button: **Grab stills from N videos**.
   - On the live map, click a video dot (a ring) to open that video.
2. Pick a video in the list on the left.
3. Press **Space** to play. Press **G** when you see a shot you like.
   You can press G while it plays.

Keys:

- **G**: grab a still. It picks the sharpest, steadiest frame within a
  quarter second of where you pressed.
- **⇧G** (Shift + G): grab exactly the frame you see.
- **Space**: play or pause.
- **← / →**: go back or forward one frame. Hold **Shift** to jump 1 second.
- **[ / ]**: jump to the previous or next suggested shot (gold diamonds).
- **↑ / ↓**: the previous or next video.
- **⌫**: remove a still. **⌘Z**: undo.
- **Esc**: close. Stills that are still saving keep saving.

There is no command for this window. To grab stills at set times from
Terminal, see "Stills from video", which uses `dji-offload stills`.

## What you'll see

- A big picture of the video, with the time and frame number in the corner.
- Small labels at the bottom: GPS, height, which way the camera faces, and
  "over APN …" when the drone is over the property.
- A strip of little pictures under it. Click or drag on it to move around.
  Gold diamonds mark good shots. The gold bar shows when the drone was over
  the property.
- A small map of where the drone flew. Click the path to jump there.
- Your stills in a row at the bottom. Each one shows the APN, height and
  heading once it is saved.

The first time you open a video, it makes a small preview copy. That takes a
little while. After that it opens fast. Your original video is never changed.

## If something goes wrong

- **"Grabbing stills needs ffmpeg"**: open Terminal and type
  `brew install ffmpeg`. Then open the window again.
- **Stills have no GPS**: install exiftool with `brew install exiftool`.
  A video with no `.SRT` file next to it has no GPS to give.
- **No heading on a still**: pull the flight logs first (menu bar, then
  Flight logs, then Pull from controller).
- **The picture looks grey and flat**: the video is D-Log M and no colour
  file (LUT) is set. Run `dji-offload set dlogm-lut /path/to/file.cube`.
- **Removed a still by mistake**: press **⌘Z**. Removed stills also sit in
  the hidden `Stills/.removed` folder; nothing is deleted.
- **"No videos found yet"**: copy a flight with video first.
