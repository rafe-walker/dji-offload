---
id: clear-drone
title: Clear the drone after copying
group: Drives and your drone
order: 110
commands: [wipe]
menu: [wipe:never, wipe:ask, wipe:always]
---
# Clear the drone after copying

Once your footage is safely on the Mac, you may want the drone's card emptied for the next flight. Think of it as taking out the trash, but only after checking the photos are really in the new bin.

**Nothing is ever deleted unless every copy has been checked.** A file is removed from the drone only if each place it was copied to still matches it exactly. Anything unchecked stays on the drone.

## How to do it

Pick how the app behaves in the menu: **Clear drone after copy**, then one of:

- **Never**: the drone is never touched.
- **Ask**: the panel asks you after each copy. This is the default.
- **Always**: the drone is emptied after every verified copy.

By hand, in Terminal:

```
dji-offload wipe
dji-offload wipe --yes
```

The first command only shows what could be deleted. Add `--yes` to delete.

To change the mode for good: `dji-offload set wipe ask` (or `never`, `always`).

## What you'll see

The panel (or Terminal) says how many files can be deleted and how many will stay, and why. After deleting you get a count of what was removed.

## If something goes wrong

- **Files "stay" on the drone.** They are not verified in every place. Run the copy again, or plug in the backup drive first.
- **It says no drone is connected.** Plug the drone in and try again.
- **You deleted by mistake.** Deleted files can't be brought back from the drone, but they are still in the Drone folder on the Mac and on your drives.
