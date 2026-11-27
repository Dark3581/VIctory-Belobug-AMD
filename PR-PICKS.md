# Open pull requests of Belobug/VIctory-Belobug-AMD, picked for this PC (2026-11-26, local, not for pushing)

The PC: RTX 3070 Ti 8 GB (D3D12 budget about 6.8 GB), 32 GB RAM, Windows 10,
the game on a 7200 rpm hard disk (F:). The goal: 30 fps in the world.

Branch `pr-picks` in this worktree (`F:\Desktop\AnyBox\VIctory-Belobug-PRs`),
from `belobug/a-publier` (4eb6cfd). First commit (fd7f998): the uncommitted
local AnyBox ports of the main working tree (`PORTED-FROM-ANYBOX.md`: Agility
SDK exports, DirectStorage read cache, indirect group cap, `play.ps1
-TargetDir/-Console`); `victory.toml` is copied too (git-ignored, so not in the
commit). Then each picked pull request, cherry-picked with `-x` from
`pull/N/head` of the `belobug` remote (fetched refs kept as `refs/prs/N`).

Every pull request listed as taken, and every one that could touch frame rate,
loading, memory, stability or the picture, was judged by reading its diff.
Pull requests that only touch tests, docs, CLI text, input devices, Linux or
other vendors' cards were skipped by their file list and description. None
was run in the game here.

## What belo3 says the time goes to (for judging)

From `belo3.txt` (the last world line, 05:12:59): 746 ms a frame; recording
39,794 list calls took 5,284 ms of all recording threads' time per frame;
24,954 refreshes; 82.3 MB a frame written back to title memory; 362 draws a
frame dropped without a host pipeline (0 being made); waits for the write
trackers' guards 33 ms. In the whole run there is no `texture not detiled`, no
`E_OUTOFMEMORY` and no `uploads ahead did not run`. So CPU-side recording and
its lock contention are the first target. Device memory failures are not seen:
the driver puts what does not fit into shared memory instead.

## Taken (24 pull requests, 26 commits on top of the local ports)

Commit order on `pr-picks`, oldest first. "Default" means it changes behaviour
with no switch set. "Switch" means it does nothing unless its variable is set.

