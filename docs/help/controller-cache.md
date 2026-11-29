---
id: controller-cache
title: Controller cache reminder
group: Flight logs
order: 450
commands: []
menu: []
---
# Controller cache reminder

The flying app on the controller keeps **preview copies of your photos**, often a couple of gigabytes. They are just leftovers, like crumbs in a toaster, and they eat the storage you need for new flights.

The app can nudge you when the crumbs pile up. It only reminds you. It never deletes them itself.

## How to do it

The reminder shows up when you pull logs (see "Pull logs from the controller"). Choose the size that triggers it, in gigabytes. Zero turns it off:

```
dji-offload set rc-cache-warn 2
dji-offload set rc-cache-warn 0
```

The default is 1.5.

To clear the cache, open the flying app on the controller and use its storage or cache setting.

## What you'll see

A line such as "Controller storage: 12.0 of 32.0 GB free; preview cache 2.1 GB", and, when the cache is at or above your limit, a tip to clear it.

## If something goes wrong

- **No reminder.** The controller was not connected, or the cache is under your limit.
- **No storage line.** The size could not be read this time. It is left out, nothing is wrong.
- **You want it quiet.** Set the limit to 0.
