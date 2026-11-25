# Webcast: zero-install screen sharing from the browser

You share a window from Chrome; friends watch a link in any browser. Nothing to install on either side.
A small server (MediaMTX) receives your stream once and fans it out to viewers, so your home upload stays at one stream (~8 Mbit/s at 1080p60) however many people watch.

```
Chrome tab "share window" ──WebRTC (WHIP)──▶ MediaMTX on VPS ──WebRTC (WHEP)──▶ friends' browsers
                                  HTTPS via Caddy; media on UDP 8189
```

- **Publishing** needs a username + password (browser prompt). **Watching** is open to anyone with the link.
- One stream at a time, at path `live`.

This is separate from the Meshcast daemon/app; it's an experiment to see whether a browser-only flow is good enough (see `BACKLOG.md`).

---

## 1. Create the Oracle Cloud VM (Always Free)

1. Sign up at <https://www.oracle.com/cloud/free/>. **Pick your home region carefully**: it can't be changed later, and free ARM servers only run there. UK South (London) is the natural choice from the UK. If free capacity is always short there, a less busy region (e.g. Frankfurt or Amsterdam) is fine for latency.
2. **Compute → Instances → Create instance**:
   - **Image**: *Canonical Ubuntu 24.04* (the setup script expects Ubuntu).
   - **Shape**: *Ampere → VM.Standard.A1.Flex*, **1 OCPU / 6 GB** is plenty (it only forwards packets).
   - **Networking**: keep "Assign a public IPv4 address" ticked.
   - **SSH keys**: upload your public key (`~/.ssh/id_ed25519.pub`).
   - If you get **"Out of capacity"**, retry later or pick a different availability domain.
3. Note the instance's **Public IP**.

## 2. Open the ports in Oracle's firewall (security list)

Instance page → the **Subnet** link → **Security** (or *Security Lists*) → *Default Security List* → **Add Ingress Rules**, three rules, source `0.0.0.0/0`:

| Protocol | Destination port | Why |
|---|---|---|
| TCP | 80 | Let's Encrypt certificate check |
| TCP | 443 | Web pages + stream setup (HTTPS) |
| UDP | 8189 | The video itself |

(The VM also has its own firewall; `setup.sh` opens the same ports there.)

## 3. A domain (optional)

Browsers only allow screen sharing on HTTPS, so you need a name for the certificate. Either:
- **No domain**: use the free `<ip-with-dashes>.sslip.io` name, e.g. `203-0-113-7.sslip.io`. It resolves to your IP with no setup. `setup.sh` offers it as the default. sslip.io is shared by many users, so if Let's Encrypt refuses a certificate for it (rate limits; visible in `docker compose logs caddy`), switch to a real domain.
- **Your own domain**: add an `A` record (e.g. `cast.example.com → <public IP>`), DNS-only. If you use Cloudflare, turn off the orange-cloud proxy: it can't carry the UDP video.

## 4. Install

From your machine:

```bash
scp -r packaging/webcast ubuntu@<public-ip>:~/
ssh ubuntu@<public-ip>
cd ~/webcast && sudo ./setup.sh
```

The script installs Docker, opens the host firewall, writes `mediamtx.yml` (it stores only a hash of your password) and starts the two containers. At the end it prints your URLs and a generated password. **Save the password; it's shown once.** Re-running the script makes a new one; to keep yours, pass it in with `PUBLISH_PASS=... sudo -E ./setup.sh`.

## 5. Stream

1. Open `https://<domain>/go` in **Chrome/Edge**, enter the username/password (remembered after the first successful stream), click **Go live**.
2. Pick what to share and approve the system dialog (on GNOME there's a second "share screen?" prompt).
   Settings are fixed for games and video: 1080p · 60 fps · H.264 · ~8 Mbit/s · stereo audio without voice processing.
3. The page shows a preview and whether sound is included; **Copy watch link** gives friends `https://<domain>`. Viewers start **muted** (browser autoplay rules); they click unmute.

Your **microphone is never captured** (browser screen sharing can't). The full-control MediaMTX page is still at `/live/publish` if ever needed.

**Audio caveat:** Chrome only provides it when sharing a **tab** or (on Windows) the **whole screen**. A single *window* comes through as video only, and on Linux whole-screen sharing has historically been video-only too. Whole-screen *system* audio includes everything you hear, Discord voices too; sharing a **tab** captures only that tab. So check game audio first. If it's missing, OBS can publish to the same server instead. That means installing OBS, on your machine only: *Settings → Stream → Service: WHIP*, *Server* `https://<domain>/live/whip`, *Bearer Token* `<username>:<password>`.

**Fullscreen games:** exclusive fullscreen can capture as black; use borderless windowed.

## Operating it

```bash
cd ~/webcast
sudo docker compose logs -f          # what's happening (auth failures, viewers connecting)
sudo docker compose restart
sudo docker compose pull && sudo docker compose up -d   # after bumping image tags
```

Upgrading MediaMTX: bump the tag in `docker-compose.yml` and check its release notes for config changes; the template is written against **v1.21.4**.

## Oracle Always Free caveats

- **Idle reclamation**: Oracle may reclaim Always Free instances that look idle for a week (very low CPU/network/memory use). A stream server that sits idle between sessions is at risk. The common fix is upgrading the account to **Pay As You Go**: Always Free resources stay free and aren't reclaimed. Set a **budget alert** (e.g. £1) so nothing billable slips through.
- **Public IP**: the default IP survives reboots but not deleting and recreating the instance. If you use a real domain, update the DNS record and re-run `setup.sh` with the new IP.
- **Egress**: 10 TB/month free. 1080p60 is about 3.6 GB per viewer-hour, so 5 viewers × 2 h every day ≈ 1.1 TB.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| Browser can't reach the page / certificate error | Port 80/443 missing in the security list, or DNS not pointing at the VM yet |
| Page loads but video never starts / "ICE failed" | UDP 8189 not open (security list *and* host firewall), or wrong `PUBLIC_IP` in `mediamtx.yml` |
| Publish says unauthorized | Wrong password; re-run `setup.sh` to set a new one |
| Choppy at 60 fps | Your upload: try 30 fps or ~5000 kbps |
