# Task Pool and DAG Design

A frontend-neutral, command-scoped task DAG drives install, update, verify, repair, VFS sync, and staged update apply. The DAG describes ordering; the resource-aware scheduler decides when a ready node may run; `compio::Dispatcher` remains the only run backend.

```text
planner -> TaskGraph -> resource-aware scheduler -> Dispatcher
                                               |-> dispatch()
                                               `-> dispatch_blocking()
```

---

## 1. Graph Model

`TaskGraphBuilder` constructs an append-only static DAG. A node may depend only on nodes already present in the builder, which rejects forward references and makes cycles unrepresentable. Duplicate dependency IDs are collapsed.

```rust
let mut graph = TaskGraph::builder();
let left = graph.add_root(left_task);
let right = graph.add_root(right_task);
let join = graph.add_task(join_task, [left, right])?;
let graph = graph.build_checked()?;
```

A node moves through:

```text
Pending -> Ready -> Running -> Succeeded
                         |-> Failed
                         `-> Ready       (sequential continuation)
Running -> Waiting -> Succeeded / Failed
                   `-> Ready             (fan-in then continuation)
Pending / Ready -> Cancelled
```

`Waiting` means the task body installed a real dynamic subgraph. The original node waits for every terminal leaf. It then either finishes or resumes with a new task payload on the same node. Linear phase changes, retries, and fallbacks use `Running -> Ready` directly and do not allocate child nodes.

The graph describes task execution rather than content ownership. Planners save durable `ArtifactClaim` records in the `ContentPlan` before moving target paths into archive, repair, or VFS subgraphs. Final integrity evaluates these claims instead of remaining task vectors, preventing ownership regressions when tasks complete early.

The graph natively supports:

- fan-out: several nodes depend on one predecessor;
- fan-in: one node depends on several predecessors;
- dynamic expansion after a manifest, local hash, or archive inspection is known;
- descendant-only cancellation after failure;
- final graph metrics and per-node state inspection.

---

## 2. Dynamic Expansion

Task runners return one `TaskRun` value:

```text
Succeeded
Failed { reason, report }
Cancelled
Continue(Task)
Expand(GraphExpansion)
ExpandThen { expansion, next }
```

`Continue` replaces the current node payload and puts the same node back in the continuation queue. It is used for download preparation, retry, verification fallback, archive discovery phases, and other one-to-one state changes. The node ID, dependencies, waiters, and unresolved count stay unchanged.

`GraphExpansion` is append-only and locally acyclic. The coordinator remaps local node IDs into the command graph and attaches the producer to all terminal leaves. Plain `Expand` finishes the producer after those leaves. `ExpandThen` resumes the producer with `next`, so a `one node -> parallel work -> one node` shape does not need an extra join node.

Stable dependency tokens let a later expansion depend on a node installed by an earlier expansion. Archive volume tasks use this to expose verified byte ranges to central-directory, control-file, extraction-shard, and cleanup nodes without putting all work in the first graph.

Dynamic nodes are now reserved for work that is truly parallel or has external token dependencies:

- reuse probing fans out across source volumes;
- archive planning creates patch probes, range fetches, extraction shards, retention work, and a final archive node;
- patch apply creates an entry DAG with base-consumer ordering;
- cleanup waits for package-part tokens installed by earlier expansions.

Policy choices are resolved before adding work. Mutually exclusive alternatives are not represented as AND dependencies. For example, a matching reuse source creates only the chosen reuse branch; failed reuse continues the same repair node with the next choice.

---

## 3. Scheduling Model

One coordinator owns graph state, ready queues, admission state, progress reduction, outcomes, and metrics. It does not run task bodies and does not create class-specific worker loops.

```text
resource-aware coordinator
|- activate graph nodes whose dependency count reached zero
|- acquire network / CPU / blocking / extract / volume / path permits
|- Dispatcher::dispatch()          async HTTP, compio file I/O, reuse copy, and delete manifests
|- Dispatcher::dispatch_blocking() MD5, ZIP, HDIFF, and filesystem tasks without async APIs
`- receive TaskFinish
   |- release every acquired permit
   |- update metrics
   |- apply terminal, continuation, or expansion results to the graph
   `- enqueue newly ready nodes
