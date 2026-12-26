# Launcher Frontend Design & Reference Spec

The Freya desktop launcher (`crates/griffr-gui`) is a product frontend, not a rendering framework or a second update engine. It registers existing install paths locally, identifies the game, region, and provider channel from the CLI JSON information report, and invokes the sibling `griffr` executable with argument vectors. No proprietary HTML, CSS, JavaScript, or game artwork is copied or bundled.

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
  - Reference `switch-bar` (static/dynamic video toggle) and `right-sidebar-container` (`w-[56px] rounded-l-[16px] bg-black/30 backdrop-blur-[6px]` for external social links) are **intentionally omitted** in Griffr because they serve third-party social/video feeds rather than local install management.
- **Top-right header & window controls** (reference-proven geometry, adapted for resizable window):
  - Buttons are `40×40` circular (`rounded-full`), `bg rgba(24, 23, 26, 0.95)`, `0.5px` border `rgba(255, 255, 255, 0.10)`, shadow `0 2px 6px rgba(0, 0, 0, 0.55)`, `gap 12px`, `inset 16px` from top-right edge.
  - Order left-to-right: Settings (`F2`), Minimize, Maximize/Restore, Close.
  - *Design choice*: Official launcher omits Maximize; Griffr exposes native Maximize/Restore via `chrome.rs` shared metrics so Winit `WM_NCHITTEST` (`HTMAXBUTTON`) and Freya drawing stay locked to the exact same logical coordinates.
  - Account login pill / top-up center / message center are intentionally omitted (no Griffr account layer).
- **Bottom footer & CTA cluster** (reference-proven):
  - Reference footer insets: `pl-10` (`40px`), `pr-[60px]`, `pb-10` (`40px`). *(Griffr scales slightly tighter at `bottom: 30px, left: 30px, right: 34px` to preserve zero-overlap at the `820px` minimum width.)*
  - Bottom-left floating status & channel card: translucent `#18171A` (`~80%` alpha), `backdrop_blur(6.)`, `rounded-[16px]`, `0.5px` border `rgba(255, 255, 255, 0.10)`, shadow `0 2px 8px rgba(0, 0, 0, 0.65)`. Replaces the reference's banner/announcement carousel (`h-[146px]`, `w-[340px]` tabs) with Griffr's authoritative install identity, channel switcher, status summary, and live progress lanes.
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

Game identity, update resolution, persisted install-change/patch recovery, file repair, and launch checks remain authoritative in the existing CLI/runtime. The GUI requests read-only update previews, displays the selected delivery strategy and declared transfer estimate, and requires a separate explicit confirmation for update, patch recovery, and repair. A new local information report is checked before execution; after mutation the GUI reloads the observed installation rather than inferring readiness from a command exit code.

The optional CLI `--events-out PATH` argument creates a new JSONL sidecar (never overwrites an existing file). The versioned `LauncherEventRecord` and frontend-neutral progress facts live in `griffr-core`. Advance records are sampled independently per lane while final observed position and terminal events are preserved. Each record includes `schema_version: 1`; there is no terminal parsing or invented aggregate percentage. Unknown totals are labeled explicitly (`總量未確定`). A failed observer must not fail the underlying operation. Multi-target update/verify batches are excluded from this single-operation sidecar because lane IDs have no target index.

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

- No game artwork is bundled. Public static backgrounds offered by the canonical launcher media API are fetched by the CLI into the per-user cache, bounded in size, and validated against provider MD5 and format signature.
- Game-rail identity thumbnails are optional public official website assets (never extracted from an installed launcher). Exact HTTPS source URLs and SHA-256 pins are compiled as metadata only; the CLI cache validates PNG signature and digest on every hit, rejects redirects, and falls back to vector emblems (`ak-fallback.svg`, `ef-fallback.svg`, `unknown-fallback.svg`) when stale or unavailable.
- The opt-in `fixture` Cargo feature exposes synthetic launcher states and progress for UI validation without starting processes or writing game files.

## 5. Known Freya / Platform Limitations

- **Backdrop blur fidelity**: Freya renders `backdrop_blur` in Skia without full CSS `backdrop-filter: saturate()` equivalence. Surfaces compensate with measured `#18171A` alpha (`0.78–0.90`) plus `0.5px–1px` white hairlines.
- **Native Windows shell integration**: Snap layouts hover behavior on `HTMAXBUTTON`, multi-DPI scaling transitions, and AccessKit/UIA verification still require native Windows acceptance before moving PR #9 out of Draft.
- **Animated micro-interactions**: Reference Framer Motion hover scale (`1.08`), hamburger-to-X keyframe morph, and `scale(1.027)` background crossfade are approximated statically/via icon swap in Freya `0.5.4` to avoid frame overhead while keeping state feedback immediate.
