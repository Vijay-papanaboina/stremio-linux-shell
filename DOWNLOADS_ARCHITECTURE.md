# Permanent Downloads: architecture and verification

## Result and source boundaries

The implementation is in this Linux shell checkout. It keeps the hosted Stremio UI and injects the Downloads interface through the shell's existing WebKit preload. The official [`Stremio/stremio-web`](https://github.com/Stremio/stremio-web) source is separate and is not vendored or patched here. Patch copies are not needed to build or run this shell and are not kept in this checkout.

The default shell startup URL still loads the hosted Stremio web application through the existing streaming server. The shell injects a small WebKit compatibility script into that page: it adds a Downloads navigation item and explicit Download actions to torrent stream cards, then sends those actions through the existing native IPC bridge. No second UI process or local UI server is used.

## Architecture found in the official components

```mermaid
sequenceDiagram
    participant Web as Stremio web UI
    participant IPC as WebKit native IPC
    participant Rust as Rust download manager
    participant Server as Local Node streaming server
    participant Engine as EngineFS and torrent engine
    participant Disk as Download folder
    Web->>IPC: downloads-add (explicit click)
    IPC->>Rust: Torrentio infoHash, fileIdx, sources, metadata
    Rust->>Server: HEAD and concurrent HTTP Range requests
    Server->>Engine: open hash/file and read selected ranges
    Engine-->>Server: verified torrent bytes
    Server-->>Rust: ranged response
    Rust->>Disk: write and persist completed ranges
    Web->>IPC: list / pause / resume / cancel / delete
```

