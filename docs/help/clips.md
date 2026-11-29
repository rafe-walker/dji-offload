---
id: clips
title: Put website clips and photos online (Cloudflare R2)
group: Video
order: 580
commands: [clips, clips put, clips ls, clips rm, clips status, clips url]
menu: []
---
# Put website clips and photos online (Cloudflare R2)

Your website needs its own small files: a silent looping video behind the headline, a few photos, maybe a price sheet to download. This puts them in a free Cloudflare storage box called an **R2 bucket**.

Think of the bucket as a free locker with a size limit. Cloudflare will not stop you when it is full; it just starts charging. So the app is the strict locker attendant: **before every upload it measures what is already in the locker and refuses anything that would go past 9 GB**. It also counts every "put something in" or "list what's inside" trip (Cloudflare calls these Class A requests) and **stops at 900,000 a month**. The free allowance is 10 GB and 1,000,000 trips, so you always keep a margin.

It is for the website's own files only. Big promo videos belong on YouTube, and full-size client deliveries do not go here.

## How to do it

One time, in the Cloudflare dashboard: make an R2 bucket (leave public access **off**), then make an R2 API token with **Object Read & Write** for **that bucket only**. Cloudflare shows an Access Key ID and a Secret Access Key once. Then tell the app:

```
dji-offload set cloudflare-account <your 32-character account id>
dji-offload set r2-bucket <bucket name>
dji-offload set r2-credentials
```

The last one asks you to paste the Access Key ID and then the Secret (you will not see them as you paste) and keeps them in your Mac's login Keychain. They are never written to the settings file, a log, or the screen. The `R2_ACCESS_KEY_ID` and `R2_SECRET_ACCESS_KEY` environment variables are used first if both are set. To forget them: `dji-offload set r2-credentials --remove`.

Check it:

```
dji-offload clips status
```

Put a video loop up (it is made smaller first, and `--mute` leaves the sound out):

```
dji-offload clips put ~/Drone/Exports/sunset.mp4 --name clips/hero-loop.mp4 --mute
```

A video becomes an H.264 MP4 no bigger than 1920 by 1080 (1080 by 1920 if upright, never enlarged), usually tens of MB. A photo (JPEG or PNG) becomes a JPEG no longer than 2400 pixels on its long side. Both lose all their hidden information first: no location, no camera or aircraft name, no dates. Without `--name` the name comes from the file name, with any aircraft maker or model word taken out, in a `clips/` or `photos/` folder.

Anything else (a PDF, a zip, or a video you already made web-ready) needs `--as-is`, and is uploaded exactly as it is, hidden information and all, in a `files/` folder.

Try it first without uploading: `--dry-run` makes the copy and checks the size cap, then stops.

Other things you can do:

```
dji-offload clips ls
dji-offload clips url clips/hero-loop.mp4 --hours 48
dji-offload clips rm clips/hero-loop.mp4
```

`clips url` makes a private link that stops working after the hours you give (24 if you don't say, 7 days at most). Anyone with the link can download that one file until then. `clips rm` asks before deleting; `--yes` skips the question.

To tighten the limits (they can only go down from the defaults, and the size cap never above 9.5 GB):

```
dji-offload set r2-cap-gb 5
dji-offload set r2-ops-cap 100000
```

## What you'll see

`clips put` prints `Making the web copy...`, then a line such as `Uploaded clips/hero-loop.mp4 (0.03 GB). Bucket: 1.24 GB of 9.00 GB cap`, and the command to get a link.

`clips status` shows whether the account is set, the bucket name, `Credentials: yes` or `no` (never the keys), the size cap, this month's Class A count against its cap, and how full the bucket is.

`clips ls` lists every file with its size and date, then the total against the cap.

The Class A count lives on this Mac and starts again on the 1st of each month (UTC). Every upload, every `clips ls` and every `clips status` lists the bucket, which counts as at least one request; a failed or retried request still counts. Deleting, checking that a file exists, and making a link do not count.

## If something goes wrong

- **"refused: the bucket holds ... which would pass the cap".** The locker is full. Delete something with `clips rm`, or make the file smaller. Replacing a file with the same name still needs room for both while it is checked, so remove the old one first when you are close to the cap.
- **"refused: ... Class A requests counted this month".** You hit the monthly trip limit. It resets on the 1st.
- **"R2 refused the credentials".** The keys are wrong, or the token cannot read and write this bucket. Make a new R2 API token and run `dji-offload set r2-credentials` again.
- **"bucket not found".** Check `dji-offload set r2-bucket` and `set cloudflare-account`.
- **"clips are not set up".** One of the three settings is missing; `clips status` shows which.
- **"ffmpeg is needed".** Video copies need ffmpeg (`brew install ffmpeg`).
- **"the R2 request counter ... is damaged".** The count file in the app's data folder is broken. Deleting it resets this month's count to 0, so only do that if you know roughly how many requests you have used.
- **The video looks grey and flat.** It was filmed in a flat colour mode. Upload the colour-corrected "Ready to edit" copy instead.
