---
id: naming
title: How photos are named
group: Clients and reports
order: 260
commands: []
menu: []
---
# How photos are named

Camera names like `DJI_0042` tell a client nothing. With renaming on, the **client's copies are named for what they show**, such as `100-Example-Rd_014_aerial-from-sw_looking-ne.jpg`. It is like labelling photo prints on the back.

Your originals keep their camera names. Only the delivery copies are renamed. Camera file names and device details are also taken out of the client copies.

## How to do it

It is on by default. To change it:

```
dji-offload set rename off
dji-offload set rename on
```

## What you'll see

In the delivery folder, files named by address, a running number, and a short description of the view: direction from the camera and what it looks at. If you picked a target, photos of it are named for it, for example `aerial-of-house-from-southeast`. A `Photo index.csv` lists each new name next to its original.

## If something goes wrong

- **Names are still camera numbers.** Renaming is off. Turn it on and rebuild (see "Rebuild a report").
- **A photo is named for the wrong thing.** Pick the right target (see "Pick the main target") and rebuild.
