# Launcher Frontend Design & Reference Spec

The Freya desktop launcher (`crates/griffr-gui`) is a self-contained product frontend. It calls `griffr-runtime` and the provider API crates **in-process** for local install identity, launch preflight, remote version queries, background/icon caching, official news, update preview/update/recovery, verify/repair, and game launch. It never locates or spawns a sibling `griffr` executable for inspection, info, media, news, or game actions; only an explicit user-triggered game launch starts the game process itself. On Windows a user can also open a public announcement in the system browser. No proprietary HTML, CSS, JavaScript, or game artwork is copied or bundled.

## 1. Provenance & Evidence Scope

| Item | Value |
| --- | --- |
| Reference client | Installed local GRYPHLINK Launcher `1.7.4` (read-only static inspection) |
| Web UI bundle metadata | `version.json`: version `0.2.16`, env `prod`, region `sg` |
| Inspected files | `res/web/index.html`, `res/web/index.9b8991.css`, `res/web/index.5f36e0.js`, `res/web/version.json`, `res/web/assets/imgs/pattern3.d6cc4b.png` (405×100 px) |
| Evidence boundary | Static layout tokens, CSS variables, geometry classes, and interaction structure only. No runtime injection, no account/session/credential data, no network traffic capture, no screenshots committed. |
| Authority split | **Reference-proven** values come directly from measured tokens in the bundle above. **Griffr design choices** adapt those patterns to a resizable native Winit/Freya desktop launcher without account/store/social chrome. |

## 2. Measured Visual Architecture

### 2.1 Color, Material & Elevation Tokens

| Token | Reference-proven value | Freya mapping (`view.rs`) |
| --- | --- | --- |
| Dark surface base | `#18171A` (`rgb(24, 23, 26)`) | `(24, 23, 26)` |
| Game rail surface | `rgba(24, 23, 26, 0.90)` | `(24, 23, 26, 230)` |
| Floating popover / status surface | `rgba(24, 23, 26, 0.90)` / `0.78`, `backdrop-filter: blur(6px)` | `(24, 23, 26, 200..230)` + `backdrop_blur(6.)` |
| Header control surface | `rgba(24, 23, 26, 0.95)`, hover overlays `rgba(255, 255, 255, 0.15)` | `(24, 23, 26, 242)`, hover `(58, 60, 64)` |
| Modal surface | `#18171A`, `backdrop-filter: blur(6px)` | `(24, 23, 26, 246)` |
| Hairline border | `0.5px` or `1px` `rgba(255, 255, 255, 0.10)` | `Border::new().width(0.5 / 1.).fill((255, 255, 255, 26)).alignment(BorderAlignment::Inner)` |
| Endfield primary / hover / pressed | `#FDFC00` / `#FEFD4D` / `#E4E300` | `(253, 252, 0)` / `(254, 253, 77)` / `(228, 227, 0)` |
| Arknights primary / hover / pressed | `#22BBFF` / `#38C2FF` / `#1FA8E5` | `(34, 187, 255)` / `(56, 194, 255)` / `(31, 168, 229)` |
| Disabled primary | `#A0A0A0` | `(160, 160, 160)` |
| Text on primary | `#18171A` (CTA span) / `#000000` (CSS var) | `(24, 23, 26)` |
| Surface shadow (cards/popovers) | `0 2px 8px rgba(0, 0, 0, 0.65)` | `(0., 2., 8., 0., (0, 0, 0, 166))` |
| Surface shadow (rail) | `0 2px 8px rgba(0, 0, 0, 0.45)` | `(0., 2., 8., 0., (0, 0, 0, 115))` |
| Surface shadow (header icons / game icons) | `0 2px 6px rgba(0, 0, 0, 0.55)` | `(0., 2., 6., 0., (0, 0, 0, 140))` |
| Surface shadow (primary CTA) | `0 3px 10px rgba(0, 0, 0, 0.55)` | `(0., 3., 10., 0., (0, 0, 0, 140))` |

*Design choice*: A subtle bottom vertical gradient scrim (`transparent` -> `rgba(24, 23, 26, 0.52)`) preserves contrast for translucent floating controls over bright artwork **without** adding a giant opaque bottom panel.

### 2.2 Typography Scale (Reference-Proven)

