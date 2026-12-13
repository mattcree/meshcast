# Backlog

Single source of truth for "what's next". Keep it short and current: when you pick something up, say so in the PR; when it ships, move it to `CHANGELOG.md`. Issues on GitHub are welcome too — link them here.

> **2026-08-23:** a six-lens production-hardening review produced [docs/HARDENING-PLAN.md](docs/HARDENING-PLAN.md); that plan supersedes the priorities below until it is complete.

Legend: **P1** needed for a smooth v1 experience · **P2** valuable · **P3** nice to have / research.

## Browser-only experiment (`packaging/webcast/`)

- [x] ~~**P1 — Run the G3 spike**~~ done 2026-12-12: incoming Durable Object WebSocket messages count **20:1** on Free (135,376 raw requests, 94/94 probes ok); duration is handler time. Results in `packaging/webcast-realtime/spike/README.md`.
- [x] ~~**P1 — Run the remaining step-0 gates**~~ done 2026-12-13: G1, G2, G4 pass. Findings that change the design: a room is reset after about 0.5–1.5 s of CPU within a few seconds (CPU per second matters, not per message); an immediate deploy cuts live rooms, a domain detach only silences them. Results in `packaging/webcast-realtime/spike/README.md`.
- [x] ~~**P1 — Revise the Worker-relay design with the step-0 results**~~ done 2026-12-13: "Webcast Relay Design" revision 3 (private artifact): MSG_WEIGHT 0.05, no room-hours cap, capacity about 15 h a day with four streams, CPU-per-second rule, JS room, off-switch order confirmed.
- [x] ~~**P1 — Owner decisions**~~ recorded 2026-12-13 (design section 12): Worker-held key, UK+US in Access and Worker, both owner addresses, 4 streams / 8 viewers / 4 tiles / 4 h, 6 h per person per day, replace on second Go live, 24 h logins, deploy any time (immediate), off stays off until `--on`, JS room.
- [x] ~~**P1 — Adversarial review of the design**~~ 2026-12-13 (private page "Relay Design Review"); design revision 4 answers it.
- [ ] **P1 — Step 0b: second spike** (design section 11): built 2026-12-13, ready to run (`packaging/webcast-realtime/spike/README.md`, "Step 0b"). G3b now pumps until requests fail (up to 2.4 million) rather than a fixed 2 million, which at 20:1 would have used the whole allowance and failed at its own end. Also D1/R1 (real-shaped room, about 5.5 GB download), AX (do requests Access refuses count as Worker requests?) and G1 in Chrome. `delete.sh` saves the analytics first. Sets `MSG_WEIGHT` and `ROOM_HOURS_MAX`; fold the G3b change into design revision 5. Needs the owner's go-ahead and an evening.
- [ ] **P1 — Step 1: local test rig** (design section 11): JS room export beside the worker-build shim first, then the rig in `dev/rig/`.

- [ ] **P1 — Field-test webcast**: deploy on Oracle Always Free, publish a window from Chrome on Bluefin at 1080p60 H264 ~8 Mbit/s, watch from 2–3 friends (incl. Windows + phone). Record latency, quality, CPU, and whether game audio comes through. Decides whether the iroh-live daemon path stays.
- [ ] **P1 — Deploy and field-test multi-stream `packaging/webcast-realtime`** (built and tested locally; the deployed site is the single-stream version and is switched off). Set everyone to `streamer`, sync, deploy, then with 2–3 friends: two streams at once, play/pause, screenshots from a real screen capture, viewer refused on go-live with a real viewer account, budget stop with real media, game audio on Bluefin.
- [ ] **P1 — webcast audio**: Play fails if a stream's audio track carries no packets (`empty_track_error`); check whether real shared audio does this during silence, and if so fall back to video only. Linux: route everything except Discord to the stream (virtual PipeWire sink, on/off command). Start tiles muted while the viewer is live, so shared system audio can't loop.
- [ ] **P2 — If webcast wins**: `/stream` in the bot posts an https Watch link to the webcast server (no pairing/daemon); per-user stream paths + publish tokens instead of one shared `live` path.

## Release readiness (v0.5.x)

- [ ] **P1 — Field-test v0.5.0 end to end** with the homelab bot updated (`deploy-bot.sh --update`): `/link` from a fresh config, `/stream` 720p30 and 1080p60, Watch from a second machine, Stop from Discord / app / tray, daemon SIGTERM mid-stream, bot restart mid-stream. Record results in the v0.5.1 changelog.
- [ ] **P1 — macOS smoke test** (capture via ScreenCaptureKit, tray, `install.sh`). We've never run it on a Mac; CI only proves it compiles.
- [ ] **P1 — Windows viewer smoke test** (`install.ps1`, `meshcast://` link, Watch).

## Install & distribution

