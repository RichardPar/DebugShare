# DebugShare – release notes

## 0.1.1 — ESP32 flasher and status

- **ESP32 flasher:** a new *ESP32* tab flashes a board plugged into your
  computer, using firmware from your computer or from DebugShare files. It
  verifies what it writes, refuses images built for another chip, and borrows
  and returns the Serial tab's port.
- **Status:** choose *Online*, *Busy*, *Away* or *Appear offline* from your
  account menu. Friends see a coloured dot on your picture. *Busy* silences
  message sounds and notifications; *Appear offline* hides you and stops calls
  ringing you. The choice is kept in `presence.json`.
- **Calls via the server:** fixed video flashing for the first seconds (or
  never appearing) when a call went through the server. A viewer that missed
  the video settings now gets them again, keyframes are no longer requested
  every second, and a slow uplink drops a few frames instead of building up
  seconds of delay.

## 0.1.0 — Version number

- The version (from `Cargo.toml`) is in the account menu, on the admin Status
  page and in the startup log line. `debugshare --version` prints it.
- **Release packages:** `packaging/build-release.sh` builds a .deb and a
  .tar.gz (with `install.sh`) for arm64 and amd64. Settings can now live in
  `/etc/default/debugshare`, which upgrades never overwrite.
- The README has screenshots and a note that DebugShare speaks plain HTTP and
  belongs behind an HTTPS proxy or tunnel.

## 2026-11-29 (later) — Delete messages, tidier message box, GIF categories

### A tidier header
- **Account menu:** a round user icon with your initials, holding Change
  password and Log out.
- **Admin menu:** a ☰ menu with User management, Settings and Status (a red dot
  shows failed logins).
- **Narrow windows:** the tabs move into ☰, so the header stays on one line.

### 🗑 Delete your own messages
- Hover one of your messages and click 🗑. It's gone for everyone at once and
  becomes *🪦 This message was deleted*, which also shows in the chat list.
- Only the sender can delete. The stored copy keeps only who sent it and when.
- A deleted photo or file can't be opened from the chat any more, but stays in
  the sender's own files.

### A tidier message box
- 📎 😊 GIF ✨ are now flat icon buttons, and the message box and Send button
  line up at the same height.
- When the panel is docked (or narrow when floating), the message box and Send
  take the top row and the icons sit underneath, so the box is never squeezed.
- Pop-ups (emoji, GIF, ✨) open just above the message box, even when it has
  grown to several lines.

### KLIPY GIF search (optional)
- **Admin switch:** a new admin **Settings** tab, where you turn KLIPY on, enter
  the app key, choose the content filter and test the key.
- **Picker:** when it's on, the GIF picker gets a *📚 Library | KLIPY* switch.
  KLIPY shows Trending, KLIPY's categories and *Search KLIPY*, loads more as you
  scroll, and says "Powered by KLIPY".
- **Following KLIPY's rules:** browsers talk to KLIPY directly (no proxy or
  cache on the server), results stay in KLIPY's order in their own grid, and
  each send is reported to KLIPY with an anonymous per-user ID. When it's off,
  browsers never contact KLIPY.
- **URL check:** the server only accepts KLIPY media URLs.

### GIF library: 705 GIFs, categories matching KLIPY's
- **Categories:** 👋 Hello, 😂 LOL, 🎂 Happy Birthday, 🙏 Thank You, 🤩 Excited,
  ✅ Yes, ❌ No, 😔 Sorry, 😀 Happy, 😢 Sad, 👍 Thumbs Up, 😱 Scared. These are
  the same as KLIPY's categories, in KLIPY's order, and the KLIPY tab shows them
  with the same labels. A category is an exact tag, so "no" doesn't also match
  "nope".
- **Re-filed:** the library was sorted into these by each GIF's search term and
  Tenor tags. About 280 GIFs are in at least one category; the rest (angry,
  sleepy, work, animals and so on) are under All and found by searching.
- **KLIPY's categories:** at most 12, leaving out kissing, love and dancing.
- **Topped up:** 36 more Tenor GIFs, 18 each for 😱 Scared and 😔 Sorry, so each
  now has 24 (741 GIFs in all).
