---
id: share
title: Make a free set to share
group: Video
order: 560
commands: [share]
menu: []
---
# Make a free set to share

You took a great picture and want to hand it out: on the free-aerials page, on Google, in a post. But a photo straight from the drone quietly says **which drone took it, its serial number and exactly where you were standing**. This makes a copy that is safe to give away, like photocopying a page and blacking out the private bits first.

Each picture comes out twice (1600 px wide for the web, 2400 px for downloads). Everything the camera wrote into the file is removed. Only this is added: your company name as the photographer, the copyright line with the licence (CC BY 4.0), the link to the free-aerials page, and your caption if you have one. The GPS position is **not** kept unless you ask for it.

It also looks for **faces, people and what might be number plates** using the Mac's own picture recognition. Anything it spots is marked "needs review" and is left off the approved list. This is a helper to point your eyes at the risky pictures. It is **not a guarantee**, so look at every picture yourself before you publish. It never blurs anything for you.

## How to do it

One time: nothing is required. `brew install exiftool` adds the extra IPTC credit fields, and `brew install ffmpeg` is needed only for clips.

For a whole flight (it takes the pictures in the flight folder and its Stills folder):

```
dji-offload share ~/Drone/2026-11-28/Flight-1_1541
```

For chosen pictures:

```
dji-offload share ~/Drone/2026-11-28/Flight-1_1541/Stills/DJI_0042_t12.jpg
```

Useful extras:

- `--caption-file captions.json`: a small file like `{"DJI_0042_t12.jpg": "Barn at dusk"}`. Captions in the flight's picks file are used when there is no caption file.
- `--clips`: also make short clips (at most 16 seconds, 1080p, no sound) with a poster picture. Give it a clip file and, if you like, `--clip-start 30 --clip-secs 12`. For a flight folder it cuts the moments chosen in the picks file.
- `--keep-gps`: keep the position in the pictures (off by default).
- `--out FOLDER`: put the set somewhere else.

## What you'll see

A folder `Share/<date>/` inside the flight folder:

- `stills/`: the pictures, named `aerial-01-1600.jpg`, `aerial-01-2400.jpg` and so on (the camera's file names are not used, because they name the maker).
- `clips/`: the clips and their posters, if you asked for clips.
- `manifest.json`: for every file, its size, checksum, caption, credit, licence, and whether it is **approved** or **needs review** and why.
- `CREDIT.txt`: the credit line and licence link to copy.

The terminal prints how many are approved and lists the ones to review. Clips always need review, because only one frame of each is checked.

Which camera file became which picture is written to `.dji-offload/share-<date>.json` in the flight folder, outside the shareable folder.

## If something goes wrong

- **Everything says "needs review: not scanned".** The face check only works on a Mac with Swift (`xcode-select --install`). Without it, look at every picture yourself.
- **"refusing to write a picture that is not clean".** The safety check found something it did not expect in the finished file (for example the maker's name in a caption). Nothing was written for that picture. Change the caption and run again.
- **It says ffmpeg is not installed.** Run `brew install ffmpeg`, then add `--clips` again.
- **No clips for a flight.** The flight has no picks file. Pass a clip file instead.
- **A DNG or other file was skipped.** Only JPEG pictures are used. Make a JPEG first with `dji-offload stills`.
