---
id: ready-to-edit
title: Ready-to-edit video copies
group: Video
order: 520
commands: [edit-copies]
menu: []
---
# Ready-to-edit video copies

Some clips are filmed flat and grey on purpose (a style called D-Log M) to keep detail. Simple editors such as iMovie can't fix the colour. This feature makes a **second copy of each such clip with the colour already fixed**, so it looks right the moment you open it. Your original stays untouched.

## How to do it

One-time set-up: `brew install ffmpeg`, then point the app at the colour file (a `.cube` file):

```
dji-offload set dlogm-lut ~/Example/dlogm.cube
```

After that, copies are made by themselves in the background after each offload. To turn that off or on:

```
dji-offload set edit-copies off
dji-offload set edit-copies on
```

To make them now:

```
dji-offload edit-copies
dji-offload edit-copies Flight-1_1827 --force
```

With no folder it covers the last offload. `--force` redoes copies that are already up to date.

## What you'll see

A `Ready to edit` folder inside the flight folder, with one `.mov` per flat clip. Normal-looking clips are skipped.

## If something goes wrong

- **"Nothing to do."** No flat clips need a copy, or they are done.
- **Nothing happens.** The colour file is not set. Run the `set dlogm-lut` command above.
- **It cannot find ffmpeg.** Run `brew install ffmpeg`.
- **It feels slow.** It runs gently in the background so your Mac stays usable.
