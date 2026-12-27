# Resume, Reuse, Extraction, and Storage Optimizations

This design uses six code stages followed by packaging metadata.

## 1. Resume Recovery and Progress Reset

- `200` after a Range request truncates and restarts from byte zero.
- `416` deletes the stale partial and retries once without Range inside the same transfer attempt.
- `DownloadReset` replaces the per-path reducer maximum only for an explicit restart; ordinary progress remains monotonic.

## 2. Cross-Volume Reuse Routing

- Source and destination paths are compared by physical volume identity.
- Proven cross-volume candidates use `CopyOnly` routing and never issue a doomed hardlink action.
- Unknown identity keeps the hardlink-first fallback.

## 3. Write ZIP Volumes from Cached Ranges

- EOCD, ZIP64 records, and the central directory are fetched before payload data.
- `MultiVolumeLayout` presents retained local parts and cached HTTP ranges through one seekable stream.
- Range partials resume from their cached prefix instead of restarting a large segment after a transient failure.
- Cached compressed ranges carry shard-level lifetime tracking and are deleted when the last overlapping shard finishes, preventing double disk footprint during staging.
- `--keep-pack-archives` uses one re-entrant retention node per volume: after the last extraction reader, it fetches uncovered gaps at background priority, resumes itself, reconstructs the part, verifies package MD5, and promotes it.
- For lazy range archive DAG run details, see [`DESIGN_task_pool.md#7-lazy-range-archive-dag`](DESIGN_task_pool.md#7-lazy-range-archive-dag).

## 4. Peak Space and Forward Commit

- Patch plans calculate per-volume peak space for selected local and HDiff payloads before extraction starts.
- Full archives omit VFS paths owned by independent file tasks. Both full and patch archives omit transaction-owned launcher metadata, ensuring single-writer ownership.
- Extraction shards verify and commit files inline, releasing staging space immediately without holding a full second installation.
- Deferred controls (`delete_files.txt`) remain private until all payload shards succeed, when `FinishArchive` publishes them.
- Successful destination checks pass to fallback integrity passes to skip re-verifying proven manifest entries.
- For task pool details, see [`DESIGN_task_pool.md`](DESIGN_task_pool.md).
- For patch apply details, see [`DESIGN_patch_steps.md`](DESIGN_patch_steps.md).

## 5. Cost-Aware Extraction Sharding

- Partition cost combines compressed source bytes, uncompressed hash/write bytes, compression-method CPU weight, and a fixed metadata cost per entry.
- Targets two ready shards per extraction slot; bounded by a 256 MiB compressed-source ceiling and a 512-entry cap per shard.
- Scheduler CPU ordering uses the same estimated cost that formed the shards.
- For shard run details, see [`DESIGN_task_pool.md#7-lazy-range-archive-dag`](DESIGN_task_pool.md#7-lazy-range-archive-dag).

## 6. File Allocation and Scheduler Reservation

- On Windows, download partials, archive ranges, ZIP entry outputs, cross-volume commits, and reuse copies reserve storage with `FILE_ALLOCATION_INFO` before streaming.
- The task scheduler tracks peak additional allocation per physical volume for each active writer, admitting new writers only when live free space covers active reservations.
- First writers use their allocation or write operation as the authoritative space check, allowing resume tasks to run on nearly full volumes. On Linux, resumable HTTP output grows with received bytes instead of retaining unwritten KEEP_SIZE allocation across interruptions.
- Read-only, verify, delete, base-release, hardlink, and metadata-only tasks do not consume byte reservations.
- Interrupted HTTP writes close the file handle before retrying; the logical EOF of the retained partial remains the resume boundary. Completed downloads with invalid content hash or an oversized payload remove their partial immediately. Failed copy paths remove partial temporary outputs immediately.


Ordinary install payload temporaries use the existing .griffr.part and .griffr.tmp.<pid>.<counter> naming contract. At a quiescent transaction boundary, the target manifest preserves still-planned download partials; a completed transaction can retire the remaining payload temporaries. Repair verification and successful reuse retire their own partials under scheduler path permits. Read-only verification does not mutate files. The scan skips private archive/patch/predownload state, unclaimed package archive volumes, linked directories, and the separate Persistent resource working set. A core-only operation also preserves the resource baseline. Atomic-write temporaries from another live PID are retained. Mutating CLI commands hold the installation write lock for these operations. The install-change marker remains recovery state, not a cross-process lock. Ordinary transaction-owned downloads retain resumable prefixes at the destination rather than in a separate .griffr.part file; nontransactional writes and necessary patch inputs keep their existing boundaries.

## 7. Bounded Transfer and Scheduler Hot Paths

- HTTP response chunks are coalesced into 1 MiB write batches and passed through a bounded two-entry queue. Receiving and digesting the next batch can overlap the previous `write_all_at` without allowing unbounded body buffering.
- Download progress advances only after a batch has been persisted, so retries and resume offsets continue to describe durable bytes. The same writer serves ordinary downloads and archive-range cache files.
- The scheduler reuses one admission snapshot across a dispatch wave. Queue depth, queued reuse commits, writer reservations, and storage availability are updated incrementally as tasks leave the ready queues.
- Admission snapshots expire at the next pending writer-reservation deadline and are invalidated when work is enqueued, restored, or releases resources. Free-space queries are delayed until an active reservation or a newly selected first writer makes the value necessary.
- One command-scoped volume-key cache avoids repeating physical-volume identity probes when continuations or related tasks route the same path. Verify files share an exact parent-directory entry, so large flat manifest directories require one probe rather than one probe per file.
- Large ready sets enter a 256-1,024 node routed frontier sampled across async, CPU, and blocking classes. Workers therefore start before the scheduler resolves every manifest path, and queue-wait percentiles no longer include time spent outside the admission queue.
- Multi-target commands use a physical-volume dependency graph instead of barriered waves. Independent successors can start immediately, while one shared compio dispatcher prevents each target from creating another runtime and blocking pool.
- Archive range tables remain sorted when ranges are registered. Coverage and missing-range queries inspect only intersecting volumes under a read lock; local layouts refresh only those touched full files, while remote full volumes are registered when promotion succeeds.
- Archive streams retain the current file, volume, range, and local cursor. Sequential reads inside one segment therefore avoid repeated range-table locks, segment scans, and seeks.
- Archive repair compares candidate groups by uncached byte count without constructing concrete request vectors, then selects the smallest archive transfer that beats the direct download remainder.
- Download timeout environment values are resolved once per process, case-insensitive MD5 checks avoid temporary lowercase strings, and uncached verification avoids constructing artifact-cache keys.

## 8. Manifest-Driven Normal Updates

- Ordinary updates compare the locally committed `game_files` manifest with the target manifest before scheduling destination checks.
- Entries whose normalized path, expected MD5, and expected size are unchanged use a metadata-only existence/size check. They are not re-read solely to prove the same content expectation again.
- New entries and entries whose expected MD5 or size changed retain the strong MD5 destination check and the same verified repair/materialization fallback.
- The optional committed baseline is supplied only for a normal update. If an install change was already pending when update started, the locally stored manifest is not a trusted committed baseline. Manifest-driven recovery uses strong destination checks for every core entry; archive-driven recovery checks the full game-file closure using current-batch artifact proofs where available.
- Explicit `verify` and repair paths remain full integrity audits; this optimization is scoped to normal updates whose old and target canonical manifests agree about an entry.
- The split mirrors the observed YoStar launcher behavior documented in [`API_YOSTAR.md`](API_YOSTAR.md): normal updates trust unchanged manifest identity plus file metadata, while full repair hashes every desired file. Griffr remains stricter for newly produced content by hashing it before atomic commit.

## 9. Per-File Materialization Providers

- Manifest-driven ensure work treats compatible installation roots, full-package archive ranges, and the direct file CDN as providers for the same desired file rather than separate command modes.
- Reuse candidates remain strongly MD5-verified before hardlink/copy commit. If reuse cannot satisfy an entry, the task continues to network materialization.
- Full-package ZIPs are not downloaded as monolithic prerequisites. The existing archive session prepares central-directory metadata lazily, then compares each candidate entry's uncached compressed bytes with the remaining direct-download bytes at network admission.
- The archive provider is selected only when its missing compressed range is smaller than the direct transfer, so exposing full packs to manifest updates cannot force a larger archive download.
- Provider selection shares the command-scoped task pool and range cache; archive cache state is cleaned after the ensure batch unless archive retention is explicitly requested by a separate archive workflow.

## 10. Patch Archives as Group Delivery Candidates

- `Patch` and `Full` are archive package kinds, not update identities. A normal update remains defined by the old and target manifests.
- A compatible official patch can compete as one group-level delivery candidate when no reuse source is available. Compare its declared compressed part bytes with the changed-file direct-transfer upper bound and the declared full-package transfer. The estimate combines game manifests with committed and target resource claims. Resource claims override package claims at the same logical path, which is counted once.
- If the patch does not beat those bounds, the manifest route stays active and its per-file planner may independently choose reuse, ZIP ranges, or direct files.
- For Hypergryph updates, deletion intent comes from the applicable official patch delete_files.txt, not the difference between game manifests. Manifest and full-package delivery read this control entry through the existing archive range DAG before materialization, without selecting the patch payload. When no applicable list exists, extra paths remain. Required outputs, launcher metadata and private state are protected; unresolved file/directory conflicts fail rather than recursively removing unlisted contents. Patch apply retains its existing base-consumer deletion dependencies.
- Explicit `--full-package`, staged predownload application, and archive-only fallback still select an archive package directly because those workflows explicitly require archive semantics.
- This keeps `pre_patch` useful for preloading while avoiding the previous `patch exists => patch pipeline` rule for ordinary updates.

## 11. Manifest-First Fresh Installation

- A normal fresh install no longer chooses a whole installation pipeline based on whether reuse roots were supplied. The target manifest is the desired state and every core game file enters the same materialization planner.
- Reuse/hardlink, compressed full-package ranges, and direct CDN files therefore compete per file even when the user did not provide a reuse source.
- When the destination was known empty before the install marker was created, file tasks start directly at materialization instead of issuing a guaranteed-missing destination hash check. Forced installs into non-empty directories keep the destination verification barrier.
- Materialization returns `ArtifactProof` values for files it committed. The final integrity closure reuses those proofs and hashes only paths that were not already proven, avoiding a second read of freshly written game data.
- `--keep-pack-archives` remains an explicit archive-retention workflow: it uses the full archive DAG because retaining verified complete volumes is itself part of the requested output, independent of reuse availability.
- Install change state records ordinary installs as `manifest`; the obsolete `reuse` install source was removed because reuse is now only a provider.

## 12. Single-Fetch Target Metadata and Parallel Planning

- `GameManifestSnapshot` retains the exact encrypted `game_files` response alongside its normalized parsed entries. The response MD5 is checked once when the snapshot is fetched.
- Launcher metadata commit writes those already-verified encrypted bytes atomically instead of downloading the immutable `game_files` payload again after content verification. `package_files` and `config.ini` still use refreshed delivery URLs, with `config.ini` committed last as the installed-version marker.
- `refresh_delivery` continues to reject a live response whose `(version, file_path, game_files_md5)` release identity differs from the snapshot, so cached manifest bytes cannot be paired with a different release.
- Install planning fetches the target game manifest concurrently with launcher resource-index/VFS planning. Normal update and unfinished-update recovery do the same. These requests describe independent content domains and join before `ContentPlan` construction.
- The optimization removes one redundant metadata request and one serial network-latency barrier without weakening payload verification or the metadata commit order.

## Validation

Validation uses `cargo fmt`, workspace `cargo check`, Clippy with warnings denied,
the Rust test suite, and the repository policy checker. Platform-specific I/O
behavior still requires final Windows verification because IOCP is the primary
runtime path.
