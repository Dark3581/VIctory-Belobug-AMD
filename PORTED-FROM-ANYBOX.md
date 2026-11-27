# Ported from AnyBox (2026-11-26, local, not for pushing)

Speed and loading changes made in AnyBox (a separate Vulkan layer for the same
title) on 2026-11-26, checked against this fork, and ported where the same cost
exists here. Every port is off unless its switch is set. Nothing here touches
shader translation.

The PC they are meant for: RTX 3070 Ti 8 GB, 32 GB RAM, Windows 10, the game
package on a 7200 rpm hard disk (F:).

## Ported

| Switch | Where | What |
|---|---|---|
| `VICTORY_READ_CACHE_MIB=512` | `crates/victory-hle/src/modules/dstorage/read_cache.rs`, wired in `dstorage.rs` (`open_file`, `File::read_at`, `submit`, `cache_wants`, the 5 s summary) | A read cache for DirectStorage file requests. When the title submits a batch, the 64 KiB windows its requests need are planned in chunks of up to 16 MiB of requests, sorted by file and offset; windows at most 256 KiB apart are read together, up to 8 MiB a read; a read that goes on where the last read of its file ended reads 1 MiB ahead. Two threads of its own run those reads, up to 8 overlapped reads each, high-priority queues first; the workers wait for their windows and copy. Requests over 4 MiB, memory sources and requests of a queue that submitted itself go as before (the last ones through the cache, read by the worker). Completion order and status entries do not change. Tuning: `VICTORY_READ_WINDOW_KIB` (64), `VICTORY_READ_GAP_KIB` (256), `VICTORY_READ_RUN_KIB` (8192), `VICTORY_READ_AHEAD_KIB` (1024), `VICTORY_READ_IN_FLIGHT` (8), `VICTORY_READ_CACHE_THREADS` (2). Log: one line at start ("file reads go through a read cache"), then every 5 s with requests "dstorage read cache: last ...". |
| `VICTORY_INDIRECT_GROUPS_MAX=50000` | `crates/victory-gpu/src/indirect.rs` (`groups_max`, `make_capped`), both clamp shaders (`indirect.rs` `SOURCE`, `indirect/batch.rs`) | An indirect compute record that asks for more than n groups in all (x*y*z as the title wrote it) runs empty. Aimed at the screen-probe trace (237,600 groups) and its ray-miss pass. Mesh records untouched. Log line at the first clamp made. An experiment, not a fix. |

Also: `scripts\play.ps1 -TargetDir target-port` runs `target-port\<Build>\victory.exe`
(default `target`, unchanged).

## Measured and inferred

- **Read cache. Measured in AnyBox, not here:** on this PC's hard disk, loading
  reads went from 2-7 MiB/s to 13-19 MiB/s and the first heavy frame came 30 s
  earlier (5:30 against 6:00), with about twice the bytes read that the requests
  needed and heavy eviction at 512 MiB. AnyBox's offline benchmark on F: gave
  18-21 MiB/s before and 39-44 MiB/s after for runs of adjacent requests, and
  4.1 MiB/s before and 5.6 MiB/s after for requests at random places.
  **Inferred:** this fork's reads have the same shape (24 workers, one request
  each, buffered, no merging), so the gain should be similar. Not measured here.
  Defaults: the measured run used a 64 KiB window and 1 MiB read-ahead (AnyBox's
  defaults then), and those are the defaults here. AnyBox changed its defaults
  later to a 32 KiB window and no read-ahead, after an offline replay of that
  run's trace. The replay's numbers are not in its notes. That pair is the
  second thing to try: `VICTORY_READ_WINDOW_KIB=32`, `VICTORY_READ_AHEAD_KIB=0`.
- **Group cap. Measured in AnyBox:** the trace cost 270-294 ms a frame there,
  running the console's own shader over data nothing had written. **Here:** on
  a card that is not AMD's, this fork already cuts that dispatch to 65,535
  groups in x (`indirect::widest`), and without `VICTORY_BVH_BUILDER` every ray
  misses (docs/fork-ray-tracing.md). Its cost on the 3070 Ti is **not known**.
  The fork's measurement with the builder on, on an RX 7900 XTX in the dorm, put
  all screen-probe traces at 6.4 ms. So the gain may be small. Risk: AnyBox had
  one device loss in a resolve pass in one of two runs with the cap. That was
  not proven to come from the cap.

## Not ported, and why

- **720p render, no port needed:** see the switches below.
- **Queue deadlock (AnyBox `split_lists_at_waits`):** already here. Lists are
  cut into host lists at their memory waits, and a queue stands at each wait
  (`crates/victory-gpu/src/queue.rs`, `cuts()`, on by default,
  `VICTORY_CUT_WAITS`).
- **clzero loops:** already here, as one exception a loop, and then patched to
  plain stores (`crates/victory-loader/src/console_insn.rs`, `ClzeroLoop`,
  `clzero_stub`).
- **Descriptor release walk / bindless table copy:** no such walk here.
  `descriptor::forget` finds a resource's views through `by_resource`. There is
  no bindless lookup table (D3D12 descriptor heaps; the cost of mirroring
  records is handled by `VICTORY_PORT_DESCRIPTORS`).
