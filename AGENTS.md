# Griffr Agent Instructions

Griffr is in active prerelease development.

Prefer a clean, maintainable design over backward compatibility. Breaking changes are expected when they remove duplication, improve correctness, or simplify the architecture.

Do not add migration, compatibility, or deprecation layers unless the user explicitly requests them.

In prerelease code, remove obsolete models and APIs instead of preserving them beside their replacements.

## Repository Scope

Primary workspace crates:

- `crates/griffr-core`: provider-neutral game/region/channel/catalog value types and small shared primitives.
- `crates/griffr-hypergryph-api`: Hypergryph/Gryphline launcher protocol, targets, crypto, and client.
- `crates/griffr-yostar-api`: YoStar launcher protocol, targets, and client.
- `crates/griffr-runtime`: frontend-neutral filesystem, task DAG, download, install/update/verify, VFS, patch, reuse, and launch execution.
- `crates/griffr-cli`: command parsing, terminal presentation, and CLI-specific orchestration.
- `crates/griffr-gui` / `crates/griffr-gui-macros`: GUI frontend and code generation.

Dependency direction is one-way:

- Provider APIs may depend on `griffr-core`.
- Provider APIs must not depend on each other or on `griffr-runtime`.
- `griffr-runtime` may consume both provider APIs.
- Frontends compose the library crates.
- Shared library crates must not gain terminal- or GUI-specific dependencies.

Reference material:
- `docs/WORDING.md`: controlled project terms and direct naming rules.

- API documentation: `docs/API.md` and `docs/API_*.md`
- Design documentation: `docs/DESIGN.md` and `docs/DESIGN_*.md`
- Reverse-engineering references: `ref/`
- Repository policy checker: `scripts/check_repo.py`

Always obey the closest nested `AGENTS.md` when working inside a subdirectory.

## Working Lifecycle

1. Record actionable work in `docs/TODO.md` when that file is part of the current workflow.
2. Select one coherent change set.
3. Check all producers, users, tests, and public re-exports before you edit an API.
4. Implement the smallest full architectural change, not a partial compatibility layer.
5. Run structural checks and relevant tests.
6. Fix findings rather than weakening checks merely to make the patch pass.
7. Update documentation and `docs/TODO.md` only after successful verification.
8. Package only after the working tree passes the available checks.
9. Re-extract the package and verify the extracted artifact again.

### Milestone delivery (Scientific-Spiral)

Keep experiments local or on branches while feasibility or value is unknown.
Open the first correct authority PR when evidence shows the direction is technically feasible, materially useful for its goal, and has no known blocker likely to overturn it.
Continue validation, cleanup, and review on that PR. PR-ready does not mean the milestone is complete or accepted. Add corrections and evidence as the review continues.
Canonical `main` records accepted milestone conclusions, not every experiment. The maintainer finalizes the accepted tree under the repository's squash-oriented merge policy.

For large refactors, keep every intermediate state internally consistent.

Do not leave old callback APIs and new channel APIs active together unless a short-lived adapter is required to land the migration safely.

## Single Source of Truth

Every domain fact should have one authoritative representation.

- Do not introduce parallel domain structs without a demonstrated semantic difference.
- This rule applies to game, target, server, profile, catalog entry, channel, and installation identity models.
- Derive views and serialization formats from the canonical model.
- Remove obsolete storage keys, serialized keys, configuration objects, and compatibility fields when no longer used.
- Move test-only code or helpers to test scope (`#[cfg(test)]` or test modules).
- Do not keep test-only production code alive with `#[allow(dead_code)]`.
- Do not copy canonical constants into CLI or GUI code. Re-export or consume them from their owning module.
- When two values look similar, find out if they are different concepts before you keep separate types.

## Cross-Crate API Rules

Shared APIs must expose domain semantics, not frontend mechanics.

- `griffr-core`, both provider API crates, and `griffr-runtime` must not depend on `indicatif`, terminal styling, CLI message wording, or GUI toolkit types.
- `griffr-core` must remain below network, archive, patch-engine, and platform-I/O layers.
- Provider API crates must not depend on `griffr-runtime` or on the other provider API crate.
- CLI and future GUI crates own rendering state and presentation policy.
- Avoid exported callback-heavy APIs. In particular, do not expose progress through `Fn`, `FnMut`, or `FnOnce` parameters across crate boundaries.
- Do not expose raw `flume::Sender<ProgressUpdate>` or `flume::Receiver<ProgressUpdate>` types. Use the shared wrapper types.
- Implementation-local synchronous callbacks remain acceptable in crate-private helpers when they are tightly scoped and do not define a cross-crate contract.
- Prefer an explicit options/context struct when a public function accumulates many independent parameters.

## Task-Pool and DAG Rules