```

The coordinator caches admission data for one dispatch wave instead of rebuilding queue depths, writer reservations, reuse backlog, and free-space state before every selected node. The cache is updated as nodes leave the queue, expires when the next writer reservation becomes due, and is invalidated by queue or active-resource changes. Physical volume identities are also cached for the command so repeated continuations do not repeat volume probes for the same path.

Every ready task is assigned one `ResourceRequest`:

```rust
struct ResourceRequest {
    run: RunClass, // AsyncIo, Cpu, or Blocking
    network: Option<NetworkClass>,
    read_volumes: Vec<VolumeId>,
    write_volumes: Vec<VolumeId>,
    metadata_volumes: Vec<VolumeId>,
    extract: bool,
    mutation_paths: Vec<PathId>,
    storage_reservations: Vec<(VolumeId, Path, Bytes)>,
    service_estimate: ServiceEstimate,
    priority_cost: u64,
    reuse_probe: bool,
    reuse_commit: bool,
}
```

Dependency readiness and resource admission are deliberately separate. A node runs only when both are satisfied. `network_slots`, `cpu_slots`, and `blocking_slots` are admission limits, not custom thread counts.

Async transfers, hardlink commits, verified reuse copies, and delete-manifest namespace actions run on Dispatcher runtimes. Async dispatch moves the scheduled node directly into the runtime closure; only blocking dispatch keeps a recoverable shared slot because a full blocking pool may reject submission. CPU and blocking work uses the Dispatcher's bounded blocking pool. A transient blocking-pool rejection restores the same graph node to the queue without losing its resource or dependency identity.

HTTP transfers use a bounded receive/write pipeline. Small body chunks are coalesced into 1 MiB batches, at most two completed batches wait for disk, and progress is emitted from completed writes rather than received bytes. This overlaps network receive, digest calculation, and storage I/O while preserving bounded memory and durable resume semantics.

---

## 4. Ready-Queue Priority and Fairness

Root nodes enter a bounded ready frontier before the admission queue. The frontier scales with command capacity and remains between 256 and 1,024 routed nodes, so a large manifest starts workers without first resolving every path. Unrouted nodes retain graph-ready state in a lightweight backlog. The backlog samples async I/O, CPU, and blocking classes round-robin, preventing one large root class from hiding otherwise usable capacity.

Requeued nodes and nodes created by dynamic expansion enter the continuation side of the backlog. Continuations route before bulk roots; once routed, the scheduler admits up to four continuations before forcing a bulk admission when bulk work is runnable. This keeps retries and dependency-unblocking work near the critical path without starving a large first scan.

`DagHint` distinguishes root, static dependency, dynamic expansion, and continuation origins. Depth and local rank are descriptive graph facts; they do not override feasibility or the existing queue ordering. Dynamic expansions and continuations use the continuation lane, while roots and static dependencies use the bulk lane.

Within one priority class, selection considers:

1. five-second age buckets;
2. physical-volume backlog;
3. waiting-writer reservation;
4. metadata rank;
5. the priority cost scalar used by the scheduler;
6. original queue order.

`ServiceEstimate` is measurement data, not a scheduling key in M1. Its CPU field is an abstract relative cost; network/read/write fields are physical bytes; metadata is a coarse operation count. The separate `priority_cost` preserves current ordering semantics without pretending the scalar is always a byte quantity.

General, archive, VFS, and archive-background network tasks receive weighted opportunities in a `4:2:1:1` cycle, while unused capacity remains borrowable.

A new HDiff decoder requires a retained decoder slot in the same global admission transaction as its execution resources. A continuation that already owns a slot requests only its execution resources. The global authority registers a denied bundle for wakeup and counts it for FIFO fairness only while the whole bundle fits. Both traced and untraced probes use this decision, and releasing the final retention owner advances the global wakeup generation.

---

## 5. Physical-Volume Admission

Reads, writes, and metadata steps are keyed by stable physical-volume identity. Verify routing caches that identity by exact parent directory, preserving directory mount-point boundaries while avoiding one Windows volume probe per sibling file. Windows resolver buffers scale with the actual mount-path prefix instead of allocating two 32K UTF-16 buffers per miss. A `VolumeIoPolicy` controls:

- `read_limit`, `write_limit`, and `metadata_limit`;
- `streaming_pressure_limit`;
- `streaming_mode`: `Mixed` or `Exclusive`.

Install-root mutation additionally uses path permits, so commit, patch, delete, hardlink, and cleanup tasks cannot mutate the same target concurrently.

Known-size writers also declare their peak additional allocation per physical volume. The first writer on a volume is always admitted: its own allocation or write operation is authoritative, including `FILE_ALLOCATION_INFO` preallocation on Windows. The scheduler never recreates an install-wide size estimate. While that writer is active, later writers are admitted only when the current free space can cover the active reservation plus the new task's declared peak. If the platform cannot provide a live free-space value, admission fails open and the writer's normal allocation/write error remains authoritative. This prevents several large outputs from starting against the same free bytes while allowing verify, delete, base release, and metadata-only work to proceed.

Reservations cover download remainders, range-cache files, reuse copies, extraction outputs, retained archive parts, patch preparation relocation, cross-volume commits, and local/HDiff patch outputs. Composite tasks declare the total output that can coexist during that task. Reservations are released when the task finishes; persistent output usage is observed through the next live free-space query. The queue takes one free-space snapshot per relevant volume for each scheduling pass, rather than querying once per candidate task.

The graph does not encode these capacity constraints as edges. Doing so would make the graph machine-specific and would serialize work unnecessarily. The graph expresses correctness ordering; admission expresses current hardware capacity.

The native HDiff path claims the full output at its first decode admission and
asks the filesystem to allocate it before writing. Windows keeps that
allocation with a separate unregistered handle while slices reopen their
compio handles. The runner-local snapshot still governs scheduling pressure,
and independent runner groups see the allocation through the filesystem.
When a coordinator abandons a batch, it clears its waiter claims. Workers
still own their execution leases until they finish or are dropped, and late
worker events remain isolated to the departed batch.

---

## 6. Download, Verify, Repair, and Reuse DAGs

Download preparation and transfer use one canonical task payload:

```text
Download { resume: None }
|- full and valid ------------------------------> success
|- resumable -> Download { resume: Some(state) } ---> transfer
`- preparation failure and retry -> Download { resume: None, retry_count + 1 }
```

