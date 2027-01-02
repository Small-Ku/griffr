# Launcher Frontend Design & Reference Spec

The Freya desktop launcher (`crates/griffr-gui`) is a self-contained product frontend. It calls `griffr-runtime` and the provider API crates **in-process** for local install identity, launch preflight, remote version queries, background/icon caching, official news, fresh install, update preview/update/recovery, verify/repair, and game launch. It never locates or spawns a sibling `griffr` executable for inspection, info, media, news, or game actions; only an explicit user-triggered game launch starts the game process itself. A user can open a public announcement in the system browser. No proprietary HTML, CSS, JavaScript, or game artwork is copied or bundled.

## 1. Gryphline reference

The reference is the installed GRYPHLINK 1.7.4 web UI, inspected read-only at
`G:/Games/Library/launcher/GRYPHLINK/1.7.4/res/web`. Its `version.json` identifies
web UI 0.2.16, production, SG. The fingerprints identify the exact static
inputs used for the structural comparison.

| Input | SHA-256 |
| --- | --- |
| `index.9b8991.css` | `6c56a8b0a76b41fdd0bcc3b2a6ef3c2a7bed519109aefb1ffb47d33ee8cf4706` |
| `index.5f36e0.js` | `461121cb7461a716bbae50f884db182a766b069c8f68aabe22d30e4ebdb8f0cb` |

- The All Games route has its own list and cover flow. It selects a title and
  switches the active game context. The installed rail reads the downloaded
  list and changes the active UUID through the switch-game event. The rail
  carries game identity. Channel identity comes from the installation.
- The selected game's home binds its own background, news, download or
  release state, and main button. The game menu is adjacent to the main button.
  It opens game settings through the native dialog bridge and also offers game
  integrity checking. The install destination and native dialog internals
  are beyond the static web evidence.
- The launcher gear dispatches `open_dialog` with `launcher_setting` in
  `index.5f36e0.js`. The native settings window supplies the movable header,
  left navigation, and grouped settings shown in the reference capture.
- The bundle associates All Games `cover` with `get_game_image`, rail icons
  with `get_game_icon`, and home media with
  `get_main_bg_image_rsp.main_bg_image`. The first two bridge-backed media
  paths have no verified public provider contract in this project. The
  per-target home image and event banner are available through the established
  public web batch request described in [API_MEDIA.md](API_MEDIA.md).

## 2. Native screen ownership

| Screen or control | Owns |
| --- | --- |
| Installed game rail | Select one registered installation. The title icon and publisher identify the target, and the tooltip gives its channel. Re-selecting the active tile returns to its home. |
| All Games | A neutral catalog of the supported PC titles and available channels. Each installed row opens that installation. A new channel opens its destination form. The catalog provides one entry point for adding an existing folder. |
| Game home | The title and current channel, one primary lifecycle action, and actionable status/progress above it. Optional publisher media appears as a bounded image of the selected target. Official news, when present, stays in its own footer area. |
| Manage game | The selected installation's location, channel, installed and release versions, diagnostics, refresh, verify, repair, and removal from the library. The entry point sits beside the primary action. |
| Launcher settings | A floating two-panel window (`#19181B` surface, left icon/title and tabs, right close button and scrollable flat sections) with a full-width language selector row and startup behavior under Launcher Settings, and Launcher Version under About. Reference-only controls without a backend (page display/dynamic background, OS auto-start, silent self-update, close-to-tray, download speed limit, log upload, agreements) are intentionally omitted. |

The catalog derives its titles and supported channels from the repository's
canonical game and target definitions. The channel list opens immediately
above Manage Game without repeating the game title over the artwork.
Channel rows identify registered installations by path. If two registrations
have the same title and channel, their catalog rows show their paths to
distinguish them. A selected installed
channel stays associated with its own game and release target. The registration
form reads the folder's local identity. The destination form for a fresh install
takes a directory and delegates validation and execution to the shared runtime.

