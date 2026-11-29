---
id: mcp
title: Let Claude work on your footage
group: Video
order: 560
commands: [mcp]
menu: []
---
# Let Claude work on your footage

Normally you type a command and read the answer. This lets **Claude do the typing for you**. You say "show me the best reveal from this morning's flight and cut a 30-second video", and Claude uses dji-offload's own tools to look at the footage, pick shots and render the video.

Think of it as giving Claude a **TV remote** for your drone folder. It can press the buttons you allowed: list flights, look at pictures, grab a still. The buttons that cost time or money, or that write files, have a **safety cover**: Claude has to say "confirm" out loud before they work, and until then they only tell you what they *would* do.

It runs on your own computer. Nothing is uploaded by the tool itself.

## How to do it

1. Print the setup text for your copy of the program:

```
dji-offload mcp --print-config
```

2. **Claude Desktop:** paste the JSON it printed into `claude_desktop_config.json` (on a Mac: `~/Library/Application Support/Claude/claude_desktop_config.json`, merge it with anything already inside `mcpServers`). Quit Claude Desktop and open it again.
3. **Claude Code:** run the `claude mcp add dji-offload -- ... mcp` line it printed, once.
4. Ask Claude: "List my recent drone flights."

Claude can only open folders **inside your drone destination folder** (the one in `dji-offload status`) and your Drafts folder. To allow one more folder, such as a drive with old flights, add it when you set things up: `dji-offload mcp --root /Volumes/T7/Drone --print-config` prints a setup that includes it.

## What each tool does

- **list_flights**: your recent flights: date, how many clips and photos, and the parcel number and address if known. Never coordinates.
- **index_flight**: cuts the clips into shots (orbit, reveal, hover and so on) and shows the table. Same as `dji-offload shots`. If the list was already made and the clips have not changed, it reuses it and says so; ask for `rebuild` to make it again (for example to drop or add the sharpness numbers).
- **find_shots**: searches that table in plain words, like `smoothest backlit reveal after 4pm` or `slow orbit longer than 4 s`. Same as `dji-offload find`. Each row shows its clip. If nothing matches, it tells you which part of the search no shot meets.
- **see**: Claude looks at a picture of the whole flight, or of one clip (a contact sheet of 24 frames). Same as `dji-offload see`. The picture is shrunk to a safe size. The clip can be its file name, its number (`0005`) or a shot number from find_shots (`0005-03`).
- **grab_still**: saves one frame from a clip at a time you give, with its location written in, and shows it to Claude. Give a shot number like `0005-03` and no time to get the middle of that shot. It never replaces a still you already have: a second grab of the same moment is saved as `...-2.jpg`. A time past the end of the clip is refused with the clip's length.
- **pick_shots**: chooses shots, stills and captions and saves `picks.json`. The free "heuristic" way scores the shots. The "ai" way asks a Claude model and costs a little money. Only Claude model names are accepted (fast, smart, haiku, sonnet, opus or a `claude-...` id); anything else is refused before anything is sent.
- **get_picks**: reads the flight's current `picks.json` (shots, stills, captions and who picked them). Look only.
- **render_cut**: makes a video from a plan or from the picks (30 s, 60 s or vertical). Takes a few minutes. Without confirm it runs the same checks as a real render and lists each clip with the in and out times it will use, plus any picks left out to fit.
- **share_set**: makes the public-safe picture set for your website and posts, with camera details removed. Pictures with people, faces or plates are marked "needs review". Without confirm it lists the pictures it would use (the camera's photos and the grabbed stills). A file that is not there, or a flight with no pictures, is an error.
- **plan_mission**: plans a waypoint mission and shows the route as a picture. It is a **dry run**: it never writes a mission file and never touches the controller. For a grid over a parcel in separate pieces, `pieces` picks one flight (`merge`), one per piece (`split`, one picture each) or lets the size and gap decide (`auto`, the default; see `dji-offload how mission`).
- **morning_drafts**: what the overnight `nightly` job made: the newest morning review (draft videos with their length, stills, captions) with file paths, and whether each night worked. It checks the review against the folder: drafts or stills made later, files that are gone, and a `picks.json` redone since are listed under "stale". Empty captions say "none generated". Look only; it changes nothing.

## The safety covers

- **render_cut**, **share_set** and an **ai** pick need `confirm: true`. Without it Claude only gets a description (for the AI pick: how big the request is and what it would cost).
- Nothing is ever overwritten: an existing `picks.json` or video is kept unless Claude is told to replace it, and a still is never replaced. Asking what an AI pick would cost works even when `picks.json` exists.
- Any path Claude names must be inside your destination folder. Paths with `..` and links that lead outside are refused.
- GPS is stripped from shared pictures.

## What you'll see

In Claude you will see the tools listed (a small hammer or plug icon) and Claude using them as it answers. Pictures from `see`, `grab_still` and `plan_mission` appear in the chat. Videos and sets are written to the flight folder (`Cuts/`, `Share/`) and Claude tells you the path.

## If something goes wrong

- **Claude does not show the tools.** Quit and reopen Claude Desktop after editing the file, and check the JSON is valid (every comma and bracket in place). For Claude Code, run `claude mcp list`.
- **"outside the allowed folders".** The path is not inside your destination folder. Check `dji-offload status`, or add `--root`.
- **"no flight named".** Ask Claude to run list_flights and use a name from it.
- **"the plan has problems".** The video plan asks for something impossible, like an out time before the in time or past the end of the clip. The list says which clip. A title card is written as `{"text": "Example Aerials", "secs": 2}`.
- **"unknown model".** Use fast, smart, haiku, sonnet or opus.
- **The frames are grey, or a still fails.** ffmpeg is not installed. Run `brew install ffmpeg`.
- **The AI pick says it cannot be used.** There is no API key, or the AI setting is off. See `dji-offload how ai`. The free heuristic pick still works.
- **Use a different copy of the program.** The setup text has the full path of the copy that printed it. Run `--print-config` again after moving or reinstalling.
