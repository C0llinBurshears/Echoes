# Echoes

A time-loop mod for Horizon, written from scratch after the idea in Wunba's video
"Minecraft But There Are 1,287 COPIES of Me". None of his code or files are used.

Every run you play is recorded. When you die, the world, the mobs and your things go back to how they were when
you typed `/echo start`, and a copy of you does everything you did, at the same moment. The next run adds
another copy, and so on.

| Command | Key | What it does |
|---|---|---|
| `/echo start` | | Begin, or pick up where you left off |
| `/echo end` | set one in Controls | Finish the run without dying, and keep it |
| `/echo discard` | | Start the run over without keeping it |
| `/echo checkpoint [name]` | K | New runs start from this moment |
| `/echo goto <name>` | | Run from another checkpoint; `goto start` is the beginning |
| `/echo hide` | J | Hide the copies; they still act |
| `/echo undo` | | Remove the last copy |
| `/echo delete <number>` | | Remove that copy, by the number over its head |
| `/echo delete everything` | | Forget every copy, checkpoint and mob in this world, and stop |
| `/echo list`, `/echo stop` | | |

**Copies** redo: blocks broken and placed (and what dropped), items picked up and thrown, chests, furnaces and
ender chests, damage dealt, arrows and thrown items, end crystals. A copy of a run you died in drops everything it
carried where you died (not with the `keep_inventory` rule on).

**Runs don't get in each other's way.** At any one block the newest run to do something there has the last word: a table
you put down in run 4 is not broken by run 3's copy a moment later. What a run got is locked in: mine an ore before an
older copy gets to it and you both have it. Copies pick up their own drops, not yours, and never take out of a chest what
a newer run put in. A mob a newer run got involved with is no longer hurt by older copies, bosses aside.

**Going back is instant**, to a checkpoint too. Only the first time a checkpoint is used after the world was opened, or
after `/echo goto`, is everything before it played again, fast.

**Mobs** are recorded the first time they are met and take the same path in every later run. They don't attack
while they do, though shots they fired are replayed. Hit one or use it and it leaves that path, and what it does
from then on is its path in every later run: who it chased, where it blew up, what it broke and what dropped.
Deleting that copy gives the mob its earlier path back. Wardens, withers and elder guardians always fight. New mobs
only spawn where and when no earlier run has been.

**Explosions** are replayed with their flash, their crater and the blocks they dropped, and hurt you if you stand there.

**Fire** burns by itself the first time and spreads the same way in every later run, lava's fires too. Put one out and
what it would have burnt is spared; build or dig beside one, or light your own, and it burns by itself again, and that is
how it goes from then on.

**Not replayed:** villager trades, taming and riding, boats and minecarts. The ender dragon and its crystals don't
come back between runs.

Single player only. Runs are kept in the world's folder, in `horizon-mod-data/echoes`: `session.bin` holds the
recordings, `undo.bin` how each changed block was at the start.