- The Rust process owns the GTK/libadwaita window, WebKit view, libmpv player, and native IPC. WebKit messages are parsed in `src/app/ipc`; the shell returns IPC signals over the same WebKit channel. The official web source is not vendored in this repository.
- `src/main.rs` starts the Node server before running GTK. `src/server.rs` manages it as a child of the desktop process and terminates it when the shell exits. Closing or navigating away from the player does not stop that process.
- Cargo metadata pins the official server bundle to **v4.22.6**. The build script downloads [the official `server.js` distribution](https://dl.strem.io/server/v4.22.6/desktop/server.js); the Flatpak build uses the same endpoint. The bundled server is minified JavaScript, not server source.
- The public [`Stremio/enginefs` wrapper](https://github.com/Stremio/enginefs/blob/master/enginefs.js) maps torrent engines by info hash and exposes `/{infoHash}/{fileIdx}` with HTTP Range and HEAD support. It forwards `tr` query parameters to peer search, sets the selected file's `Content-Disposition` on download requests, and passes `enginefs-prio` to the file read stream as a priority value. The official server bundle configures a per-hash store under its `cacheRoot/stremio-cache` directory (falling back to a server temporary cache if that root is unusable), and expires idle engines. Streaming pieces therefore belong to the server cache lifecycle: closing playback does not itself delete them, but cache retention and process restarts are controlled by the server. This cache is separate from the persistent Downloads files.
- EngineFS exposes `/stats.json` and per-hash stats with peers, swarm transfer rates, downloaded bytes, file metadata, and active selections. Those are torrent-engine statistics; the new Downloads page reports durable selected-file bytes and its own transfer rate so a task can recover across server or app restarts.
- Torrentio's torrent-backed stream objects provide `infoHash`, `fileIdx`, and `sources`; the official source is [`TheBeastLT/torrentio-scraper`](https://github.com/TheBeastLT/torrentio-scraper). Downloads pass those fields through. Tracker URLs are filtered, a matching DHT source is retained or added when explicit sources are present, and the server resolves the selected file through its existing torrent engine.
- The EngineFS wrapper source is available. The torrent-engine implementation and its full piece picker are not present in the shell, web, EngineFS, or publicly fetchable official source checked here. The official `Stremio/torrent-stream` GitHub path was not publicly fetchable at investigation time. I did not replace it with an unofficial implementation.

### What the piece-selection boundary means

The download manager issues 4–8 concurrent, disjoint byte-range requests rather than one sequential full-file request. It uses the server's existing EngineFS read streams and sets download priority to `-1`; ordinary player requests retain the server's normal priority. A download-only task creates no playback-priority selection. The torrent engine remains responsible for peer choice, piece verification, and any rarest-first/endgame behavior it supports. Since that engine code is only available through the official server distribution, this patch does not claim or implement a separate rarest-first scheduler. The concurrent-range behavior is tested against a local HTTP fixture; live swarm scheduling is not.

EngineFS keeps one engine per info hash. Download records are deduplicated only for the same `(infoHash, fileIdx)`. Two different hashes never share pieces. Different files inside one torrent remain separate download records while the existing torrent-level engine can serve both.

## Implementation

### Native shell

- New code lives in `src/app/downloads/{manager,model}.rs`, with `src/app/downloads/mod.rs` as the module boundary. `src/app/imp.rs` wires startup recovery, download IPC, and downloaded playback tracking to the manager.
- Only the injected UI's explicit `downloads-add` action creates a task. Normal playback does not create a task or turn the streaming cache into a Downloads record.
- Tasks persist as JSON under the Stremio XDG data directory. The default output is `~/Downloads/Stremio Downloads`; a selected folder gets the same app-owned subfolder. Per-task resumable data stays under the hidden `.stremio-download-data` folder. Movies are finalized directly in `Stremio Downloads`; episodes are finalized as `Series/<series title>/Season NN/SxxExx - Episode title.ext` (season 0 uses `Specials`, missing season metadata uses `Episodes`). Stremio's web model has a series `MetaItem.id`, an episode `Video.id`, and numeric season/episode fields; it does not model each season as a separately identified object. The extension comes from the selected torrent file, while the folder and filename come from Stremio metadata. Each completed range is synced and atomically recorded; finalization uses a no-overwrite hard link (with a create-only copy fallback) and removes the partial file. Startup resumes unfinished ranges. Existing files are never overwritten.
- The Downloads settings control sets the maximum number of active download tasks from 1 to 8 (default 3). Each task requests up to 8 disjoint byte ranges concurrently, so the task limit controls whole torrents while range concurrency helps each swarm transfer efficiently. Lowering the limit does not interrupt active tasks; it takes effect as slots become available.
- The manager runs for the app lifetime, independently of the player. Pause, resume, cancel, failure, completion, and deletion are explicit task states. A paused/canceled HTTP request can be interrupted while connecting or reading. Deletion removes the task's dedicated directory and only its validated final file; it leaves other episodes, unrelated files, and EngineFS's shared torrent cache intact.
- Completed-download playback stores a per-item position in the persistent task record. The shell observes mpv's `time-pos`, saves progress periodically and on pause/player stop, then seeks to the saved position when the local file has loaded. End of file clears the position so replay starts from the beginning.
- The `download-location` and `download-concurrency` GSettings keys store the selected parent folder and active-task limit. The shell uses the [XDG desktop portal file chooser](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.FileChooser.html) and saves the chosen path without probing permissions or creating a test file. The manager creates its Stremio subfolder and task directory when a download starts; filesystem permissions decide whether those real writes succeed, and their actual OS errors are reported.
- Completed items expose a validated `file://` URI to the frontend, which encodes it as a Stremio stream and opens it in the normal Stremio player. The snapshot sent over IPC contains UI metadata and the completed file URI, not torrent tracker lists or internal resume paths.

### Web UI integration

- The shell-injected compatibility view adds a Download control to torrent-backed stream cards and a Downloads page inside the existing WebKit main content area, leaving the Stremio header and sidebar in place. It selects the active visible Stremio route layout, inserts the Downloads link into that route's vertical sidebar, and reattaches the page host to that route's content pane after navigation. Movies and series appear at the top level. Selecting a series opens a dedicated in-page series view containing only that series' season-grouped episodes, with a Back control. Episodes are sorted by number. Starting a download leaves the user on the current page and shows a short confirmation toast. Sidebar clicks navigate in one click. The page shows poster/title/episode metadata, source and file names, description, active-task progress, speed, location, storage, concurrency setting, task controls, and Play/Resume actions for completed files. A saved resume time is shown on the item. Completed entries have no progress bar. Playing a downloaded episode builds a season/episode-sorted queue from completed downloads for the same series, with in-player previous/next controls and automatic advance at end of file; the series view also has a Play downloaded episodes action. Download metadata uses the selected episode from Stremio's core state, with stream-card props and torrent-description parsing as fallbacks. It runs in the existing WebKit view against the hosted UI; it does not require a second web server.
- The injected interface is present in the native shell only; it does not change `web.stremio.com` for browser users.

### Files changed

- Native repository: `Cargo.toml`, `Cargo.lock`, `data/com.stremio.Stremio.gschema.xml`, `src/app/downloads/`, `src/app/ext.rs`, `src/app/imp.rs`, `src/app/ipc/{downloads-ui,event,mod,preload,request,response}.rs`, `src/app/mod.rs`, `src/app/video/`, `src/app/webview/mod.rs`, and this architecture report.

## Verification

| Requirement | Evidence and boundary |
| --- | --- |
| Normal streaming does not create downloads | Code path review: task creation exists only behind `downloads-add`. No live playback session was run. |
| Explicit Download creates a persistent task | Manager mock-server test creates the task and writes persistent state. A headless Chromium DOM harness exercised the injected Download click and confirmed it sent the torrent hash, file index, and selected episode metadata over native IPC. A click in the actual WebKit desktop window was not verified. |
| Same torrent while streaming reuses session/pieces | Implementation targets the same local server URL and info hash; EngineFS keys its engine by info hash and uses a per-hash cache. Not tested with a real Torrentio playback session. |
| Playback continues during download; player close does not stop task | Manager lifetime is the application lifetime, and player requests retain higher priority. Not runtime-tested with mpv and an active torrent. |
| Download without playback | Manager range transfer is tested without a player. The real bundled torrent endpoint was not run against a swarm. |
| Non-sequential/high-throughput request behavior | Mock test observes concurrent HTTP ranges and exact output. Rarest-first/endgame inside the bundled engine cannot be audited or changed from available source. |
| Progress and incomplete recovery | Mock test verifies saved partial ranges survive constructing a new manager and that only the missing range is requested on recovery. |
| Custom location and Flatpak path | Manager tests confirm selecting a folder performs no permission probe or directory creation, while free-space lookup uses its existing parent volume until the first download creates task folders. The interactive portal and Flatpak sandbox were not run. |
| Metadata-based file layout and completed local playback | Manager tests verify movie root placement, `Series/<title>/Season NN` nesting, season/episode filename ordering, existing-file collision protection, storage accounting, and rejection of missing or symlinked files. Existing downloads are not reclassified or moved at startup. The frontend routes a Play click through `window.core.encodeStream`; actual mpv playback was not exercised. |
| Completed-download resume position | Position is stored per task and restored after mpv reports the file loaded. Periodic position writes, resume seeking, pause/stop handling, and EOF reset were not runtime-tested. |
| Downloads navigation after route changes | A headless Chromium DOM harness kept a hidden Home layout mounted while adding a different active route, then verified the Downloads link and page used the active sidebar and content pane. The actual WebKit desktop navigation was not visually inspected. |
| Pause/resume/cancel/delete UI flows | Native IPC and manager actions are implemented and compile. These controls were not manually exercised in a running UI. |

Commands/results:

- `cargo fmt --all -- --check` — passed.
- `cargo test --locked` — 11 passed, including mock HTTP concurrency/range recovery, configurable task concurrency, metadata-based organization, collision protection, delete isolation, and completed-file presence checks.
- `cargo build --locked` — passed using Cargo's default project `target/` directory; binary: `target/debug/stremio-linux-shell`. The build uses the official v4.22.6 server bundle from Stremio's distribution endpoint.
- `glib-compile-schemas --strict --dry-run data` — passed.
- The rebuilt desktop app and its bundled Node server launched briefly with isolated XDG data/config/cache paths under `/tmp`. Hyprland placed the window on workspace 6 while workspace 3 was active, so I stopped it without switching workspaces; no actual GUI click or visual navigation is claimed. The separate headless Chromium DOM harness passed the sidebar reattachment and torrent Download IPC click checks. The Rust shell build and tests above include the final implementation.

No ADB/device testing was performed. No Torrentio stream was downloaded, and no live peer swarm or GUI player flow was available for this verification pass.

Playback-position resume was added after the build and test results above; that addition has not been revalidated.
