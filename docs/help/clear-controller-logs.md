---
id: clear-controller-logs
title: Clear logs from the controller
group: Flight logs
order: 440
commands: [logs clear-controller]
menu: []
---
# Clear logs from the controller

Controller memory fills up. This **deletes old flight diaries from the controller, but only ones that are already safe** on your Mac. It is like shredding a paper copy only after checking the scan is perfect.

A log is deleted only if it is saved and unchanged on the Mac, saved and matching on every marked drive that is plugged in, and already decoded. Everything else stays, with the reason.

## How to do it

First, see the plan. This deletes nothing:

```
dji-offload logs clear-controller
```

When you are happy with it, delete for real:

```
dji-offload logs clear-controller --yes
```

You need `brew install libmtp` and the controller connected as for pulling (see "Pull logs from the controller").

## What you'll see

The plan: how many logs can be cleared, how many stay and why, and how much space you get back. After `--yes`, the app checks the controller again and reports how many are gone.

## If something goes wrong

- **Nothing is clearable.** Run `dji-offload logs run` first so logs are saved and decoded.
- **A log stays "not on drive".** Plug in your marked drive and run `dji-offload logs import`.
- **A delete fails.** It is tried twice. Run the command again.
