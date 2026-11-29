---
id: parcel-lookup
title: Look up a parcel by position
group: Parcels and land
order: 320
commands: [parcels lookup]
menu: []
---
# Look up a parcel by position

Give it a latitude and longitude and it tells you whose plot of land is there. It is like dropping a pin on a map and reading the label.

## How to do it

```
dji-offload parcels lookup 31.55 -110.27
```

The first number is latitude, the second is longitude. Use a minus sign for west. It works with no internet, as long as the parcel data is downloaded (see "Parcel data").

## What you'll see

- **APN**: the parcel number.
- **Address**: the street address on file, if any.
- **Acres**: the size.
- **Land**: who manages it, when it is public land (see "Public land").
- **PLSS**: the legal location, township, range and section.
- **City**: the city or town, or "Unincorporated Cochise County".

## If something goes wrong

- **It says there is no parcel database.** Run `dji-offload parcels update` first.
- **It says there is no county parcel at that point.** The spot is public land or outside the county. The Land line may still tell you who manages it.
- **Wrong results.** Check that the longitude is negative.