The custom Windows caption controls use the same logical coordinates for Freya
rendering and native hit testing. The management and registration dialogs
use the shared modal layer with Escape dismissal. In a minimum 820×620
window, the title and image occupy the upper area, and the news and action
cluster keep their independent footer widths.

## 3. Interaction, Lifecycle & Narrow/Edge States

### 3.1 Operations & Authoritative State

Game identity, fresh installs, update resolution, persisted install-change/patch recovery, file repair, and launch checks are implemented once in `griffr-runtime` and called by **both** `griffr-cli` and `griffr-gui`:
- `griffr_runtime::commands::{install_game, update_installations, verify_installations, predownload_resume}` provide the shared fresh install, update, verify/repair (with transaction closure and forward-only patch barriers), predownload resume, and YoStar operations moved out of `griffr-cli`. CLI wraps them with its indicatif terminal renderer and `--events-out` JSONL sidecar; GUI calls them on a worker thread with a `compio` runtime using the canonical `ProgressSender` and `EventSender` wrappers with a separate channel for each operation. The runtime sends typed `CommandEvent` values. The CLI renders diagnostic messages, patch checks and JSON reports. The GUI consumes launcher events without a terminal renderer.
- `griffr_runtime::{inspect_local, query_remote_release, prepare_launch, fetch_launcher_media, fetch_game_icon}` provide typed read-only inspection, launch preflight, and verified media/news caching.
- GUI startup preflight (`inspect_progress`) publishes local identity first and runs launch preflight and remote release queries concurrently in-process. Identity (`backend`, `path`, `game`, `region`, `channel`, `sub_channel`, `version`) and recovery state are re-checked against persisted disk state before any action executes; after a mutation the GUI re-inspects persisted state rather than trusting completion alone.
- **No UAC self-relaunch from GUI**: CLI `launch` retains its existing `ensure_admin()` elevation path; GUI launch calls `LaunchPlan::start` directly and surfaces any OS permission error in the status card rather than re-running the GUI executable elevated.
- Cancellation of superseded inspections is cooperative (`AtomicBool` token checked between local inspection and preflight/remote phases, and before applying results or media/news loads).

An absolute `GRIFFR_LAUNCHER_HOME` overrides the GUI library and preference directory and places media and icons under its `cache` subdirectory. This allows an isolated launch of the default binary with a separate library. Installed game paths still refer to real files.

The CLI `--events-out PATH` argument creates a new JSONL sidecar (never overwrites an existing file); runtime emits structured `LauncherEvent`s through `EventSender` so CLI sidecars and GUI progress lanes receive the same typed facts. The versioned `LauncherEventRecord` and frontend-neutral progress facts live in `griffr-core`. Advance records are sampled independently per lane while final observed position and terminal events are preserved. Each record includes `schema_version: 1`; there is no terminal parsing or invented aggregate percentage. Unknown totals are labeled explicitly (`總量未確定`). A failed observer must not fail the underlying operation. Multi-target update/verify batches are excluded from this single-operation sidecar because lane IDs have no target index.

Local-only JSON `info` exposes a `launch_state` projection with available install-volume space and recovery guidance based on the native install marker and patch recovery state. Only recoverable extracted/delete-pending patch states map to `recover`; inconsistent or mismatched markers require attention. The preview's declared transfer upper bound is not the operation's peak disk requirement; actual available capacity is shown without inventing a disk estimate.

### 3.2 Installation lifecycle

| State | Primary action | Visible feedback |
| --- | --- | --- |
| Empty library | Open All Games | Browse supported titles or register an existing installation |
| Inspecting | Disabled | In-progress local, launch and release checks |
| Ready | Play | Channel identity and, when relevant, offline release status |
| Update available | Review update | Target version, transfer estimate and available install-volume space before confirmation |
| Interrupted update or repair | Resume | Confirmation for the pending change |
| Active operation | Disabled | Observed progress per lane |
| Blocked | View details | The selected installation's diagnostics in Manage game |

