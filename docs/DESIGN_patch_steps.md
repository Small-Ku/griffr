# Patch Steps

This document describes the forward-only patch step implemented in `griffr-runtime`.

---

## 1. Scope & Normalization

A patch archive can contain standard replacements and a VFS payload (`patch.json`, `vfs_files/`, and `delete_files.txt`).

*   **Normalization:** An empty vfs_base_path denotes the install root. It cannot select external asset relocation. Root-relative entries cannot use private state, launcher metadata, or patch control paths. Path fields (`local_path`, `base_file_path`, `patch_path`) normalize to defaults if empty.
*   **Safety:** Paths containing drive prefixes, absolute indicators, or parent directory traversals (`..`) are rejected during deserialization.

---

## 2. Staged Update Metadata

`stage fetch` stores each package set under `.griffr/predownload/<from>-<to>/` and persists `.griffr-predownload.json` alongside the split archive parts:
*   Records game identity, channel, source/target versions, and archive file hashes.
*   Prevents incorrect versions from being applied based on directory names alone.

---

## 3. Archive Check and Patch Plan

Before mutating the installation:
1.  Validates entry paths and checks for duplicates.
2.  Probes final outputs and candidate HDiff bases, then selects one source per deliverable entry. If an entry has no usable source, an update with final verification enabled may delegate its install-relative path to the authoritative ContentPlan. Standalone patch checks and apply without that authority fail for unavailable entries.
3.  Builds a source-directed extraction set containing ordinary top-level files, deferred markers, and only the selected local/HDiff payloads.
4.  Simulates disk space for that selected extraction set, patch output waves, staging, and deletions.
5.  Saves the selected sources to `.griffr/patch/plan.json` before any archive entry changes the installation.
6.  Fails early if free space on the destination volume is insufficient.

Archive updates and recovery use the persisted plan. An extracted manifest uses the same source selector against on-disk payloads and persists its plan before mutation. The command-level `.griffr/state.json` marker wraps this patch plan and keeps the target version visible if the process stops before final integrity and metadata sync.

---

## 4. Forward-Only Patch Flow

Rollbacks are not supported. The patch runs forward:

1.  Write `.griffr/patch/plan.json`.
2.  Extract only selected patch payloads to private staging. Validate selected HDiff headers and their old/new sizes before direct archive commits. Unused alternate diffs and payloads for already-valid outputs are skipped entirely.
3.  Extract manifest-owned ordinary top-level files directly to their destination during an install change; other ordinary files use a temporary path. Verify each file before emitting its proof. In a command-level update, the outer transaction excludes launcher metadata (config.ini, game_files, package_files) from the patch archive and owns their final synchronization. Otherwise deferred markers such as `config.ini` remain private.
4.  Prepare VFS folder/links and move deferred markers to `.griffr/patch/deferred`.
5.  Remove files marked for deletion unless they remain active patch bases.
6.  After extraction completes, the persisted patch plan owns staging until successful cleanup or explicit recovery discard; cancellation of an archive cleanup node cannot remove payloads still needed by independent entries. Apply each patch entry as a DAG node. Local payloads are verified before destination replacement; An HDiff output whose base is a different path may be written directly during an install change when no external work directory is selected and the output is inside the install root. Self-overwriting HDiff entries retain a temporary output so their base remains recoverable; external work directories retain their allocation contract. Every output is verified before reporting completion. Each entry returns an `ArtifactProof`; an already-correct output returns an `Existing` proof without reporting a mutation.
7.  Delete a base file after all of its consumer nodes finish.
8.  Apply remaining deletes and clean the payload staging tree.
9.  Atomically commit deferred markers and remove the private patch plan and deferred data. Run the update resource ensure tasks after the patch finishes so they cannot replace a base that another HDiff still reads. Include delegated paths in the final integrity check; the resource index or target game manifest determines the required content. For a command-level update, launcher metadata remains owned by the outer integrity closure, with config.ini committed last. When a persisted patch is resumed successfully and the target release still matches, proceed to that closure without replaying the archive.

---

When an applicable patch is not selected for payload delivery, the update reads only its official delete list through the archive range DAG. It checks paths against the target ContentPlan before materializing files, retains unlisted paths, and preserves new target descendants on replay. Without an applicable list, no obsolete paths are inferred from the old manifest. The control-only deletion route rejects linked paths instead of following external asset links.

## 5. Entry DAG

To prevent a patch output from overwriting a file that another patch still needs as a base, the runner creates exact entry dependencies:

