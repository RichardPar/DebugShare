<p align="center"><img src="docs/logo.png" width="160" alt="DebugShare logo"></p>

<h1 align="center">DebugShare</h1>

<p align="center"><b>Share the serial port, the files, the chat and the call: bring up hardware together, from anywhere.</b></p>

## Why this exists

I'm an embedded software engineer and I work remotely. A lot of the time the
hardware I'm writing code for isn't on my desk. It's on a bench somewhere else,
with someone next to it who can plug things in, press reset and tell me what
the LEDs are doing.

Bringing up a board like that usually means juggling several tools: one for
chat, another for a call, a file-sharing service for firmware images and logs,
and some way to see the serial console, which usually means asking for
copy-pasted output or screenshots of a terminal.

DebugShare puts all of that in one place, in the browser, on a box we control:

- **Shared serial port:** the person next to the hardware plugs the board into
  their computer and attaches the port in the browser. I can watch the console
  live, or type into it, from wherever I am. No drivers or remote-desktop tools
  are needed on either side.
- **Bring-up sessions:** a call (with screen sharing or a camera pointed at the
  board) running alongside the serial console, so we can debug it together as
  it happens.
- **Files:** firmware builds go one way, logs and core dumps come back the
  other, without email attachment limits or a third-party file service.
- **Chat:** for everything in between, with history to look back on.

The goal is simple: get the hardware working, even when the engineer and the
hardware are in different places.

## What it does

A small self-hosted file dump and serial-debug tool:

- **Login** with an admin **user manager**, and **invite codes** so people can create their own account
- A **messenger** for groups (1:n, up to 32 people) as well as direct chats
  between two friends, with friend requests, photos, files, emoji and GIFs
- **Video and voice calls** in any chat, including group calls, with screen
  sharing, camera/mic pickers and a call window you can move and resize. Media
  goes direct between browsers when possible, otherwise through the tunnel
- An admin **Status** page: who's logged in, live connections, IP addresses and login attempts
- A **private file space per user**, with folders
- **Drag & drop** uploads — files or whole folders — chunked and resumable
- **Share** files/folders with specific users (*view* or *edit*)
- An interactive **serial terminal** in the browser (Web Serial + xterm.js),
  shareable live with specific users (*watch* or *type & control*), with log
  saving and auto-reconnect when the device is unplugged or resets

One static binary (~3.3 MB, pure Rust, no database). Users, shares, invites,
friends and groups are small JSON files, and chat history is one JSON-lines file
per conversation. All web assets (including xterm.js) are embedded.

> **Plain HTTP only.** DebugShare has no TLS of its own: it serves plain HTTP
> and is meant to sit behind an HTTPS reverse proxy or tunnel (here, Cloudflare
> Tunnel). Don't expose port 8090 directly to the internet. Over plain HTTP,
> passwords and session cookies cross the network unencrypted, and browsers
> turn off calls, screen sharing and the serial terminal (they need HTTPS).
> The plain-HTTP LAN address is for trusted networks only.

The version is set in `Cargo.toml`. Run `debugshare --version` to see it; the
account menu and the admin Status page show it too.

## Screenshots

Demo accounts and data. The faces in the call screenshots are drawn cartoons fed in as fake cameras.

| | |
|---|---|
| ![My files](docs/screenshots/files.png) | ![Messenger](docs/screenshots/messenger.png) |
| **My files:** drag & drop uploads, folders, sharing | **Messenger:** chats, groups, calls |
| ![User manager](docs/screenshots/users.png) | ![Status](docs/screenshots/status.png) |
| **User manager** and invite codes (admin) | **Status:** sessions, connections, IPs, logins (admin) |
| ![Group video call](docs/screenshots/call-video.png) | ![Voice call](docs/screenshots/call-audio.png) |
| **Video call** with a group (screen sharing, mute, camera pickers) | **Voice call:** a compact window, with a ring on whoever is talking |

<img src="docs/screenshots/account-menu.png" alt="Account menu" width="340" align="right">

The account menu, with the running version at the bottom.

<br clear="right">

## Deployment

