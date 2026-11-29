---
id: parcels
title: Parcel data
group: Parcels and land
order: 310
commands: [parcels update]
menu: [parcels]
---
# Parcel data

A parcel is a plot of land, and its APN is the county's ID number for it. The app keeps **a local copy of the county's parcel map** so it can say which parcel each photo was taken over, with no internet needed during a flight.

Download it once, then refresh now and then.

## How to do it

Click the menu-bar icon and choose **Update parcel data**. Or in Terminal:

```
dji-offload parcels update
```

It needs the internet and downloads about 50 MB the first time.

To tag flights with parcels or stop doing it: `dji-offload set parcels on` or `off`.

## What you'll see

A notification, or a line in Terminal, like "Updated: 100000 parcels, 20 cities and towns". Flights are then labelled with an address and parcel number. A flight over more than one parcel lists them all.

## If something goes wrong

- **The download fails.** Check the internet and try again.
- **"An offload is running."** Try again when it finishes.
- **Flights have no address.** The data is not downloaded yet, or the flight was outside Cochise County. Other features still work anywhere.