| Role | Size / Line height | Weight |
| --- | --- | --- |
| Primary CTA label | `16px` | `700` (Bold) |
| Modal / section header | `18px–24px` | `700` (Bold) |
| Status / popover title | `14px–17px` | `500–700` |
| Header login / popover item | `13px` / `18px` | `400` |
| Caption / secondary metadata | `12px` / `18px` | `400` |
| Micro badge / compact label | `10px–11px` | `400–700` |

*Design choice*: Traditional Chinese UI labels with technical English identifiers where canonical (e.g., `F2`, `F5`, `Esc`, `GiB`/`MiB`, `GRIFFR`).

### 2.3 Shell Layout, Spacing & Alignment

- **Default viewport**: `1164×648` logical px (near `16:9`/`5:3` art ratio), resizable down to `820×620` min. *(Design choice: reference Qt window is non-resizable; Griffr adds OS resize handles when restored.)*
- **Outer shell**: `9px` padding, `10px` gap between persistent left rail and rounded artwork viewport (`corner_radius: 16px`, `Overflow::Clip`).
- **Left game rail** (reference-proven):
  - Width `88px`, full height, `py 20px`, `bg rgba(24, 23, 26, 0.90)`, `1px` hairline border `rgba(255, 255, 255, 0.10)`, `rounded-[18px]`, shadow `0 2px 8px rgba(0, 0, 0, 0.45)`.
  - Game icon tile: `48×48` inner image (`rounded-[8px]`, `0.5px` border `rgba(255, 255, 255, 0.10)`, shadow `0 2px 6px rgba(0, 0, 0, 0.55)`) inside `58×58` frame (`padding 3px`, `rounded-[12px]`, `2px` border).
  - Rail states (reference-proven): idle border transparent; hover border `rgba(255, 255, 255, 0.35)` + scale `1.08`; active border `rgba(255, 255, 255, 0.75)`; pressed scale `0.97`. *(Griffr maps active/hover border directly in Freya without heavy solid white fill.)*
  - Bottom all-games button: `52×52`, `rounded-[8px]`, `2px` border (`rgba(255, 255, 255, 0.75)` when library modal is open, transparent idle), 2×2 vector grid icon.
- **Full-bleed artwork viewport**:
  - Single image fills 100% of the stage with `object-cover` (`ImageCover::Center`, `AspectRatio::Max`). Narrower windows crop edges while preserving center composition.
  - Unavailable media falls back to a calm game-tinted gradient plus clean typographic fallback (never blank black).
  - Reference `switch-bar` (top center hover control for static/dynamic **video** artwork toggle — verified in `index.5f36e0.js` `gy.DYNAMIC`/`gy.STATIC` handler, not a region switch) and `right-sidebar-container` (third-party social/survey links) are **intentionally omitted** in Griffr.
- **Top-right header & window controls** (reference-proven geometry, adapted for resizable window):
  - Buttons are `40×40` circular (`rounded-full`), `bg rgba(24, 23, 26, 0.95)`, `0.5px` border `rgba(255, 255, 255, 0.10)`, shadow `0 2px 6px rgba(0, 0, 0, 0.55)`, `gap 12px`, `inset 16px` from top-right edge.
  - Order left-to-right: Settings (`F2`), Minimize, Maximize/Restore, Close.
  - *Design choice*: Official launcher omits Maximize; Griffr exposes native Maximize/Restore via `chrome.rs` shared metrics so Winit `WM_NCHITTEST` (`HTMAXBUTTON`) and Freya drawing stay locked to the exact same logical coordinates.
  - Account login pill / top-up center / message center are intentionally omitted (no Griffr account layer).