A transfer failure expands another `Download { resume: None }` node until the shared retry budget is exhausted. The scheduler selects CPU preparation or async I/O from `resume.is_some()`; no transfer-only task variant or runner input wrapper duplicates the payload.

Normal repair and explicit relink use conditional subgraphs:

```text
normal repair
Verify destination
|- valid -> success
`- invalid -> RepairFile

explicit relink
RepairFile
|- verified source -> ReuseFile
|                    |- hardlink success -> success
|                    |- hardlink failure -> copy fallback
|                    `- reuse failure -> another RepairFile
`- no source -> Verify destination -> optional Download
```

Reuse candidates are grouped by physical volume. Probes run as parallel DAG roots; the winning probe expands the selected commit node. Both hardlink and copy commits use the async runner; copy commits stream with positional `compio::fs::File` I/O while verifying MD5 inline. The enclosing repair node waits for all probe terminals and the selected commit chain. Failed candidates do not release an unrelated download branch prematurely.

Integrity repair can also use the current full-package archive without adding a global verify barrier or a second download state machine:

```text
Verify file
|- valid -> success
`- invalid -> RepairFile
             |- first failure expands the existing archive metadata DAG
             |    DiscoverArchiveDirectory
             |      -> FetchArchiveRange as required
             |      -> InspectArchiveIndex
             |- reuse probe may still win
             `- Download { resume: None, archive_repair: Some(session) }
                  -> Download { resume: Some(state), archive_repair: Some(session) }
                     |- index not ready -> start individual transfer now
                     |- exact missing archive bytes >= remaining direct bytes -> individual transfer
                     `- smaller exact archive bytes -> FetchArchiveRepairFile
                                                    -> ExtractArchiveRepairFile
                                                    -> final MD5 verify + commit
```

