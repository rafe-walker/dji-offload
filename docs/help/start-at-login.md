---
id: start-at-login
title: Start at login
group: App and settings
order: 630
commands: [install, uninstall]
menu: [login]
---
# Start at login

If the app is already running when you plug the drone in, the offload starts by itself. **Start at login** makes the Mac open the app every time you log in, like a light on a timer.

## How to do it

In the menu, tick or untick **Start at login**.

Or in Terminal:

```
dji-offload install --menubar
dji-offload install
dji-offload uninstall
```

- `install --menubar` starts the menu-bar app at login.
- `install` instead runs a small background helper whenever the drone is plugged in. It also adds a `dji-offload` shortcut for Terminal; `--no-shortcut` skips that.
- `uninstall` removes the helper. Your footage and settings are not touched.

The two never run together: one replaces the other.

## What you'll see

A message saying what was installed. After a login or restart, the menu-bar icon appears. Choosing Start at login in the menu may close this copy and open a fresh one; that is normal.

## If something goes wrong

- **The icon did not appear after a restart.** Run `dji-offload install --menubar` again, then log out and in.
- **Two copies fight.** Run `dji-offload uninstall`, then install the one you want.
- **A shortcut was not added.** Open a new Terminal window; it takes effect there.