- **Picker styling:** Popular / New / Mine and the search box now match the
  Library | KLIPY switch.
- **The library:** the 36 Wikimedia GIFs were replaced by 705 popular GIFs
  collected from Tenor's public search pages (safe-search results, animated
  WebP, 194 MB). Each was checked by eye; politicians, adverts, swearing and
  anything risqué were left out. They're owned by `richard`. The Tenor page
  for each one is listed in `/var/lib/debugshare/gifs-credits.tsv`.
- **Picker:** shows up to 1000 GIFs per view (was 120). Tile captions skip the
  category word.

## 2026-11-29 — Emoji, nudges, winks, memes and a self-hosted GIF library

Everything runs on the box; there's no
GIPHY or other outside service. The message box has four new buttons:
📎 😊 **GIF** ✨.

### 😊 Emoji and emoticons
- **Emoji picker:** 8 categories plus your recently used emoji.
- **Classic emoticons** turn into emoji as you'd expect: `:)` `:D` `;)` `:(`
  `:P` `:'(` `<3`, and MSN-style codes like `(y)` 👍 `(l)` ❤️ `(k)` 💋 `(c)` ☕
  `(b)` 🍺 `(pi)` 🍕, plus `(bug)` 🐛 and `(fire)` 🔥.
  - Links are never altered.
  - The message keeps what was typed; the emoji are only how it's shown.
- **Big emoji:** a message that is just 1–4 emoji shows big, without a bubble.

### ✨ Nudges, winks and memes
- **📳 Nudge:** shakes the other person's messenger with a buzz and pops it open
  on your chat.
- **Winks:** full-window animations (hearts, confetti, laugh, fire, applause,
  party), each with a ▶ replay button in the chat.
- **Limit:** one nudge or wink every 5 seconds per person per chat, so nobody
  can spam them.
- **🖼 Make a meme:** classic white-with-black-outline captions over your own
  picture, a pasted screenshot, or a plain background. It's sent as a photo.
  Every photo in a chat also has a **😂 Meme** link to remix it.

### GIF: your own GIPHY
- A shared, searchable library for everyone on this DebugShare. GIFs animate in
  the picker, and one click sends.
- **Tabs:** 🔥 Popular (most sent), 🆕 New, ⭐ Mine.
- **Categories:** see the newer entry above.
- **Three ways to add GIFs:**
  - **➕ Upload** a GIF, WebP, PNG/JPEG sticker or short MP4/WebM clip;
  - **⭐ GIF** under any photo or video someone sent in a chat;
  - **🎥 Make a GIF:** record 2–5 s from your camera with caption text burned in.
- **Search:** tags match as you type ("lgt" finds `lgtm`).
- **In chat:** clips loop silently like GIFs.
- **Editing:** whoever added a GIF, or an admin, can re-tag (✎) or delete (✕) it.
- **Limits:** 8 MB per GIF, 2 GB for the whole library (`DEBUGSHARE_GIF_LIBRARY`).
  The library doesn't count against personal storage quotas.

### Tested
- **Two headless browsers:** emoticon conversion, big emoji, the picker and
  recent emoji, a nudge shaking the other window, a hearts wink (34 particles
  and a replay button), a meme arriving as an 800×600 photo, a camera-made GIF
  (59 KB) looping silently on the other side, searching "lgt" and sending it
  back, and saving a chat photo to the library.
- **Server checks:** the 5-second cooldown, rejection of unknown effects and
  unknown GIFs, and refusal of SVG or untagged uploads.
- No JavaScript errors or security-policy violations.

### Notes
- **Starter set:** replaced later the same day by the Tenor set (see the newer
  entry above).
- **Storage:** the library lives in `/var/lib/debugshare/gifs/` (private to the
  service, mode 700). The README's backup `tar` command already includes it.
- **Emoji look** depends on each viewer's device font (iPhone, Android or
  Windows style).
- **Docs:** the README covers all of this, plus the `DEBUGSHARE_GIF_LIBRARY`
  setting and the new `/api/gifs…` endpoints.
- **Deploying** restarts the service, which logs everyone out.