| PR | Default/switch | Why taken (from the diff) |
|---|---|---|
| #414 | default | The per-draw frame check reads the shared atomic before swapping it: one cache-line write per frame instead of one per draw on every recording thread. |
| #415 | default | The per-list maps keyed by address (`root_srv_slots`, `root_uav_slots`, the list's `states` and `twins`, deferred `textures`) use the existing `AddressHash` instead of SipHash. Checked that `AddressHash` hashes tuples. |
| #413 | default | `read_there` zeroes only the bytes no mapped run covers, not the whole buffer first. Checked that every byte inside a run is read or zeroed on every failure path. |
| #401 | default | A grown upload-queue bounce buffer goes through `retire_resource` (the bury lag) instead of being released at once (memory freed while the card may still use it). |
| #426 | default | The XMA decoder thread runs at `THREAD_PRIORITY_HIGHEST`. Its loop sleeps between 2.7 ms blocks, so it does not starve the frame threads. Audio under CPU load only. |
| #375 | default | DirectStorage: the walls-trace file list is kept only with the trace on (it grew without bound otherwise), and compressed bytes are dropped before BCPack decoding. Applies cleanly over the local read cache. |
| #402 | switch | `VICTORY_DSTORAGE_WORKERS=n`, `VICTORY_DSTORAGE_PRIORITY=below`: fewer or lower-priority DirectStorage workers, for hard-disk experiments. |
| #410 | switch | `VICTORY_PIPELINE_WAIT_AGAIN_MS=n`: a pipeline still compiling holds up only the first frame that waits for it; later frames wait n ms at most (the draw is dropped and pops in later). |
| #409 | default | The placed-texture size memo is keyed without the two filler words and also used for `first == 0` (it went through `Texture::new` every time before). The raw-description set that grew forever is diagnostics-only now and capped at 65,536. |
| #434 | default | Upload planning in one pass instead of three. A test compares the layout with the old planner; pair offsets checked by hand. |
| #437 | default | Card-step dependency levels through two interval max-trees when steps x copies >= 262,144, the old pairwise loop below that or for empty ranges. Checked the tree's max/tag logic and that it applies the same overlap rule as `meet`. Randomized equivalence test included. |
| #440 | default | Snapshot parts by one sorted sweep (`outside`) instead of repeated subtraction when 32 or more ranges are pending; the old code for empty spans. Randomized equivalence test included. |
| #443 | default (`VICTORY_MAP_SAME=0` undoes the xmem part) | `loose()` and `exact()` find their copy under the shared lock in every mode and make new buffers outside the lock (looked up again after; the loser is dropped). The `exact` sweep runs only when the map has doubled. xmem skips re-mapping a page that already shows the same page of the same section, which also keeps its write guards. belo3 spends 5,284 ms of recording-thread time a frame, so list-thread lock waits are the most promising target. Chosen over #451 (below). |
| #454 | default | Upload ahead (on in `play.ps1`): `claim` reserves its entry under the lock before preparing staging, so a list can no longer record its own upload of the same texture beside the copy queue's. A failed copy leaves the texture to the lists instead of marking it uploaded. Slots of new pool textures are shown only after older submissions, the rule `VICTORY_SHOW_NEW_LATER` already applies elsewhere. Checked that `staging()` does not re-enter `ahead::take` (no self-wait). |
| #393 | default | Detile/retile reuse precomputed column-run offsets per tile. Equivalence tests in `victory-formats` pass. Small at belo3's 0.6 ms a frame, more while streaming. |
| #396 | default | Heap textures that were seen changing in place keep being rechecked every 400 frames instead of being dropped after five checks; a descriptor rewrite resets it. Picture: late-streamed textures. |
| #371 | switch | `VICTORY_LIBRARY_STORE_LATER=1`: a pipeline finished during a library save is handed out at once and stored after the save. `VICTORY_LIBRARY_SAVE_S=n` (default 20, at least 5), `VICTORY_LIBRARY=0`. Lock order checked. The library file is on the hard disk (cache dir on F:), so fewer saves may also help loading. |
| #373 | switch | `VICTORY_SCRATCH_SPARE_MB`, `VICTORY_SEND_SPARE_MB`: how much idle upload memory is kept (1 GiB + 768 MiB now). |
| #374 | switch | `VICTORY_STAGING_IDLE_MS`, `VICTORY_WINDOW_IDLE_MS`, `VICTORY_READ_KEEP_MB`: shorter keep times for staging buffers and windows (5 min with 12 GiB free now), smaller per-thread read buffers. |
| #372 | switch | `VICTORY_LIST_IDLE_TRIM_S=n`, `VICTORY_LIST_IDLE_MOST=n`: trims the pool of 512 idle command lists, whose allocators keep their peak memory. |
| #412 | default (log text) | The device-removed report counts unfinished submissions instead of saying "nothing of ours was running", and gives the fences of the drawing, keep-awake and relay copy queues. Diagnosis only. |
| #419 | default | `WM_CLOSE` on the main window (and on the renderer's fallback window) ends the title through suspension, as the close button already did, so the title gets its suspend and save callbacks. |
| #470, first commit only (effdae4) | default (`VICTORY_FILE_CACHE=0` undoes it) | Read-only, non-overlapped `CreateFileW/A` opens lose `FILE_FLAG_NO_BUFFERING`, so a second launch can read those files from the Windows file cache instead of the hard disk. Overlapped opens keep the flag. It logs the first 8 unbuffered opens, so the log says whether the title uses this path at all. DirectStorage opens are a different path and are not affected. The second commit (detile retry) is left out: belo3 has no `texture not detiled` warning, and it conflicts with #454 in `ahead.rs`. |
| #428, plus a local switch | default (`VICTORY_FETCH_GUARD=0` undoes it) | Relay (`VICTORY_RELAY=2`, `VICTORY_RELAY_COPY=1`, both `play.ps1` defaults): a copy-queue fetch of shader results no longer runs beside a later submission that writes the same card copy. Such a fetch goes to the drawing queue, or the drawing queue waits for it on the GPU. **Reproduced on this RTX 3070 Ti**: the base fails its own test with 10, 8 and 8 of 12 results wrong in title memory; with #428, 0 of 12 three times in a row, and the new test passes twice; with `VICTORY_FETCH_GUARD=0`, 11 of 12 wrong again. The `VICTORY_FETCH_GUARD` switch is mine, added in the same commit (`fetchguard::on`), so the frame-rate cost can be A/B'd. |

## Skipped