```text
PreparePatchApply
  |- ApplyPatchEntry A ---\
  |- ApplyPatchEntry B ---+-> ReleasePatchBase X
  `- ApplyPatchEntry C ---> ApplyPatchEntry D (replaces C's base)
                              |
       all entry/base leaves -+-> ApplyPatchDeletes
                              `-> CommitPatchDeferred
                              `-> CleanPatchApply
```

*   A writer depends on consumers of its physical or logical aliases; unrelated entries do not share a wave-wide join.
*   Each entry declares its base and payload reads, output/work writes, and destination mutation path to the scheduler.
*   Path mutation locks reject equal, ancestor, and descendant conflicts while allowing unrelated files to run together.
*   If a dependency cycle is detected, the patch fails before step work begins.
*   A command-local `VerifiedArtifactCache` prevents redundant base checks across entry nodes.
*   Dependency waves remain a derived view for peak-space simulation. All three entry points use exact DAG dependencies.

---

## 6. Staging, Work Directory, and Asset Links

*   **Source-Directed Staging:** Patch archives do not extract the full `vfs_files/` tree. The selected plan determines the exact local and HDiff payload paths needed by the run; all alternatives remain compressed and unfetched when range delivery is used.
*   **Work Directory:** When using `--work-dir`, selected payload staging and HDiff temporary files are created outside the install root. A copy into a destination-local candidate computes its integrity digest before atomic replacement.
*   **External Asset Root:** `--external-asset-root` moves the patch-managed asset tree to an external target and links it into the install. Details are stored in `.griffr-storage.json`. Verification and repair resolve the same physical target.
*   **Codecs:** The supported input is HDIFFSF20 with an empty compression identifier or zstd. Unsupported headers are rejected before ordinary archive commits or recovery preparation mutates installed files. Already-verified outputs need no old payload. All three entry points use the same native decoder; the complete output is verified before commit. No legacy decoder fallback is retained.
*   **Extracted manifests:** The manifest task loads or builds the plan on the CPU lane. HDiff decode slices run on the compio I/O lane with CPU admission. Local payloads stay available to every consumer until staging cleanup.
*   **Decoder ownership:** Each queued decode checkpoint can be consumed once. On reopen the decoder checks the opened base and payload identity, size and modification time, and checks that the private output is the same file at the expected length. An interrupted or failed WorkUnit consumes its in-memory checkpoint. The next recovery run regenerates any entry that has yet to commit from the selected plan. The final decode WorkUnit synchronizes and closes its output before the commit WorkUnit can verify and publish it.
*   **Output space:** The first decode asks the scheduler for the full planned output allocation. On Windows the decoder retains an unregistered handle to keep the allocation across slice closes. When the first eligible writer cannot allocate, it returns the filesystem error and drops the private candidate. A successful allocation query permits later slices to reuse those bytes without a second storage reservation; volume write pressure is still acquired. If allocation cannot be confirmed, later growth remains conservatively reserved. The decode CPU lease covers the blocking allocation call, with shared pool capacity sized for CPU and non-CPU blocking tasks plus fallback headroom. Fresh archive plans estimate the additional allocation peaks for each dependency wave. Manifest-owned direct archive entries do not reserve staging bytes. Independent HDiff outputs credit their old destination only when its observed allocated bytes and link count support that credit; a shared hardlink gets no credit. The estimate is not a filesystem guarantee (snapshots, reflinks and open handles may retain blocks); live scheduler admission and actual allocation remain authoritative. Local patch hardlinks remain atomic, and transaction-owned copy fallbacks write directly when their destination is inside the install root.
*   **Interrupted output cleanup:** Each HDiff output directory carries a synchronized owner marker for its canonical install root. The worker holds an exclusive lock on the marker through decode and commit. Recovery and discard with a saved plan inspect the known destination parents and configured work directory, skip active locks and foreign markers, and remove only the abandoned candidate and its own marker.

---

## 7. Crash Recovery

`get_patch_recovery_state` selects the recovery path at startup:
*   If a complete plan, selected payload set, and deferred marker set exist, the update skips successfully matched files, re-verifies bases, and resumes work.
*   If source-directed extraction stopped before all selected payloads or deferred markers arrived, normal `update` removes only the private staging/plan state and rebuilds it from the current archives. Already committed files remain and are selected as `AlreadyPresent` by the rebuilt plan.
*   The patch is marked done only after staging cleanup and deferred version-marker commits succeed.

---

## 8. File Preallocation Reference

For details on the physical file allocation strategy on Windows (including `FILE_ALLOCATION_INFO` and temporary-file preallocation), refer to [`DESIGN_optimizations.md`](DESIGN_optimizations.md).
