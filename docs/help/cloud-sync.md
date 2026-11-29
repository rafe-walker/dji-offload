---
id: cloud-sync
title: Keep your flight log in the cloud (Cloudflare D1)
group: Flight logs
order: 430
commands: [cloud status, cloud sync]
menu: []
---
# Keep your flight log in the cloud (Cloudflare D1)

Your flight log (`flights.csv`) is like a paper logbook that lives in your Mac's drawer. This makes a **photocopy that lives on the internet**, in a free Cloudflare database called D1, and re-copies it whenever the logbook changes. A website or another computer can then read it without touching your Mac.

It copies the log, never the pictures or videos. It is a mirror: a flight added or changed here is added or changed there, and a row that is gone from your log is removed there too. Running it twice does nothing the second time. Rows that did not change are not sent again, which keeps you far under D1's free daily limit.

## How to do it

One time, in the Cloudflare dashboard: make a D1 database, and a token that may edit D1 (an API token with the permission "D1: Edit"). Then tell the app three things:

```
dji-offload set cloudflare-account <your 32-character account id>
dji-offload set cloudflare-d1 <the database's id>
dji-offload set cloudflare-token
```

The first two are ids, not secrets, and go into the settings file. The last one asks you to paste the token (you will not see it as you paste) and puts it in your Mac's login Keychain. It is never written to the settings file or any log. A token in the `CLOUDFLARE_API_TOKEN` environment variable is used first. To forget it: `dji-offload set cloudflare-token --remove`.

Check that it all works:

```
dji-offload cloud status
```

See what a sync would do without sending anything:

```
dji-offload cloud sync --dry-run
```

Then do it:

```
dji-offload cloud sync
```

You rarely need to. When all three settings are present, a sync runs by itself after `dji-offload logs run` (and the menu-bar app's log pull) and after `dji-offload nightly`. If it cannot reach Cloudflare, it prints one warning line and the pull or the night carries on as normal. It never asks you anything.

## What you'll see

`cloud status` lists the account, the database, `Token: yes` or `no` (the token itself is never shown), the number of rows here, and whether Cloudflare answers with the number of rows there.

`cloud sync` prints one line such as `Cloud: 2 added, 1 updated, 0 deleted, 41 unchanged (44 flights in flights.csv)`.

In the cloud, the table is called `flights`. It has one row per flight, the same columns as `flights.csv` (the folder column holds just the folder's name), a key called `pk` (the date and flight number, or the log's start time for a log with no footage), `row_hash` and `synced_at`.

One real flight is sometimes split into parts (for example `part 1 of 2` and `part 2 of 2`, in the `log_part` column). Each part carries the numbers for the **whole flight**, such as its minutes and distance. So when you add things up from the cloud copy, count a split flight once; do not add its parts together.

If your cloud table was made by an older version, the next sync adds the `log_part` column to it by itself, once. An older `flights.csv` without that column still syncs; the column is just left empty.

## If something goes wrong

- **"Cloudflare token rejected".** The token is wrong, expired, or may not edit D1. Make a new one and run `dji-offload set cloudflare-token` again.
- **"database not found".** The account or database id is wrong. Check `dji-offload set cloudflare-account` and `set cloudflare-d1` against the dashboard.
- **"cloud sync is not set up".** One of the three settings is missing; `cloud status` shows which.
- **"flights.csv has no flights yet".** Run `dji-offload logs run` first. An empty log never wipes the cloud copy.
- **"network problem" or "rate limiting".** Try again in a few minutes; nothing was lost.
