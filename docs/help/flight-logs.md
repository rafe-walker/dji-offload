---
id: flight-logs
title: Flight logs
group: Flight logs
order: 410
commands: [logs run, logs import, logs decode, logs match, logs export, logs status]
menu: [logs_csv, logs_dir]
---
# Flight logs

The drone's controller keeps a **diary of every flight**: how long, how far, how high, battery used, and warnings. Footage does not have these numbers. The app saves the diaries, reads them, and adds them to a spreadsheet, `flights.csv`, one row per flight. It is handy for Part 107 records and invoices.

## How to do it

Do everything in one go:

```
dji-offload logs run
```

That pulls from the controller if it is plugged in, imports, decodes, matches logs to flights by time, and rebuilds the spreadsheet. The same steps one at a time:

```
dji-offload logs import
dji-offload logs decode
dji-offload logs match
dji-offload logs export
dji-offload logs status
```

`logs import` takes a folder if your logs are somewhere else. `logs decode --force` reads every log again. `logs status` shows counts.

In the menu: **Flight logs**, then **Open flights.csv** or **Open log folder**.

## What you'll see

Copies of the logs in `flight-logs` inside your Drone folder (and on your marked drives), and a `flights.csv` with real flight time, distance, max height and speed, battery, and warnings. Nothing on the controller is changed.

## When a flight was split into parts

Sometimes one real flight becomes several flights in the app, for example when you swap batteries or the camera pauses for a while. The controller keeps just one diary for it. Every part that sits inside that diary's time gets the diary's numbers, and the new `log_part` column says `part 1 of 2`, `part 2 of 2`. The numbers are for the **whole flight**, not just that part, so do not add the parts together; count it once.

## If something goes wrong

- **A notice says the file or folder does not exist yet.** It or folder is made after logs are decoded. Run `dji-offload logs run`.
- **Decoding fails.** You need to store the app key once (see "Store the DJI app key").
- **A flight shows no log.** The match goes by time. If times look off by hours, set the offset: `dji-offload set log-utc-offset -420` (minutes from UTC; -420 is Arizona).
