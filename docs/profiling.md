# orlens profiling report (demo mode)

Date 2026-12-05, macOS arm64, orlens v0.2.2 (main @ 2775ca5).

## Setup
- Docker daemon returned HTTP 500, so `demo/cluster.sh` (k3s) could not run. Used the built-in synthetic demo: `ORLENS_DEMO_PODS=<n> ORLENS_FPS=1`. This feeds ~1000 row events/s plus a synthetic metrics sample every 2 s. It exercises the row store, sort, table render and metrics history, but **not** the real kube client, TLS, JSON decode or watchers.
- Binary: `cargo build --release` with `strip=false`, `debug=line-tables-only` (same LTO/opt as shipping), built into a separate target dir. Repo untouched.
- Tools: `sample` (20 s, 1 ms), `footprint`, `vmmap -summary`, `heap`. Xcode/xctrace unavailable. Window was open but idle (no user interaction), so this is the steady-state "live table" cost.

## Memory

| Pods | Footprint | RSS | malloc allocated | malloc nodes |
|---|---|---|---|---|
| 1 000 | 324 MB | 132 MB | 25.6 MB | 72k |
| 10 000 | 341-391 MB | 143-158 MB | 32.6-35 MB | 100k |
| 50 000 | 378 MB | 188 MB | 62.8 MB | 220k |

**Where the 390 MB footprint (10k pods) goes**

| Category | Size | Depends on pod count? |
|---|---|---|
| IOSurface (Metal drawable/backing surfaces) | 148 MB | no |
| "Owned physical footprint (graphics)" | 117-164 MB | no (grew 117 -> 164 MB at 10k during the first run, flat in others) |
| Malloc small + large (app data) | 34-52 MB | **yes** |
| IOAccelerator (GPU buffers/atlas) | ~7-10 MB | no |
| __TEXT (clean, binary) | 15 MB | no |
| Everything else (stacks, __DATA, CoreUI) | ~6 MB | no |

Findings:
1. **Most memory is GPU/graphics, not data: ~265-310 MB (70-80%) of footprint is IOSurface + graphics, independent of pod count.** Going from 1k to 50k pods adds only ~54 MB. The README's "tens of megabytes at 100k pods" holds for the data; the window itself costs ~300 MB on this display. Biggest lever: 148 MB of IOSurface is six surfaces ~25 MB each, consistent with triple-buffered drawables on a large/Retina window. Check gpui's drawable count and size, and whether a surface is kept for the hidden/occluded window.
2. **Data cost is ~0.75 KB/pod marginal** (1k -> 50k: +37 MB malloc over 49k pods). The row itself is ~270 B, so ~0.5 KB/pod is the metrics history (40 samples x 8 B = 320 B + map overhead, as docs/memory.md says), plus the order `Vec<usize>` (8 B) and the IndexMap. Metrics history is therefore the largest per-pod item, ~2x the row. Options: fewer samples, or keep history only for visible/selected rows.
3. **malloc fragmentation 18-30%** (e.g. 59 MB reserved vs 35 MB allocated at 10k). Allocation churn from 1000 upserts/s plus `Arc<str>` name/owner allocations is the likely cause. `PodRow.name` and `owner_kind` are separate `Arc<str>` allocations per row (the demo allocates `Arc::from("ReplicaSet")` per row instead of interning). Real watchers might not do this; verify.
4. **No leak found.** 10k pods, 150 s: allocated flat at 32.6 MB; footprint +3 MB (341 -> 344 MB), all in malloc reserved/fragmentation. A longer soak against a real cluster would be needed to rule out slow growth.
5. `Malloc Large` jumps from 6 MB (1k) to 36 MB (50k): the large `IndexMap`, order vector and metrics map. They are re-grown on every Reset; `shrink_to_fit` is already applied.

## CPU (10k pods, ~35% of one core steady, 1 ms sampling over 20 s)

The main thread was ~64% idle in the run loop. Of the busy time (inclusive, approximate):

| Cost | Share of main-thread samples | Notes |
|---|---|---|
| **Re-sort of visible order (`TableModel::refresh_order`, `sort_unstable_by`)** | ~9% on main + a further 329 samples on a worker thread (~13% of main-thread-equivalent in total) | Runs whenever `store.generation()` changes, i.e. after **every** event batch (~100 times/s at demo rate). Full filter + O(n log n) sort of 10k rows with `memcmp` string compares (`_platform_memcmp` is the top non-idle leaf). |
| gpui window draw (prepaint/paint) | ~24% | `prepaint` ~11%, `request_layout` ~6%, taffy `compute_layouts` ~5% on main, with more on a worker. |
| Text shaping/painting (`paint_line`, `shape_text`) | ~4% | |
| gpui `BoundsTree::insert`, element-state hash maps | ~3% | |
| Backend (tokio workers: demo stream, store update) | <2% | `demo_rows` stream: 173 samples across both workers. |

Findings:
1. **The sort is the top app-specific CPU cost and scales as O(n log n) per event batch.** At 50k pods (not measured for CPU) expect it to dominate. Fixes: coalesce events and refresh at most once per frame / ~16-100 ms; for single-row Upserts with the default order, binary-insert instead of re-sorting; avoid re-sorting when the changed row's sort key did not change (restarts/status churn is the common case).
2. The metrics sample (every 2 s in demo, 15 s real) bumps `MetricsState::generation`, forcing a full re-sort even when sorting by a non-usage column. Include the metrics generation only if the active sort or filter uses usage.
3. Remaining time is gpui layout/paint for a mostly-static table. Rendering is already virtualized. The layout cost (taffy) suggests rows re-request layout on every frame while the HUD (`ORLENS_FPS`) or data changes; making the table redraw only when `refresh_order` returned true or the viewport changed would cut it.
4. The CPU is spent even with an idle window because the demo emits ~1000 events/s. A real cluster will usually be far quieter, so this measures worst-case churn, not typical use.

## Recommended actions (by impact)
1. Investigate and cap the ~150-300 MB graphics surfaces (IOSurface/drawables): the dominant memory consumer.
2. Throttle/coalesce `refresh_order`; skip when the changed key is not part of the sort; do not re-sort on metrics ticks unless sorting by usage.
3. Reduce per-row metrics history overhead (0.5 KB/pod), e.g. a compact ring buffer per row (`[u16;40]`-style quantization or a shared time-indexed column).
4. Intern `owner_kind` (and `Arc<str>` names where possible) to reduce allocation count and fragmentation.
5. Re-run against a real cluster (fix Docker, `demo/cluster.sh up`) to cover the kube client, JSON decode and watch paths, which this synthetic run bypasses.

## Raw artifacts
In `/private/tmp/claude-503/-Users-A200202434-orlens/aa4fd961-c2cc-437b-bed9-fe6abf4def1a/scratchpad/`: `sample.txt` (CPU call tree), `footprint.txt`, `vmmap.txt`, `heap.txt`, symbolized binary at `target/release/orlens`.
