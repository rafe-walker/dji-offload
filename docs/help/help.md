---
id: help
title: Help topics
group: App and settings
order: 640
commands: [help-topics, how]
menu: [help]
---
# Help topics

This help is built in. Every feature has one short page like this one, in plain words. You can read it in a window or in Terminal.

## How to do it

In the menu-bar app, choose **Help…**. Type in the search box and click a topic.

In Terminal, list every topic:

```
dji-offload help-topics
```

Read one:

```
dji-offload how offload
dji-offload how clear-drone
```

A part of the name is enough, as long as it points to one topic. Spaces work too: `dji-offload how clear drone`.

## What you'll see

The window shows topics on the left and the page on the right. In Terminal, the page is printed as plain text: a short intro, then how to do it, what you will see, and what to try if something goes wrong.

## If something goes wrong

- **It says no single help topic matches.** The message lists the topics. Pick one.
- **The search finds nothing.** Try one simple word like "map" or "backup".
- **The Help window won't open.** The menu-bar app only runs on a Mac. In Terminal, `dji-offload how` always works.