`Esc` closes the active dialog or goes back. `F2` opens launcher settings.
The settings header moves the dialog within the launcher. Closing settings
returns to the home, catalog, or install form that opened it.
`F5` refreshes the selected installation. `Tab` and `Enter` navigate and activate
controls. Removing a registration updates the launcher library and offers
undo. The installation's game files stay on disk. The native and custom close
paths both honor the active-job guard.

## 4. Media and review fixtures

- Rail and catalog use game identity thumbnails from the public publisher
  website or the official App Store listing. The exact URLs and SHA-256 pins
  live in `griffr-runtime/src/media_cache.rs`. The CLI debug media commands use
  the same runtime cache and provenance, not a separate downloader. The other small rail marks identify
  publishers. Their source URLs are recorded in the GUI's publisher assets
  directory.
- The home image and optional news banner carousel use the selected target's
  public provider response. The runtime retains all verified banner entries in
  feed order. With one banner, the card displays a single image without
  carousel controls. With two or more banners, the left and right edges reveal
  their own arrows and the bottom strip reveals pagination. Keyboard focus
  reveals all controls and enables `ArrowLeft`, `ArrowRight`, `Home`, and `End`.
  The 10-second autoplay pauses while the banner is hovered, focused by the
  keyboard, hidden, or covered by a dialog. Manual navigation resets the timer.
  Each news tab sizes to its label and the active underline sits within the
  label's width. The cache checks the public HTTPS origin, format, size, and
  provider MD5 and disallows redirects. A missing image leaves the home text
  and controls visible. A bannerless feed gives announcements the full card
  width. A news link is
  enabled only for a public HTTPS URL with an explicit false provider
  `need_token` flag.
- With the opt-in `fixture` feature and `--fixture`, the native UI uses synthetic
  install snapshots and job events. Fresh-install destination selection is
  available, with execution disabled. Launch, update, verify and repair actions
  use fixture results. Game identity images read only from the preseeded
  launcher icon cache. Optional public home/news data replays from
  `GRIFFR_FIXTURE_MEDIA_DIR` using one batch file per exact
  `{game}-{region}-{channel}-{sub_channel}-{language}.json` and image files named
  by their verified provider digest and extension, plus official YoStar website
  captures under `yostar/arknights-{region}.json` (empty regions remain empty).
  Optional private local theme assets may be opted into via
  `GRIFFR_FIXTURE_ORIGINAL_THEME_DIR` for catalog `background.webp`, per-locale
  `cover.webp`, distinct Hypergryph home `default_background.webp`, and offline
  fallback `channel/official/game_icon.png` without embedding proprietary assets
  in the repository. The released client reads its public media through the
  runtime for the corresponding target.

## 5. Native verification

The disposable Windows CI probe exercises actual window geometry and native
hit testing, installed selection, management, catalog and registration entry,
resize, status, and update preview. It uses a fixture-enabled executable and
a separate launcher home.

## 6. Self-Contained Execution & Privilege Boundaries

- **No sibling CLI executable dependency**: `griffr-gui` does not search for `griffr.exe`, invoke `Command::new` for CLI subcommands, or parse CLI stdout / JSONL sidecars. Both `griffr` (CLI) and `griffr-gui` link the same `griffr-runtime` functions and typed models (`griffr-core` value types, `LaunchState`, `UpdatePreview`, `LauncherEvent`, `ProgressUpdate`/`ProgressSender`).
- **Subprocess use is limited to starting the actual game**: `LaunchPlan::start` spawns the game's executable directly (`griffr-runtime/src/launcher.rs`). Normal inspection, update preview, update, recovery, verify, repair, news, and artwork/icon loads spawn zero child processes.
- **Correctness barriers preserved**: install/update/verify/recover run through `TaskPoolRunner` and `InstallWriteLock` inside `griffr-runtime`, retaining `InstallChangeState` markers, forward-only patch apply barriers, metadata finish markers, and post-update integrity closure unchanged.