- [ ] **P1 — macOS `.app` bundle** (Info.plist with `meshcast` URL scheme, LaunchAgent autostart, ad-hoc codesign; notarisation later). Unblocks `meshcast://` on macOS and removes the quarantine dance.
- [ ] **P2 — Linux packages**: `.deb`/`.rpm` via `cargo-deb`/`cargo-generate-rpm`, Flatpak (needs portal-only capture, verify PipeWire portal works sandboxed). AppImage as a stopgap.
- [ ] **P2 — Windows MSI** (WiX) with protocol registration; later: Windows capture once iroh-live supports it.
- [ ] **P2 — aarch64 Linux bot binary** (Raspberry Pi / ARM VPS) in the release matrix (cross or native runner) and multi-arch container image.
- [ ] **P2 — Self-update**: `meshcast update` (re-runs the installer logic) and a "new version available" hint in the app (GitHub releases API, opt-in).
- [ ] **P3 — Homebrew tap / AUR package.**

## Discord UX

- [x] ~~**P1 — https "Watch in Meshcast" link**~~ shipped: **Open in app** button → `https://mattcree.github.io/meshcast/watch/#<ticket>` (`docs/watch/index.html`, Pages from `/docs`).
- [ ] **P2 — Persist active stream cards in the bot** (`state.json`) so a bot restart mid-stream still lets Stop / StreamStopped update the card.
- [ ] **P2 — Role/permission gating**: server setting for who may `/stream`; optional "viewers must have role X" (Watch checks member roles).
- [ ] **P2 — Stream card polish**: show viewer count live (edit on `ViewerUpdate`), elapsed time, "also streaming" when two people go live in one channel.
- [ ] **P3 — `/stream` in voice channels posts to the channel's text chat**; auto-stop when the streamer leaves the voice channel (needs `GUILD_VOICE_STATES`, non-privileged).
- [ ] **P3 — Localisation** of bot strings.

## Remote control (shipped in Unreleased — follow-ups)

- [ ] **P1 — Field-test control** on GNOME Wayland (portal dialog, absolute pointer mapping, keysyms incl. non-ASCII text), GNOME X11, KDE; macOS (Accessibility prompt, main-display mapping). Measure glass-to-glass latency.
- [ ] **P2 — Linux X11 without a RemoteDesktop portal** (KDE X11): XTest via `x11rb`.
- [ ] **P2 — Multi-monitor mapping on macOS** (enigo maps to the main display only); window-capture → control should be limited to that window's bounds.
- [ ] **P2 — Clipboard sync, file drop, gamepad; "laser pointer only" mode; control for streams started from the CLI.**
- [ ] **P3 — Upstream the `from_portal_stream` constructor** to n0-computer/iroh-live and drop the fork.

## Streaming quality & features

- [ ] **P1 — Desktop/system audio** (PipeWire monitor source on Linux, loopback on macOS) instead of/in addition to microphone; per-source toggles in the app and `/stream`.
- [ ] **P2 — Relay integration** for 5+ viewers: `publish via relay <addr>` in config and `/stream`, docs for running `irl relay` on a VPS, bandwidth guidance in the card.
- [ ] **P2 — Hardware encoding** (VA-API/VideoToolbox) when available; expose in settings. Check iroh-live feature flags.
- [ ] **P2 — Viewer window**: fullscreen (F/double-click), mute/volume, latency + bitrate overlay, "reconnecting…" instead of closing when the publisher blips.
- [ ] **P2 — Window/region capture choice remembered** (portal restore token on Wayland).
- [ ] **P3 — Multi-publisher rooms** ("a stream is a room"): let a second person `/stream join` into the same card; iroh-live rooms support it.
- [ ] **P3 — Camera overlay / picture-in-picture.**

## Robustness & engineering

- [x] ~~**P1 — Integration test at the gossip layer**~~ shipped: `daemon_session_roundtrip` (fake bot ↔ real daemon session over iroh-gossip: join, StartStream → consent → StreamFailed, Ping/Pong, ControlDenied, clean shutdown) and `control_roundtrip` (control channel). Both `#[ignore]` (network); run in CI as a non-blocking step. Follow-up: exercise pairing (`/link`) and the approve path with a fake capture source.
- [ ] **P2 — Older-glibc Linux builds**: Linux release binaries are built on Ubuntu 24.04 (glibc 2.39) because `cros-libva` needs libva ≥ 2.20. Options: build in a container with newer libva on an older base, or drop the `vaapi` default feature of iroh-live/moq-media (check whether the preset H.264 path actually uses VA-API hardware encode first — it may matter for 1080p60 CPU load).
- [ ] **P2 — Bump iroh / iroh-gossip / iroh-live** to current revisions (pinned April 2026); check upstream for Windows capture and relay API changes.
- [ ] **P2 — Replace file IPC with a local socket** only if the command set grows (see `docs/DESIGN.md` §3.3) — not before.
- [ ] **P2 — Log files** for the daemon/app (`~/.local/state/meshcast/*.log`, rotated) so users can attach them to bug reports without running from a terminal.
- [ ] **P2 — Crash-safe state**: if the daemon dies with a stream live, next start should notify the bot (`StreamStopped`) so the card isn't stale.
- [ ] **P3 — Rust tray on Linux** if/when a StatusNotifier crate works without GTK on the main thread (would remove the Python dependency).
- [ ] **P3 — Metrics**: viewer count / bitrate exposed via `meshcast status --json`.

## Done recently (see CHANGELOG)

- v0.5.0: stable pairing derivation, multi-link daemon, Stop from Discord, decline/failure feedback, viewer-window tracking, SIGTERM handling, CI, release automation (bot binary + container image), one-line installers for Linux/macOS/Windows, docs.