The first failed `RepairFile` claims metadata preparation once and expands the normal `DiscoverArchiveDirectory -> FetchArchiveRange -> InspectArchiveIndex` chain for each package group. A clean verification run therefore creates no archive task and makes no archive HTTP request. The canonical `Download` variant still owns both CPU-only resume preparation and the admitted async transfer; its optional repair session is only routing context. Source choice occurs after the prepared `Download` receives a direct network slot. If the index is not ready, the individual transfer starts inside that same task and is never cancelled or reassigned. Only downloads still waiting for admission can use metadata that became ready later. Explicit relink mode delays metadata discovery until destination verification also fails.

Archive repair is deliberately simple in this phase: it uses the archive only when the currently missing exact entry bytes are strictly smaller than the prepared individual download remainder. It unions only overlapping or exactly adjacent ranges and never downloads a gap merely to reduce the request count. Repair ranges use an isolated ephemeral cache below the package identity, so cleanup cannot remove install or update resume data. Archive metadata failure, range failure, extraction failure, or final verification failure continues the same graph node through the individual-file fallback. Range download and per-entry extraction are separate continuation tasks, so one ready entry can decompress while other archive ranges are still downloading.

### Batch Execution and Peer Reuse

- **Batch Execution**: `update` and `verify` build a dependency graph over target and reuse-source physical volumes. Targets that share any volume retain input-order serialization; unrelated targets start as soon as their own predecessors finish instead of waiting for a wave-wide barrier.
- **Shared Runtime**: Concurrent targets use independent schedulers and event channels over one command-scoped compio `Dispatcher` and one correctly sized blocking pool. This prevents `--jobs` from multiplying runtime threads.
- **Shared Scalar Capacity**: `TaskPoolRunnerGroup` owns one command-wide global capacity authority for CPU, blocking, network, extraction, and reuse-probe admission. Runner-local scalar limits are not statically divided by target count: an idle runner strands no scalar capacity, while aggregate admission can never exceed the command-wide hard limit. Per-volume limits remain runner-local because the outer volume-dependency graph serializes targets that name the same physical volume. Global waiter ordering only protects an older overlapping request once its complete scalar demand is feasible; it does not reserve partial resources for a multi-resource request.
- **Reuse Provenance**: Selected same-game targets act as automatic peer sources for later batch targets. Explicit `--reuse-from` enables manifest-driven updates without archive extraction. Automatic peers bypass archives only when target-version matched; otherwise, they serve as VFS/repair sources.
- **Candidate Validation**: Reused files are verified against the target manifest's size and MD5 before commit. Cross-game reuse is rejected.
- **Hardlink Safety**: Hardlink reuse uses atomic replacement to maintain copy-on-write isolation for Griffr mutations. `--force-copy` forces copy fallback.
- **Manifest Cleanup**: File ensure removes only verified old-manifest files blocking target transitions or remaining obsolete post-ensure. Modified files, unowned content, symlinks, and junctions are retained. Cleanup paths are canonicalized inside the install root.

---

## 7. Lazy Range Archive DAG

Remote install/update and retained local predownload archives now share one entry task. `ArchiveSource` selects only the backing layout; all later discovery, planning, extraction, retention, and commit code is common.