| | |
|---|---|
| Public URL | `https://<your-hostname>` (Cloudflare Tunnel or another HTTPS proxy) |
| LAN URL | `http://<box-ip>:8090` |
| Host | any Linux box (built here for aarch64) |
| App service | `debugshare` — binary `/usr/local/bin/debugshare`, data `/var/lib/debugshare`, runs as user `debugshare` |
| Tunnel service | `cloudflared-debugshare` — token in `/etc/cloudflared/debugshare.token` (root, 600) |

Both services are enabled at boot. The tunnel is token-based (remotely managed):
its public hostname → `http://localhost:8090` is set in the Cloudflare dashboard
(Zero Trust → Networks → Tunnels).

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

Bump `version` in `Cargo.toml` first, so you can tell which build is running.

    scp target/aarch64-unknown-linux-musl/release/debugshare <user>@<box-ip>:/tmp/
    ssh -t <user>@<box-ip> \
      'sudo install -m755 /tmp/debugshare /usr/local/bin/ && rm /tmp/debugshare && sudo systemctl restart debugshare'

To check the new build is running: `journalctl -u debugshare -n 20 | grep listening`
shows `DebugShare <version> listening on …`.

Scripts and styles are requested with a version tag (`?v=…`) built from their
contents, so after an update neither browsers nor Cloudflare's cache serve stale
copies; no cache purge is needed.

What a restart does:

- **Kept:** files, users, shares, invites, friends, groups and chat history.
- **Lost:** web logins are held in memory, so everyone has to log in again. The
  Status tab's history (IPs, login attempts) also starts empty.
- **Calls:** calls in progress end. The chat records them with the length so far.
- **Serial:** after logging back in, the owner's Serial page re-attaches the
  last port by itself (with *auto-reconnect* on). Viewers click *Watch* again.

### Backup

Everything lives in `/var/lib/debugshare`: users, shares, invites, friends,
groups, chat history (`chat/`) and everyone's files (`home/`). `tmp/` holds
unfinished uploads and can be skipped. A copy taken while the service runs is
fine, because the JSON files are replaced atomically and chat files are only
appended to:

    sudo tar -C /var/lib -czf debugshare-$(date +%F).tgz --exclude=debugshare/tmp debugshare

To restore, stop the service, unpack it back into `/var/lib`, then
`sudo chown -R debugshare: /var/lib/debugshare` and start the service again.

## Release packages

    ./packaging/build-release.sh

builds static binaries for **arm64** and **amd64** and writes to `dist/`:

| File | For |
|---|---|
| `debugshare_<ver>_arm64.deb`, `debugshare_<ver>_amd64.deb` | Debian, Ubuntu, Raspberry Pi OS, Armbian |
| `debugshare-<ver>-linux-arm64.tar.gz`, `…-amd64.tar.gz` | any Linux with systemd |
| `SHA256SUMS-<ver>` | checksums |

The binaries are static (musl), so one package works on any distro version.
The script needs the `aarch64-unknown-linux-musl` and `x86_64-unknown-linux-musl`
Rust targets, `aarch64-linux-gnu-gcc` and `dpkg-deb`.

Both packages install the same service: it runs as the `debugshare` user, keeps its
data in `/var/lib/debugshare`, and reads settings from `/etc/default/debugshare`.
That file is never overwritten by an upgrade.

## Fresh install (new machine)

**Debian/Ubuntu (.deb):**

    sudo apt install ./debugshare_0.1.0_amd64.deb      # or _arm64.deb
    sudo journalctl -u debugshare | grep password      # initial admin password

The service starts straight away. The binary is `/usr/bin/debugshare`.
`sudo apt install` of a newer .deb upgrades and restarts it.
`sudo apt remove debugshare` stops and removes it; data in `/var/lib/debugshare`
is kept, even on purge.

**Any systemd Linux (.tar.gz):**

    tar xzf debugshare-0.1.0-linux-amd64.tar.gz        # or -arm64
    cd debugshare-0.1.0-linux-amd64
    sudo ./install.sh
    sudo journalctl -u debugshare | grep password      # initial admin password