- **Bottom footer & CTA cluster** (reference-proven):
  - Reference footer insets: `pl-10` (`40px`), `pr-[60px]`, `pb-10` (`40px`). *(Griffr scales slightly tighter at `bottom: 30px, left: 30px, right: 34px` to preserve zero-overlap at the `820px` minimum width.)*
  - Bottom-left footer stack (reference placement: `banner-announcement-container` on the left of the footer):
    - **Official news card** (`146px` high, `left_width` wide, `rounded-[16px]`, `0.5px` border `rgba(255,255,255,0.10)`, shadow `0 2px 8px rgba(0,0,0,0.65)`, `bg rgba(24,23,26,0.90)`): authentic Hypergryph/Gryphline media API `get_media` announcement tabs and items (fetched via `griffr_runtime::fetch_news`, never invented). Tab headers (`13px` bold, active accent pill) switch among the first 3 non-empty tabs; up to 3 rows show `13px` title + right-aligned `11px` `YYYY-MM-DD` date. Explicit `Loading`, `Unavailable` (with error summary), `Empty`, and `Idle` states are rendered. Clicking a row opens it in the default browser via `ShellExecuteW("open", ...)` **only** if `safe_external_url` re-validates `https:` with no embedded credentials and the API item does not require an account token (`need_token == false`); non-HTTPS, credentialed, `javascript:`/`file:` and token-bound URLs are never made clickable.
    - **Status & channel card** (directly below the news card with `8px` spacing, anchored `bottom: 30, left: 30`): translucent `#18171A`, `backdrop_blur(6.)`, `rounded-[16px]`, `0.5px` hairline, authoritative install identity, channel/install picker, status summary, and live progress lanes. Total left stack height stays below the artwork title and never overlaps the bottom-right CTA at the `820px` minimum width (`30 + 365 + 8 + 310 + 34 = 747 < 820`).
  - **Bottom-right CTA & adjacent game settings button** (reference-proven):
    - Two **separate** sibling controls separated by `gap-3` (`12px`) — **not** merged into one accent pill:
      1. **Left**: `52×52` circular dark translucent button (`rgba(24, 23, 26, 0.78)`, `0.5px` border `rgba(255, 255, 255, 0.10)`, shadow `0 2px 6px rgba(0, 0, 0, 0.55)`). Uses a 3-bar menu icon at rest and transitions to a close (`X`) icon while `Overlay::GameActions` is open.
      2. **Right**: Standalone primary CTA pill (`194×60`, `rounded-[30px]`, game accent fill, `#18171A` bold `16px` label, shadow `0 3px 10px rgba(0, 0, 0, 0.55)`).
    - Game actions popover (`Overlay::GameActions`): `w-[220px]`, `bg rgba(24, 23, 26, 0.90)`, `backdrop_blur(6.)`, `0.5px` border `rgba(255, 255, 255, 0.10)`, `rounded-[12px]`, anchored directly above the CTA cluster. Items: Refresh (`F5`), Verify files, Repair files, Install location & library.
- **Modals & popovers**:
  - Reference dialog: `w-[470px]`, `p-[24px]`, `rounded-[16px]`, `1px` border `rgba(255, 255, 255, 0.10)`, `bg #18171A`, `gap-[24px]`, shadow `0 2px 8px rgba(0, 0, 0, 0.65)`.
  - Reference popover: `rounded-[8px]`, `0.5px` border `rgba(255, 255, 255, 0.10)`, `bg rgba(24, 23, 26, 0.90)`, `backdrop_blur(6.)`, item padding `11px 8px`, hover `rgba(255, 255, 255, 0.10)`.
  - Griffr Library and Settings dialogs scale responsively (`clamp(580..760)` / `clamp(660..780)`) with the same `#18171A` material, hairline border, and `16px` radius.

## 3. Interaction, Lifecycle & Narrow/Edge States

### 3.1 Operations & Authoritative State

Game identity, update resolution, persisted install-change/patch recovery, file repair, and launch checks are implemented once in `griffr-runtime` and called by **both** `griffr-cli` and `griffr-gui`:
- `griffr_runtime::commands::{update, verify, predownload}` contain the shared update, verify/repair (with transaction closure and forward-only patch barriers), predownload resume, and YoStar operations moved out of `griffr-cli`. CLI wraps them with its indicatif terminal renderer and `--events-out` JSONL sidecar; GUI calls them on a worker thread with a `compio` runtime using the canonical `ProgressSender` and `EventSender` wrappers with a separate channel for each operation. The runtime sends typed `CommandEvent` values. The CLI renders diagnostic messages, patch checks and JSON reports. The GUI consumes launcher events without a terminal renderer.
- `griffr_runtime::{inspect_local, query_remote_release, prepare_launch, fetch_background_cache, fetch_game_icon, fetch_news}` provide typed read-only inspection, launch preflight, and verified media/news caching.
- GUI startup preflight (`inspect_progress`) publishes local identity first and runs launch preflight and remote release queries concurrently in-process. Identity (`backend`, `path`, `game`, `region`, `channel`, `sub_channel`, `version`) and recovery state are re-checked against persisted disk state before any action executes; after a mutation the GUI re-inspects persisted state rather than trusting completion alone.
- **No UAC self-relaunch from GUI**: CLI `launch` retains its existing `ensure_admin()` elevation path; GUI launch calls `LaunchPlan::start` directly and surfaces any OS permission error in the status card rather than re-running the GUI executable elevated.
- Cancellation of superseded inspections is cooperative (`AtomicBool` token checked between local inspection and preflight/remote phases, and before applying results or media/news loads).