```text
OpenArchive(Remote | Local)
  -> DiscoverArchiveDirectory
     -> [missing range fetches]
     -> InspectArchiveIndex
     -> [control range fetches]
     -> ReadArchiveControls + plan extraction

  -> plan extraction:
     |- patch probes / relocation measurement
     |- extraction-critical range fetches
     `- SavePatchPlan when required

  -> ordinary full archive:
       ExtractArchiveShard * N
         -> ordinary entry temp file
         -> ZIP CRC + size/MD5 verification
         -> atomic destination replace immediately
       ExtractArchiveShard(control) -> private staging only
       [RetainArchiveVolume(N) after each volume's last reader]
       -> FinishArchive (commit deferred controls only)
       -> VFS/delete follow-up
       -> CleanupArchive

  -> patch archive:
       ExtractArchiveShard * N -> staged patch/control payloads
       [RetainArchiveVolume(N) after each volume's last reader]
       -> FinishArchive
       -> persisted patch entry DAG
       -> CleanupArchive
```

Square-bracket steps are optional. A missing-range fetch group uses `ExpandThen`: the current discovery or retention node waits for the fetch roots and then resumes itself. It does not add a separate planning, saver, ready-barrier, or finish child.

The structural node reduction, excluding actual transfer and extraction work, is:

- every linear `then` transition adds zero nodes instead of one;
- full-volume retention uses `N` nodes instead of `2N + 1` (`fill`, `save`, and one global ready barrier);
- ordinary full archives add no commit-batch nodes: the extraction shard is already the verified writer, and `FinishArchive` only joins the finished shards/retention nodes before follow-up;
- the zero-shard and nonzero-shard planners use the same retention/finish builder.

`MultiVolumeLayout` maps one logical ZIP address space onto remote package volumes, retained local parts, and small cached range files. `MultiVolumeStream` implements `Read + Seek` over whichever backing segment contains the requested offset. The same EOCD, ZIP64, central-directory, and extraction code therefore serves retained local archives, production HTTP Range installs, and the ignored official sample test.

Range downloads are exact and resumable:

- Every request requires HTTP `206 Partial Content`;
- Partial ranges are cached as `*.range.part`;
- Retries resume from the existing partial length and request only the missing suffix;
- Finished segments are renamed atomically to `*.range`;
- Only overlapping or exactly adjacent requests are unioned; entry gaps are never downloaded as overfetch;
- Cache directory keys include package sizes and MD5s to prevent stale range reuse.

The directory planner first reads only the final EOCD search window. ZIP64 locator or end-record dependencies dynamically add preceding ranges. Central-directory parsing then derives a conservative source range for each entry—from its local header to the next local header or central directory—so encryption headers, data descriptors, and alignment padding remain available without exposing ZIP codec details to the scheduler.

Extraction shards preserve release frontiers and carry explicit entry lists. The planner targets two ready shards per extraction slot, then balances contiguous entries by estimated work: compressed source bytes, uncompressed hash/write bytes, compression-method CPU weight, and per-entry metadata cost. The 256 MiB compressed-source ceiling remains, a 512-entry cap bounds small-file batches, and a single ZIP entry is never split. Hard frontier/range/entry limits may therefore create more shards than the target. The scheduler uses the same estimated cost for CPU ordering. Shards coalesce range requests internally and depend directly on their missing fetch nodes, allowing extraction to overlap with downloading without collapsing adjacent shards into full-volume requests.

```text
Fetch range 001:A ----|
Fetch range 002:B ----+-> Extract shard A -> verify/commit entries --|
                                                               |
Fetch range 017:C ------> Extract shard B -> verify/commit entries --+-> FinishArchive
                                                               |
Fetch range 038:D ----|                                        |
Fetch range 039:E ----+-> Extract shard C -> verify/commit entries --|
```

Within an active install change, full-package entries with a target manifest expectation extract directly to their final paths and verify size and MD5 before emitting a proof. Entries without an expectation and nontransactional extraction retain temporary storage and atomic replacement. Controls such as `delete_files.txt` extract to private staging; `FinishArchive` commits controls after all payload shards succeed, removes private staging, and releases archive resources.

Full packages use a path-ownership set: paths assigned to VFS or launcher metadata tasks are omitted from the extraction plan so VFS or metadata tasks remain sole writers. Launcher metadata (`config.ini`, `game_files`, `package_files`) syncs only after final game-file verification, with `config.ini` committed last. Patch packages cannot omit entries; overlapping VFS tasks depend on patch archive roots.

### Final-file outcomes

All file writers use artifact commit helpers in `runtime/task_pool/fs_ops/artifact.rs`:

- `commit_observed_artifact`: Inline writers pass write-time digests without re-reading source files.
- `commit_verified_artifact`: Staged payloads and HDiff outputs validate private sources before replacement and validate final paths after cross-volume copies.
- `TaskOutcome::Committed { proof }`: Carries `ArtifactProof` for written files. `TaskOutcome::Verified` is for read-only checks.

Final integrity passes use `ArtifactProof` to skip re-verifying unmodified target files.

Mutation barriers remain strict:

1. Parse patch and delete controls before extraction starts;
2. Run patch base MD5 probes and size checks in parallel with range fetches;
3. `SavePatchPlan` joins probes and runs before patch extraction shards;
4. Extraction shards own target paths to prevent concurrent writes;
5. Files replace target destinations only after size and MD5 verification succeeds;
6. Every shard finishes before archive finish and follow-up work;
7. Ephemeral retention releases range data after dependent shards finish;
8. Full-volume retention gives each volume a `RetainArchiveVolume(N)` node after its last extraction shard;
9. Volume retention nodes fetch missing ranges, verify package MD5, and promote `.zip.NNN` files;
10. Limit physical volume retention writes to one per volume at a time;
11. `FinishArchive` waits for all shards and volume retention nodes before publishing controls;
12. Run VFS/delete follow-up downstream of `FinishArchive`, syncing launcher metadata after game-file verification and committing `config.ini` last.

`ArchiveRetention` is the single policy switch across full-volume and range downloads:

- `Ephemeral`: Streams required ranges, releases them by shard lifetime, and cleans up residual archive data after commit.
- `KeepFullVolumes`: Retains range data until each volume's last reader finishes, fills that volume's gaps, verifies its package MD5, preserves the `.zip.NNN` file, and releases its cache independently.
- Predownload apply uses the same retention policy for local volumes.

Gap filling starts after the last extraction shard for that volume. Its network class is lower priority than extraction-critical ranges, and volume saving is limited to one writer per physical volume.

### Official archive format check

Synthetic tests cover raw byte splits, independent ZIP parts, split central directories, range-local extraction, spanned metadata rejection, and MD5 validation.

An ignored integration test checks the production remote source against the official Endfield package:

```powershell
cargo test -p griffr-runtime check_official_archive_sample -- --ignored --nocapture
```

It has no custom environment variables. It:

- Queries the launcher API;
- Caches ranges under `target/griffr-test-samples/archive-range-sample/<version>-<payload-id>`;
- Downloads EOCD tails, ZIP64/end records, central directories, and a bounded set of entry ranges;
- Fails if multiple volume boundaries expose standalone EOCD records;
- Compares central-directory paths with the decrypted `game_files` manifest;
- Extracts sampled entries via `MultiVolumeLayout` and `MultiVolumeExtractor`;
- Verifies output size and MD5 against the official manifest.

The ignored test checks for format changes without adding runtime support for independent or PKZIP-spanned archives.

---

## 8. Failure and Cancellation

Each dispatched node produces exactly one result. Only the coordinator releases resource permits.

On failure:

- the node becomes `Failed`;
- its not-yet-running descendants become `Cancelled`;
- independent branches remain runnable;
- a dynamic parent waiting on the failed terminal becomes `Failed`;
- only failures with `report = true` create `WorkerEvent::Outcome(TaskOutcome::Failed { ... })`.

The Dispatcher boundary wraps task runs with `catch_unwind`. A panic becomes a reported node failure. The coordinator discards stale queued entries for cancelled nodes and releases their acquired permits immediately.

Cross-expansion token dependencies are checked before graph mutation. A child cannot depend on its expanding parent, a static descendant of that parent, or a dynamic ancestor that is waiting on it; those references are rejected as cycles instead of surfacing later as an admission deadlock.

The coordinator reports an admission deadlock when unresolved graph nodes remain but there is neither runnable/in-flight work nor a transiently full Dispatcher blocking pool. On early return or unwinding, the coordinator drops its finish sender and drains outstanding worker completions before returning to the command. This retains the installation write lock through dispatched work and releases completion-owned capacity leases.

---

## 9. Progress and Metrics

`WorkerEvent` is the frontend-neutral stream with exactly three forms:

- `Progress { phase, path, finished, total, reset }` for transient counters;
- `Retried { path, reason }` for retry notices;
- `Outcome(TaskOutcome)` for durable scheduler results.

Terminal facts are defined only in `TaskOutcome`; they are not mirrored as separate `WorkerEvent` variants. DAG state is not encoded as renderer-specific callbacks.

`TaskPoolMetrics` contains scheduler timing and a `TaskGraphSummary`:

- total, pending, ready, running, waiting, succeeded, failed, and cancelled nodes;
- dynamic expansion count;
- finished dispatch count;
- queue-wait p50 and p95 for work already routed into admission;
- task-duration p50 and p95;
- initial graph activation, initial routing, and first-task-start latency;
- ready-frontier limit, peak unrouted backlog, and volume-key cache hit/miss counts;
- per-volume read/write/metadata counts, typed estimated read/write service bytes, and service time.

When `TaskPoolConfig::scheduler_trace` is enabled, the same run also returns a versioned `SchedulerTrace`. The default remains disabled. Trace events cover node creation/readiness/routing/admission/start/finish, every observed candidate probe and blocker set, selected candidate index/lookahead state, and snapshots of the existing `ResourceState` after acquire/release. Routed events serialize the resource vector materialized at the bounded ready frontier; no trace-heavy state is stored permanently in DAG nodes. The trace can be serialized as versioned JSON, parsed with schema validation, re-aggregated into scheduler metrics, and paired into per-attempt service-estimate/runtime samples.

`run_tasks*` remains a convenience wrapper that turns a vector into independent root nodes. Callers that need explicit ordering use `TaskGraphBuilder` and `run_task_graph*` or `TaskPoolRunner::run_graph`.

---

## 10. Granularity and Boundaries

DAG nodes represent meaningful restartable work:

- one archive volume;
- one file check, repair, or write;
- one extraction shard;
- one archive finish node or manifest mutation.

Network chunks, read buffers, and individual hashing blocks are intentionally not nodes. Fine-grained byte processing stays inside one runner to avoid millions of scheduler entries.

Patch apply ordering and recovery are documented in [`DESIGN_patch_steps.md`](DESIGN_patch_steps.md). File allocation and Windows storage strategy are documented in [`DESIGN_optimizations.md`](DESIGN_optimizations.md).

## Durable workload capture and replay

The optional scheduler trace output records schema-versioned NDJSON with run and node identities, explicit dependency edges, WorkUnit phases and continuation generations, resource demand, admission and completion events, and service quantities with observed, estimated, or unknown provenance. Scalar and batched verification record actual storage bytes read. Path and volume identities are interned into opaque identifiers before records reach the bounded writer queue; payload bytes and original path components are not included.

Strict capture waits for space in the bounded queue; loss-aware capture records dropped events and cannot provide replay authority if records were lost. Incomplete captures, invalid dependency or lifecycle references, and dangling decoder retention are rejected for replay. A rejected dispatch is not a started attempt: admission and decoder retention are restored before retry. Compact schema 5 retains the validated workload semantics, including decoder slot acquisition and release and observed batch service evidence.

Replay advances virtual time through readiness, current-policy selection, complete feasibility, atomic admission and observed service durations. Batch selection reserves resource demand as each member is selected. Replay summaries are deterministic for the same compact input and configuration. Replay is structural evidence, not a calibrated prediction of throughput under different capacity, devices, caching, or concurrent runners. It does not implement adaptive capacity or change the production ordering policy.

Use `--scheduler-trace-out <trace.ndjson>` on a normal install, update, or verify command to request strict capture. Update and verify capture are restricted to one target and one job. Capture records the resolved Git source tree; subsequent scheduler runs use separate sibling trace files.