- **Texture flush lock taken only when an upload is due:** this fork has no
  global texture flush under one lock before each ExecuteCommandLists. Textures
  go up per list and on a copy queue. Inferred from reading `texture.rs`, not
  measured.
- **Title writes without a system query:** already here
  (`host::write_mapped`: `NtWriteVirtualMemory` or `safecopy`, on by default,
  `VICTORY_DIRECT_WRITES`).
- **Page mapping hash walk (xmem views_by_address):** the same shape exists.
  `xmem::Shown::forget` scans one `Vec` per page for the address, so a page
  shown at many addresses costs O(views) a removal. But the scan is over
  contiguous memory, not the node-by-node multimap walk that AnyBox measured at
  0.48 ms a removal at 40,000 views. Estimated at tens of microseconds here,
  **not measured**. Check before porting: the `M` lines of
  `VICTORY_DSTORAGE_LOG=<file>` (`xmem::map_costs`) during a load burst.

## Render resolution 1280x720

From `crates/victory-loader/src/resolution.rs`, not measured on this PC.

- Series X profile (the default): `VICTORY_OUTPUT=1920x1080`. The title's own
  upscaler keeps its 2/3 scale, so the render size is 1280x720 and the picture
  is upscaled to 1080p. Or `VICTORY_OUTPUT=2560x1440` + `VICTORY_RENDER_SCALE=0.5`,
  which also renders 1280x720 but presents 1440p. Below 2/3 the title's largest
  render size stays at 2/3, so its buffers stay sized for 1707x960.
  `VICTORY_RENDER_SCALE` accepts only 0.5 to 1.0, so AnyBox's 1/3 at 4K output
  is not available.
- Series S (`--console series-s`, output 1920x1080): it already renders
  1280x720 by default (scale 2/3), with no switch. `VICTORY_FFX_SCALE` below
  2/3 crashed the title (run res-6), so do not lower it.

## How to run and what to compare

Built here: `cargo build --locked --profile diag -p victory --features diagnostics --target-dir target-port`
(clean, no warnings; Agility SDK DLLs copied to `target-port\diag\D3D12\`). Not run in the title.

```powershell
# A: baseline (this build, nothing new on), with the fork's 5 s DirectStorage line
scripts\play.ps1 -TargetDir target-port -Exe F:\Desktop\AnyBox\GTA6.Xbox.v1.0.2.1\game_scarlett_master.exe -More @{VICTORY_LOG='victory_hle::modules::dstorage=debug,info'}
# B: read cache
scripts\play.ps1 -TargetDir target-port -Exe F:\Desktop\AnyBox\GTA6.Xbox.v1.0.2.1\game_scarlett_master.exe -More @{VICTORY_LOG='victory_hle::modules::dstorage=debug,info'; VICTORY_READ_CACHE_MIB='512'}
# C: B + 720p render (Series X profile) + group cap
scripts\play.ps1 -TargetDir target-port -Exe F:\Desktop\AnyBox\GTA6.Xbox.v1.0.2.1\game_scarlett_master.exe -More @{VICTORY_LOG='victory_hle::modules::dstorage=debug,info'; VICTORY_READ_CACHE_MIB='512'; VICTORY_OUTPUT='1920x1080'; VICTORY_INDIRECT_GROUPS_MAX='50000'}
```

Without `-TargetDir`, play.ps1 runs `target\diag`. Series S is not a play.ps1 switch:
run `target-port\diag\victory.exe run <exe> --execute --console series-s` from the repository
root with the same variables set in that window (play.ps1 also sets its own defaults, which a
direct run does not).

Compare A with B, after a reboot or on files not read lately, so that the OS cache does not
flatter either:
- the time from start to the first in-world frame;
- `dstorage: last 5.0 s` (debug): `mb_per_s`, `reading_workers`, `waiting`;
- B only, `dstorage read cache: last ...`: `disk_mib_per_s` (AnyBox: 13-19 against 2-7),
  `kib_a_read`, `all_cached`, `ahead_or_between_mib` against `of_it_used_mib` (over-read),
  `evicted_mib`, `straight_after_a_failed_window` (should stay 0), `workers_waiting`.
C: the frame time on the same spot, against B; the group cap's line at start ("indirect
compute records that ask for more than this many groups run empty"); a wrong picture in
lighting (probes) or a device loss means: drop `VICTORY_INDIRECT_GROUPS_MAX` first.

Tests: `cargo test -p victory-hle` 169 passed (7 new for the cache), and the dstorage tests
pass 5 times in a row with `VICTORY_READ_CACHE_MIB=64` set. `cargo test -p victory-gpu`: 396
passed, 1 failed, `pipeline::host::tests::depth_bounds_pipeline_loads_and_filters_draws`
(an empty root signature refused with E_INVALIDARG on this PC's GPU, in code not changed
here; it is not checked whether it fails without these changes). The new WARP test
`warp_records_over_the_groups_cap_run_empty` passes for both clamps.