An absolute `GRIFFR_LAUNCHER_HOME` overrides the GUI library and preference directory and places media and icons under its `cache` subdirectory. This allows an isolated launch of the default binary with a separate library. Installed game paths still refer to real files.

The CLI `--events-out PATH` argument creates a new JSONL sidecar (never overwrites an existing file); runtime emits structured `LauncherEvent`s through `EventSender` so CLI sidecars and GUI progress lanes receive the same typed facts. The versioned `LauncherEventRecord` and frontend-neutral progress facts live in `griffr-core`. Advance records are sampled independently per lane while final observed position and terminal events are preserved. Each record includes `schema_version: 1`; there is no terminal parsing or invented aggregate percentage. Unknown totals are labeled explicitly (`總量未確定`). A failed observer must not fail the underlying operation. Multi-target update/verify batches are excluded from this single-operation sidecar because lane IDs have no target index.

Local-only JSON `info` exposes a `launch_state` projection with available install-volume space and recovery guidance based on the native install marker and patch recovery state. Only recoverable extracted/delete-pending patch states map to `recover`; inconsistent or mismatched markers require attention. The preview's declared transfer upper bound is not the operation's peak disk requirement; actual available capacity is shown without inventing a disk estimate.

### 3.2 Lifecycle State Matrix

| State | Primary CTA | Adjacent game actions (`52×52`) | Status card |
| --- | --- | --- | --- |
| Loading / inspecting | Disabled (`正在檢查安裝`) | Disabled | Shows which check is still running (local / launch / update) |
| Empty library | `選擇遊戲` (opens Library) | Disabled | Prompts user to add an existing install folder |
| Ready (online or offline) | `開始遊戲` (accent pill + play icon) | Enabled | Quiet identity, channel/version, ready status |
| Update available | `更新遊戲` (opens preview + confirm) | Enabled | Target version summary |
| Interrupted patch / update | `繼續更新` (confirm required) | Enabled | Explains pending transaction |
| Interrupted repair | `繼續修復` (confirm required) | Enabled | Prompts resume |
| Active update / verify / repair | Disabled (phase label) | Disabled | Per-lane observed progress bars; no guessed total |
| Blocked / error | `查看原因` (opens actions popover) | Enabled | Concise error / preflight reason |

### 3.3 Keyboard-First, Spatial Continuity & Edge States

- Shortcuts: `Esc` dismisses the active popover/modal/confirmation (when not busy), `F2` opens Launcher Settings, `F5` re-inspects the active installation, `Tab`/`Enter` navigate and activate controls.
- Spatial continuity: background artwork stays mounted across overlays and during inspection; status card and CTA remain anchored in the bottom corners across ready, update, confirmation, and progress phases.
- Optimistic/reversible: removing an installation from the library does not delete game files and displays an undo toast (`撤銷`) restoring the exact index and selection metadata.
- Narrow window (`820×620`): `status_width()` clamps down cleanly so the bottom-left status card and bottom-right confirmation/CTA cluster never overlap (`30 + status_width + 16 <= content_width - 34 - 310`).
- Undecorated window close: the explicit custom close path enforces the same `ACTIVE_JOB` guard because Freya's programmatic close bypasses the `WindowConfig` native close hook.

## 4. Media & Identity Cache

- No game artwork is bundled. Public static backgrounds offered by the canonical launcher media API are fetched in-process by `griffr_runtime::fetch_background_cache` into the per-user cache, bounded in size (`16 MiB`), restricted to exact provider HTTPS origins without redirects, and validated against provider MD5 and format signature.
- Game-rail identity thumbnails are optional public official website assets (never extracted from an installed launcher). Exact HTTPS source URLs and SHA-256 pins are compiled in `griffr-runtime/src/media_cache.rs` only; `fetch_game_icon` validates PNG signature and digest on every hit, rejects redirects, and falls back to vector emblems (`ak-fallback.svg`, `ef-fallback.svg`, `unknown-fallback.svg`) when stale or unavailable.
- The opt-in `fixture` Cargo feature exposes synthetic launcher states and progress for UI validation without starting processes or writing game files.

