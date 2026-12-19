---
title: Why RamWarden stopped trusting RSS
description: Version 1 summed resident memory per app and overcounted Brave by 2.3 times. Version 2 reads what the kernel actually charges.
date: 2026-12-19
status: draft
tags: [memory, linux, rewrite]
---

The first version of RamWarden made every decision from one number, and that number was wrong.

## The number that lied

Version 1 added up resident set size (RSS) for every process with the same name. That sounds reasonable until you remember that a browser shares a lot of pages between its renderers. RSS counts each shared page once per process, so the total grows with every tab even when the real memory does not.

Here is Brave on one real machine, all three figures read at the same moment:

| Measurement | Brave |
| --- | --- |
| Summed RSS (what version 1 reported) | **15,094 MB** |
| Proportional set size (`smaps_rollup`) | **6,512 MB** |
| The kernel's own cgroup charge | **6,347 MB** |

Proportional set size (PSS) and the cgroup charge agree. RSS was out by 2.3 times, and every choice version 1 made rested on it.

## What version 2 reads instead

Version 2 reads PSS and the cgroup's `memory.current`, which are correct by construction. Shared pages are split fairly between the processes that use them, and the cgroup figure is what the kernel itself is holding against the app.

## The wrong trigger, too

Version 1 also acted on `used / total`. That ratio cannot tell a full but healthy machine from one that is stalling. On the same box, 23 GiB of 30 GiB "used" included 4 GB that zram had already compressed away.

Version 2 triggers on Pressure Stall Information instead: the wall time your machine actually lost waiting for memory. If nothing is waiting, there is nothing to fix.

## Why this mattered for the rewrite

Measuring the right thing came first, because a memory manager that acts on its own has to be right about what it sees. The rest of the rewrite, including the move from Python to Rust, is built on these two numbers.
