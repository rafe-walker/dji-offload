---
id: jobs
title: Who a flight is for
group: Clients and reports
order: 210
commands: [tag]
menu: []
---
# Who a flight is for

Every flight can be for someone or something: a **client**, your **library** of already-flown places, or your own **promo** (marketing). Telling the app lets it build the right files. It is like putting a sticky note on each flight folder.

- **Client** builds a delivery folder with a branded PDF report, renamed web-size photos, a photo list, and a map for Google Earth.
- **Library** adds watermarked sample photos and a row in the library spreadsheet.
- **Promo** adds a row in the promo spreadsheet.

## How to do it

After an offload the panel asks about each flight. Pick one or more, and type the client name if you pick Client. Then press the main button. Its label tells you what happens:

- **Save**: no flight is marked Client. Library, Promo and Parcel lines only tag the flight and add its row in the spreadsheet. Nothing else is built.
- **Save and build client report**: at least one flight is marked Client, so its delivery folder and report are built.
- **Decide later**: you picked nothing yet.

The panel then confirms, for example "Saved: 3 flights tagged Promo", and shows a **Close** button. If you close the panel without pressing the button, your picks are saved anyway. A flight you did not touch stays "decide later".

Later, or from Terminal:

```
dji-offload tag Flight-1_1827 --client "Example Realty"
dji-offload tag Flight-1_1827 --library
dji-offload tag Flight-1_1827 --promo
dji-offload tag Flight-1_1827 --client "Example Realty" --overlay
dji-offload tag Flight-1_1827 --clear
dji-offload tag Flight-1_1827 --ask
```

`--clear` removes the old choices first. `--ask` opens the same dialog as after an offload. To stop the question after each offload, use `dji-offload set ask-job never`.

## What you'll see

A line saying what the flight is now for, then the files being built, then a note that the spreadsheets were updated. Client files go in a folder named `Delivery - 100 Example Rd - 2026-04-28`.

## If something goes wrong

- **It says there is no flight folder with that name.** Use the folder's exact name, or the full path.
- **It says the folder exists on several dates.** Give the full path, including the date folder.
- **No client name.** Reports need one. Add `--client "Name"`.
