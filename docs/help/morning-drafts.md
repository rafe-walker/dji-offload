---
id: morning-drafts
title: Morning drafts (review window)
group: Video
order: 575
commands: []
menu: [morning]
---
# Morning drafts (review window)

This is the page you open with your coffee. It shows what the overnight job (`dji-offload how nightly`) made: for each flight, the overview picture, the draft videos, the picked stills and the captions, ready to copy.

You can tell it what you like. Give a draft or a still a thumbs up or a thumbs down, and type a note if you want ("too fast", "love the light"). Those answers are saved in plain words in a file called `taste.md`, and next time Claude picks shots it reads that file, like a helper editor who remembers your taste.

## How to do it

In the menu-bar app, choose **Morning drafts…**. The newest morning opens in its own window.

Prefer a browser? Open `index.html` in the day's folder inside your Drafts folder (default `~/Drone/Drafts`). It has the same videos, stills and captions, and the **Copy** buttons, but no thumbs (a web page cannot write to your files).

Each caption has a **Copy** button. Each flight shows whether Claude or the plain scoring rule picked the shots, and about what the AI cost for that flight.

## What you'll see

A line like this is added to `taste.md` (in the settings folder) for each thumb:

```
2026-11-29 flight Flight-1: liked the gbp30 draft (orbit 0001-03 (golden hour, slow))
2026-11-29 flight Flight-1: disliked the still from DJI_0042 at 18.4s (golden light) - note: too soft
```

Only the short name (`Flight-1`) is written, never the full folder name, because this file is sent to Claude with each pick request. You can open `taste.md` in any text editor and change or delete lines.

## If something goes wrong

- **"No drafts yet".** The overnight job has not run. Try `dji-offload nightly` in Terminal, or set it up with `dji-offload install --nightly`.
- **A video will not play.** That draft failed to render (ffmpeg is missing or the picks were off). The page lists what went wrong at the top of the flight.
- **The window shows yesterday.** Choose **Morning drafts…** again; it always opens the newest day.
- **A thumb did nothing.** A notification says why when a vote cannot be saved.
