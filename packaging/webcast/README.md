# Webcast: locked-down, zero-install screen sharing from the browser

You go live from Chrome; friends watch in any browser. Nothing to install. Everyone signs in through **Cloudflare Access**, and only people on your list get in.

```
browser ──HTTPS──▶ Cloudflare Access ──tunnel──▶ cloudflared ──▶ Caddy ──▶ MediaMTX      (pages + stream setup)
browser ──UDP 8189 (encrypted WebRTC video)────────────────────────────────▶ MediaMTX      (video only)
```

| Address | Who | What |
|---|---|---|
| `https://golive.<domain>` | streamers | One-button **Go live** page |
| `https://watch.<domain>` | viewers (+ streamers) | Watch page |

## Security model

Every request for a page or stream setup has to get past four checks:

1. **Cloudflare Access login + policy.** Sign in (Google or an emailed one-time code); your email must be on that hostname's policy.
2. **cloudflared verifies Cloudflare's signed Access token** for *that hostname's* application (team + audience tag). This stops anything that didn't come through the right Access app: a deleted or misconfigured app, a viewer token used on the go-live host, or any attempt to reach the tunnel without Access. It does **not** check *who* the person is; that's the policy's job (1) and the allowlist's (3).
3. **Server-side allowlist** (`allowed-users.txt`, enforced by Caddy): default deny, exactly one identity that must match exactly. This is the backstop if a Cloudflare policy is ever made too broad. It reads the identity header Cloudflare Access attaches, so it relies on (1) and (2) being in front of it. The watch host also only exposes the watch page and the *read* endpoints; streaming endpoints don't exist there.
4. **Publish password** for going live, stored on the server only as a hash. It doesn't depend on Cloudflare's access decisions. Cloudflare does handle the HTTPS for pages and stream setup, so it can see that traffic (including this password).

**What Cloudflare can and can't see:** Cloudflare is trusted with logins and the page/stream-setup traffic. The **video and audio never pass through Cloudflare**: they go straight from browsers to the server over WebRTC (encrypted end to end between browser and server).

And the server:
- **No public web ports.** The tunnel dials *out* to Cloudflare. Inbound is only UDP 8189 (video) plus SSH from your IP. Port scans of the server find no website.
- Containers run **non-root, read-only, with no Linux capabilities**; services listen on 127.0.0.1 only.
- **SSH key-only**, no root login; **automatic security updates**.
- The server only ever holds its own tunnel key. Your Cloudflare API token stays on your machine.

**Known limits** (by design of WebRTC/Access):
- **UDP 8189 is open to the internet.** It only completes encrypted video sessions that were created by an authenticated request; it serves nothing on its own.
- **Removing someone doesn't kick them from a stream they're already watching.** It takes effect at their next connection. Restart MediaMTX (`sudo docker compose restart mediamtx`) to cut everyone off immediately.
- **Peers learn the server's IP** (needed for the video). They never learn yours: you connect to the server, not to them.

---

## 1. Oracle Cloud VM (Always Free)

1. Sign up at <https://www.oracle.com/cloud/free/>. Home region: **UK South (London)** (permanent; free ARM servers only run there).
2. **Compute → Instances → Create instance**:
   - Image **Canonical Ubuntu 24.04**, shape **Ampere VM.Standard.A1.Flex, 1 OCPU / 6 GB**.
   - Keep "Assign a public IPv4 address"; upload your SSH public key.
   - "Out of capacity" → retry later or another availability domain.
