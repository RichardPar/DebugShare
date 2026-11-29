# DebugShare

A small self-hosted file dump and serial-debug tool:

- **Login** with an admin **user manager**, and **invite codes** so people can create their own account
- An admin **Status** page: who's logged in, live connections, IP addresses and login attempts
- A **private file space per user**, with folders
- **Drag & drop** uploads — files or whole folders — chunked and resumable
- **Share** files/folders with specific users (*view* or *edit*)
- An interactive **serial terminal** in the browser (Web Serial + xterm.js),
  shareable live with specific users (*watch* or *type & control*), with log
  saving and auto-reconnect when the device is unplugged or resets

One static binary (~2.5 MB, pure Rust, no database). Users, shares and invites
are three small JSON files; all web assets (including xterm.js) are embedded.

## Deployment (current)

| | |
|---|---|
| Public URL | the HTTPS address (Cloudflare Tunnel) |
| LAN URL | `http://<box-ip>:8090` |
| Host | Linux box (Armbian bookworm, aarch64) |
| App service | `debugshare` — binary `/usr/local/bin/debugshare`, data `/var/lib/debugshare`, runs as user `debugshare` |
| Tunnel service | `cloudflared-debugshare` — tunnel `<tunnel-id>`, token in `/etc/cloudflared/debugshare.token` (root, 600) |

Both services are enabled at boot. The tunnel is token-based (remotely managed):
its public hostname → `http://localhost:8090` is set in the Cloudflare dashboard
(Zero Trust → Networks → Tunnels). Older files in `/etc/cloudflared/` belong to
other, unused tunnels and are not used by this service.

Useful commands on the box:

    systemctl status debugshare cloudflared-debugshare
    journalctl -u debugshare -f
    journalctl -u cloudflared-debugshare -f

## Build

Static arm64 binary (needs the `aarch64-unknown-linux-musl` Rust target and
`aarch64-linux-gnu-gcc` as linker — configured in `.cargo/config.toml`):

    cargo build --release --target aarch64-unknown-linux-musl
    # -> target/aarch64-unknown-linux-musl/release/debugshare

For local testing: `cargo build --release` and run
`DEBUGSHARE_DATA=./data ./target/release/debugshare`.

## Update the running box

    scp target/aarch64-unknown-linux-musl/release/debugshare <user>@<box-ip>:/tmp/
    ssh -t <user>@<box-ip> \
      'sudo install -m755 /tmp/debugshare /usr/local/bin/ && rm /tmp/debugshare && sudo systemctl restart debugshare'

What a restart does:

- **Kept:** files, users, shares and invites.
- **Lost:** web logins are held in memory, so everyone has to log in again. The
  Status tab's history (IPs, login attempts) also starts empty.
- **Serial:** after logging back in, the owner's Serial page re-attaches the
  last port by itself (with *auto-reconnect* on). Viewers click *Watch* again.

## Fresh install (new machine)

    sudo install -m755 debugshare /usr/local/bin/
    sudo useradd -r -s /usr/sbin/nologin -d /var/lib/debugshare debugshare
    sudo cp debugshare.service /etc/systemd/system/
    sudo systemctl daemon-reload && sudo systemctl enable --now debugshare
    journalctl -u debugshare | grep password      # initial admin password

On first start a user `admin` is created with a random password printed to the
log (or set `DEBUGSHARE_ADMIN_PASSWORD` before the first start). **Change it
straight away** via *Change password*.

### Cloudflare Tunnel

    curl -fsSLO https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-arm64.deb
    sudo dpkg -i cloudflared-linux-arm64.deb
    sudo cp cloudflared-debugshare.service /etc/systemd/system/
    # enter the tunnel token without it reaching shell history or logs:
    sudo bash -c 'umask 077; read -rsp "Tunnel token: " T; echo; printf %s "$T" > /etc/cloudflared/debugshare.token'
    sudo systemctl daemon-reload && sudo systemctl enable --now cloudflared-debugshare

Then add the public hostname → `http://localhost:8090` in the Cloudflare dashboard.

## Configuration (env vars, set in `debugshare.service`)

