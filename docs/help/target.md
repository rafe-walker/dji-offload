---
id: target
title: Pick the main target
group: Clients and reports
order: 230
commands: [target]
menu: []
---
# Pick the main target

A flight often covers a house and the neighbours too. The **main target** tells the report what the flight is really about, so the cover and the featured pages show that house and not the next-door lot. Think of it as pointing at the subject before the photo album is made.

## How to do it

Aim at a spot by its position:

```
dji-offload target Flight-1_1827 --at 31.91,-110.01 --label house
```

Or aim at where a photo was pointing:

```
dji-offload target Flight-1_1827 --photo 0042 --label house
```

Go back to the middle of the main parcel (the default):

```
dji-offload target Flight-1_1827 --centre
```

With no option it only shows the current target. Then rebuild the report (see "Rebuild a report").

## What you'll see

The target's position and label, and a count of how many photos show it. Photos that show it are named after it, for example `aerial-of-house-from-southeast`.

## If something goes wrong

- **It says a photo has no GPS position or no camera heading.** That photo can't tell where it looked. Use `--at` with a position instead.
- **A rough-guess note.** The photo looks at the horizon or has no height. `--at` is more exact.
- **Nothing changed in the report.** Run the rebuild after changing the target.