1. Use one command-scoped `TaskPoolRunner` per `install`, `update`, or `verify --repair` invocation.
2. `download_vfs_resources` must use the caller's runner; do not create a hidden internal pool.
3. Represent dependent work as one DAG batch where practical, including VFS work through `extra_tasks`.
4. Avoid duplicated runner branches. Build conditional task lists, then run the shared runner once.
5. `verify --repair --relink-reuse` requires an effective reuse source. This can be an explicit `--reuse-from` path or another compatible `--path` in the same batch.
6. `verify --scope core` must preserve the core-only resource scope of `install/update --resources package-only`.
7. Reuse policy:
   - the normal install/update game-file ensure flow and VFS sync use `prefer_reuse = false`;
   - explicit relink mode may use `prefer_reuse = true`.
8. Preserve correctness barriers:
   - archive and game-file ensure finish before dependent verification;
   - do not verify files before their ensure dependencies finish unless those dependencies are represented in the same DAG.
9. Integrate new install/update/verify phases with the shared runner and DAG model by default.
   - If another pool is required, add a code comment that explains why the shared runner cannot be used.
10. Preserve forward-only patch apply barriers:
    - check the archive and save the selected plan before staged files change the install;
    - defer `config.ini` and other finish markers until VFS patch application and cleanup succeed;
    - release a patch base only after its final consumer commits;
    - delete-only paths may be removed early, but planned outputs and still-referenced bases must remain protected.

## Static Analysis Policy

`scripts/check_repo.py` contains only repository-specific checks that the Rust
toolchain does not express. Keep it dependency-free and focused on stable
architecture boundaries:

- layered `griffr-core` / provider API / `griffr-runtime` dependencies and frontend-neutral APIs;
- canonical progress wrappers and lane catalog;
- Dispatcher-only task-pool concurrency;
- explicit blocking filesystem calls inside production async code;
- removed duplicate model names and broad source file names.

Do not add generic Rust syntax, formatting, name resolution, module graph, cfg,
unused-code, style, or compiler diagnostics to the Python checker. Rustfmt,
rustc, Clippy, Cargo, and the Rust test suite are authoritative for those
concerns.

When adding a repository policy rule:

- require a concrete invariant that rustc and Clippy do not already enforce;
- keep the implementation small and deterministic;
- attach a stable diagnostic code;
- add positive and negative cases under `scripts/tests`;
- document the rule in `scripts/README.md`;
- prefer a Rust type, unit test, or compile-time constraint when it can express
  the invariant directly.

The checker must never invoke Cargo or claim to replace compiler-level
validation.

## Verification Commands

Preferred full Rust validation when the toolchain is available:

```powershell
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Run targeted tests while iterating, then run the workspace-level commands before packaging.

Repository policy check and its regression suite:

```powershell
mise run repo-check

# To run individual checks through the locked Pixi Python environment:
pixi run --locked policy
pixi run --locked tests
pixi run --locked compile
```

Also run `ruff check scripts` when Ruff is available. If Cargo or the Rust
toolchain is unavailable, run the repository policy checks and state clearly
that compiler-level validation did not run. Never present the Python checker as
equivalent to a successful Cargo build.

## Functional Verification

Validate affected command flows when touched:

- `install`
- `update`
- `verify`
- `verify --repair`
- `predownload` and resume behavior
- VFS setup/sync
- archive extraction, patch application, and delete manifests
- launch behavior when launch-related code changes

Prefer Windows and PowerShell-native tests because Windows is the primary platform and the runtime is designed around compio/IOCP.

For progress changes, test at least:

- independent lanes do not overwrite one another;
- each lane retains one unit;
- the first visible state is available before the first long item finishes;
- retries do not move byte progress backward;
- no-repair and all-reuse paths stop cleanly;
- receiver closure stops the renderer;
- disabling progress has negligible behavioral impact;
- progress delivery failure does not fail the work;
- durable result history contains no transient samples.

## Packaging

When the user requests a ZIP:

1. Remove build artifacts and transient caches that should not ship, especially Python `__pycache__` and `.pyc` files.
2. Preserve repository-relative paths.
3. Create the archive from the verified working tree.
4. Extract it into a fresh directory.
5. Run `scripts/check_repo.py` and its regression suite against the extracted copy.
6. Run Cargo checks against the extracted copy when the toolchain is available.
7. Report the archive SHA-256.

Do not claim a packaged artifact passed checks that were run only against a different working directory.

## Documentation Expectations

Update design documentation when an architectural contract changes.

In particular, keep the following aligned with code:

- task-pool event and outcome model;
- progress protocol and lane catalog;
- patch run order;
- API/channel configuration;
- checker diagnostic documentation.

Documentation should describe the current design, not preserve a history of obsolete prerelease APIs.

## Review Priorities

When reviewing or modifying code, prioritize in this order:

1. correctness and filesystem safety;
2. single source of truth;
3. task dependency correctness;
4. frontend-neutral crate boundaries;
5. deterministic progress semantics;
6. cancellation, retry, and error behavior;
7. maintainability and testability;
8. performance on the Windows large-file I/O workload;
9. user-facing polish.

Do not trade correctness for a smoother-looking progress bar. Progress is an observation of work, never the source of truth for work state.
