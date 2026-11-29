---
id: menu-bar-app
title: The menu-bar app
group: Getting started
order: 20
commands: [menubar]
menu: [status, demo, quit]
---
# The menu-bar app

The menu-bar app is a small icon at the top of your screen. It **watches for the drone** and does the offload for you. Think of it as a helper standing at the door: when the drone comes in, it takes the footage and files it.

## How to do it

Start it from Terminal:

```
dji-offload menubar
```

To have it start by itself every time you log in, see "Start at login".

Click the icon to open the menu. The first line is a status line that tells you what the app is doing, such as "Watching for the drone" or "Reading the drone". You can't click it.

To try the app with no drone, play a made-up run:

```
dji-offload menubar --demo
```

In demo mode the menu has "Play the demo again". Nothing is copied.

To close the app, choose **Quit** at the bottom of the menu.

## What you'll see

The icon changes with the job. A ring that fills up means copying. An amber ring means the app is waiting for an answer from you. A green check means the drone is safe to unplug. The floating panel opens by itself when a copy starts (see "The panel").

## If something goes wrong

- **It says the menu-bar app is already running.** Look for the icon at the top of the screen. Only one copy can run.
- **No icon.** The menu bar can hide icons when it is crowded. Close another menu-bar app or use a bigger screen area.
- **The app only works on a Mac.** On other computers, use `dji-offload run`.
