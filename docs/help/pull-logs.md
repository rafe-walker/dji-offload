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

## Automatic: plug it in

With the menu-bar app running, you do not have to press anything. **Plugging in the controller starts the pull by itself**, like plugging in the drone starts an offload. It checks the USB cable every few seconds, and pulls once per plug-in. Unplug it and plug it in again to pull again. It is still read-only: nothing on the controller is ever deleted.

Turn it off or on:

```
dji-offload set controller-auto-pull off
dji-offload set controller-auto-pull on
```

It is on by default. If the controller is not on the file transfer screen when you plug it in, the app says so; pick file transfer and use **Pull from controller**.

## What you'll see

A notification says **Reading controller…** when it starts, and one line when it finishes: "Controller: 2 new flight logs, decoded, flight log updated", "Controller: nothing new", or "Controller: problem:" with the reason. You get it whether or not the panel is open.


New logs are listed, downloaded, checked by size, and imported. A line reports the controller's storage and, if the preview cache is big, a tip to clear it (see "Controller cache"). A notification summarises what was added.

## If something goes wrong

- **It says the libmtp tools are not installed.** Run `brew install libmtp`.
- **It says no controller was found over USB.** Check the cable, unlock the controller, and pick file transfer. Only one app can use it at a time.
- **Only some logs came.** Run it again; logs already saved are skipped.
- **Copy by hand instead.** Put the files in the `FlightRecord` folder under `flight-logs`, then run `dji-offload logs import`.
