---
id: logs-key
title: Store the DJI app key
group: Flight logs
order: 430
commands: [logs set-key]
menu: []
---
# Store the DJI app key

Newer flight logs are locked. To read them, the app needs a free **developer key** from DJI. You paste it once and the app keeps it in the Mac's Keychain, the same safe place your passwords live.

## How to do it

Get a key from DJI's developer site by making a free developer account and an app. Then run:

```
dji-offload logs set-key
```

Paste the key when it asks and press Return. The key is read from what you type, never from the command line, so it does not stay in your Terminal history.

## What you'll see

A message that the key is stored. After that `dji-offload logs decode` can unlock logs. Each log's unlock code is fetched from DJI once and kept, so later reads work offline.

## If something goes wrong

- **Decode still fails.** Check that the key was copied whole, with no spaces at the ends. Run `dji-offload logs set-key` again to replace it.
- **A Keychain prompt appears.** Allow it. The app needs to read its own saved key.
- **No internet.** Only the first read of each log needs it.
