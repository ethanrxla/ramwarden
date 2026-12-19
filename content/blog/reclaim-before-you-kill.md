---
title: "Reclaim before you kill: RamWarden's remediation ladder"
description: RamWarden acts in order of what a wrong call costs you. Most memory pressure is handled by the kernel before any app is frozen or closed.
date: 2026-12-19
status: draft
tags: [memory, linux, design]
---

A memory manager that acts on its own will sometimes be wrong. So RamWarden orders what it does by what a wrong decision costs you, and starts with the cheapest.

## The ladder

| Pressure | Rung | What happens | Cost if wrong |
| --- | --- | --- | --- |
| `some avg10 > 2%` | Reclaim | The kernel pages cold memory to zram | A few page faults |
| `> 5%` | Page-out | Targeted `process_madvise`, soft cap | A few page faults |
| `> 10%` | Tabs | Unload eligible idle browser tabs, at most five at a time | The tab reloads when you open it |
| `> 15%` | Suspend | Pause idle apps on your watchlist | The app looks frozen until resumed |
| `full > 25%` or under 500 MB free | Kill | Close the app | Unsaved work is gone |

In practice most pressure never gets past the first rung.

## Reclaim costs almost nothing

Every desktop app on a modern systemd session sits in its own cgroup, and on a normal install `memory.reclaim` on that cgroup is writable with no special privileges. So RamWarden can ask the kernel to page an app's cold memory out to zram, reversibly, and the app never knows it happened. In one test, asking for 400 MB from one Brave scope returned 137 MB of real RAM with both processes still serving pages.

## Undo when the pressure passes

When pressure drops, everything reversible is undone: suspended apps resume and soft caps are lifted. Between the release and trigger thresholds the ladder holds still, so a machine hovering at the line does not suspend and resume the same app every few seconds.

## The last rung gives you a window

Killing an app arms a countdown you can cancel. When it ends, targets leave the queue one at a time, coldest first, and pressure is read again between each one. If you used an app again after it was queued, it is spared.

## What it will never touch

- Anything structurally protected: the compositor, virtual machines, containers, terminals and agent sessions.
- Anything outside your own user session.
- For suspend and kill, anything that is not on your watchlist.

Activity detection decides what to spare. It never widens what may be touched.