| Var | Default | |
|---|---|---|
| `DEBUGSHARE_BIND` | `0.0.0.0:8090` | listen address |
| `DEBUGSHARE_DATA` | `./data` | holds `home/<user>/`, `users.json`, `shares.json`, `invites.json`, `tmp/` |
| `DEBUGSHARE_ADMIN_PASSWORD` | random | first-run admin password only |
| `DEBUGSHARE_SECURE_COOKIE` | off | `1` adds `Secure` to the login cookie — only if the site is reached **exclusively** over HTTPS (it would break LAN http logins) |

## Using it

### Accounts & invite codes

Admins manage users in the **Users** tab (add, reset password, make/revoke
admin, delete). Below that, **Invite codes**: pick how many uses (1–25), an
expiry (1/7/30 days or never) and an optional note, then **Create invite** — the
sign-up link (`/signup#code=…`) is copied for you. New users open it (or click
*Have an invite code? Create an account* on the login page), choose a username
and password, and are logged straight in as a normal (non-admin) user. The list
shows who used each code; **Revoke** kills a code immediately. Codes look like
`CJ8X-XWH3-34R9` (no look-alike characters; case and dashes don't matter).

The code travels in the link's `#fragment`, which browsers never send to the
server, so it can't land in Cloudflare/proxy access logs or `Referer` headers.
The sign-up page also wipes it from the address bar and history as soon as it
loads. The app itself doesn't log request URLs. Remaining exposure is wherever
you paste the link (chat, email); single use plus expiry limits the damage.

Forgotten passwords: an admin resets them in the Users tab.

### Status (admins)

The **Status** tab refreshes every 5 s. The tab shows a red badge with the
number of failed logins in the last 24 h. It shows:

- **Summary:** users online now, login sessions, live connections, uploads in
  progress, IP addresses seen, failed logins (24 h), and server uptime.
- **Logged in:** every active session with user, IP, browser, when they logged
  in and when they were last active. *Online* means a request in the last 30 s;
  open pages poll every 5 s. **Log out** ends that session immediately, but it
  doesn't lock the account; use *Reset password* or *Delete* in Users for that.
- **Live connections:** attached serial ports (label, open/baud, who it's
  shared with), people watching ports, and unfinished chunked uploads.
- **IP addresses:** every address that reached the server, with the accounts
  seen from it, request count, successful and failed logins, and first/last
  seen.
- **Login attempts:** logins and invite sign-ups, each ok or failed with the
  reason (*wrong password*, *unknown user*, *bad invite code*, *username taken*).
  Tick *failed only* to filter.

Each address is tagged with how it arrived:

- *tunnel*: via Cloudflare. The real client IP comes from `CF-Connecting-IP`.
- *direct*: straight to port 8090 on the LAN.
- *local*: from the box itself.

Forwarding headers are only trusted from localhost, where cloudflared connects
from. A LAN client can't fake its address.

All of this is in memory and starts empty after a restart. Keeps up to 1000
addresses and 500 attempts. Failed attempts and new sign-ups are also written
to the service log with their IP:

    journalctl -u debugshare | grep -E 'Failed|New account'

### Files & sharing

- **My files** is private to you. Create folders, drag files *or folders* onto
  the page (structure is kept), or click the drop area to pick files.
- **Share** on any item → pick users: *Can view*, or for folders *Can edit*
  (upload, create folders, delete inside it). Shared items show a
  `shared · N` tag.
- Recipients see it under **Shared with me**.
- Deleting an item removes its shares; deleting a user deletes their files and shares.

Uploads go in 32 MB chunks, so they pass Cloudflare's 100 MB request cap. Each
chunk retries on network errors, and the upload resumes from the last chunk the
server confirmed. Each upload has a ✕ cancel button. Reloading or closing the tab
abandons an upload (partial data is cleaned up after 2 h).

### Serial terminal

**Serial** tab → **Choose port…** picks a serial port on *your own* computer.

- A real terminal (xterm.js): type directly; arrows, Ctrl-C and colours work.
  *Enter sends* chooses CR / LF / CRLF.
- **Open / Close** the port; change the **baud** live (it reopens at the new rate).
- **⤢ Maximize** fills the browser window — **Esc** or *⤡ Restore* to go back
  (while maximized, Esc is not sent to the device).
- **Save log** downloads the whole session (up to 50 MB) as text.
- **auto-reconnect** (on by default): if the device is unplugged or drops off
  USB while resetting (ESP32 native USB, Pico…), the port stays attached and
  shared, and viewers see *device unplugged – waiting*. The port reopens at the
  same baud when the device is plugged back in. After a page reload the last
  port is re-attached without the picker, with its label, baud, Enter mode and
  sharing. *Detach port* forgets it. Only works for USB adapters, which are
  recognised by vendor/product ID. With two identical adapters it may pick
  either.

**Sharing a port:** it's private until you click **Share…** and pick users,
each *Can watch* or *Can type & control* (type, open/close, change baud).
Only those users see it under *Ports shared with you*; viewers get the last
64 KB of output on joining. Removing someone disconnects them immediately.
Permissions are enforced by the server.

**Connection drops:** the server pings every serial WebSocket every 30 s, so
idle links aren't cut by Cloudflare's ~100 s idle timeout. If a link drops
anyway, the owner's page reconnects. Viewers keep their screen and rejoin
the same port (same owner and label) automatically for up to 10 minutes.
Returning to the window puts keyboard focus back in the terminal.

If a port won't open, a hint panel appears under the toolbar with the likely
fix for your OS (on Linux, a ready-made udev rule with the adapter's vendor ID
filled in) and a *Try again* button.

**Browser requirements:** attaching a port needs **Chrome, Edge or Chromium**
and **HTTPS** (use the HTTPS address — the LAN http address can
watch/type into shared ports but can't attach one).

## Troubleshooting

### Chromium lists the port but won't open it (Linux)

Serial devices (`/dev/ttyACM*`, `/dev/ttyUSB*`) are usually `root:dialout`
mode 660, so your user can't open them. ModemManager may also grab ACM
devices for a few seconds after plug-in.

**Fix without logging out** — let the logged-in desktop user access the device
automatically on plug-in, and keep ModemManager off it (here for WCH chips,
vendor `1a86`, e.g. CH340/CH9102/CH343 on ESP32 boards):

    echo 'SUBSYSTEM=="tty", ATTRS{idVendor}=="1a86", TAG+="uaccess", ENV{ID_MM_DEVICE_IGNORE}="1"' \
      | sudo tee /etc/udev/rules.d/70-serial-uaccess.rules
    sudo udevadm control --reload-rules && sudo udevadm trigger --subsystem-match=tty --action=add
    getfacl /dev/ttyACM0 | grep "$USER"     # expect user:<you>:rw-

The file name must sort before `73-seat-late.rules` (hence `70-`). For other
adapters add a line with their vendor ID (`udevadm info -q property /dev/ttyACM0 | grep VENDOR_ID`),
e.g. `0403` FTDI, `10c4` CP210x, `2e8a` Raspberry Pi Pico, `303a` Espressif native USB.

**Permanent alternative** (needs a fresh login): `sudo usermod -aG dialout $USER`
(`uucp` on Arch).

Also check nothing else holds the port: `fuser -v /dev/ttyACM0`
(Arduino IDE / PlatformIO monitor, `screen`, `minicom`…).

### The serial terminal stops working / a viewer gets disconnected

- **Typing does nothing after switching windows:** click into the terminal.
  The page also does this for you when you come back.
- **Viewer's terminal froze:** the server pings every 30 s to keep Cloudflare
  from dropping idle links. If a link drops anyway, the viewer reconnects on
  its own and the terminal says so. If the owner's port is really gone (tab
  closed, *Detach*), viewers see *owner detached the port* and stop trying after
  10 minutes.
- **Device reset or replugged, port stays closed:** check *auto-reconnect* is
  ticked. On Linux the udev rule above must cover the device, otherwise the
  reopen fails with a permission error after every replug.

### Status tab shows 127.0.0.1 for tunnel visitors

The tunnel's public hostname must point at `http://localhost:8090`.
cloudflared then adds `CF-Connecting-IP` with the real client address.
Another reverse proxy on the box works too, if it sets `X-Forwarded-For`.

### Uploads over 100 MB fail

They shouldn't any more (chunked). If a script uses the single-request
`POST /api/upload` endpoint, send it to the LAN address instead of the tunnel.

### Can't reach the HTTPS address right after setup

Local DNS may have cached the "doesn't exist" answer; wait ~30 min or
`resolvectl flush-caches`.

## Security notes

- Passwords are argon2-hashed; login cookies are HttpOnly + SameSite=Strict;
  failed logins are delayed 0.5 s and recorded with the client IP (Status tab +
  service log). There is no lockout — consider
  **Cloudflare Access** in front of the public hostname for an extra login gate.
- All file paths are confined to the user's home or the shared item;
  cross-site WebSocket connections are rejected.
- Invite sign-ups with a wrong code are delayed 0.7 s and logged. Codes are
  single-use by default, expire, and never appear in request URLs.
- The Status tab only trusts `CF-Connecting-IP` / `X-Forwarded-For` from
  localhost (cloudflared), so recorded IPs can't be spoofed from the LAN.
- `users.json`, `shares.json` and `invites.json` are written atomically with
  mode 600.
- The first-run admin password is printed to the service log. Change it.

## API (for scripts)

All endpoints need the `debugshare_session` cookie from `POST /login`
(form fields `username`, `password`). `root` is `me` or a share id.

| Method | Path | |
|---|---|---|
| GET | `/api/files?root=&dir=` | list a folder |
| POST | `/api/folders` `{root, path}` | create folder |
| DELETE | `/api/files?root=&path=` | delete file/folder |
| GET | `/files/{root}/{path}` | download |
| POST | `/api/upload?root=&dir=` | single-request multipart upload |
| POST | `/api/upload/start` `{root, dir, name, size}` | chunked upload → `{id, chunk}` |
| PUT | `/api/upload/{id}?offset=N` | raw chunk bytes → `{received}` (409 + `received` on mismatch) |
| POST | `/api/upload/{id}/finish` | complete → `{name}` |
| GET/POST | `/api/shares` `{path, user, write}` | list / create-or-update your shares |
| DELETE | `/api/shares/{id}` | revoke (owner) or remove from your list (recipient) |
| GET | `/api/shared-with-me` | items shared with you |
| GET/POST/PUT/DELETE | `/api/users…` | user manager (admin) |
| GET/POST | `/api/invites` `{note, uses, days}` | list / create invite codes (admin) |
| DELETE | `/api/invites/{code}` | revoke an invite (admin) |
| GET | `/api/status` | sessions, connections, uploads, IPs, login attempts (admin) |
| DELETE | `/api/status/sessions/{id}` | log out one session (admin) |
| POST | `/api/signup` `{code, username, password}` | create an account with an invite (no login needed; code in the body, never the URL) |
| POST | `/logout` | end your session |
| GET | `/api/me` | `{username, admin}` |
| POST | `/api/me/password` `{current, new}` | change your password |
| GET | `/api/people` | other users (for share pickers) |
| GET | `/api/streams` | serial ports you own or that are shared with you |
| WS | `/ws/serial/publish?label=` | attach a port (owner's browser) |
| WS | `/ws/serial/view/{id}` | watch / type into a shared port |

Example:

    curl -c jar -d 'username=me&password=…' http://<box-ip>:8090/login
    curl -b jar -F file=@crash.log 'http://<box-ip>:8090/api/upload?root=me&dir=logs'

## Project layout

    src/main.rs      auth, sessions, user manager, routes, startup
    src/files.rs     per-user file spaces, folders, downloads, sharing
    src/invites.rs   invite codes and self sign-up
    src/status.rs    admin status: client IPs, sessions, connections, login attempts
    src/uploads.rs   chunked/resumable uploads
    src/serial.rs    serial port relay (WebSockets), per-user port sharing
    static/          index.html, login.html, signup.html, vendor/ (xterm.js 6, fit addon — MIT)
    debugshare.service, cloudflared-debugshare.service   systemd units
