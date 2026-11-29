---
id: pull-logs
title: Pull logs from the controller
group: Flight logs
order: 420
commands: [logs pull]
menu: [logs_pull]
---
# Pull logs from the controller

This **copies new flight diaries from the controller over a USB cable**. It only reads. Think of it as photocopying the diary and leaving the original on the shelf.

## How to do it

One time, install the USB helper:

```
brew install libmtp
```

Then plug in the controller, unlock it, and choose "file transfer" on its USB screen. Close any other app that reads the controller. Then use the menu: **Flight logs**, then **Pull from controller**. Or:

```
dji-offload logs pull
```

## What you'll see

New logs are listed, downloaded, checked by size, and imported. A line reports the controller's storage and, if the preview cache is big, a tip to clear it (see "Controller cache"). A notification summarises what was added.

## If something goes wrong

- **It says the libmtp tools are not installed.** Run `brew install libmtp`.
- **It says no controller was found over USB.** Check the cable, unlock the controller, and pick file transfer. Only one app can use it at a time.
- **Only some logs came.** Run it again; logs already saved are skipped.
- **Copy by hand instead.** Put the files in the `FlightRecord` folder under `flight-logs`, then run `dji-offload logs import`.
