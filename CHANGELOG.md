# Changelog

All notable changes to Meshcast. Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [SemVer](https://semver.org/) (0.x: minor bumps may change protocol or config).

## [Unreleased]

### Added
- `packaging/webcast-realtime/free-plan.sh`: `deploy.sh` (and the spike's) refuse to deploy unless the account is on Workers Free with no paid or usage-billed subscription (needs Billing: Read on the scoped token), and unless the Worker config binds nothing billable: only Durable Objects, vars and routes, and no Cloudflare Realtime. Cloudflare's own spending limits are for paid accounts only and are not a hard cap, so the Free plan is the cap.
- `packaging/webcast/`: experimental zero-install alternative. Go live from Chrome (one-button `/go` page, fixed 1080p60 H.264 ~8 Mbit/s + stereo audio) to a self-hosted MediaMTX; friends watch in any browser. Locked down: Cloudflare Access login on separate watch/go-live hostnames, cloudflared enforcing each hostname's Access token, a server-side email allowlist (default deny; watch host exposes only read endpoints), a hashed publish password, no public web ports (Cloudflare Tunnel; only UDP 8189 inbound). `cloudflare-sync.sh` configures Cloudflare from `allowed-users.txt` via a scoped API token (Access policies/apps, tunnel, DNS), so there is one list of people and the server never holds an account-wide credential, non-root read-only containers, key-only SSH, unattended upgrades. Setup script + guide for Oracle Cloud Always Free.
- `packaging/webcast-realtime/`: serverless variant of webcast, a Rust Cloudflare Worker (workers-rs) in front of Cloudflare Realtime SFU, so there is no VPS and viewers never connect to the streamer. The Worker verifies the Cloudflare Access token itself (RS256, team issuer, per-hostname audience), enforces the email allowlist, keeps the SFU app token server-side, and enforces a hard usage budget in a Durable Object (pessimistic per-viewer ledger over a rolling 31 days, viewer and per-email caps, max stream length, heartbeat timeouts, force-close with retries). Go live page has Game (1080p60) and Film (1080p30) presets. `deploy.sh` deploys with the scoped API token only (it now also needs Workers Scripts: Edit and Workers Routes: Edit) and never a saved `wrangler login`; `webcast-off.sh` is the off switch (detaches both hostnames; a running stream is cut within about 90 s).
- `packaging/webcast-realtime/`: several people can be live at once (one stream each, `MAX_STREAMS`). The watch page is a grid: each stream is a tile showing the streamer's latest screenshot, and nothing is received or counted until a viewer presses play; pause ends the feed on the server. Limits are now `MAX_STREAMS`, `MAX_FEEDS` and `MAX_FEEDS_PER_PERSON` (replacing `MAX_VIEWERS` and `MAX_SESSIONS_PER_EMAIL`). The budget checks now also count live publisher sessions, closing a gap the abuse simulation found with several streamers. Stored state from the single-stream version is migrated on load. Both pages stop on their own after a minute without contact with the Worker, and idle status checks no longer write to storage.
- `packaging/webcast-realtime/` review fixes: a stale tab can no longer end a stream that was restarted elsewhere (`/api/stop` needs the page's own live session); a refused Go live leaves a running stream alone; the safety timer schedules its next run before doing any work; SFU calls time out after 10 s; a session the SFU will not close is given up after a bounded time instead of being charged for ever; `deploy.sh` always uploads the Realtime app token, so a replaced token takes effect; the reason a stream ended stays on screen; Stop while connecting no longer shows a script error; a tile stopped before its first frame can be played again; an expired sign-in is reported as such; non-ASCII emails are rejected.
- `cloudflare-sync.sh`: when the Zero Trust team has the One-time PIN login method, both Access apps accept only that and skip the method picker, so friends log in with an emailed code and need no account.
- `cloudflare-sync.sh` only manages Access policies and apps by default; tunnel and DNS are opt-in with `--with-tunnel` (MediaMTX setup only) and refuse to take over a hostname that points elsewhere.

## [0.7.0] - 2026-08-23

Production-hardening release: a six-lens review (security, reliability, operability, performance, UX, code quality) drove batches A–D plus supply-chain fixes — see `docs/HARDENING-PLAN.md`. Highlights: the daemon now re-joins the bot after any disconnect (was "Waiting for bot…" forever), the pairing PIN oracle and reusable control token are closed, streams use hardware H.264 when available, there are real log files, and the stream card / consent dialog are much clearer. Pairing needs both sides ≥ 0.5; steady-state signalling stays compatible one minor version back.

### Product / UX
- Stream card is now two rows: **Watch** / **Request control** / **Open in app** for viewers, **End stream** / **Revoke control** for the streamer — Watch is no longer sitting next to a Stop that scolds most clickers. "Stop" is "End stream" everywhere.
- Consent dialog rewritten: "You ran /stream in <server>", an explicit "Sharing: your screen • your microphone" with the **mic toggle inline**, the remote-control opt-in, and an "approve within ~90 s" note. Buttons are **Start sharing** / **Not now**.
- **Microphone is now off by default** (a screen-share shouldn't silently broadcast your mic; desktop audio isn't captured yet anyway).
- Windows: `/stream` fails fast with "streaming from Windows isn't supported yet — you can still watch" instead of four steps to a capture error.
- `/link` when already linked explains that one link covers every server the bot is in (no more dead per-server entries).
- Remote-control requests name the viewer as "Display Name (@username)" (harder to spoof); capture-failure copy points at the real cause.
- "Open in app" page is platform-aware: a Copy-command button on macOS (no `meshcast://` there yet), a browser-prompt hint on Linux/Windows.

### Performance
- Hardware H.264 encoding (VAAPI on Linux, VideoToolbox on macOS) when a usable device is present, probed with a graceful fall back to software openh264. New `video.codec` setting: `auto` (default), `h264`, `h264-vaapi`, `h264-vtb`. The encoder in use is logged.
- Fixed: a 60 fps stream *without* remote control was actually captured at 30 fps (`ScreenCapturer::new()` pinned 30) — capture now uses the requested rate.
- Viewer decode defaults to `Auto` (hardware where available; `MESHCAST_SW_DECODE=1` forces software).
- Remote control: the viewer coalesces pointer moves to one per frame and the streamer collapses queued moves, cutting the D-Bus/portal round trips under a fast mouse from ~1000/s to tens/s.
- The viewer window stops repainting at 60 Hz once the stream has ended.
- `docs/DESIGN.md` §6 bandwidth table corrected to the real bitrate formula (720p30 ≈ 2.5, 1080p60 ≈ 7–8 Mbit/s per viewer).


### Fixed
- **Daemon re-joins the bot** after a bot restart, a network partition, or starting while the bot is down (iroh-gossip never retries bootstrap on its own); ended subscriptions are re-subscribed with backoff. Signals emitted while the bot is unreachable are queued and flushed on reconnect instead of being silently dropped.
- Bot answers immediately when the user's app isn't connected (`/stream`, Request control) instead of waiting for a timeout; `START_TIMEOUT` raised to 240 s to cover consent + the portal dialog; a `StreamReady` racing the timeout is now stopped; a failed card post stops the stream and says why; invalid tickets from an app are rejected.
- Bot aborts the old gossip receiver on re-`/link`/`/unlink` (no more cross-machine state corruption / task leak).
- Daemon only honours `StopStream`/`RevokeControl`/`ViewerUpdate` from the link that owns the stream; `StopStream` also cancels a pending consent prompt.
- Startup no longer hangs forever offline (`online()` bounded to 15 s).
- Tray writes commands atomically; the daemon no longer consumes a half-written (empty) command file.

### Security
- Pairing: each `/link` topic accepts only its own PIN and closes after 3 wrong attempts (was a global, un-rate-limited oracle over all pending PINs); the bot records the paired app's endpoint id and ignores messages from anyone else on the topic; both sides ignore swarm-relayed (non-direct) gossip messages.
- Remote control: the token is consumed by the first successful `Hello` (a reuse is refused and the live session untouched); the connecting endpoint is logged.
- Stream tickets and control-grant addresses are relay-only — no direct IPs posted to the channel.
- Config/control directories are created `0700`; `notify-send` arguments can't be mistaken for options; names lose leading dashes; the stream ticket is no longer logged.
- Docs (`SECURITY.md`, `docs/DESIGN.md` §5, `docs/REMOTE-CONTROL.md`) corrected to describe the real trust boundaries.

## [0.6.0] - 2026-08-22

Remote control. New feature — field reports welcome (see `docs/REMOTE-CONTROL.md`). Default streaming/watching behaviour is unchanged unless you tick the new checkbox.

### Added
- **Remote control** (`docs/REMOTE-CONTROL.md`): a viewer can request control of the streamer's mouse and keyboard from the stream card; the streamer approves per request in the app, can revoke from card/app/tray, and all held keys are released on revoke/disconnect. Off by default (checkbox in the consent dialog). Input travels over a dedicated iroh protocol (`meshcast/control/1`) with a one-time token. Linux uses the xdg-desktop-portal RemoteDesktop session (combined with screen-cast, so pointer mapping is exact — needs our iroh-live fork's `PipeWireScreenCapturer::from_portal_stream`); macOS/Windows use `enigo`. Viewer: F8 pause, Esc Esc release, on-screen banner.
- New signals (`ControlRequest/Granted/Denied/Token/Revoked`, `RevokeControl`, `ControlAvailable`), IPC commands `grant`/`deny`/`revoke`, `approve:control`, config `[control] allow_requests`.

- Remote-control hardening after review: exact aspect-fit pointer mapping in the viewer; portal pointer coordinates in stream *pixels* (HiDPI-correct); every portal step bounded by a timeout; cancelling the portal dialog fails the stream instead of opening a second dialog; the portal session is closed (and all keys released) on stream stop rather than aborted; a grant nobody connects to lapses after 60 s; releases are never rate-limited or dropped; Ctrl/Cmd+C/X/V forwarded (egui intercepts them as Copy/Cut/Paste); chord key releases always sent; bot Revoke waits for confirmation; card timestamp no longer drifts; token-bearing signals never logged.
- Integration tests over real iroh: `control_roundtrip` (control channel) and `daemon_session_roundtrip` (fake bot ↔ real daemon session via gossip); `run_session` takes a shutdown future.
- **Open in app** button on the stream card: an https link (GitHub Pages, `docs/watch/`) that opens `meshcast://watch/<ticket>` for viewers who have the app but aren't linked; the ticket stays in the URL fragment.

### Changed
- `iroh-live`/`moq-media` now come from `github.com/mattcree/iroh-live` (branch `meshcast-0.5`: upstream `edd9bcc` + the one constructor above).

## [0.5.0] - 2026-08-22

Hardening and "ready to install" release. Bot and app from this version remain compatible with 0.4.x peers for steady-state signals; **pairing requires both sides ≥ 0.5.0** (new topic derivation — existing links keep working).

### Added
- **Stop from Discord**: the stream card has a **Stop** button (streamer only); `/stream` while live offers Stop. (`/stream stop` was documented in 0.4 but didn't exist.)
- `/unlink` command; `meshcast unlink --name` to remove one link; `meshcast status`.
- Immediate feedback in Discord when the streamer declines, the app times out, capture fails or a stream is already running (`StreamFailed` signal) — no more waiting 30 s for a generic timeout.
- Unlinked viewers clicking **Watch** get install instructions plus the ticket for `meshcast watch`.
- Daemon subscribes to **all** linked bots (previously only the first).
- `meshcast watch` shows an error window instead of silently exiting when it can't connect; window title includes the stream name; 30 s connect timeout.
- Desktop notifications on macOS (`osascript`); Linux unchanged.
- App: starts the daemon if it isn't running (all platforms), "Daemon not running" state, audio toggle in the window.
- Tray (Linux): works on Ubuntu (Ayatana AppIndicator), honours `XDG_CONFIG_HOME`/`MESHCAST_CONFIG_DIR`, `--show` flag, restarts the daemon if it dies, no longer assumes a toolbox.
- **CI** workflow: fmt, clippy (`-D warnings`), tests, shellcheck, and `cargo check` on macOS/Windows.
- **Release** workflow now also ships the bot (`meshcast-bot-linux-x86_64.tar.gz`), a container image (`ghcr.io/mattcree/meshcast-bot`), `SHA256SUMS`, and the desktop archives include the tray script, desktop files and installers.
- Installers: `scripts/install.sh` (Linux/macOS, no root, verifies checksums, registers launcher + `meshcast://` + autostart), `scripts/install.ps1` (Windows, registers `meshcast://`), `scripts/uninstall.sh`; `deploy-bot.sh` now uses the prebuilt binary (falls back to source), supports system or user systemd scope, `--update`, `--uninstall`.
- Docs: `docs/DESIGN.md`, `docs/DISCORD-SETUP.md`, `CONTRIBUTING.md`, `BACKLOG.md`, `SECURITY.md`, rewritten `README.md`, `LICENSE` file.
- 18 unit tests in `meshcast-signal` (wire format, pairing codes, config migration, IPC, process helpers).

### Changed
- Pairing topic is derived with BLAKE3 (`derive_key`) instead of `std::hash::DefaultHasher`, whose output is not guaranteed stable across Rust versions.
- Bot state stores a minimal `BotLink { topic }` per user (reads old entries fine).
- Config/state files are written atomically with `0600`; config dir honours `MESHCAST_CONFIG_DIR` and the platform config dir on macOS/Windows.
- Viewer windows are tracked as child processes and reaped; the limit (5) now applies to *open* windows, not lifetime clicks.
- Daemon handles SIGTERM (systemd stop, tray Quit, `timeout`) and tells the bot the stream stopped before exiting.
- Daemon no longer blocks at startup waiting for an offline bot.
- Workspace version is now shared (`0.5.0`), release profile strips + thin-LTO.
- `custom_id`s no longer carry the stream title (Discord's 100-char limit); setup state lives in the bot.

### Fixed
- `meshcast-app` failed to compile on macOS/Windows (`PathBuf::and_then`).
- Title longer than ~85 chars broke the Start button (custom_id limit).
- Watch silently stopped working after five clicks per daemon lifetime.
- A second `/stream` while live would start a second capture and orphan the first.
- Daemon ignored the audio toggle.
- Viewer set in the bot wasn't cleared when a stream ended.
- Bot **Stop** waits for the app to confirm and otherwise forces the card to "ended" (a crashed daemon no longer leaves a dead Live card); a late `StreamReady` with nobody waiting makes the bot tell the app to stop, so the two can't disagree.
- Linking/unlinking/reloading no longer restarts the daemon session — links are added/removed in place and a live stream survives unrelated link changes; settings changes in the window take effect immediately; `meshcast link` tells a running daemon to reconnect.
- Liveness checks (daemon/app/tray) verify the PID really is a Meshcast process, so a stale PID file after a crash or reboot can't block start-up.
- Linux tray: single instance (menu launch while the autostarted tray runs just opens the window), daemon respawn limited to once per minute.
- `install.sh` replaces binaries atomically (no more `Text file busy` when upgrading while a stream or viewer is open); `deploy-bot.sh` run as root migrates a pre-0.5 user-scope install (identity, links, token) instead of starting a second bot.
- macOS/Windows: keep using `~/.config/meshcast` if a pre-0.5 config exists there.

### Removed
- Legacy `meshcast1…` pairing tokens and the `link.json` file (0.1–0.2 era).
- `scripts/install-uri.sh` and the root `meshcast.desktop` (superseded by `install.sh` + `packaging/linux/`).

## [0.4.0] - 2026-04-07
- Daemon decoupled from the window; tray via Python AppIndicator; multi-server UI; consent dialog; desktop notifications.

## [0.3.x] - 2026-04-07
- Short pairing codes (PIN), unified link storage; CI fixes for Linux deps.

## [0.2.0] - 2026-04-07
- Two-step stream start (config card → consent), stream-ended updates, viewer "Stream ended", security review fixes, settings persisted, 60 fps.

## [0.1.0] - 2026-04-06
- First working end-to-end: bot `/link` + `/stream`, gossip signalling, egui viewer, GitHub Releases.

[Unreleased]: https://github.com/mattcree/meshcast/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/mattcree/meshcast/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/mattcree/meshcast/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/mattcree/meshcast/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/mattcree/meshcast/compare/v0.3.1...v0.4.0
[0.3.x]: https://github.com/mattcree/meshcast/compare/v0.2.0...v0.3.1
[0.2.0]: https://github.com/mattcree/meshcast/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mattcree/meshcast/releases/tag/v0.1.0