| PR | Why |
|---|---|
| #449 | A no-op: `HostList::transition` already legalizes both states (`legal_for(copy.flags(), ..)`, the same flags `legal_state` reads through `GetDesc`) and returns `None` when they are equal. It only adds two `GetDesc` calls per barrier. It cannot fix a black world. |
| #444 | No effect on this card: an 8 GB card's budget (about 6.8 GiB) stays in the `<= 9 GiB` tier (16/512 MiB). The idea can be tried here with `VICTORY_CARD_BUFFERS_MIN_MB=1` and `VICTORY_CARD_BUFFERS_MB=1024`, at the risk of more VRAM pressure. |
| #451 | Overlaps #443 in `shadow::exact()`. Adds a power-of-two buffer pool (64 KiB to 64 MiB buckets, up to 320 MiB) with quarantine and zeroing: more memory and code for the lock fix #443 already makes. Not run in the game. |
| #424 | Per-draw buffer state tracking (a `Vec` and tracker calls for every vertex buffer, index buffer and root view of every draw) to silence a debug-layer error. No symptom in belo3, it adds CPU to the path that is already the bottleneck, and it conflicts with the local `indirect.rs` changes. |
| #442 | Shader translation change (console thread ids in 2-D/3-D groups from an LDS counter) without a `TRANSLATOR_VERSION` bump, so the existing shader cache keeps serving the old translations; taking it means re-translating everything and rebuilding pipelines. It may fix picture bugs on NVIDIA (the code names NVIDIA's 8x8 groups as non-consecutive). Worth a separate try with the version bumped. |
| #471 | A whole-fork merge (20 commits, 31 files): geometry-shader translation, a DXBC hash change that invalidates shader caches, RX 6600 XT launchers and panel. Not reviewable as one unit. Its commit b508add (HDD prefetch for the texture store) could be looked at alone, but the texture store is off here. |
| #464 | Intel Arc low-memory profile, 19 commits on a base 49 commits old. |
| #453 | Radeon-specific rendering changes (995 lines). |
| #433 | Geometry shaders the title does not dispatch (the PR says so). |
| #469, #397 | Ray tracing: a draft DXR 1.1 path and AMD hardware BVH. |
| #422, #339 | AMD compiler crashes on RDNA4; #324, already in the base, covers it. |
| #379 | Refuses Series S with an output other than 1920x1080. This run uses 1920x1080, and belo4's crash (write to 0x0 at +0x2215c35) is not the +0x28f03e8 division it guards. |
| #306 | RDNA 2 8 GB workaround (`VICTORY_LIST_POOL=0`, Series S profile) on an old `play.ps1`; its variables can be passed with `-More` if wanted. |
| #287 | Retries textures refused with `E_OUTOFMEMORY`; belo3 has no such refusal. Base 49 commits old. |
| #386 | Changes default trimming under host RAM pressure and runs the staging sweep every second without `VICTORY_RESIDENCY`; belo3 shows no RAM pressure. |
| #394 | Five commit-limit switches; `VICTORY_STAGING_BAR` would put staging into VRAM on an 8 GB card. No commit-limit symptom here. |
| #404, #427 | Texture store limits and accounting; the texture store is off. |
| #335 | No description; overlaps #372 and #373 in `list.rs` and `send.rs`. |
| #297 | xmem lazy file-backed pages, 37 commits on an old base. |
| #299, #273 | Based on `main`, not `a-publier` (hundreds of commits apart). |
| #345, #363, #366 | Wave64/wave32 translation changes without a translator version bump (same cache issue as #442). |
| #360 | Agility SDK runtime for Windows 10: the local ports already export the Agility SDK and add `apps/victory/build.rs`; it would conflict. |
| #359 | The optional HUD's buffers only. |
| #441, #436, #430, #431, #384, #317, #277, #356, #387, #388, #403 | Warm-up, translate, pipeline-library or launcher reporting; nothing in the run's path. |
| #432, #357, #406, #407, #321, #320 | Diagnostics lines only. |
| #378, #343 | Stack-walk crash fixes for `VICTORY_PROFILE`; #343 is already in the base. |
| #475, #474, #462, #450, #418, #382, #381, #305, #276, #322 | Tests, fuzzing, CI, clippy. |
| #463, #461, #460, #459, #458, #456, #398, #448, #370, #389 | CLI messages, HRESULT tidying, docs, translations, launch scripts. |
| #421 | Linux/Proton. |
| #420, #367 | DualSense input. |
| #369 | A message when Windows has no audio output. |
| #361 | FidelityFX frame generation on the `-Fsr4K` path only. |
| #271, #272 | Base 218 commits old; descriptor-reserve and frame-interval logging. |

## Conflicts