This installs `/usr/local/bin/debugshare` and `/etc/systemd/system/debugshare.service`.
Running `install.sh` from a newer tarball upgrades and restarts it, and
`sudo ./uninstall.sh` removes it (data and settings are kept).

**By hand:**

    sudo install -m755 debugshare /usr/local/bin/
    sudo useradd -r -s /usr/sbin/nologin -d /var/lib/debugshare debugshare
    sudo cp debugshare.service /etc/systemd/system/
    sudo systemctl daemon-reload && sudo systemctl enable --now debugshare
    journalctl -u debugshare | grep password      # initial admin password

Change settings in `/etc/default/debugshare` (see `packaging/debugshare.default`),
then `sudo systemctl restart debugshare`.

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

## Configuration (env vars, set in `/etc/default/debugshare`)

Defaults are in `debugshare.service`; anything in `/etc/default/debugshare`
overrides them.


| Var | Default | |
|---|---|---|
| `DEBUGSHARE_BIND` | `0.0.0.0:8090` | listen address |
| `DEBUGSHARE_DATA` | `./data` | holds `home/<user>/`, `users.json`, `shares.json`, `invites.json`, `friends.json`, `groups.json`, `presence.json`, `chat/`, `gifs/` + `gifs.json`, `settings.json`, `tmp/` |
| `DEBUGSHARE_ADMIN_PASSWORD` | random | first-run admin password only |
| `DEBUGSHARE_QUOTA` | `10G` | default storage per user (`500M`, `10G`, `1T`, `unlimited`); admins can override it per user |
| `DEBUGSHARE_GIF_LIBRARY` | `2G` | total size of the shared GIF library |
| `DEBUGSHARE_ICE` | Cloudflare STUN | JSON list of STUN/TURN servers browsers use to find a direct route for calls, e.g. `[{"urls":"stun:stun.cloudflare.com:3478"}]`. `[]` = direct links only on the same LAN |
| `DEBUGSHARE_SECURE_COOKIE` | off | the cookie is already `Secure` for HTTPS (tunnel) visitors; `1` forces it for everyone — only if nobody uses the plain-http LAN address |

## Using it

### The header

*My files*, *Shared with me* and *Serial* are tabs across the top. On the right
are the 💬 Messenger button and a round icon with your initials, which opens your
account menu (*Change password*, *Log out*, and the running version). Admins also get a **☰** menu on the
left with *User management*, *Settings* and *Status*. A red dot on ☰ means there
were failed logins in the last 24 h. When the window is narrow (or a wide
messenger is docked), the tabs move into ☰ too.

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

### Settings (admins)

