---
id: ai
title: Let Claude help pick shots and write captions
group: Video
order: 550
commands: [ai status, ai pick, ai batch-status, ai batch-collect]
menu: []
---
# Let Claude help pick shots and write captions

Think of Claude as a helper editor who looks at your contact sheets (the pages `see` makes), reads the shot list, and says "use these shots, in this order, and here is a caption". It writes the answer to a small file, `picks.json`, in the flight's `.dji-offload` folder, which the cutting tools read.

It is **optional**. With no key, or with the helper off, the same file is made by a plain scoring rule (good light, smooth, sharp, on target, a mix of moves, never take-off or landing). Nothing else in the program needs the AI.

You pay Anthropic for each request out of your API credits. A normal flight costs a few cents.

## How to do it

One-time setup, in plain steps:

1. In claude.ai, open Settings, then Billing, and link your Claude Console organisation. Your monthly API credits live there.
2. Open the Claude Console (console.anthropic.com), go to API keys, and create a key. Copy it. It starts with `sk-ant-`.
3. In Terminal run `dji-offload set anthropic-key`, paste the key and press Return. You will not see it as you paste. It goes into your Mac's login Keychain. It is never written to the settings file or any log.
4. Check: `dji-offload ai status`.

Then, for a flight:

```
dji-offload ai pick ~/Drone/2026-11-28/Flight-1_1541 --dry-run
dji-offload ai pick ~/Drone/2026-11-28/Flight-1_1541
```

`--dry-run` shows how big the request is and what it should cost, and sends nothing. `--heuristic` skips the AI on purpose. `--model fast` (Haiku), `smart` (Sonnet, the default) or `opus` chooses the helper's brain. `--batch` sends it as a batch for half the price; ready within about an hour. Later: `dji-offload ai batch-status FLIGHT`, then `dji-offload ai batch-collect FLIGHT`.

To ask a question about footage, see the `see` page: `dji-offload see CLIP --ask "which frames are soft?"`.

Settings (see `dji-offload set`): `ai` (on, off or auto; auto means on when a key exists), `ai-model-fast`, `ai-model-smart`, `ai-monthly-budget` (dollars, default 150) and `ai-per-run-budget` (dollars, default 2). To forget the key: `dji-offload set anthropic-key --remove`. A key in the `ANTHROPIC_API_KEY` environment variable is used first.

If you keep a file of your tastes at `~/Library/Application Support/dji-offload/taste.md` (plain text, like "I like slow orbits, never harsh midday sun"), it is sent along.

## What you'll see

`ai status` says whether a key is set (never the key itself), the two models, and about how much you have spent this month against your budget. Each request is added to `ai-usage.csv` in the settings folder. The numbers are estimates from token counts; the Console is the real bill.

`ai pick` prints the path of `picks.json`: 5 to 8 shots in play order with in and out times and a reason each, 3 to 6 stills, and captions for a Google post, YouTube, X and Bluesky in Stronghold's voice. The `source` line in the file says `heuristic` or `ai:` and the model name.

## Privacy

Sent to Anthropic: the contact-sheet pictures (video frames), a table of shots (height, speed, move, light, sun direction, how much of the shot shows the target) and your taste notes. **Never sent:** GPS coordinates, parcel numbers, addresses, or the flight folder's name. Anthropic's Commercial Terms of Service (anthropic.com/legal/commercial-terms) say Anthropic may not train models on customer content sent through the API. Anthropic's own data-usage pages say how long requests are kept.

## If something goes wrong

- **"Not using AI: no API key".** Do step 3 above. The heuristic picks were written instead.
- **"API key rejected".** The key is wrong or was deleted in the Console. Make a new one and run `set anthropic-key` again.
- **"monthly API credits used up".** Your Console credit balance is empty. Add credits there, or wait for the reset. The heuristic picks are used meanwhile.
- **"not sent" with a budget message.** The program stopped itself before spending past your limit. Raise it with `dji-offload set ai-monthly-budget 200`.
- **Pictures are grey boxes.** ffmpeg is missing, so the helper cannot see frames. Run `brew install ffmpeg`.
- **A caption is missing.** The helper may not write a caption that names the drone or says more than the footage shows; it leaves it empty. Write that one by hand.