- #373 over #434, `crates/victory-gpu/src/host/send.rs` test module: both added tests; kept both.
- #428 over #412, `crates/victory-gpu/src/host.rs` `relay_card_back`: kept #412's `RELAY_FETCH` fence note and #428's choice of queue and list.
- Everything else cherry-picked cleanly.

## Build and tests (all on this PC)

- `cargo build --locked --profile diag -p victory --features diagnostics --target-dir target-prs`: builds with no warnings (`target-prs\diag\victory.exe`). `target-prs\diag\D3D12\` holds `D3D12Core.dll` and `d3d12SDKLayers.dll`, copied from the main tree's `target\diag\D3D12\`.
- `cargo test -p victory-formats`: 42 passed, 0 failed, 5 ignored.
- `cargo test -p victory-hle`: 172 passed in the library (plus 3 one-test binaries), 0 failed, 2 ignored.
- `cargo test -p victory-gpu --lib -- --test-threads=1`: 417 passed, **1 failed**, 35 ignored. With `--features diagnostics`: 467 passed, 1 failed, 35 ignored. The failure is `pipeline::host::tests::depth_bounds_pipeline_loads_and_filters_draws` (`root_signature` returns `E_INVALIDARG` at `pipeline/host.rs:1315`). **It fails the same way on the untouched base** `belobug/a-publier` 4eb6cfd on this PC (checked in a temporary worktree, since removed); #287's author reports the same on clean `main`. None of the taken pull requests touches that file.
- `cargo test -p victory`: 32 passed, 0 failed.
- Relay race (#428): ignored tests, one per process, with `VICTORY_CARD_BUFFERS_MIN_MB=1 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1`. The minimum is needed because an 8 GB card keeps 4 MiB copies off the card by default. Results are in the #428 row above.

## How to run this build

From a normal PowerShell window (not as administrator):

```powershell
cd F:\Desktop\AnyBox\VIctory-Belobug-PRs
scripts\play.ps1 -Exe F:\Desktop\AnyBox\GTA6.Xbox.v1.0.2.1\game_scarlett_master.exe -TargetDir target-prs -More @{VICTORY_READ_CACHE_MIB='512'; VICTORY_OUTPUT='1920x1080'; VICTORY_INDIRECT_GROUPS_MAX='50000'}
```

`VICTORY_INDIRECT_GROUPS_MAX=50000` is there because belo3's log shows it was
set in that run ("... run empty (VICTORY_INDIRECT_GROUPS_MAX) n=50000"). Leave
it out only if the comparison is not belo3.

Leave all new switches unset for the first run, so it differs from belo3 only
by the pull requests' defaults. Then add one at a time:
`VICTORY_FETCH_GUARD='0'` (the cost of #428), `VICTORY_LIBRARY_STORE_LATER='1'`
with `VICTORY_LIBRARY_SAVE_S='120'`, and `VICTORY_PIPELINE_WAIT_AGAIN_MS='8'`.

## What to compare against belo3

| Line in the log | belo3 | Expected direction |
|---|---|---|
| Time from start to the first world frame (`core_restofworld001.rpf` opened, then the first `fps` line in the world) | about 9.5 min | the same or shorter (#375; #470 only if the title opens files through `CreateFile`) |
| `victory_gpu::host: N fps, M ms/frame` in the world | 150 ms early, 540-750 ms later (746 ms at 05:12:59) | lower. Whether it still grows over time matters as much as the first value. |
| `copystat: recording per frame ... list calls ... ms (all recording threads)` | 39,794 calls, 5,284 ms | lower (#443, #415, #414, #409) |
| `waits for the write trackers' locks per frame ... guards` | 316 waits, 33.4 ms | the same or lower |
| `title pages are mapped by ...; pages asked to show what they showed already, passed over so far: N` (new) | not present | N > 0 means #443's xmem part is doing something |
| `fetches of card copies' pieces per frame (VICTORY_RELAY_COPY=1): A on the copy queue, B on the drawing queue ...; C waits ...` (new) | not present | B and C show what #428 costs. If fps is lower than belo3, repeat with `VICTORY_FETCH_GUARD=0`. |
| `files: the title opened a file unbuffered` (new) | not present | absent means #470 changes nothing for this title |
| `what shaders wrote put into title memory per frame` | 82.3 MB | about the same (not targeted) |
| shared-memory part of the memory line | about 6.4 GB | about the same (nothing here lowers VRAM use) |
| device removed or crash | none in belo3 | none. If one happens, the report now has the queue fences (#412). |
