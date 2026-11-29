---
id: backup-now
title: Back up now
group: Drives and your drone
order: 150
commands: [backup]
menu: [backup_now]
---
# Back up now

This starts the backup sweep right away. Think of it as pressing "save everything" instead of waiting for the next plug-in.

## How to do it

Click the menu-bar icon and choose **Back up now**.

Or in Terminal:

```
dji-offload backup
dji-offload backup --dry-run
dji-offload backup --to /Volumes/Example
```

`--dry-run` shows what would be copied. `--to` sweeps onto one named drive even if it is not marked.

## What you'll see

Every drone file on the Mac is compared with the backup drive by size and by a fingerprint of its contents. Anything missing is copied, keeping the day and flight folders. A notification reports the result.

## If something goes wrong

- **It says no backup drive is plugged in and marked.** Mark one first (see "Back up everything to a drive").
- **It says an offload is running.** The sweep waits for the copy to finish. Try again afterwards.
- **It says it is busy with another job.** Only one job runs at a time. Try again in a minute.