## 5. Known Freya / Platform Limitations

- **Backdrop blur fidelity**: Freya renders `backdrop_blur` in Skia without full CSS `backdrop-filter: saturate()` equivalence. Surfaces compensate with measured `#18171A` alpha (`0.78–0.90`) plus `0.5px–1px` white hairlines.
- **Native Windows shell integration**: Snap layouts hover behavior on `HTMAXBUTTON`, multi-DPI scaling transitions, and AccessKit/UIA verification still require native Windows acceptance before moving PR #9 out of Draft.
- **Animated micro-interactions**: Reference Framer Motion hover scale (`1.08`), hamburger-to-X keyframe morph, and `scale(1.027)` background crossfade are approximated statically/via icon swap in Freya `0.5.4` to avoid frame overhead while keeping state feedback immediate.

## 6. Arknights Region / Server Switch Inspection (Local GRYPHLINK 1.7.4)

Read-only inspection of the installed `GRYPHLINK` `1.7.4` client (`G:\Games\Library\launcher\GRYPHLINK\1.7.4`, web bundle `version.json` `0.2.16` `sg`, plus the Bilibili launcher `1.6.0` bundle for comparison) established:

1. **Left game rail is an install/game switcher, not a server switcher.** Items in `Jm` (`downloaded_game_list_req` / `all_game_list_req`) call `switch_game_req { from: uuid, to: uuid }` (`switch_game_rsp` swaps the active game context). Each item renders a `48×48` (`3rem`) rounded `[8px]` icon with `0.5px` `white/10` border and shadow inside a `58×58` (`p-[3px] rounded-[12px] border-[2px]`) frame whose border transitions from transparent to `rgba(255,255,255,0.75)` when active and `rgba(255,255,255,0.35)` on hover. Griffr's rail already follows this model (`grouped_paths` groups installed paths by game, `choose_group` / `choose_install` switches the active registered install).
2. **Top `switch-bar` is only a background video toggle.** `_y` / `gy.DYNAMIC` vs `gy.STATIC` renders two `20px` icons in a `switch-tabs` pill (`bg #bdbdbd4d`, `blur(4px)`, `border .5px #fff3`) that appears only on top hover when `video_url` exists.
3. **No in-place CN Official/Bilibili region switch exists in the reference UI.** Channel identity is fixed per launcher build/install: `launcher_channel_name` (`official` vs `bilibili`) and `channel`/`sub_channel` come from native metadata (`config.ini` / `channel` IDs, e.g. Official `6/6` for SG or `1/1` vs Bilibili `2/2` for CN). Neither `index.5f36e0.js`, the Bilibili `index.ff0a17.js`, nor `Games.exe` strings expose a server/channel switch control (`dashboard.server_label` is only for character-binding dashboard filters).
4. **Decision for Griffr**: Do **not** add a synthetic in-place `config.ini` region mutator (which would desynchronize channel IDs, appcode, and local metadata identity). Keep switching limited to real registered installs via the existing status-card channel/install row (`Overlay::Channels`) and game rail. This preserves channel identity authority while matching the reference's actual placement and semantics.

## 7. Self-Contained Execution & Privilege Boundaries

- **No sibling CLI executable dependency**: `griffr-gui` does not search for `griffr.exe`, invoke `Command::new` for CLI subcommands, or parse CLI stdout / JSONL sidecars. Both `griffr` (CLI) and `griffr-gui` link the same `griffr-runtime` functions and typed models (`griffr-core` value types, `LaunchState`, `UpdatePreview`, `LauncherEvent`, `ProgressUpdate`/`ProgressSender`).
- **Subprocess use is limited to starting the actual game**: `LaunchPlan::start` spawns the game's executable directly (`griffr-runtime/src/launcher.rs`). Normal inspection, update preview, update, recovery, verify, repair, news, and artwork/icon loads spawn zero child processes.
- **Correctness barriers preserved**: update/verify/recover run through `TaskPoolRunner` and `InstallWriteLock` inside `griffr-runtime`, retaining `InstallChangeState` markers, forward-only patch apply barriers, metadata finish markers, and post-update integrity closure unchanged.
