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

Each picture comes out twice (1600 px wide for the web, 2400 px for downloads), plus four social sizes: square, portrait, story and a link-preview card. They are cropped around the main target if the flight has one (otherwise the middle), are never stretched bigger than the original, and have a thin gold strip with the credit along the bottom. Everything the camera wrote into the file is removed. Only this is added: your company name as the photographer, the copyright line with the licence (CC BY 4.0), the link to the free-aerials page, and your caption if you have one. The GPS position is **not** kept unless you ask for it.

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
- `--set open|partner|area`: who may use the pictures. `open` (the default) is CC BY 4.0, free for anyone with credit. `partner --to "Name"` is free with credit for that one partner only, and they may not pass the files on. `area` is free with credit, only to promote local businesses and places (it says Cochise County, Arizona unless you give `--to "Other place"`). A `LICENSE.txt` in plain English goes in the folder, and the same terms are written inside every picture. They are our own simple terms, not legal advice.
- `--client-ok`: a flight done for a client belongs to the client, so it is **refused** by default. Add this only if the client said yes.
- `--library-ok`: a flight tagged for the **library** (the catalog of already-flown footage you sell later) is **refused** by default too, because giving it away for free would undercut those sales. Add this only if you really mean to give it away.
- `--place "Bisbee, Arizona"`: the town or area name shown with each picture on the website. Without it, the town comes from the parcel lookup for that flight (or "Cochise County, Arizona" outside a town). It is only ever a town or area name, never a street address or parcel number, so a place with a number in it is refused.
- `--title "Old barn from above"`: a short title for every picture. Without it, each picture's title is the first sentence of its caption, or "Aerial view near" the place when there is no caption.

## What you'll see

A folder `Share/<date>/` inside the flight folder:

- `stills/`: the pictures, named `aerial-01-1600.jpg`, `aerial-01-2400.jpg` and so on (the camera's file names are not used, because they name the maker).
- `clips/`: the clips and their posters, if you asked for clips.
- `manifest.json`: for every file, its size, checksum, caption, credit, licence, and whether it is **approved** or **needs review** and why.
- `social/`: the square, portrait, story and link-preview pictures.
- `CREDIT.txt` and `LICENSE.txt`: the credit line to copy and the terms in plain English.
- `public.json`: a tidy list of only the **approved** pictures (names, sizes, a short title, the town or area, caption, description for screen readers, credit, licence, checksum) for the website to read later.

The terminal prints how many are approved and lists the ones to review. Clips always need review, because only one frame of each is checked.

Which camera file became which picture is written to `.dji-offload/share-<date>.json` in the flight folder, outside the shareable folder.

## Who got what (the give-away log)

Every set you make adds one line to a give-away log, like a guest book: the date, the flight folder, the kind of set, who it was for ("anyone" for an open set), how many files, and where the set was written. To see it:

```
dji-offload share --log
```

It prints the log as a simple spreadsheet file (CSV), so you can also open it in Numbers or Excel. It lives in the app's own settings folder, not in the flight folder.

## Did they credit us?

When someone posts one of your pictures, you can check their page gives you credit:

```
dji-offload share --check-live www.example.com/news/barn-photos
```

It opens that page **once** (it gives up after 20 seconds) and answers two questions with yes or no: does the page show your company name as the credit, and does it link back to your free-aerials page (the one in `CREDIT.txt`)? If either answer is no, it finishes with an error, so you can use it in a script. It only reads the page; it never posts or changes anything.

## Check a set later

```
dji-offload share --check-credits ~/Drone/2026-11-28/Flight-1_1541/Share/2026-11-28
```

It looks at every picture in the folder and confirms the credit, the licence and the terms are still inside, and that no drone maker or GPS position has crept in (for example after someone re-saved the pictures in another program). If anything is wrong it lists each one and finishes with an error, so you can use it in a script.

## If something goes wrong

- **"this flight is a client job".** The flight is tagged for a client. Their pictures are theirs, so no free set is made. Use `--client-ok` only if they agreed.
- **"this flight is kept for the paid library".** The flight is tagged for the library catalog, so it is not given away. Use `--library-ok` only if you changed your mind about selling it.
- **"--place must be a town or area name only".** Leave out house numbers, roads and parcel numbers: `--place "Sierra Vista, Arizona"`.
- **`--check-live` says NO, but the credit is on the page.** Some sites (and most social apps) build the page in the browser after it loads, or need a login, so the plain page this check reads does not have the text yet. Look at it yourself in a browser.
- **`--check-live` says the page "answered HTTP 404" (or another number).** The address is wrong, the post was removed, or the site blocks automatic readers.
- **"--set partner needs --to".** Say who the partner is: `--set partner --to "Example Ranch Co"`.

- **Everything says "needs review: not scanned".** The face check only works on a Mac with Swift (`xcode-select --install`). Without it, look at every picture yourself.
- **"refusing to write a picture that is not clean".** The safety check found something it did not expect in the finished file (for example the maker's name in a caption). Nothing was written for that picture. Change the caption and run again.
- **It says ffmpeg is not installed.** Run `brew install ffmpeg`, then add `--clips` again.
- **No clips for a flight.** The flight has no picks file. Pass a clip file instead.
- **A DNG or other file was skipped.** Only JPEG pictures are used. Make a JPEG first with `dji-offload stills`.