**KLIPY GIF search:** tick *Enable KLIPY*, paste the app key from
[partner.klipy.com](https://partner.klipy.com/api-keys), pick a content filter
(high, medium, low or off; medium by default) and *Save*. *Test key* asks KLIPY
for one trending GIF from your browser. That only works once KLIPY is saved as
on and the page has been reloaded, because until then the browser's security
policy blocks KLIPY. People see the KLIPY tab after reloading.

How it works, following KLIPY's integration rules:
- **Direct from the browser:** browsers call `api.klipy.com` and load media
  from `static.klipy.com` themselves. The server never proxies or caches KLIPY,
  so KLIPY sees users' IP addresses.
- **The key is visible to users:** while KLIPY is on, the key is sent to
  logged-in pages, and the security policy allows those KLIPY domains. When it's
  off, neither happens and browsers never contact KLIPY. KLIPY GIFs already in
  chats then show as a placeholder.
- **Anonymous IDs:** each user is identified to KLIPY by a random ID
  (`customer_id`), never their username. When someone sends a KLIPY GIF, their
  browser tells KLIPY's share endpoint, as KLIPY asks.
- **URL check:** the server only accepts KLIPY messages whose media URL is on
  `https://static.klipy.com`, `static1` or `static2`.
- **Storage:** everything is kept in `settings.json`.
- **Ads:** leave ads switched off for the key in KLIPY's dashboard. Ad entries
  aren't shown.

### Status (admins)

The **Status** tab refreshes every 5 s. The tab shows a red badge with the
number of failed logins in the last 24 h. It shows:

- **Summary:** users online now, login sessions, live connections, uploads in
  progress, IP addresses seen, failed logins (24 h), and server uptime with the running version.
- **Logged in:** every active session with user, IP, browser, when they logged
  in and when they were last active. *Online* means a request in the last 30 s;
  open pages poll every 5 s. **Log out** ends that session immediately, but it
  doesn't lock the account; use *Reset password* or *Delete* in Users for that.
- **Live connections:** attached serial ports (label, open/baud, who it's
  shared with), people watching ports, calls in progress (who is in them), and
  unfinished chunked uploads.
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

### Messenger

The **💬 Messenger** button in the header opens the messenger as a panel over
whatever you're doing. Files, Shared, Serial and the other tabs keep working
underneath, so you can chat or be in a call while watching a serial port or
dropping files. The panel has three modes, all remembered:

- **Floating:** drag it by its title bar and resize it from the bottom-right
  corner.
- **⇥ Dock:** pins it to the right edge and the page shrinks to make room. Drag
  its left edge to change the width. *⧉ Float* undocks it.
- **⧉ Pop out:** opens it in its own browser window, for example on a second
  monitor; calls work there too. While the pop-out is open, the Messenger button
  brings that window forward, and only the pop-out plays sounds and shows
  desktop notifications. Incoming-call banners still show in both.
- **✕** hides the panel. Messages, unread counts and incoming calls keep
  arriving. In a narrow panel the chat list and the open chat take turns (←
  goes back).

Inside the messenger:

- **Friends:** type a username and click **Add**. They get a request to
  **Accept** or **Decline**. If you both ask each other, you're friends straight
  away. Only friends can message or call each other. *⋯ → Remove friend* undoes
  it; the history is kept.
- **Your status:** pick *Online*, *Busy*, *Away* or *Appear offline* in your
  account menu (the round icon with your initials). Friends see a green, red or
  amber dot on your picture, and the word under your name in a chat. Your choice
  is kept until you change it, even across logins and server restarts; when you
  have no page open, friends see you as offline whatever you picked.
  - **Busy:** messages, nudges and winks arrive silently, with no sound, pop-up
    or desktop notification. Calls still ring.
  - **Away:** just shows you're not at your desk.
  - **Appear offline:** friends see you as offline and can't ring you. You can
    still use everything, and they can still see *Seen* on messages you read.
- **Chats:** chats are 1:n. **New group** makes a group with any of your
  friends (up to 32 people), and every friend also has a direct chat with you. In a group, *⋯* lets you rename it, add your
  own friends, see members, or leave. The person who created the group can
  remove people.
- Messages arrive instantly, with *typing…* and *Seen* / *Seen by …*, unread
  counts on the tab, a sound, and an optional desktop notification (*🔔 Notify
  me*) when the tab is in the background. Links are clickable. Enter sends,
  Shift+Enter adds a new line.
- **Deleting:** hover one of your own messages (text, photo, file or GIF) and
  click 🗑 (on touch screens it's always faintly visible). It's deleted for
  everyone straight away and leaves a *🪦 This message was deleted* line.
  - Only the sender can delete a message.
  - The stored copy is wiped too: only who sent it and when are kept.
  - A deleted photo or file can no longer be opened from the chat, but the file
    itself stays in your own files until you delete it there.

**Photos, videos and files in chat:**
- To send, drag them onto an open chat, paste a screenshot (Ctrl+V) in the
  message box, or click 📎.
- Each file uploads in 32 MB pieces with a progress bubble (✕ cancels), so
  large videos get past Cloudflare's 100 MB limit.
- **Images** show inline (click for full size). **Videos** and **audio** play
  right in the chat, with seeking; a new message arriving doesn't interrupt
  playback. Other files show as a download card. Each media item also has a
  download link.
- Attachments are stored in the sender's **Chat attachments** folder in My
  files, so they count against the sender's quota. If the sender deletes one
  there, it disappears from the chat ("deleted by the sender").
- Only members of that conversation can open them.
- **Safety:** what's shown inline is decided by the file's actual contents, not
  its name. PNG, JPEG, GIF and WebP images, MP4/MOV/WebM video, and
  MP3/M4A/Ogg/WAV audio display inline. Everything else, including SVG and
  HTML, can only be downloaded. Inline files are served under a sandboxing
  security policy.
- iPhone HEVC videos may not play in Chrome; use the download link.

**Emoji, nudges, winks, memes and GIFs** (buttons next to the message box):
- **😊 Emoji picker:** categories plus your recently used emoji.
- **Classic emoticons:** typed text shows as emoji, for example `:)` `:D` `;)`
  `:(` `:P` `:'(` `<3` `(y)` `(n)` `(l)` `(k)` `(f)` `(c)` `(b)` `(pi)` `(*)`
  `(i)` `(bug)` `(fire)`. The message keeps what was typed. A message that is
  just 1–4 emoji shows big.
- **✨ → 📳 Nudge:** shakes the other person's messenger with a buzz and pops it
  open on that chat.
- **✨ → Winks:** full-window animations for everyone in the chat: hearts,
  confetti, laugh, fire, applause, party. Each has a ▶ replay button in
  the chat. Nudges and winks are limited to one every 5 s per person per chat.
- **✨ → 🖼 Make a meme:** classic white-and-black caption text over your own
  picture, a pasted screenshot, or a plain background. It's sent as a photo.
  Every photo in a chat also has a **😂 Meme** link to remix it.
- **GIF:** a **shared GIF library** for everyone on this DebugShare, like
  GIPHY but self-hosted, with no outside service. GIFs play in the picker;
  click one to send it.
  - Tabs: *🔥 Popular* (most sent), *🆕 New* and *⭐ Mine*.
  - Category chips match KLIPY's categories, in the same order: *Hello, LOL,
    Happy Birthday, Thank You, Excited, Yes, No, Sorry, Happy, Sad, Thumbs Up,
    Scared*. Each is an exact tag (`hello`, `lol`, `happy-birthday`, `thank-you`,
    `excited`, `yes`, `no`, `sorry`, `happy`, `sad`, `thumbs-up`, `scared`), so add
    one when tagging a GIF to file it there. GIFs in none of them are under *All*
    and found by searching. Categories combine with search and the tabs.
  - **KLIPY** (optional, an admin switches it on in *Settings*): a *📚 Library |
    KLIPY* switch at the top of the picker. KLIPY shows trending GIFs, KLIPY's
    own categories and *Search KLIPY*, in KLIPY's order, with more loading as you
    scroll. Clicking one sends it; the chat shows it straight from KLIPY's media
    servers (KLIPY GIFs aren't copied into the library).
  - **Adding to the library:**
    - **➕ Upload** a GIF, WebP, PNG/JPEG sticker or short MP4/WebM clip;
    - **⭐ GIF** under any photo or video in a chat;
    - **🎥 Make a GIF:** record 2–5 s from your camera with optional caption
      text, then save to the library and send it.
  - Each GIF needs tags; search matches tags by prefix ("lgt" finds `lgtm`).
  - Clips loop silently in chat like GIFs.
  - Whoever added a GIF, or an admin, can re-tag (✎) or delete (✕) it.
  - Each item is at most 8 MB, and the library at most `DEBUGSHARE_GIF_LIBRARY`
    (2 GB). It doesn't count against personal quotas.

#### Video and voice calls

![Incoming call](docs/screenshots/call-ringing.png)

📞 *Call* (voice) or 🎥 *Video* in any chat, including groups. Every
online member's open pages ring, with *Answer*, *Answer audio only* or
*Decline*. Unanswered calls stop after 45 s. A group call keeps going while
anyone is in it, and members can **Join** a call already in progress from the
chat header. During a call:

![Group video call](docs/screenshots/call-video.png)

- *Mute*, *Camera on/off* and *Share screen* (a window, tab or the whole
  screen).
- **Camera / microphone pickers** appear when you have more than one. On phones
  the cameras are listed as *Front camera* / *Back camera*. **🔄** flips to the
  next camera. You can switch mid-call, and the choice is remembered for the
  next call. Your own preview is mirrored only for front-facing cameras.
- The call opens in **its own frame** over the page, so files, serial and the
  messenger stay usable. Drag it by its title bar and resize it from the
  bottom-right corner; its position and size are remembered. **⤢** (or
  double-clicking the title bar) fills the browser window and **⤡** goes back;
  **⛶** is true full screen. Double-click a person to view just them full
  screen. In a small frame the buttons shrink to icons.
- **Voice (audio-only) calls stay compact:** just avatars and names, with a green
  ring on whoever is talking and 🔇 on anyone muted. The frame expands to the
  video layout when anyone starts video or shares a screen, and shrinks back
  when all video stops. Each layout remembers its own size.
- Each person's tile says whether their media comes **direct** or **via
  server**.
- The chat gets a call entry: length and who joined, or *missed* / *declined*.

How call media travels:

- Each browser compresses its own mic (Opus, 32 kbit/s) and camera (VP8 or
  H.264, 640×360 at 15 fps, about 450 kbit/s; screen share 1280×720 at about
  1.2 Mbit/s). It uses the browser's built-in WebCodecs, so no plugins.
- For each pair of people the browsers first try a **direct link** (a WebRTC
  data channel, using STUN to find a route). This works on the same LAN and
  across many home routers.
- If there's no direct route within 10 s, or it drops later, that pair's media
  goes **through the tunnel**. The server forwards the compressed frames over a
  call WebSocket without decoding them. A group call can mix both.
- **Cloudflare limits:**
  - The call WebSocket only carries frames under 1 MB.
  - Each browser replaces its call connection with a fresh one before it has
    carried 64 MB, and reconnects by itself if it drops. A long call never hits
    a per-connection limit.
  - Chat and control messages use a separate small socket, capped at 256 KB per
    message.
- **When a link is slow,** video frames are dropped (never audio) and the
  picture recovers at the next keyframe. Audio has a small jitter buffer of
  about 60–350 ms.
- **Through the tunnel,** each person uploads their stream once and the server
  copies it to everyone else. Every viewer downloads everyone else's stream.
  Plan for roughly 0.5 Mbit/s per camera per viewer.

Calls need **HTTPS** (the public address, or `localhost`) and a current Chrome,
Edge, Firefox or Safari. The LAN `http://` address can chat but not call.
Use headphones if you hear echo.

### Files & sharing

- **My files** is private to you. Create folders, drag files *or folders* onto
  the page (structure is kept), or click the drop area to pick files.
- **Share** on any item → pick users: *Can view*, or for folders *Can edit*
  (upload, create folders, delete inside it). Shared items show a
  `shared · N` tag.
- Recipients see it under **Shared with me**.
- Deleting an item removes its shares; deleting a user deletes their files and shares.

**Storage quota:**
- Each user has a storage limit: the default from `DEBUGSHARE_QUOTA` (10 GB),
  or their own, which an admin sets in **Users → Quota…** (`500M`, `5G`, `1T`,
  `unlimited` or `default`).
- My files shows a usage bar, red from 90%.
- Files uploaded into a folder someone shared with edit rights count against
  the **folder owner**.
- Unfinished uploads are counted as soon as they start, so several parallel
  uploads can't overshoot.
- An upload that wouldn't fit is refused straight away with how much space is
  left. Deleting files frees space immediately.
- As a backstop, uploads are refused if they'd leave less than 2 GB free on
  the server's disk.
- Chat history and the messenger aren't counted.

Uploads go in 32 MB chunks, so they pass Cloudflare's 100 MB request cap. Each
chunk retries on network errors, and the upload resumes from the last chunk the
server confirmed. Each upload has a ✕ cancel button. Reloading or closing the tab
abandons an upload (partial data is cleaned up after 2 h).

### ESP32 flasher

**ESP32** tab: flash a board plugged into *your own* computer (ESP32 family and
ESP8266). Same browser requirements as the serial terminal.

1. **Choose port…** (or use the one already attached on the Serial tab).
2. Add the firmware: `.bin` files from your computer, or from DebugShare (your
   own files and ones shared with you). Offsets are filled in from the file
   names; a merged/factory image goes at `0x0`.
3. **Flash**. Each file is verified after writing and the board is reset.

Images built for a different chip, overlapping offsets and files too big for the
board are refused before anything is written. If the port is attached on the
Serial tab it is borrowed and reopened afterwards, so people watching it see the
new firmware boot. Only the person with the board can flash it; viewers can't.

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

### Calls: no picture / no sound / "via server" only

- **Buttons greyed out:** you're on the `http://` LAN address. Use the HTTPS
  address.
- **The browser asks for camera/mic permission once.** If you blocked it, allow
  it again from the padlock icon in the address bar.
- **"via server" between two people on the same LAN:** that's fine, just more
  traffic through the tunnel. Some networks block peer-to-peer UDP. A TURN
  server in `DEBUGSHARE_ICE` can help for remote people, but only if the browsers
  can reach it.
- **Choppy video through the tunnel:** someone's upload is too slow. Turn
  cameras off; audio keeps priority.

### Status tab shows 127.0.0.1 for tunnel visitors

The tunnel's public hostname must point at `http://localhost:8090`.
cloudflared then adds `CF-Connecting-IP` with the real client address.
Another reverse proxy on the box works too, if it sets `X-Forwarded-For`.

### Uploads over 100 MB fail

They shouldn't any more (chunked). If a script uses the single-request
`POST /api/upload` endpoint, send it to the LAN address instead of the tunnel.

### Can't reach the public hostname right after setup

Local DNS may have cached the "doesn't exist" answer; wait ~30 min or
`resolvectl flush-caches`.

## Security notes

**Logins and tokens**
- Passwords are hashed with Argon2 and must be at least 8 characters.
- Session tokens are 256-bit random values from the OS. They're only kept in
  memory and never written to logs or shown anywhere; the Status page uses a
  separate id.
- The login cookie is `HttpOnly` (scripts can't read it) and `SameSite=Strict`
  (other sites can't send it). It's also `Secure` (HTTPS-only) whenever you
  come through the tunnel; LAN logins over plain http still work.
- A login lasts 7 days after last use and 30 days at most.
- Changing your password logs out your other sessions. An admin resetting a
  password or deleting a user logs that user out everywhere.
- **Brute force:**
  - Every failed login waits 0.5 s.
  - After 10 failures in 15 minutes, an address (the real client IP behind
    Cloudflare) is blocked for the rest of those 15 minutes, even with the right
    password. Wrong invite codes count too.
  - A username that fails 5 times from anywhere answers 3 s slower for 15
    minutes.
  - Unknown and real usernames take the same time to answer, so nobody can
    probe which accounts exist.
  - Blocks and failures are in the service log and the Status tab.
- Invite codes have about 59 bits of randomness, are single-use by default,
  expire, and never appear in URLs that reach the server.
- The tunnel token is only in `/etc/cloudflared/debugshare.token` (root, 600),
  passed with `--token-file`, so it never shows on the command line or in
  process lists.

**Browser protections**
- Requests that change anything (POST/PUT/DELETE) are refused if they come
  from another site. That's on top of SameSite cookies and JSON-only APIs.
- WebSockets check their origin.
- Headers on every response:
  - `Content-Security-Policy`: scripts and connections only from this site, no
    framing, no plugins;
  - `X-Frame-Options: DENY` and `X-Content-Type-Options: nosniff`;
  - `Referrer-Policy`;
  - `Permissions-Policy`: camera, mic, screen and serial for this site only;
  - HSTS over HTTPS.
- Downloads are always sent as attachments (`application/octet-stream`), so an
  uploaded HTML or SVG file can't run scripts on the site. Everything users
  type is escaped before it's shown.

**Data and access**
- File paths are confined to the user's own folder or the shared item.
- Share, group, chat and call permissions are checked on the server for every
  request. A call's media socket only accepts the account that joined.
- On the box, `/var/lib/debugshare` is `0700` and new files are created private
  (`UMask=0077`), so other accounts on the machine can't read uploads, chats or
  password hashes. The service runs sandboxed (`systemd-analyze security
  debugshare` → 3.0 OK): no capabilities, a read-only system, no access to
  home folders.
- Limits:
  - per-user storage quotas, and uploads stop 2 GB before the disk is full;
  - 1 MB per serial/media message and 256 KB per chat message;
  - 32 unfinished uploads per user;
  - 96 MB per upload chunk.

**Known limits / your choices**
- **The LAN address is plain http,** so passwords and cookies cross the LAN
  unencrypted. If everyone can use the tunnel, set
  `DEBUGSHARE_BIND=127.0.0.1:8090` (tunnel only) and
  `DEBUGSHARE_SECURE_COOKIE=1`.
- **Calls relayed through the server and chat history aren't end-to-end
  encrypted.** Whoever controls the box can read them. Direct call links are
  encrypted browser to browser.
- **The first-run admin password is printed to the service log,** which members
  of `systemd-journal`/`adm` can read. Change it.
- **Cloudflare Access** in front of the public hostname adds a second login
  gate, for example email one-time codes.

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
| GET/POST/PUT/DELETE | `/api/users…` | user manager (admin); `PUT {quota: "5G"\|"unlimited"\|"default"}` sets a quota |
| GET/POST | `/api/invites` `{note, uses, days}` | list / create invite codes (admin) |
| DELETE | `/api/invites/{code}` | revoke an invite (admin) |
| GET | `/api/status` | version, sessions, connections, uploads, IPs, login attempts (admin) |
| DELETE | `/api/status/sessions/{id}` | log out one session (admin) |
| POST | `/api/signup` `{code, username, password}` | create an account with an invite (no login needed; code in the body, never the URL) |
| GET | `/api/friends` | friends, incoming and outgoing requests |
| POST | `/api/friends/request` `{user}` / `/api/friends/accept` `{user}` | ask / accept |
| DELETE | `/api/friends/{user}` | decline, cancel or unfriend |
| GET/POST | `/api/convs` `{name, members}` | your chats / create a group |
| PUT | `/api/convs/{id}` `{name?, add?, remove?}` | rename, add friends, remove (creator) |
| POST | `/api/convs/{id}/leave` | leave a group |
| GET | `/api/chat/{conv}?before=` | history (100 per page) |
| POST | `/api/chat/{conv}/read` | mark read |
| DELETE | `/api/chat/{conv}/msg/{id}` | delete one of your own messages for everyone |
| GET/POST | `/api/gifs?q=&cat=&sort=` / `?tags=` (raw body) | search (`q` matches tag prefixes, `cat` one exact tag; up to 1000 results) / add to the GIF library |
| POST | `/api/gifs/from-chat` `{conv, msg, tags}` | save a chat photo/video as a GIF |
| GET/PUT/DELETE | `/api/gifs/{id}` `{tags}` | GIF file / re-tag / delete (owner or admin) |
| GET | `/api/chat/{conv}/file/{id}` | a chat attachment (members only; byte ranges; `?download=1`) |
| GET | `/api/ice` | STUN/TURN servers for direct call links |
| WS | `/ws/messenger` | chat, presence, ringing, call control; send `{"t":"status","status":"online"\|"busy"\|"away"\|"offline"}` to set your status |
| WS | `/ws/call/{id}?peer=` | call media relay |
| POST | `/logout` | end your session |
| GET | `/api/me` | `{username, admin, storage: {used, limit}}` |
| POST | `/api/me/password` `{current, new}` | change your password |
| GET | `/api/people` | other users (for share pickers) |
| GET/PUT | `/api/admin/settings` `{klipy_enabled, klipy_key, klipy_filter}` | site settings (admin) |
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
    src/quota.rs     per-user storage quotas and disk-space guard
    src/gifs.rs      the shared GIF library
    src/messenger.rs friends, chats, groups, call control and media relay
    src/status.rs    admin status: client IPs, sessions, connections, login attempts
    src/uploads.rs   chunked/resumable uploads
    src/serial.rs    serial port relay (WebSockets), per-user port sharing
    docs/screenshots/  the README's screenshots
    static/          index.html, messenger.js, flash.js, login.html, signup.html, vendor/ (xterm.js 6, fit addon — MIT; esptool-js 0.7.1 — Apache-2.0)
    debugshare.service, cloudflared-debugshare.service   systemd units
    packaging/       build-release.sh (.deb + .tar.gz), install.sh, uninstall.sh, deb scripts, settings template