3. Instance page → Subnet → **Security** / *Default Security List*:
   - **Delete** the default `0.0.0.0/0 TCP 22` rule and **add** `TCP 22` from **your home IP** (`<ip>/32`; find it at <https://ifconfig.me>).
   - **Add** `UDP 8189` from `0.0.0.0/0`.
   - Nothing else. **No 80/443.**
   - *If your home IP changes and SSH stops working*: edit this rule in the console. The console is your recovery path.

## 2. Domain on Cloudflare

The domain's DNS must be on Cloudflare (free plan): **Add a site** → follow the nameserver change at your registrar. If the domain already hosts email or a website, Cloudflare imports the existing records; check them before switching nameservers.

You'll use two subdomains, e.g. `watch.<domain>` and `golive.<domain>`. Keep them **one level deep**: Cloudflare's free certificate covers `*.<domain>` but not `watch.cast.<domain>`. Don't create their DNS records yourself; `setup.sh` does.

## 3. Cloudflare: one-time dashboard step + API token

1. Cloudflare dashboard → **Zero Trust** → pick a **team name** and the **Free** plan (up to 50 users). That's the only manual Cloudflare step.
   Login methods: *One-time PIN* (emailed code) is on by default; optionally add **Google** under Settings → Authentication.
2. **My Profile → API Tokens → Create Token → Custom token**:
   - Account · **Access: Apps and Policies** · Edit
   - Account · **Access: Organizations, Identity Providers, and Groups** · Read
   - Account · **Cloudflare Tunnel** · Edit
   - Zone · **DNS** · Edit, with *Zone Resources* = only your domain
   - Optional: *Client IP Address Filtering* = your home IP, and a TTL.
3. Save just the token on **your machine** (never in the repo, never on the server):
   ```bash
   mkdir -p ~/.config/webcast && install -m 600 /dev/null ~/.config/webcast/cloudflare-token
   $EDITOR ~/.config/webcast/cloudflare-token     # paste the token, save
   ```

## 4. Configure (on your machine)

```bash
cd packaging/webcast
cp webcast.env.example webcast.env              # set PUBLIC_IP, VIEWER_HOST, STREAMER_HOST
cp allowed-users.example.txt allowed-users.txt  # lowercase emails + role (streamer/viewer)
./cloudflare-sync.sh --with-tunnel
```

`cloudflare-sync.sh --with-tunnel` makes Cloudflare match `allowed-users.txt` (**the single list of people**):
- Access policies `webcast-viewers` / `webcast-streamers` hold exactly those emails.
- Access applications for both hostnames use them, with 24 h sessions.
- A tunnel named `webcast` is created once. Its key is written to `tunnel.json`, which only goes to the server.
- Proxied DNS records for both hostnames point at the tunnel.
- It fills `CF_TEAM`, `VIEWER_AUD`, `STREAMER_AUD` into `webcast.env`.

`webcast.env`, `allowed-users.txt` and `tunnel.json` are git-ignored. **`tunnel.json` is a secret.** Anyone with it can serve traffic for your two hostnames (behind Access).

## 5. Install on the server

```bash
scp -r packaging/webcast ubuntu@<public-ip>:~/
ssh ubuntu@<public-ip>
cd ~/webcast && sudo ./setup.sh
```

It installs everything, applies the lockdown, starts the containers, and prints the **publish password once**. Save it in your password manager. The server never gets your API token or any account-wide Cloudflare credential.

## 6. Go live

1. Open `https://golive.<domain>` in **Chrome/Edge**, sign in through Cloudflare, enter the publish username/password (your password manager can fill it), click **Go live**.
2. Pick what to share and approve the system dialog.
   Settings are fixed for games and video: 1080p · 60 fps · H.264 · ~8 Mbit/s · stereo audio.
3. **Copy watch link** → send friends `https://watch.<domain>`. They sign in once (24 h), then click unmute.

Audio: your **microphone is never captured**. Sharing a **tab** includes only that tab's sound. **Entire screen** with system audio (Windows; Linux varies) includes everything you hear, Discord voices too. A single **window** has no sound. **Fullscreen games:** use borderless windowed.

## 7. Verify the lockdown (do this once, from outside)

From a browser/device **not** signed in to Cloudflare (e.g. a private window or phone on mobile data):

- [ ] `https://watch.<domain>` → Cloudflare login page, not the stream.
- [ ] `curl -sI https://watch.<domain>/live/whep` → `302` to `cloudflareaccess.com` (or `403`), never `200`/`404` from the server.
- [ ] `curl -sI https://golive.<domain>/live/whip` → same.
- [ ] Signed in as a **viewer**: `https://golive.<domain>` is refused.
- [ ] **Token check (layer 2) works on its own:** on the server, change one character of `STREAMER_AUD` in `~/webcast/webcast.env`, run `sudo ./setup.sh`, and sign in to `https://golive.<domain>`. It must fail with an Access/403 error from cloudflared even though Cloudflare let you log in. Put the right value back and re-run setup.
- [ ] `nmap -Pn -p 22,80,443,8080,8081,8889 <public-ip>` from outside → only 22 (and only from your IP), the rest filtered.

## Managing people

1. Edit `allowed-users.txt` on your machine.
2. `./cloudflare-sync.sh --with-tunnel` (updates the Cloudflare policies).
3. Copy it to the server and re-run setup (updates the server-side allowlist):
   ```bash
   scp allowed-users.txt ubuntu@<public-ip>:~/webcast/ && ssh ubuntu@<public-ip> 'cd ~/webcast && sudo ./setup.sh'
   ```

New publish password: `sudo ./setup.sh --reset-password`.

## Operating

```bash
cd ~/webcast
sudo docker compose ps
sudo docker compose logs -f               # auth failures, viewers connecting
sudo docker compose restart mediamtx      # drop all current viewers
```

Upgrades: bump image tags in `docker-compose.yml` (check MediaMTX release notes; the template targets **v1.21.4**), copy the folder over, `sudo ./setup.sh`. Security updates for Ubuntu install automatically.

Changing hostnames later: update `webcast.env`, re-run `./cloudflare-sync.sh --with-tunnel` (it creates apps/DNS for the new names; delete the old apps and DNS records in the dashboard), copy the folder over and re-run setup.

Lost `tunnel.json`: delete the `webcast` tunnel in Zero Trust → Networks → Tunnels, then re-run `./cloudflare-sync.sh --with-tunnel` (makes a new one) and setup.

## Oracle Always Free caveats

- **Idle reclamation**: Oracle may reclaim instances that look idle for a week. Upgrading to **Pay As You Go** stops that, and Always Free resources stay free. Set a **£1 budget alert**.
- **Egress**: 10 TB/month free; 1080p60 is about 3.6 GB per viewer-hour.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| Cloudflare error 1033 / "tunnel not found" | `cloudflared` not running: `sudo docker compose logs cloudflared` |
| Signed in but "Forbidden" | Email not in `allowed-users.txt` (lowercase, re-run setup) |
| Signed in but blank / error from cloudflared about Access | AUD tag in `webcast.env` doesn't match that hostname's Access app |
| Page loads, video never starts | UDP 8189 missing in the security list, or wrong `PUBLIC_IP` |
| Go live says "Lost contact with the server" | Cloudflare session expired: reload the page |
| OBS instead of browser | *Service: WHIP*, *Server* `https://golive.<domain>/live/whip`, *Bearer Token* `<user>:<password>`. Cloudflare Access blocks OBS unless you add a **service token**, so not set up by default |
