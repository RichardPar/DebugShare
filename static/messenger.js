// DebugShare messenger: friends, chats (groups of up to 32, and direct chats) and audio/video calls.
//
// Calls: each browser encodes its own mic (Opus) and camera/screen (VP8/H.264) with WebCodecs.
// Frames go to every other participant either
//   * directly, over a WebRTC data channel, when the two browsers can reach each other, or
//   * through the server, over the call's media WebSocket (/ws/call/{id}) via the tunnel.
// The direct link is tried per pair; the relay is always there as a fallback. The relay
// socket is replaced with a fresh one before it has carried 64 MB (Cloudflare caps what one
// connection may transfer), and reconnects by itself if it drops.
// Uses globals from the main page script: $, api, esc, toast, me, cur, wsBase, sleep.
(() => {
  'use strict';

  const ROTATE_BYTES = 64 * 1024 * 1024;
  const AUDIO_RATE = 48000;
  const CAM = { maxW: 640, maxH: 360, fps: 15, bitrate: 450_000 };
  const SCREEN = { maxW: 1280, maxH: 720, fps: 8, bitrate: 1_200_000 };
  const DIRECT_TIMEOUT = 10_000;
  // Drop video (never audio) once this much is waiting to go out. Kept small so a slow uplink
  // costs a few dropped frames instead of building up seconds of delay.
  const VIDEO_BACKLOG = 256 * 1024;
  const KEY_GAP = 1000; // at most one requested keyframe per second (they're big and lower quality)

  const el = id => document.getElementById(id);
  const M = { ws: null, retry: 0, friends: { friends: [], incoming: [], outgoing: [] }, convs: [], open: '',
              msgs: {}, more: {}, readBy: {}, typing: {}, people: [], ice: [], lastTyping: 0, pending: {} };
  let C = null;     // the current call
  let ring = null;  // incoming call being shown

  const callSupport = () => {
    if (!window.isSecureContext) return 'Calls need HTTPS – use the https:// address.';
    if (!navigator.mediaDevices?.getUserMedia) return "This browser can't use the camera/microphone.";
    if (!('AudioEncoder' in window) || !('VideoDecoder' in window)) return 'This browser is too old for calls (needs WebCodecs: current Chrome, Edge, Firefox or Safari).';
    return '';
  };

  // ---------- helpers ----------
  const colour = name => { let h = 0; for (const c of name) h = (h * 31 + c.charCodeAt(0)) % 360; return `hsl(${h} 55% 45%)`; };
  const initials = name => (name.match(/[A-Za-z0-9]/g) || ['?']).slice(0, 2).join('').toUpperCase();
  // Presence: what someone chose to show (online, busy, away) while connected, otherwise offline.
  const STATUS = { online: 'Online', busy: 'Busy', away: 'Away', offline: 'Offline' };
  const stOf = x => (x && STATUS[x.status] ? x.status : x?.online ? 'online' : 'offline');
  const dot = st => (st && st !== 'offline' ? `<span class="dot ${st}" title="${STATUS[st]}"></span>` : '');
  const avatar = (name, st, cls = '') => `<span class="av ${cls}" style="background:${colour(name)}">${esc(initials(name))}${dot(st === true ? 'online' : st)}</span>`;
  const quiet = () => M.status === 'busy'; // busy: no message sounds, pop-ups or notifications
  const conv = id => M.convs.find(c => c.id === id);
  const otherOf = c => c.members.find(m => m.user !== me.username) || { user: '?' };
  const linkify = t => esc(t).replace(/\bhttps?:\/\/[^\s<]+[^\s<.,;:!?)\]'"]/g, u => `<a href="${u}" target="_blank" rel="noopener noreferrer">${u}</a>`);
  const hhmm = s => new Date(s * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  const shortTime = s => { const d = new Date(s * 1000), n = new Date(); return d.toDateString() === n.toDateString() ? hhmm(s) : d.toLocaleDateString([], { day: 'numeric', month: 'short' }); };
  const mmss = secs => `${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, '0')}`;
  function callText(m) {
    const c = m.call, kind = c.video ? 'Video call' : 'Call';
    if (c.secs == null) return `${c.video ? '🎥' : '📞'} ${m.from === me.username ? `${kind} – ${c.reason === 'declined' ? 'declined' : 'no answer'}` : `Missed ${kind.toLowerCase()} from ${m.from}`}`;
    return `${c.video ? '🎥' : '📞'} ${kind} · ${mmss(c.secs)}${c.people.length > 2 ? ' · ' + c.people.join(', ') : ''}`;
  }
  function preview(m) {
    if (!m) return '';
    if (m.call) return callText(m);
    if (m.event) return `${m.from} ${m.event}`;
    const who = m.from === me.username ? 'You: ' : '';
    if (m.deleted) return who + '🪦 Message deleted';
    if (m.gif || m.klipy) return who + '🎞 GIF';
    if (m.fx) return who + (m.fx === 'nudge' ? '📳 Nudge!' : '✨ Wink: ' + (WINKS[m.fx.split(':')[1]]?.[0] || ''));
    if (m.file) return who + ({ image: '📷 Photo', video: '🎬 Video', audio: '🎵 Audio' }[m.file.kind] || '📎 ' + m.file.name);
    return who + m.text.replace(/\s+/g, ' ');
  }

  // ---------- notifications & sounds ----------
  let toneCtx = null, toneTimer = null;
  function tone(pattern) { // 'ring' (incoming), 'back' (outgoing ringback), 'blip' (message)
    stopTone();
    if (pattern !== 'back' && popoutAlive()) return; // the pop-out window makes the sounds
    try { toneCtx ||= new AudioContext(); toneCtx.resume(); } catch { return; }
    const beep = (f, t0, d, v = 0.08) => {
      const o = toneCtx.createOscillator(), g = toneCtx.createGain();
      o.frequency.value = f; g.gain.value = v; o.connect(g).connect(toneCtx.destination);
      const t = toneCtx.currentTime + t0; o.start(t); g.gain.setTargetAtTime(0, t + d - 0.03, 0.01); o.stop(t + d);
    };
    if (pattern === 'blip') return beep(880, 0, 0.09, 0.05);
    if (pattern === 'nudge') { // a buzzy rattle
      const o = toneCtx.createOscillator(), g = toneCtx.createGain(); o.type = 'sawtooth'; o.frequency.value = 70; g.gain.value = 0.07;
      o.connect(g).connect(toneCtx.destination); const t = toneCtx.currentTime; o.start(t);
      for (let i = 0; i < 7; i++) g.gain.setValueAtTime(i % 2 ? 0.0 : 0.07, t + i * 0.1);
      g.gain.setValueAtTime(0, t + 0.7); o.stop(t + 0.72); return;
    }
    if (pattern === 'wink') { [660, 880, 990, 1320].forEach((f, i) => beep(f, i * 0.09, 0.12, 0.04)); return; }
    const once = pattern === 'ring' ? () => { beep(880, 0, 0.18); beep(1100, 0.22, 0.18); beep(880, 0.6, 0.18); beep(1100, 0.82, 0.18); }
                                    : () => { beep(440, 0, 1, 0.04); beep(480, 0, 1, 0.04); };
    once(); toneTimer = setInterval(once, pattern === 'ring' ? 2500 : 3000);
  }
  function stopTone() { clearInterval(toneTimer); toneTimer = null; }
  function notify(title, body, tag) {
    if (popoutAlive() || !document.hidden || !('Notification' in window) || Notification.permission !== 'granted') return;
    try { const n = new Notification(title, { body, tag }); n.onclick = () => { window.focus(); n.close(); }; } catch {}
  }

  // ---------- my status ----------
  function renderMyStatus() {
    const st = M.status || 'online';
    for (const id of ['userAv', 'userAv2']) {
      const av = el(id); if (!av) continue;
      av.querySelector('.dot')?.remove();
      av.insertAdjacentHTML('beforeend', st === 'offline' ? '<span class="dot offline"></span>' : dot(st));
    }
    for (const b of document.querySelectorAll('#statusPick [data-status]')) b.classList.toggle('on', b.dataset.status === st);
    const lbl = el('whoStatus'); if (lbl) lbl.textContent = st === 'offline' ? 'Appearing offline' : STATUS[st];
  }
  el('statusPick')?.addEventListener('click', e => {
    const b = e.target.closest('[data-status]'); if (!b) return;
    if (!send({ t: 'status', status: b.dataset.status })) toast('Not connected – try again in a moment');
  });

  // ---------- connection ----------
  function connect() {
    const ws = M.ws = new WebSocket(`${wsBase}/ws/messenger`);
    ws.onopen = () => { M.retry = 0; if (C) endCall('connection to the server was lost'); loadAll(); };
    ws.onmessage = e => { try { onMsg(JSON.parse(e.data)); } catch (err) { console.error(err); } };
    ws.onclose = () => { if (M.ws !== ws) return; M.ws = null; setTimeout(connect, Math.min(30000, 1000 * 2 ** M.retry++)); };
  }
  function send(o) {
    if (M.ws?.readyState === 1) { M.ws.send(JSON.stringify(o)); return true; }
    toast('Not connected to the server – retrying…'); return false;
  }

  async function loadAll() {
    try {
      const [f, c] = await Promise.all([api('GET', '/api/friends'), api('GET', '/api/convs')]);
      M.friends = f; M.convs = c;
    } catch { return; }
    renderSide(); renderBadge();
    if (visible()) renderConv();
  }
  async function loadConvs() { try { M.convs = await api('GET', '/api/convs'); } catch { return; } renderSide(); renderBadge(); if (visible()) renderConv(); }

  function onMsg(m) {
    switch (m.t) {
      case 'chat': return onChat(m.msg);
      case 'chat_update': return onChatUpdate(m.msg);
      case 'typing': {
        (M.typing[m.conv] ||= {})[m.from] = Date.now() + 4000;
        if (m.conv === M.open) renderTyping();
        setTimeout(() => { if (m.conv === M.open) renderTyping(); }, 4100);
        return;
      }
      case 'read': { (M.readBy[m.conv] ||= {})[m.by] = m.id; if (m.conv === M.open) renderMsgs(false); return; }
      case 'presence': {
        const st = m.status || (m.online ? 'online' : 'offline');
        for (const c of M.convs) for (const x of c.members) if (x.user === m.user) { x.online = m.online; x.status = st; }
        for (const f of M.friends.friends) if (f.user === m.user) { f.online = m.online; f.status = st; }
        renderSide(); if (visible()) renderHead(); return;
      }
      case 'my_status': M.status = m.status; renderMyStatus(); return;
      case 'friends': return loadAll();
      case 'convs': return loadConvs();
      case 'call_state': { const c = conv(m.conv); if (c) { c.call = m.call; renderSide(); if (m.conv === M.open) renderHead(); } return; }
      case 'ring': return showRing(m);
      case 'unring': if (ring?.id === m.id) hideRing(); return;
      case 'joined': return onJoined(m);
      case 'peer_joined': if (C?.id === m.id) addPeer(m.peer, m.user); return;
      case 'peer_left': if (C?.id === m.id) removePeer(m.peer); return;
      case 'ended':
        if (C && (m.id === C.id || (!m.id && !C.id))) endCall(m.reason === 'you left' ? '' : m.reason);
        else if (!m.id && m.reason) toast(m.reason);
        return;
      case 'error': toast(m.error); if (C && !C.id) endCall(''); return;
    }
  }

  function onChat(msg) {
    const c = conv(msg.conv);
    if (!c) return loadConvs();
    c.last = msg;
    if (M.msgs[msg.conv] && !M.msgs[msg.conv].some(x => x.id === msg.id)) M.msgs[msg.conv].push(msg);
    const mine = msg.from === me.username;
    if (!mine && !msg.event) {
      if (M.typing[msg.conv]) delete M.typing[msg.conv][msg.from];
      const watching = msg.conv === M.open && visible() && !document.hidden && document.hasFocus();
      if (watching) markRead(msg.conv);
      else {
        c.unread = (c.unread || 0) + 1;
        if (!msg.call && !msg.fx && !quiet()) { tone('blip'); notify(c.dm ? msg.from : `${msg.from} in ${c.title}`, (msg.file || msg.gif || msg.klipy ? preview({ ...msg, from: '' }) : msg.text).slice(0, 140), 'msg-' + msg.conv); }
      }
    }
    M.convs.sort((a, b) => (b.last?.id || 0) - (a.last?.id || 0));
    renderSide(); renderBadge();
    if (msg.fx) playFx(msg);
    if (msg.conv === M.open) { renderMsgs(mine); renderTyping(); }
  }

  // A message changed in place (so far: its sender deleted it).
  function onChatUpdate(msg) {
    const c = conv(msg.conv);
    if (!c) return;
    const list = M.msgs[msg.conv], i = list ? list.findIndex(x => x.id === msg.id) : -1;
    if (i >= 0) list[i] = msg;
    if (c.last?.id === msg.id) c.last = msg;
    renderSide();
    if (msg.conv === M.open) renderMsgs(false);
  }

  // ---------- side panel ----------
  function renderBadge() {
    const n = M.convs.reduce((s, c) => s + (c.unread || 0), 0) + M.friends.incoming.length;
    el('chatCount').textContent = n; el('chatCount').classList.toggle('hidden', !n);
    document.title = (n ? `(${n}) ` : '') + document.title.replace(/^\(\d+\) /, '');
  }
  function renderSide() {
    const f = M.friends;
    el('reqs').innerHTML =
      f.incoming.map(r => `<div class="req">${avatar(r.user, false, 'sm')}<b>${esc(r.user)}</b><span class="who">wants to be friends</span>
        <button class="primary" data-acc="${esc(r.user)}">Accept</button><button data-rm="${esc(r.user)}">Decline</button></div>`).join('') +
      f.outgoing.map(r => `<div class="req">${avatar(r.user, false, 'sm')}<b>${esc(r.user)}</b><span class="who">request sent</span>
        <button data-rm="${esc(r.user)}">Cancel</button></div>`).join('');
    el('convList').innerHTML = M.convs.length ? M.convs.map(c => {
      const st = c.dm ? stOf(otherOf(c)) : 'offline', online = st !== 'offline';
      const n = c.members.filter(x => x.online && x.user !== me.username).length;
      return `<div class="ci ${c.id === M.open ? 'on' : ''}" data-conv="${esc(c.id)}">
        ${c.dm ? avatar(c.title, st) : `<span class="av" style="background:${colour(c.id)}">👥</span>`}
        <span class="nm">${c.call ? '🔴 ' : ''}${esc(c.title)}</span>
        <span class="tm">${c.last ? shortTime(c.last.time) : ''}</span>
        <span class="pv">${c.last ? esc(preview(c.last)) : c.dm ? (online ? STATUS[st].toLowerCase() : 'say hello 👋') : `${c.members.length} people${n ? ` · ${n} online` : ''}`}</span>
        <span class="ub">${c.unread ? `<span class="tag bad">${c.unread}</span>` : ''}</span>
      </div>`;
    }).join('') : '<div class="empty">No chats yet</div>';
    el('notifBtn').classList.toggle('hidden', !('Notification' in window) || Notification.permission !== 'default');
  }
  el('reqs').addEventListener('click', async e => {
    const { acc, rm } = e.target.dataset;
    try {
      if (acc) { await api('POST', '/api/friends/accept', { user: acc }); toast(`You and ${acc} are now friends`); }
      if (rm) await api('DELETE', '/api/friends/' + encodeURIComponent(rm));
    } catch (err) { toast(err.message); }
  });
  el('convList').addEventListener('click', e => { const c = e.target.closest('[data-conv]'); if (c) show(c.dataset.conv); });
  el('addFriend').addEventListener('submit', async e => {
    e.preventDefault();
    const user = el('addFriendName').value.trim(); if (!user) return;
    try {
      const r = await api('POST', '/api/friends/request', { user });
      toast(r.status === 'accepted' ? `You and ${r.user} are now friends` : `Friend request sent to ${r.user}`);
      el('addFriendName').value = '';
    } catch (err) { toast(err.message); }
  });
  el('addFriendName').addEventListener('focus', async () => {
    if (M.people.length) return;
    try { M.people = await api('GET', '/api/people'); el('peopleList').innerHTML = M.people.map(p => `<option value="${esc(p)}">`).join(''); } catch {}
  });
  el('notifBtn').addEventListener('click', async () => { try { await Notification.requestPermission(); } catch {} renderSide(); });

  // ---------- conversation ----------
  function show(id) {
    M.open = id || '';
    localStorage.setItem('msgrOpenConv', M.open);
    renderSide(); renderConv();
  }

  async function renderConv() {
    const c = conv(M.open);
    el('msgr').classList.toggle('has-conv', !!c);
    el('conv').classList.toggle('hidden', !c);
    el('convEmpty').classList.toggle('hidden', !!c);
    if (!c) return;
    renderHead();
    if (!M.msgs[c.id]) {
      el('msgs').innerHTML = '<div class="m-ev">loading…</div>';
      try { await loadHistory(c.id, false); } catch (err) { el('msgs').innerHTML = `<div class="m-ev">${esc(err.message)}</div>`; return; }
      if (M.open !== c.id) return;
    }
    renderMsgs(true); renderTyping();
    markRead(c.id);
    if (matchMedia('(pointer:fine)').matches) el('msgText').focus();
  }
  async function loadHistory(id, older) {
    const before = older ? M.msgs[id]?.[0]?.id : null;
    const r = await api('GET', `/api/chat/${encodeURIComponent(id)}${before ? `?before=${before}` : ''}`);
    M.msgs[id] = older ? r.messages.concat(M.msgs[id] || []) : r.messages;
    M.more[id] = r.more; M.readBy[id] = r.read_by;
  }
  function renderHead() {
    const c = conv(M.open); if (!c) return;
    el('convAv').innerHTML = c.dm ? avatar(c.title, stOf(otherOf(c))) : `<span class="av" style="background:${colour(c.id)}">👥</span>`;
    el('convTitle').textContent = c.title;
    el('convSub').innerHTML = c.dm ? STATUS[stOf(otherOf(c))].toLowerCase()
      : c.members.map(x => `<span class="pres ${stOf(x)}" title="${STATUS[stOf(x)]}">${stOf(x) === 'offline' ? '○' : '●'}</span> ${esc(x.user)}`).join('&nbsp; ');
    const why = callSupport();
    for (const b of ['callAudioBtn', 'callVideoBtn']) { el(b).disabled = !!why || !!C; el(b).title = why || (C ? 'You are already in a call' : el(b).dataset.t || ''); }
    el('convBack').classList.toggle('hidden', el('msgr').clientWidth > 620);
    const call = c.call;
    el('convCall').innerHTML = call && C?.id !== call.id
      ? `<div class="callbar"><span>🔴 ${call.video ? 'Video call' : 'Call'} in progress${call.users.length ? ' · ' + call.users.map(esc).join(', ') : ''}</span>
          <button class="primary" id="joinCallBtn" ${why || C ? 'disabled' : ''}>Join</button></div>` : '';
    el('joinCallBtn')?.addEventListener('click', () => startCall(c.id, call.video));
  }
  function renderTyping() {
    const t = M.typing[M.open] || {}, now = Date.now();
    const who = Object.keys(t).filter(u => t[u] > now);
    el('typing').textContent = who.length ? `${who.join(', ')} ${who.length > 1 ? 'are' : 'is'} typing…` : '';
  }
  function renderMsgs(stick) {
    const box = el('msgs'), c = conv(M.open), list = M.msgs[M.open] || [];
    if (!c) return;
    const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 80;
    let html = M.more[M.open] ? '<div class="m-ev"><button id="olderBtn">Load older messages</button></div>' : '';
    let day = '', prevFrom = '';
    for (const m of list) {
      const d = new Date(m.time * 1000).toDateString();
      if (d !== day) { day = d; prevFrom = ''; html += `<div class="m-day">${new Date(m.time * 1000).toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' })}</div>`; }
      if (m.event) { html += `<div class="m-ev">${esc(m.from === me.username ? 'You' : m.from)} ${esc(m.event)} · ${hhmm(m.time)}</div>`; prevFrom = ''; continue; }
      if (m.fx) {
        const k = m.fx.startsWith('wink:') ? m.fx.slice(5) : '';
        html += `<div class="m-ev fx">${esc(fxText(m))} · ${hhmm(m.time)}${k ? ` <button type="button" data-replay="${esc(k)}">▶ replay</button>` : ''}</div>`;
        prevFrom = ''; continue;
      }
      if (m.call) { html += `<div class="m-ev" title="${esc(m.call.reason)}">${esc(callText(m))} · ${hhmm(m.time)}</div>`; prevFrom = ''; continue; }
      const mine = m.from === me.username;
      const when = esc(new Date(m.time * 1000).toLocaleString());
      if (m.deleted) {
        html += `<div class="m-row ${mine ? 'mine' : ''}">${!mine && !c.dm && prevFrom !== m.from ? `<div class="m-who">${esc(m.from)}</div>` : ''}<div class="bub gone" title="${when}">🪦 ${mine ? 'You deleted this message' : 'This message was deleted'}</div></div>`;
        prevFrom = m.from; continue;
      }
      html += `<div class="m-row ${mine ? 'mine' : ''}">${mine ? `<button type="button" class="m-del" data-del="${m.id}" title="Delete for everyone">🗑</button>` : ''}${!mine && !c.dm && prevFrom !== m.from ? `<div class="m-who">${esc(m.from)}</div>` : ''}
        ${m.gif ? `<span data-mid="${m.id}" title="${when}">${gifMedia(m.gif.id, m.gif.kind, 'm-gif')}</span>` : ''}${m.klipy ? klipyMsg(m, when) : ''}${m.file ? fileHtml(m, when) : ''}${m.text ? `<div class="bub${m.file ? ' cap' : ''}${!m.file && bigEmoji(m.text) ? ' big' : ''}" title="${when}">${richText(m.text)}</div>` : ''}</div>`;
      prevFrom = m.from;
    }
    const lastMine = [...list].reverse().find(m => m.from === me.username && !m.event && !m.call);
    if (lastMine && list[list.length - 1] === lastMine) {
      const rb = M.readBy[M.open] || {};
      const seen = Object.keys(rb).filter(u => rb[u] >= lastMine.id);
      if (seen.length) html += `<div class="m-seen">${c.dm ? 'Seen' : 'Seen by ' + seen.map(esc).join(', ')}</div>`;
    }
    for (const j of M.pending[M.open] || [])
      html += `<div class="m-row mine" data-pending="${j.key}"><div class="bub up">⏫ ${esc(j.name)} · <span class="pct">${j.pct}%</span><button data-cancel="${j.key}" title="Cancel">✕</button></div></div>`;
    const oldHeight = box.scrollHeight, oldTop = box.scrollTop;
    // Keep video/audio players (and images) that already exist, so a new message doesn't stop playback.
    const keep = new Map([...box.querySelectorAll('[data-mid]')].map(e => [e.dataset.mid, e]));
    box.innerHTML = html || '<div class="m-ev">No messages yet – say hello 👋</div>';
    for (const e of box.querySelectorAll('[data-mid]')) { const old = keep.get(e.dataset.mid); if (old) e.replaceWith(old); }
    if (stick || atBottom) box.scrollTop = box.scrollHeight;
    else box.scrollTop = oldTop + (box.scrollHeight - oldHeight) * (oldTop < 40 ? 1 : 0);
    el('olderBtn')?.addEventListener('click', async () => {
      const h = box.scrollHeight;
      try { await loadHistory(M.open, true); } catch (err) { return toast(err.message); }
      renderMsgs(false); box.scrollTop = box.scrollHeight - h;
    });
  }
  let readTimer = null;
  function markRead(id) {
    const c = conv(id); if (c) c.unread = 0;
    renderBadge(); renderSide();
    clearTimeout(readTimer);
    readTimer = setTimeout(() => api('POST', `/api/chat/${encodeURIComponent(id)}/read`).catch(() => {}), 300);
  }
  const refocus = () => { if (visible() && M.open && conv(M.open)?.unread) markRead(M.open); };
  window.addEventListener('focus', refocus);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) refocus(); });

  el('sendForm').addEventListener('submit', e => {
    e.preventDefault();
    const t = el('msgText').value;
    if (!t.trim() || !M.open) return;
    if (send({ t: 'chat', conv: M.open, text: t })) { el('msgText').value = ''; autosize(); }
  });
  // ---------- attachments: drag & drop, paste, 📎 ----------
  const fileUrl = m => `/api/chat/${encodeURIComponent(m.conv)}/file/${m.id}`;
  function fileHtml(m, when) {
    const f = m.file, url = fileUrl(m), dl = `${url}?download=1`, label = `${esc(f.name)} · ${fmtSize(f.size)}`;
    if (f.kind === 'image') return `<a href="${url}" target="_blank" rel="noopener" data-mid="${m.id}" title="${when}"><img class="m-img" src="${url}" alt="${esc(f.name)}" loading="lazy"></a><span class="m-dl"><a class="m-dl" href="${dl}">⬇ ${label}</a> · <a class="m-dl" href="#" data-meme="${url}" title="Make a meme from this picture">😂 Meme</a> · <a class="m-dl" href="#" data-savegif="${m.id}" title="Save to the shared GIF library">⭐ GIF</a></span>`;
    if (f.kind === 'video') return `<video class="m-vid" data-mid="${m.id}" src="${url}" controls preload="metadata" playsinline title="${when}"></video><span class="m-dl"><a class="m-dl" href="${dl}">⬇ ${label}</a>${f.size <= 8 << 20 ? ` · <a class="m-dl" href="#" data-savegif="${m.id}" title="Save to the shared GIF library (silent loop)">⭐ GIF</a>` : ''}</span>`;
    if (f.kind === 'audio') return `<audio data-mid="${m.id}" src="${url}" controls preload="none" title="${when}"></audio><a class="m-dl" href="${dl}">⬇ ${label}</a>`;
    return `<a class="m-file" href="${dl}" title="${when}">📄 <span>${esc(f.name)}</span><small>${fmtSize(f.size)}</small></a>`;
  }
  // Images arriving later shouldn't leave you scrolled up; broken media gets a clear note.
  el('msgs').addEventListener('load', e => {
    const box = el('msgs');
    if (e.target.tagName === 'IMG' && box.scrollHeight - box.scrollTop - box.clientHeight < 400) box.scrollTop = box.scrollHeight;
  }, true);
  el('msgs').addEventListener('error', e => {
    const t = e.target; if (!['IMG', 'VIDEO', 'AUDIO'].includes(t.tagName)) return;
    const holder = t.closest('a[data-mid]') || t;
    const note = document.createElement('div'); note.className = 'm-gone';
    note.textContent = t.tagName === 'IMG' ? "🖼 Can't show this image (deleted by the sender?)" : "🎬 This browser can't play it here – use the download link (or it was deleted)";
    holder.replaceWith(note);
  }, true);
  el('msgs').addEventListener('click', e => {
    const key = e.target.dataset?.cancel; if (!key) return;
    for (const list of Object.values(M.pending)) for (const j of list) if (j.key === key) { j.cancelled = true; j.abort?.(); }
  });

  const stamp = () => new Date().toISOString().slice(0, 19).replace(/[-:]/g, '').replace('T', '-');
  async function sendFiles(list) {
    const convId = M.open;
    if (!convId || !conv(convId)) return toast('Open a chat first');
    for (const f of list) await sendFile(convId, f); // one after another, in order
  }
  async function sendFile(convId, file) {
    let name = file.name || '';
    if (!name || /^image\.(png|jpe?g|gif|webp)$/i.test(name)) name = `screenshot-${stamp()}.${(file.type.split('/')[1] || 'png').replace('jpeg', 'jpg')}`;
    const job = { key: Math.random().toString(36).slice(2), name, pct: 0, cancelled: false, abort: null, id: null };
    (M.pending[convId] ||= []).push(job);
    if (convId === M.open) renderMsgs(true);
    try {
      // Same chunked upload as the file manager (32 MB pieces: fine with Cloudflare's 100 MB cap).
      const st = await api('POST', '/api/upload/start', { root: 'me', dir: 'Chat attachments', name, size: file.size });
      job.id = st.id;
      let off = 0;
      while (off < file.size) {
        if (job.cancelled) throw new Error('cancelled');
        off = await putChunk(job, file.slice(off, Math.min(file.size, off + st.chunk)), off, file.size);
      }
      const r = await api('POST', `/api/upload/${st.id}/finish`);
      job.id = null;
      send({ t: 'file', conv: convId, path: 'Chat attachments/' + r.name });
    } catch (e) {
      if (!job.cancelled) toast(`Couldn't send ${name}: ${e.message}`);
      if (job.id) fetch(`/api/upload/${job.id}`, { method: 'DELETE' }).catch(() => {});
    } finally {
      M.pending[convId] = (M.pending[convId] || []).filter(j => j !== job);
      if (convId === M.open) renderMsgs(false);
    }
  }
  function putChunk(job, blob, offset, total) {
    return new Promise((resolve, reject) => {
      let tries = 0;
      const go = () => {
        const x = new XMLHttpRequest();
        job.abort = () => x.abort();
        x.open('PUT', `/api/upload/${job.id}?offset=${offset}`);
        x.upload.onprogress = e => {
          job.pct = total ? Math.min(99, Math.floor((offset + e.loaded) * 100 / total)) : 99;
          const p = el('msgs').querySelector(`[data-pending="${job.key}"] .pct`); if (p) p.textContent = job.pct + '%';
        };
        x.onload = () => {
          let b = {}; try { b = JSON.parse(x.responseText); } catch {}
          if (x.status === 200 || (x.status === 409 && b.received != null)) resolve(b.received); // 409: carry on from where the server is
          else reject(new Error(b.error || x.statusText || 'upload failed'));
        };
        x.onerror = () => { if (job.cancelled) return reject(new Error('cancelled')); if (++tries > 5) return reject(new Error('network error')); setTimeout(go, 1000 * 2 ** tries); };
        x.onabort = () => reject(new Error('cancelled'));
        x.send(blob);
      };
      go();
    });
  }
  el('attachBtn').addEventListener('click', () => el('attachInput').click());
  el('attachInput').addEventListener('change', () => { const f = [...el('attachInput').files]; el('attachInput').value = ''; if (f.length) sendFiles(f); });
  el('msgText').addEventListener('paste', e => {
    const f = [...(e.clipboardData?.files || [])];
    if (f.length) { e.preventDefault(); sendFiles(f); }
  });

  el('msgText').addEventListener('keydown', e => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); el('sendForm').requestSubmit(); }
  });
  const autosize = () => { const t = el('msgText'); t.style.height = 'auto'; t.style.height = Math.min(160, t.scrollHeight + 2) + 'px'; };
  el('msgText').addEventListener('input', () => {
    autosize();
    if (Date.now() - M.lastTyping > 2500 && M.open && el('msgText').value) { M.lastTyping = Date.now(); send({ t: 'typing', conv: M.open }); }
  });
  el('convBack').addEventListener('click', () => show(''));
  el('callAudioBtn').dataset.t = 'Audio call'; el('callVideoBtn').dataset.t = 'Video call';
  el('callAudioBtn').addEventListener('click', () => startCall(M.open, false));
  el('callVideoBtn').addEventListener('click', () => startCall(M.open, true));

  // ---------- groups / details ----------
  let groupMode = null; // {create:true} | {add: convId}
  function openGroupDlg(mode) {
    groupMode = mode;
    const c = mode.add ? conv(mode.add) : null;
    const inGroup = new Set(c ? c.members.map(x => x.user) : []);
    const choices = M.friends.friends.filter(f => !inGroup.has(f.user));
    el('groupDlgTitle').textContent = c ? `Add people to ${c.title}` : 'New group';
    el('groupName').classList.toggle('hidden', !!c);
    el('groupName').value = '';
    el('groupSave').textContent = c ? 'Add' : 'Create';
    el('groupPickHint').textContent = choices.length ? 'Pick friends:' : 'All your friends are already here – add more friends first.';
    el('groupPick').innerHTML = choices.map(f => `<label><input type="checkbox" value="${esc(f.user)}">${avatar(f.user, stOf(f), 'sm')} ${esc(f.user)}</label>`).join('');
    el('groupDlg').showModal();
  }
  el('newGroupBtn').addEventListener('click', () => openGroupDlg({ create: true }));
  el('groupCancel').addEventListener('click', () => el('groupDlg').close());
  el('groupSave').addEventListener('click', async () => {
    const picked = [...el('groupPick').querySelectorAll('input:checked')].map(i => i.value);
    if (!picked.length) return toast('Pick at least one friend');
    try {
      if (groupMode.add) await api('PUT', '/api/convs/' + encodeURIComponent(groupMode.add), { add: picked });
      else { const r = await api('POST', '/api/convs', { name: el('groupName').value, members: picked }); await loadConvs(); show(r.id); }
      el('groupDlg').close();
    } catch (err) { toast(err.message); }
  });

  el('convMenuBtn').addEventListener('click', () => {
    const c = conv(M.open); if (!c) return;
    el('convDlgTitle').textContent = c.title;
    if (c.dm) {
      el('convDlgBody').innerHTML = `<p class="who">Direct chat with ${esc(c.title)}.</p><button class="danger" id="unfriendBtn">Remove friend</button>
        <p class="who" style="font-size:12px">You won't be able to message or call each other until one of you sends a new request. The chat history is kept.</p>`;
      el('unfriendBtn').onclick = async () => {
        if (!confirm(`Remove ${c.title} from your friends?`)) return;
        try { await api('DELETE', '/api/friends/' + encodeURIComponent(c.title)); el('convDlg').close(); show(''); } catch (err) { toast(err.message); }
      };
    } else {
      const owner = c.created_by === me.username;
      el('convDlgBody').innerHTML = `<div class="row" style="flex-wrap:nowrap"><input type="text" id="renameInput" value="${esc(c.title)}" maxlength="60" style="flex:1"><button id="renameBtn">Rename</button></div>
        <div class="who" style="margin:12px 0 4px">${c.members.length} people${c.created_by ? ` · created by ${esc(c.created_by)}` : ''}</div>
        <div class="pick">${c.members.map(x => `<div class="row">${avatar(x.user, stOf(x), 'sm')} <span style="flex:1">${esc(x.user)}${x.user === me.username ? ' (you)' : ''}</span>
          ${owner && x.user !== me.username ? `<button class="danger" data-kick="${esc(x.user)}">Remove</button>` : ''}</div>`).join('')}</div>
        <div class="row"><button id="addPeopleBtn">Add people…</button><span style="flex:1"></span><button class="danger" id="leaveBtn">Leave group</button></div>`;
      el('renameBtn').onclick = async () => { try { await api('PUT', '/api/convs/' + encodeURIComponent(c.id), { name: el('renameInput').value }); el('convDlg').close(); } catch (err) { toast(err.message); } };
      el('addPeopleBtn').onclick = () => { el('convDlg').close(); openGroupDlg({ add: c.id }); };
      el('leaveBtn').onclick = async () => {
        if (!confirm(`Leave ${c.title}?`)) return;
        try { await api('POST', `/api/convs/${encodeURIComponent(c.id)}/leave`); el('convDlg').close(); show(''); } catch (err) { toast(err.message); }
      };
      el('convDlgBody').querySelectorAll('[data-kick]').forEach(b => b.onclick = async () => {
        if (!confirm(`Remove ${b.dataset.kick} from the group?`)) return;
        try { await api('PUT', '/api/convs/' + encodeURIComponent(c.id), { remove: b.dataset.kick }); el('convDlg').close(); } catch (err) { toast(err.message); }
      });
    }
    el('convDlg').showModal();
  });
  el('convDlgClose').addEventListener('click', () => el('convDlg').close());

  // ---------- incoming call ----------
  function showRing(m) {
    if (C) return; // already in a call
    ring = m;
    const c = conv(m.conv);
    el('ringAv').innerHTML = avatar(m.from, true);
    el('ringTitle').textContent = c && !c.dm ? `${m.from} is calling ${m.title}` : `${m.from} is calling`;
    el('ringSub').textContent = m.video ? 'Video call' : 'Audio call';
    el('ringVideo').textContent = m.video ? 'Answer with video' : 'Answer';
    el('ringAudio').classList.toggle('hidden', !m.video);
    const why = callSupport();
    el('ringVideo').disabled = el('ringAudio').disabled = !!why;
    el('ringSub').textContent += why ? ` – ${why}` : '';
    el('ringUi').classList.remove('hidden');
    tone('ring');
    notify(`${m.from} is calling`, m.video ? 'Video call' : 'Audio call', 'call');
  }
  function hideRing() { ring = null; el('ringUi').classList.add('hidden'); stopTone(); }
  el('ringDecline').addEventListener('click', () => { if (ring) send({ t: 'decline', id: ring.id }); hideRing(); });
  el('ringVideo').addEventListener('click', () => answer(ring?.video));
  el('ringAudio').addEventListener('click', () => answer(false));
  async function answer(video) {
    const r = ring; if (!r) return;
    hideRing();
    if (!await prepareCall(r.conv, video)) return send({ t: 'decline', id: r.id });
    send({ t: 'join', id: r.id });
  }

  // =====================================================================
  //                                CALLS
  // =====================================================================

  // Audio worklets: capture 20 ms mic blocks; play each peer's decoded audio with a small jitter buffer.
  const WORKLETS = `
  class Cap extends AudioWorkletProcessor {
    constructor() { super(); this.buf = new Float32Array(960); this.n = 0; }
    process(inputs) {
      const ch = inputs[0] && inputs[0][0];
      if (ch) for (let i = 0; i < ch.length; i++) {
        this.buf[this.n++] = ch[i];
        if (this.n === 960) { this.port.postMessage(this.buf, [this.buf.buffer]); this.buf = new Float32Array(960); this.n = 0; }
      }
      return true;
    }
  }
  class Play extends AudioWorkletProcessor {
    constructor() { super(); this.q = []; this.len = 0; this.off = 0; this.run = false;
      this.port.onmessage = e => { this.q.push(e.data); this.len += e.data.length;
        while (this.len > sampleRate * 0.35 && this.q.length > 1) { this.len -= this.q[0].length - this.off; this.q.shift(); this.off = 0; } }; }
    process(_, outputs) {
      const out = outputs[0][0]; let i = 0;
      if (!this.run && this.len >= sampleRate * 0.06) this.run = true;
      while (this.run && i < out.length && this.q.length) {
        const b = this.q[0], n = Math.min(out.length - i, b.length - this.off);
        out.set(b.subarray(this.off, this.off + n), i); i += n; this.off += n; this.len -= n;
        if (this.off >= b.length) { this.q.shift(); this.off = 0; }
      }
      if (i < out.length) { out.fill(0, i); if (!this.q.length) this.run = false; }
      return true;
    }
  }
  registerProcessor('ds-cap', Cap); registerProcessor('ds-play', Play);`;
  const workletUrl = URL.createObjectURL(new Blob([WORKLETS], { type: 'text/javascript' }));

  async function pickVideoCodec() {
    if (!('VideoEncoder' in window)) return null;
    for (const codec of ['vp8', 'avc1.42E01F', 'vp09.00.10.08']) {
      const cfg = { codec, width: 640, height: 360, bitrate: CAM.bitrate, framerate: CAM.fps, latencyMode: 'realtime' };
      if (codec.startsWith('avc')) cfg.avc = { format: 'annexb' };
      try { if ((await VideoEncoder.isConfigSupported(cfg)).supported) return codec; } catch {}
    }
    return null;
  }

  // Get mic/camera and set up the call UI before telling the server (so the click counts as the
  // user gesture that unlocks audio playback).
  async function prepareCall(convId, video) {
    const why = callSupport();
    if (why) { toast(why); return false; }
    if (C) { toast("You're already in a call"); return false; }
    let ctx;
    try { ctx = new AudioContext({ sampleRate: AUDIO_RATE, latencyHint: 'interactive' }); } catch { ctx = new AudioContext(); }
    C = { id: '', conv: convId, video, me: 0, peers: new Map(), ctx, mic: true, cam: false, screen: false,
          seq: { 1: 0, 2: 0 }, forceKey: true, vcount: 0, started: 0, link: null, title: conv(convId)?.title || 'Call' };
    showCallUi();
    let stream = null;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: micConstraints(), video: video ? camConstraints() : false });
    } catch (e) {
      if (video) { try { stream = await navigator.mediaDevices.getUserMedia({ audio: micConstraints() }); toast("Couldn't use the camera – joining with audio only"); } catch {} }
      if (!stream) toast(`Couldn't use the microphone (${e.message}) – you can listen but not talk`);
    }
    if (!C) { stream?.getTracks().forEach(t => t.stop()); return false; } // hung up meanwhile
    C.audioTrack = stream?.getAudioTracks()[0] || null;
    C.camTrack = stream?.getVideoTracks()[0] || null;
    C.cam = !!C.camTrack; C.mic = !!C.audioTrack;
    try {
      await ctx.audioWorklet.addModule(workletUrl);
      await ctx.resume();
      if (C.audioTrack) setupAudioSend();
    } catch (e) { toast('Audio setup failed: ' + e.message); }
    C.codec = await pickVideoCodec();
    if (C?.cam) setupVideoSend();
    updateLocalTile(); updateButtons(); refreshDevices();
    return !!C;
  }

  async function startCall(convId, video) {
    if (!convId) return;
    if (!await prepareCall(convId, video)) return;
    if (!send({ t: 'call', conv: convId, video })) return endCall('');
    tone('back');
  }

  function onJoined(m) {
    if (!C || (C.id && C.id !== m.id) || C.conv !== m.conv) { send({ t: 'leave', id: m.id }); return; }
    C.id = m.id; C.me = m.me; C.video = m.video;
    for (const p of m.peers) addPeer(p.peer, p.user);
    if (m.peers.length) { stopTone(); C.started = Date.now(); } else if (!toneTimer) tone('back');
    C.link = new Link(m.id, m.me);
    renderHead();
  }

  // ---------- media relay link (rotating WebSocket) ----------
  class Link {
    constructor(id, peer) { this.id = id; this.peer = peer; this.ws = null; this.closed = false; this.rotating = false; this.open(); }
    open() {
      const ws = new WebSocket(`${wsBase}/ws/call/${encodeURIComponent(this.id)}?peer=${this.peer}`);
      ws.binaryType = 'arraybuffer'; ws.bytes = 0;
      ws.onopen = () => {
        if (this.closed) return ws.close();
        const old = this.ws; this.ws = ws; this.rotating = false;
        if (old && old !== ws) setTimeout(() => old.close(), 3000); // let in-flight frames arrive
        if (!old && C) {
          this.text({ t: 'hello' }); sendState(); if (C.vcfg) this.text(C.vcfg); C.forceKey = true;
          for (const p of C.peers.values()) if (C.me > p.id && !p.pc) rtcStart(p, true); // try a direct link
        }
      };
      ws.onmessage = e => {
        if (typeof e.data === 'string') { ws.bytes += e.data.length; try { onLinkText(JSON.parse(e.data)); } catch {} }
        else { ws.bytes += e.data.byteLength; const b = new Uint8Array(e.data); onRelayFrame(b); }
        this.check(ws);
      };
      ws.onclose = () => {
        if (this.closed || this.ws !== ws) return;
        this.ws = null; // dropped: reconnect (the server keeps our place in the call)
        setTimeout(() => { if (!this.closed && !this.ws) { this.open(); } }, 1500);
      };
    }
    // Replace the socket before it has carried ROTATE_BYTES.
    check(ws) { if (ws === this.ws && ws.bytes > ROTATE_BYTES && !this.rotating) { this.rotating = true; this.open(); } }
    get backlog() { return this.ws?.bufferedAmount || 0; }
    bin(b) {
      const ws = this.ws; if (ws?.readyState !== 1) return;
      if (b[0] === 2 && skipVideo(this, b[1] & 1, ws.bufferedAmount)) return; // drop video, never audio
      ws.send(b); ws.bytes += b.byteLength; this.check(ws);
    }
    text(o) { const ws = this.ws; if (ws?.readyState === 1) { const s = JSON.stringify(o); ws.send(s); ws.bytes += s.length; } }
    close() { this.closed = true; this.ws?.close(); }
  }

  function onLinkText(m) {
    if (!C) return;
    const p = C.peers.get(m.from);
    switch (m.t) {
      case 'hello': // a peer's media link (re)connected: bring it up to date
        if (p) greet(p); // not known yet: addPeer() greets them when 'peer_joined' arrives
        return;
      case 'state': if (p) { p.state = m; updateTile(p); } return;
      case 'vcfg': if (p) configureDecoder(p, m); return;
      case 'keyreq': // they can't decode us: a keyframe, and our settings in case they missed them
        C.forceKey = true; if (C.vcfg) C.link.text({ ...C.vcfg, to: m.from }); return;
      case 'rtc': if (p) onRtc(p, m); return;
    }
  }

  // Bring one peer up to date: our mic/camera state, video settings, a keyframe, a direct link.
  function greet(p) {
    if (!C?.link) return;
    sendState(p.id); if (C.vcfg) C.link.text({ ...C.vcfg, to: p.id }); C.forceKey = true;
    if (C.me > p.id && !p.pc) rtcStart(p, true);
  }

  // A backed-up link drops video until it has caught up, then resumes at a keyframe (deltas
  // after a gap can't be decoded, so sending them would only waste the bandwidth).
  function skipVideo(o, key, backlog) {
    if (backlog > VIDEO_BACKLOG) { o.skipping = true; C.forceKey = true; return true; }
    if (o.skipping && !key) return true;
    o.skipping = false; return false;
  }

  // ---------- sending ----------
  function sendFrame(kind, key, payload) {
    const seq = C.seq[kind] = (C.seq[kind] + 1) & 0xffff;
    const b = new Uint8Array(8 + payload.byteLength), dv = new DataView(b.buffer);
    b[0] = kind; b[1] = key ? 1 : 0; dv.setUint16(2, seq); dv.setUint32(4, Math.round(performance.now()) >>> 0);
    b.set(payload, 8);
    let relay = false;
    for (const p of C.peers.values()) {
      if (p.direct && p.dc?.readyState === 'open') {
        if (kind === 2 && skipVideo(p, key, p.dc.bufferedAmount)) continue;
        try { p.dc.send(b); } catch { relay = true; }
      } else relay = true;
    }
    if (relay) C.link?.bin(b);
  }
  function sendState(to) {
    if (!C?.link) return;
    C.link.text({ t: 'state', mic: C.mic, cam: C.cam, screen: C.screen, ...(to ? { to } : {}) });
  }

  function setupAudioSend() {
    const ctx = C.ctx;
    C.aenc = new AudioEncoder({
      output: chunk => { const d = new Uint8Array(chunk.byteLength); chunk.copyTo(d); if (C?.id) sendFrame(1, true, d); },
      error: e => console.warn('audio encoder', e),
    });
    C.aenc.configure({ codec: 'opus', sampleRate: ctx.sampleRate, numberOfChannels: 1, bitrate: 32000 });
    const src = C.micSrc = ctx.createMediaStreamSource(new MediaStream([C.audioTrack]));
    const cap = new AudioWorkletNode(ctx, 'ds-cap', { numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1] });
    const mute = ctx.createGain(); mute.gain.value = 0;
    src.connect(cap).connect(mute).connect(ctx.destination); // keep the node running
    let ts = 0;
    cap.port.onmessage = e => {
      const buf = e.data;
      ts += buf.length * 1e6 / ctx.sampleRate;
      if (C?.mic && rms(buf) > 0.02) C.talkAt = Date.now();
      if (!C?.mic || !C.id || C.aenc.state !== 'configured' || !C.peers.size) return;
      const ad = new AudioData({ format: 'f32-planar', sampleRate: ctx.sampleRate, numberOfFrames: buf.length, numberOfChannels: 1, timestamp: ts, data: buf });
      try { C.aenc.encode(ad); } catch {} ad.close();
    };
    C.capNode = cap;
  }

  // Video: draw the camera/screen into a canvas at the target size, encode, send.
  function setupVideoSend() {
    if (C.venc || !C.codec) { if (!C.codec) toast("This browser can't encode video – others will only hear you"); return; }
    C.vcanvas = document.createElement('canvas'); C.v2d = C.vcanvas.getContext('2d', { alpha: false });
    C.venc = new VideoEncoder({
      output: (chunk, meta) => {
        if (meta?.decoderConfig) {
          C.vcfg = { t: 'vcfg', codec: meta.decoderConfig.codec };
          C.link?.text(C.vcfg);
        }
        const d = new Uint8Array(chunk.byteLength); chunk.copyTo(d);
        if (C?.id) sendFrame(2, chunk.type === 'key', d);
      },
      error: e => { console.warn('video encoder', e); C.vencCfg = null; },
    });
    C.vtimer = setInterval(videoTick, 1000 / CAM.fps);
  }
  function videoTick() {
    if (!C?.venc || !C.id || !C.peers.size) return;
    const src = el('localVideo');
    const mode = C.screen ? SCREEN : C.cam ? CAM : null;
    if (!mode || !src || src.readyState < 2 || !src.videoWidth) return;
    if (C.screen && (C.vcount++ % Math.round(CAM.fps / SCREEN.fps))) return; // lower frame rate for screens
    if (C.venc.encodeQueueSize > 2 || C.link?.backlog > VIDEO_BACKLOG) return; // not encoded = nothing missing
    const scale = Math.min(1, mode.maxW / src.videoWidth, mode.maxH / src.videoHeight);
    const w = Math.max(2, Math.round(src.videoWidth * scale / 2) * 2), h = Math.max(2, Math.round(src.videoHeight * scale / 2) * 2);
    const key = `${w}x${h}@${mode.bitrate}`;
    if (C.vencCfg !== key) {
      const cfg = { codec: C.codec, width: w, height: h, bitrate: mode.bitrate, framerate: mode.fps, latencyMode: 'realtime' };
      if (C.codec.startsWith('avc')) cfg.avc = { format: 'annexb' };
      try { C.venc.configure(cfg); } catch (e) { console.warn(e); return; }
      C.vencCfg = key; C.vcanvas.width = w; C.vcanvas.height = h; C.forceKey = true; C.lastKey = -1e9; // new settings: key now
    }
    C.v2d.drawImage(src, 0, 0, w, h);
    const frame = new VideoFrame(C.vcanvas, { timestamp: Math.round(performance.now() * 1000) });
    C.vframes = (C.vframes || 0) + 1;
    const now = performance.now();
    const keyFrame = (C.forceKey && now - (C.lastKey || -1e9) >= KEY_GAP) || C.vframes % (mode.fps * 4) === 0;
    if (keyFrame) { C.forceKey = false; C.lastKey = now; }
    try { C.venc.encode(frame, { keyFrame }); } catch {} frame.close();
  }

  // ---------- receiving ----------
  function onRelayFrame(b) {
    if (b.length < 12) return;
    const from = new DataView(b.buffer, b.byteOffset).getUint32(0);
    const p = C?.peers.get(from);
    if (p) onFrame(p, b.subarray(4));
  }
  function onFrame(p, b) {
    const dv = new DataView(b.buffer, b.byteOffset, b.byteLength);
    const kind = b[0], key = b[1] & 1, seq = dv.getUint16(2), ts = dv.getUint32(4), data = b.subarray(8);
    const last = kind === 1 ? p.aseq : p.vseq;
    const gap = last == null ? 1 : (seq - last) & 0xffff;
    if (gap === 0 || gap > 32768) return; // duplicate or late (e.g. while switching direct <-> relay)
    if (kind === 1) {
      p.aseq = seq;
      if (!p.adec) makeAudioOut(p);
      if (p.adec?.state === 'configured') try { p.adec.decode(new EncodedAudioChunk({ type: 'key', timestamp: ts * 1000, data })); } catch {}
      return;
    }
    p.vseq = seq;
    if (gap > 1) p.needKey = true;
    if (!p.vdec || p.vdec.state !== 'configured' || (p.needKey && !key)) return keyReq(p);
    try { p.vdec.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: ts * 1000, data })); p.needKey = false; }
    catch { p.needKey = true; keyReq(p); }
  }
  function keyReq(p) {
    if (Date.now() - (p.lastKeyReq || 0) < 1000) return;
    p.lastKeyReq = Date.now(); C.link?.text({ t: 'keyreq', to: p.id });
  }
  function makeAudioOut(p) {
    try {
      if (!p.play) {
        p.play = new AudioWorkletNode(C.ctx, 'ds-play', { numberOfInputs: 0, numberOfOutputs: 1, outputChannelCount: [1] });
        p.play.connect(C.ctx.destination);
      }
      p.adec = new AudioDecoder({
        output: ad => {
          const f = new Float32Array(ad.numberOfFrames);
          ad.copyTo(f, { planeIndex: 0, format: 'f32-planar' }); ad.close();
          if (rms(f) > 0.02) p.talkAt = Date.now();
          p.play.port.postMessage(f, [f.buffer]);
        },
        error: e => { console.warn('audio decoder', e); p.adec = null; },
      });
      p.adec.configure({ codec: 'opus', sampleRate: AUDIO_RATE, numberOfChannels: 1 });
    } catch (e) { console.warn(e); }
  }
  function configureDecoder(p, cfg) {
    if (p.vcodec === cfg.codec && p.vdec?.state === 'configured') return;
    p.vcodec = cfg.codec;
    try {
      p.vdec?.close();
      p.vdec = new VideoDecoder({
        output: frame => {
          const cv = p.canvas;
          if (cv.width !== frame.displayWidth || cv.height !== frame.displayHeight) { cv.width = frame.displayWidth; cv.height = frame.displayHeight; }
          cv.getContext('2d').drawImage(frame, 0, 0); frame.close();
          p.lastVideo = Date.now(); updateTile(p);
        },
        error: e => { console.warn('video decoder', e); p.needKey = true; p.vcodec = null; },
      });
      p.vdec.configure({ codec: cfg.codec, optimizeForLatency: true });
      p.needKey = true; keyReq(p);
    } catch (e) { console.warn(e); }
  }

  // ---------- direct (browser to browser) links ----------
  function rtcStart(p, initiator) {
    if (!M.ice || p.pc || !('RTCPeerConnection' in window)) return;
    const pc = p.pc = new RTCPeerConnection({ iceServers: M.ice });
    p.pendingCands = [];
    pc.onicecandidate = e => { if (e.candidate) C?.link?.text({ t: 'rtc', to: p.id, cand: e.candidate }); };
    pc.onconnectionstatechange = () => {
      if (pc.connectionState === 'failed' || pc.connectionState === 'closed') rtcDrop(p, pc);
      if (pc.connectionState === 'disconnected') setTimeout(() => { if (pc.connectionState === 'disconnected') rtcDrop(p, pc); }, 4000);
    };
    const useDc = dc => {
      p.dc = dc; dc.binaryType = 'arraybuffer';
      dc.onopen = () => {
        if (!C || p.pc !== pc) return;
        clearTimeout(p.rtcTimer); p.direct = true;
        C.link?.text({ t: 'direct', peer: p.id, on: true }); // stop relaying this peer's media to us
        C.forceKey = true; updateTile(p);
      };
      dc.onclose = () => rtcDrop(p, pc);
      dc.onmessage = e => { if (C) onFrame(p, new Uint8Array(e.data)); };
    };
    if (initiator) {
      useDc(pc.createDataChannel('media', { ordered: true, maxRetransmits: 2 }));
      pc.createOffer().then(o => pc.setLocalDescription(o)).then(() => C?.link?.text({ t: 'rtc', to: p.id, sdp: pc.localDescription })).catch(() => rtcDrop(p, pc));
    } else pc.ondatachannel = e => useDc(e.channel);
    p.rtcTimer = setTimeout(() => { if (!p.direct) rtcDrop(p, pc); }, DIRECT_TIMEOUT); // stay on the relay
  }
  async function onRtc(p, m) {
    try {
      if (m.sdp) {
        if (m.sdp.type === 'offer') { rtcDrop(p, p.pc); rtcStart(p, false); }
        if (!p.pc) return;
        await p.pc.setRemoteDescription(m.sdp);
        if (m.sdp.type === 'offer') { await p.pc.setLocalDescription(await p.pc.createAnswer()); C?.link?.text({ t: 'rtc', to: p.id, sdp: p.pc.localDescription }); }
        for (const c of p.pendingCands.splice(0)) p.pc.addIceCandidate(c).catch(() => {});
      } else if (m.cand && p.pc) {
        if (p.pc.remoteDescription) p.pc.addIceCandidate(m.cand).catch(() => {}); else p.pendingCands.push(m.cand);
      }
    } catch (e) { console.warn('direct link', e); rtcDrop(p, p.pc); }
  }
  function rtcDrop(p, pc) {
    if (!pc || p.pc !== pc) return;
    clearTimeout(p.rtcTimer);
    if (p.direct) { p.direct = false; C?.link?.text({ t: 'direct', peer: p.id, on: false }); p.needKey = true; } // back to the relay
    p.pc = null; p.dc = null;
    try { pc.close(); } catch {}
    if (C) updateTile(p);
  }

  // ---------- call UI ----------
  function showCallUi() {
    el('callGrid').innerHTML = `<div class="tile me" id="tile-me"><video id="localVideo" autoplay playsinline muted></video>
      ${avatar(me.username, false, 'ph')}<span class="tl">You</span></div>`;
    el('callUi').classList.remove('hidden');
    callUi.classList.toggle('audio-only', !C.video);
    applyCallFrame();
    clearInterval(C.uiTimer); C.uiTimer = setInterval(updateInfo, 1000);
    clearInterval(C.talkTimer); C.talkTimer = setInterval(updateTalking, 200);
    updateInfo(); updateButtons();
  }
  function updateInfo() {
    if (!C) return;
    const n = C.peers.size;
    el('callInfo').textContent = `${C.title} · ` + (!C.id ? 'starting…' : n ? `${n + 1} people · ${mmss(Math.floor((Date.now() - C.started) / 1000))}` : 'ringing…');
    for (const p of C.peers.values()) updateTile(p); // camera-off detection
    updateLayout();
  }
  // Compact (avatars only) while nobody shows video; the video layout as soon as anyone does.
  function anyVideo() {
    if (!C) return false;
    if (C.cam || C.screen) return true;
    for (const p of C.peers.values()) if (p.tile.classList.contains('has-video')) return true;
    return false;
  }
  function updateLayout() {
    const audio = !anyVideo();
    if (callUi.classList.contains('audio-only') === audio) return;
    callUi.classList.toggle('audio-only', audio);
    applyCallFrame();
  }
  // Green ring on whoever is talking.
  const rms = f => { let s = 0; for (let i = 0; i < f.length; i += 4) s += f[i] * f[i]; return Math.sqrt(s / (f.length / 4)); };
  function updateTalking() {
    if (!C) return;
    const now = Date.now();
    el('tile-me')?.classList.toggle('talking', C.mic && now - (C.talkAt || 0) < 350);
    for (const p of C.peers.values()) p.tile.classList.toggle('talking', now - (p.talkAt || 0) < 350);
  }
  function addPeer(id, user) {
    if (!C || C.peers.has(id)) return;
    const tile = document.createElement('div');
    tile.className = 'tile'; tile.id = 'tile-' + id;
    tile.innerHTML = `<canvas></canvas>${avatar(user, false, 'ph')}<span class="tl"></span><span class="route"></span>`;
    el('callGrid').append(tile);
    const p = { id, user, tile, canvas: tile.querySelector('canvas'), state: { mic: true, cam: false }, direct: false };
    C.peers.set(id, p);
    tile.addEventListener('dblclick', () => tile.requestFullscreen?.());
    if (!C.started) { C.started = Date.now(); stopTone(); }
    updateTile(p); updateInfo(); applyCallFrame(); // compact frame grows with the number of people
    greet(p);
  }
  function removePeer(id) {
    const p = C?.peers.get(id); if (!p) return;
    rtcDrop(p, p.pc);
    try { p.vdec?.close(); } catch {} try { p.adec?.close(); } catch {} p.play?.disconnect();
    p.tile.remove(); C.peers.delete(id); updateInfo(); applyCallFrame();
  }
  function updateTile(p) {
    const showVideo = (p.state.cam || p.state.screen) && Date.now() - (p.lastVideo || 0) < 3000;
    p.tile.classList.toggle('has-video', showVideo);
    p.tile.querySelector('.tl').textContent = `${p.user}${p.state.mic === false ? ' 🔇' : ''}${p.state.screen ? ' · sharing screen' : ''}`;
    p.tile.querySelector('.route').textContent = p.direct ? 'direct' : 'via server';
  }
  function updateLocalTile() {
    const v = el('localVideo'); if (!v || !C) return;
    const track = C.screen ? C.screenTrack : C.cam ? C.camTrack : null;
    v.srcObject = track ? new MediaStream([track]) : null;
    v.classList.toggle('cam', !C.screen && C.camTrack?.getSettings?.().facingMode !== 'environment'); // mirror only selfie views
    el('tile-me').classList.toggle('has-video', !!track);
    el('tile-me').querySelector('.tl').textContent = `You${C.mic ? '' : ' 🔇'}${C.screen ? ' · sharing screen' : ''}`;
    updateLayout();
  }
  function updateButtons() {
    if (!C) return;
    const lbl = (icon, text) => `${icon}<span class="lbl"> ${text}</span>`;
    el('cMic').innerHTML = C.mic ? lbl('🎙', 'Mute') : lbl('🔇', 'Unmute'); el('cMic').classList.toggle('off', !C.mic); el('cMic').disabled = !C.audioTrack;
    el('cCam').innerHTML = lbl('📷', C.cam ? 'Stop video' : 'Start video'); el('cCam').classList.remove('off'); // camera off is normal, not a warning
    el('cScreen').innerHTML = lbl('🖥', C.screen ? 'Stop sharing' : 'Share screen'); el('cScreen').classList.toggle('off', C.screen);
    el('cScreen').classList.toggle('hidden', !navigator.mediaDevices?.getDisplayMedia);
  }
  el('cMic').addEventListener('click', () => {
    if (!C?.audioTrack) return;
    C.mic = !C.mic; C.audioTrack.enabled = C.mic;
    updateButtons(); updateLocalTile(); sendState();
  });
  el('cCam').addEventListener('click', async () => {
    if (!C) return;
    if (C.cam) { C.camTrack?.stop(); C.camTrack = null; C.cam = false; }
    else {
      try {
        const s = await navigator.mediaDevices.getUserMedia({ video: camConstraints() });
        if (!C) return s.getTracks().forEach(t => t.stop());
        C.camTrack = s.getVideoTracks()[0]; C.cam = true; setupVideoSend(); C.forceKey = true;
      } catch (e) { return toast("Couldn't use the camera: " + e.message); }
    }
    updateButtons(); updateLocalTile(); sendState();
  });
  el('cScreen').addEventListener('click', async () => {
    if (!C) return;
    if (C.screen) return stopScreen();
    try {
      const s = await navigator.mediaDevices.getDisplayMedia({ video: { frameRate: { ideal: SCREEN.fps } }, audio: false });
      if (!C) return s.getTracks().forEach(t => t.stop());
      C.screenTrack = s.getVideoTracks()[0]; C.screen = true;
      C.screenTrack.addEventListener('ended', stopScreen);
      setupVideoSend(); C.forceKey = true;
    } catch { return; }
    updateButtons(); updateLocalTile(); sendState();
  });
  function stopScreen() {
    if (!C?.screen) return;
    C.screenTrack?.stop(); C.screenTrack = null; C.screen = false; C.forceKey = true;
    updateButtons(); updateLocalTile(); sendState();
  }
  // ---------- camera / microphone choice ----------
  const camConstraints = () => {
    const id = localStorage.getItem('callCam');
    return { ...(id ? { deviceId: { ideal: id } } : {}), width: { ideal: 640 }, height: { ideal: 360 }, frameRate: { ideal: 15 } };
  };
  const micConstraints = () => {
    const id = localStorage.getItem('callMic');
    return { ...(id ? { deviceId: { ideal: id } } : {}), echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 };
  };
  // Phones report e.g. "camera2 1, facing front"; make that readable.
  const camName = (d, i) => {
    const l = d.label || `Camera ${i + 1}`;
    if (/facing front|front|user/i.test(l)) return 'Front camera' + (/\d/.test(l) && !/facing/i.test(l) ? ` (${l})` : '');
    if (/facing back|back|rear|environment/i.test(l)) return 'Back camera' + (/\d/.test(l) && !/facing/i.test(l) ? ` (${l})` : '');
    return l;
  };
  async function refreshDevices() {
    if (!C || !navigator.mediaDevices?.enumerateDevices) return;
    let devs = [];
    try { devs = await navigator.mediaDevices.enumerateDevices(); } catch {}
    if (!C) return;
    const cams = C.cams = devs.filter(d => d.kind === 'videoinput' && d.deviceId);
    const mics = devs.filter(d => d.kind === 'audioinput' && d.deviceId);
    const curCam = C.camTrack?.getSettings?.().deviceId || localStorage.getItem('callCam');
    const curMic = C.audioTrack?.getSettings?.().deviceId || localStorage.getItem('callMic');
    el('cCamSel').innerHTML = cams.map((d, i) => `<option value="${esc(d.deviceId)}" ${d.deviceId === curCam ? 'selected' : ''}>${esc(camName(d, i))}</option>`).join('');
    el('cMicSel').innerHTML = mics.map((d, i) => `<option value="${esc(d.deviceId)}" ${d.deviceId === curMic ? 'selected' : ''}>🎙 ${esc(d.label || `Microphone ${i + 1}`)}</option>`).join('');
    el('cCamSel').classList.toggle('hidden', cams.length < 2);
    el('cFlip').classList.toggle('hidden', cams.length < 2);
    el('cMicSel').classList.toggle('hidden', mics.length < 2);
  }
  navigator.mediaDevices?.addEventListener?.('devicechange', refreshDevices);
  async function useCamera(id) {
    localStorage.setItem('callCam', id);
    if (!C?.cam) return refreshDevices(); // used next time the camera is turned on
    C.camTrack?.stop(); // phones can't open two cameras at once
    try {
      const s = await navigator.mediaDevices.getUserMedia({ video: { ...camConstraints(), deviceId: { exact: id } } });
      if (!C) return s.getTracks().forEach(t => t.stop());
      C.camTrack = s.getVideoTracks()[0]; C.forceKey = true; C.vencCfg = null; // new size → reconfigure
    } catch (e) { C.camTrack = null; C.cam = false; toast("Couldn't switch camera: " + e.message); }
    updateButtons(); updateLocalTile(); sendState(); refreshDevices();
  }
  async function useMic(id) {
    localStorage.setItem('callMic', id);
    if (!C) return;
    try {
      const s = await navigator.mediaDevices.getUserMedia({ audio: { ...micConstraints(), deviceId: { exact: id } } });
      if (!C) return s.getTracks().forEach(t => t.stop());
      const t = s.getAudioTracks()[0];
      t.enabled = C.mic || !C.audioTrack;
      C.audioTrack?.stop(); C.audioTrack = t; C.mic = t.enabled;
      if (C.capNode) { C.micSrc?.disconnect(); C.micSrc = C.ctx.createMediaStreamSource(new MediaStream([t])); C.micSrc.connect(C.capNode); }
      else setupAudioSend();
    } catch (e) { toast("Couldn't switch microphone: " + e.message); }
    updateButtons(); updateLocalTile(); sendState(); refreshDevices();
  }
  el('cCamSel').addEventListener('change', () => useCamera(el('cCamSel').value));
  el('cMicSel').addEventListener('change', () => useMic(el('cMicSel').value));
  el('cFlip').addEventListener('click', () => {
    const cams = C?.cams || []; if (cams.length < 2) return;
    const curId = C.camTrack?.getSettings?.().deviceId || el('cCamSel').value;
    const next = cams[(cams.findIndex(d => d.deviceId === curId) + 1) % cams.length];
    if (!C.cam) { localStorage.setItem('callCam', next.deviceId); el('cCam').click(); } else useCamera(next.deviceId);
  });

  // ---------- the call frame: draggable, resizable, can fill the window or go full screen ----------
  const callUi = el('callUi');
  const CF = JSON.parse(localStorage.getItem('callFrame') || '{}');
  const saveCF = () => localStorage.setItem('callFrame', JSON.stringify(CF));
  // Each layout keeps its own size: CF.w/h for video, CF.aw/ah for the compact audio view.
  function frameSize() {
    if (callUi.classList.contains('audio-only')) {
      const n = (C?.peers.size || 0) + 1;
      return [CF.aw || Math.min(innerWidth, Math.max(430, Math.min(n, 5) * 112 + 40)), CF.ah || (n > 5 ? 300 : 210)];
    }
    return [CF.w || Math.min(720, innerWidth * 0.94), CF.h || Math.min(480, innerHeight * 0.8)];
  }
  function applyCallFrame() {
    callUi.classList.toggle('max', !!CF.max);
    el('cMax').textContent = CF.max ? '⤡' : '⤢';
    if (CF.max) return;
    const [w, h] = frameSize();
    callUi.style.width = Math.min(w, innerWidth) + 'px';
    callUi.style.height = Math.min(h, innerHeight) + 'px';
    if (CF.x == null) { const r = callUi.getBoundingClientRect(); CF.x = Math.max(0, innerWidth - w - 20); CF.y = r.top; } // then anchor top-left so resizing feels normal
    CF.x = Math.min(CF.x, Math.max(0, innerWidth - Math.min(w, innerWidth))); // keep a grown frame on screen
    callUi.style.left = Math.max(0, Math.min(CF.x, innerWidth - 160)) + 'px';
    callUi.style.top = Math.max(0, Math.min(CF.y, innerHeight - 50)) + 'px';
    callUi.style.right = 'auto';
  }
  el('callHead').addEventListener('pointerdown', e => {
    if (CF.max || document.fullscreenElement || e.target.closest('button')) return;
    const r = callUi.getBoundingClientRect(), dx = e.clientX - r.left, dy = e.clientY - r.top;
    const move = ev => {
      CF.x = Math.max(0, Math.min(ev.clientX - dx, innerWidth - 160)); CF.y = Math.max(0, Math.min(ev.clientY - dy, innerHeight - 50));
      callUi.style.left = CF.x + 'px'; callUi.style.top = CF.y + 'px'; callUi.style.right = 'auto';
    };
    const up = () => { removeEventListener('pointermove', move); removeEventListener('pointerup', up); saveCF(); };
    addEventListener('pointermove', move); addEventListener('pointerup', up);
  });
  el('callHead').addEventListener('dblclick', e => { if (!e.target.closest('button')) el('cMax').click(); });
  new ResizeObserver(() => {
    if (callUi.classList.contains('hidden') || CF.max || document.fullscreenElement) return;
    // Only remember sizes the user chose (programmatic resizes match frameSize()).
    const [w, h] = frameSize();
    if (Math.abs(callUi.offsetWidth - w) < 3 && Math.abs(callUi.offsetHeight - h) < 3) return;
    if (callUi.classList.contains('audio-only')) { CF.aw = callUi.offsetWidth; CF.ah = callUi.offsetHeight; }
    else { CF.w = callUi.offsetWidth; CF.h = callUi.offsetHeight; }
    saveCF();
  }).observe(callUi);
  el('cMax').addEventListener('click', () => { CF.max = !CF.max; saveCF(); applyCallFrame(); });
  el('cFull').addEventListener('click', () => {
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    else callUi.requestFullscreen?.().catch(() => {});
  });
  el('cHang').addEventListener('click', () => { if (C?.id) send({ t: 'leave', id: C.id }); endCall(''); });

  function endCall(reason) {
    if (!C) return;
    const c = C; C = null;
    stopTone();
    clearInterval(c.uiTimer); clearInterval(c.vtimer); clearInterval(c.talkTimer);
    for (const p of c.peers.values()) {
      try { p.pc?.close(); } catch {} try { p.vdec?.close(); } catch {} try { p.adec?.close(); } catch {}
    }
    try { c.aenc?.close(); } catch {} try { c.venc?.close(); } catch {}
    for (const t of [c.audioTrack, c.camTrack, c.screenTrack]) t?.stop();
    c.link?.close();
    c.ctx.close().catch(() => {});
    if (document.fullscreenElement === callUi) document.exitFullscreen().catch(() => {});
    el('callUi').classList.add('hidden');
    el('callGrid').innerHTML = '';
    if (reason) toast(reason.charAt(0).toUpperCase() + reason.slice(1));
    renderHead();
  }
  window.addEventListener('beforeunload', () => { if (C?.id) send({ t: 'leave', id: C.id }); });


  // =====================================================================
  //          emoji, classic emoticons, nudges, winks and memes
  // =====================================================================
  const EMOJI = {
    '😀': '😀 😃 😄 😁 😆 😅 🤣 😂 🙂 🙃 😉 😊 😇 🥰 😍 🤩 😘 😗 😚 😋 😛 😜 🤪 😝 🤑 🤗 🤭 🤫 🤔 🤐 🤨 😐 😑 😶 😏 😒 🙄 😬 🤥 😌 😔 😪 🤤 😴 😷 🤒 🤕 🤢 🤮 🤧 🥵 🥶 🥴 😵 🤯 🤠 🥳 😎 🤓 🧐 😕 😟 🙁 😮 😯 😲 😳 🥺 😦 😧 😨 😰 😥 😢 😭 😱 😖 😣 😞 😓 😩 😫 🥱 😤 😡 😠 🤬 😈 👿 💀 ☠️ 💩 🤡 👹 👻 👽 🤖 😺 😸 😹 😻 😼 😽 🙀 😿 😾',
    '👍': '👋 🤚 ✋ 🖖 👌 🤌 🤏 ✌️ 🤞 🤟 🤘 🤙 👈 👉 👆 👇 ☝️ 👍 👎 ✊ 👊 🤛 🤜 👏 🙌 👐 🤲 🤝 🙏 ✍️ 💪 🦾 🧠 👀 👁️ 👅 👄 🫶 🙋 🙅 🙆 🤷 🤦 🙇 💁 🧑‍💻 🧑‍🔧 🧑‍🔬 🕵️ 🥷 🧙 🦸 🧟',
    '❤️': '❤️ 🧡 💛 💚 💙 💜 🖤 🤍 🤎 💔 ❣️ 💕 💞 💓 💗 💖 💘 💝 💟 💋 💯 💢 💥 💫 💦 💨 💬 💭 💤 ✨ ⭐ 🌟 🔥 🎉 🎊',
    '🐶': '🐶 🐱 🐭 🐹 🐰 🦊 🐻 🐼 🐨 🐯 🦁 🐮 🐷 🐸 🐵 🙈 🙉 🙊 🐔 🐧 🐦 🐤 🦆 🦅 🦉 🦇 🐺 🐗 🐴 🦄 🐝 🐛 🦋 🐌 🐞 🐜 🕷️ 🐢 🐍 🦎 🐙 🦑 🦀 🐠 🐟 🐬 🐳 🦈 🐊 🐘 🦒 🐑 🐐 🐕 🐈 🐇 🦔 🌵 🌲 🌴 🌱 🍀 🍁 🍄 🌷 🌹 🌻 🌸 🌈 ☀️ ⛅ 🌧️ ⛈️ ❄️ ☃️ 🌙 ⚡ 🌊',
    '🍕': '🍏 🍎 🍐 🍊 🍋 🍌 🍉 🍇 🍓 🍒 🍑 🥭 🍍 🥥 🥝 🍅 🥑 🍆 🥔 🥕 🌽 🌶️ 🥦 🧄 🍞 🥐 🧀 🥚 🍳 🥓 🥩 🍗 🌭 🍔 🍟 🍕 🥪 🌮 🌯 🥗 🍝 🍜 🍲 🍛 🍣 🍱 🥟 🍤 🍙 🍦 🍩 🍪 🎂 🍰 🧁 🍫 🍬 🍭 🍿 ☕ 🍵 🧃 🥤 🍺 🍻 🥂 🍷 🥃 🍸 🍹',
    '⚽': '⚽ 🏀 🏈 ⚾ 🎾 🏐 🏉 🎱 🏓 🏸 🏒 ⛳ 🏹 🎣 🥊 🛹 ⛸️ 🎿 🏂 🏋️ 🚴 🏆 🥇 🎮 🕹️ 🎲 ♟️ 🎯 🎳 🎸 🎹 🎺 🎻 🥁 🎤 🎧 🎬 🎨 🚗 🚕 🚌 🏎️ 🚓 🚑 🚒 🚚 🚜 🏍️ 🚲 🛴 ✈️ 🚀 🛸 🚁 ⛵ 🚢 🚂 🗺️ 🏠 🏢 🏰 🗽 🌋 🏖️ 🏕️',
    '💡': '💡 🔦 🔌 🔋 💻 🖥️ ⌨️ 🖱️ 🖨️ 📱 ☎️ 📞 📟 📺 📻 🎙️ ⏱️ ⏰ ⌛ ⏳ 📡 🛰️ 🔧 🔨 🪛 ⚙️ 🔩 🧰 🧲 🧪 🔬 🔭 💾 💿 🧮 🔍 🔒 🔓 🔑 🛠️ 📦 📧 ✉️ 📝 📎 📌 📍 ✂️ 🗑️ 📁 📂 📅 📈 📉 📊 📋 📚 🔖 🏷️ 💰 💵 💳 🎁 🎈 🎀 🪄 🧸 🔔 📣',
    '✅': '✅ ☑️ ✔️ ❌ ❎ ⚠️ 🚫 ⛔ 🛑 ❗ ❓ ‼️ ⁉️ ♻️ 🔴 🟠 🟡 🟢 🔵 🟣 ⚫ ⚪ 🟥 🟩 🟦 ⬛ ⬜ ▶️ ⏸️ ⏹️ ⏺️ ⏭️ ⏮️ 🔁 🔀 ➡️ ⬅️ ⬆️ ⬇️ ↗️ ↘️ 🔼 🔽 ➕ ➖ ✖️ ➗ ♾️ #️⃣ 0️⃣ 1️⃣ 2️⃣ 3️⃣ 4️⃣ 5️⃣ 6️⃣ 7️⃣ 8️⃣ 9️⃣ 🔟 🆗 🆕 🆘 🆙 🔝 🏁 🚩 🏳️ 🏴',
  };
  let emojiTab = localStorage.getItem('emojiRecent') ? '🕘' : '😀';
  const recentEmoji = () => { try { return JSON.parse(localStorage.getItem('emojiRecent') || '[]'); } catch { return []; } };
  function renderEmoji() {
    const tabs = ['🕘', ...Object.keys(EMOJI)];
    el('emojiTabs').innerHTML = tabs.map(t => `<button type="button" data-tab="${t}" class="${t === emojiTab ? 'on' : ''}" title="${t === '🕘' ? 'Recently used' : ''}">${t}</button>`).join('');
    const list = emojiTab === '🕘' ? recentEmoji() : EMOJI[emojiTab].split(' ');
    el('emojiGrid').innerHTML = list.length ? list.map(e => `<button type="button" data-emoji="${e}">${e}</button>`).join('') : '<div class="who" style="grid-column:1/-1;padding:10px">Emoji you use will show up here.</div>';
  }
  function insertText(t) {
    const ta = el('msgText'), s = ta.selectionStart ?? ta.value.length, e = ta.selectionEnd ?? s;
    ta.value = ta.value.slice(0, s) + t + ta.value.slice(e);
    ta.selectionStart = ta.selectionEnd = s + t.length;
    ta.focus(); autosize();
  }
  function togglePop(id) {
    for (const p of ['emojiPop', 'funPop', 'gifPop']) el(p).classList.toggle('hidden', p !== id || !el(p).classList.contains('hidden'));
    // sit just above the composer, however tall it is (it wraps when narrow and grows with long text)
    if (id) el(id).style.bottom = (el('sendForm').offsetHeight + 8) + 'px';
    if (id === 'emojiPop' && !el('emojiPop').classList.contains('hidden')) renderEmoji();
  }
  el('emojiBtn').addEventListener('click', e => { e.stopPropagation(); togglePop('emojiPop'); });
  el('funBtn').addEventListener('click', e => { e.stopPropagation(); togglePop('funPop'); });
  document.addEventListener('click', e => { if (!e.target.closest('.pop')) togglePop(null); });
  document.addEventListener('keydown', e => { if (e.key === 'Escape') togglePop(null); });
  el('emojiTabs').addEventListener('click', e => { const t = e.target.closest('[data-tab]'); if (t) { emojiTab = t.dataset.tab; renderEmoji(); } });
  el('emojiGrid').addEventListener('click', e => {
    const b = e.target.closest('[data-emoji]'); if (!b) return;
    insertText(b.dataset.emoji);
    localStorage.setItem('emojiRecent', JSON.stringify([b.dataset.emoji, ...recentEmoji().filter(x => x !== b.dataset.emoji)].slice(0, 36)));
  });

  // Classic emoticons typed as text, shown as emoji (the message itself keeps what was typed).
  const FACES = [[":'(", '😢'], ['</3', '💔'], ['<3', '❤️'], [':-)', '🙂'], [':)', '🙂'], [':-D', '😃'], [':D', '😃'], [';-)', '😉'], [';)', '😉'],
    [':-(', '🙁'], [':(', '🙁'], [':-P', '😛'], [':P', '😛'], [':p', '😛'], [':-O', '😮'], [':O', '😮'], [':o', '😮'], [':-S', '😕'], [':S', '😕'],
    [':s', '😕'], [':-|', '😐'], [':|', '😐'], ['8-)', '😎'], ['B-)', '😎'], [':-*', '😘'], [':*', '😘'], [':-$', '😳'], [':$', '😳'],
    [':-@', '😠'], [':@', '😠'], ['^_^', '😊'], ['^^', '😊'], ['XD', '😆'], ['xD', '😆'], ['o_O', '🤨'], ['O_o', '🤨'], ['-_-', '😑'], [':/', '😕'], [':\\', '😕'], ['>:(', '😠'], ['>:)', '😈'], ['O:)', '😇']];
  const CODES = { y: '👍', n: '👎', l: '❤️', u: '💔', k: '💋', f: '🌹', w: '🥀', '*': '⭐', c: '☕', b: '🍺', d: '🍸', pi: '🍕', '@': '🐱', '&': '🐶',
    s: '🌙', '#': '☀️', r: '🌈', e: '📧', o: '⏰', m: '💬', g: '🎁', '^': '🎂', 8: '🎵', i: '💡', ap: '✈️', au: '🚗', mo: '💰', mp: '📱', co: '💻',
    h: '😎', a: '😇', 6: '😈', cl: '☁️', li: '⚡', um: '☂️', sn: '🐌', tu: '🐢', so: '⚽', ip: '🏝️', st: '🌧️', '?': '❓', '!': '❗', bug: '🐛', fire: '🔥', ok: '👌' };
  const reEsc = s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const FACE_RE = new RegExp(`(^|\\s)(${FACES.map(f => reEsc(f[0])).join('|')})(?=$|\\s|[.,!?])`, 'g');
  const FACE_MAP = Object.fromEntries(FACES);
  const emoticonize = t => t.replace(/\(([a-z0-9]{1,4}|[*@&#^?!])\)/gi, (m, k) => CODES[k.toLowerCase()] || m)
                            .replace(FACE_RE, (m, pre, f) => pre + FACE_MAP[f]);
  const URL_RE = /\bhttps?:\/\/[^\s<]+[^\s<.,;:!?)\]'"]/g;
  // Text → safe HTML: links clickable, emoticons as emoji, everything else escaped.
  function richText(t) {
    let out = '', last = 0;
    for (const m of t.matchAll(URL_RE)) {
      out += esc(emoticonize(t.slice(last, m.index)));
      const u = esc(m[0]);
      out += `<a href="${u}" target="_blank" rel="noopener noreferrer">${u}</a>`;
      last = m.index + m[0].length;
    }
    return out + esc(emoticonize(t.slice(last)));
  }
  const segmenter = 'Segmenter' in Intl ? new Intl.Segmenter() : null;
  // A message of just 1–4 emoji is shown big, without a bubble.
  function bigEmoji(t) {
    const s = emoticonize(t).trim();
    if (!s || s.length > 40 || !/^[\p{Extended_Pictographic}\p{Emoji_Component}‍️\s]+$/u.test(s) || /^[\d#*\s]+$/.test(s)) return false;
    const n = segmenter ? [...segmenter.segment(s.replace(/\s/g, ''))].length : 1;
    return n <= 4;
  }

  // ---------- nudges & winks ----------
  const WINKS = { hearts: ['Hearts', ['❤️', '💖', '💕', '💗', '💘'], 'up'], confetti: ['Confetti', ['🎉', '🎊', '✨', '🥳'], 'down'],
    laugh: ['Laugh', ['😂', '🤣', '😆', '😹'], 'down'], fire: ['Fire', ['🔥', '🔥', '💥'], 'up'], clap: ['Applause', ['👏', '👏', '🙌'], 'up'],
    // kiss: no longer offered, kept so older kiss winks in history still show and replay
    kiss: ['Kiss', ['💋', '😘', '😚', '💕'], 'up'], party: ['Party', ['🥳', '🎈', '🎂', '🎁', '🎉'], 'up'] };
  function fxText(m) {
    const mine = m.from === me.username, who = mine ? 'You' : m.from;
    if (m.fx === 'nudge') return mine ? 'You sent a nudge! 📳' : `${m.from} sent ${conv(m.conv)?.dm ? 'you ' : ''}a nudge! 📳`;
    const w = WINKS[m.fx.split(':')[1]];
    return `✨ ${who} sent a wink: ${w ? w[0] + ' ' + w[1][0] : ''}`;
  }
  function sendFx(fx) { togglePop(null); if (M.open) send({ t: 'fx', conv: M.open, fx }); }
  el('funPop').addEventListener('click', e => { const b = e.target.closest('[data-fx]'); if (b) sendFx(b.dataset.fx); });
  function playWink(kind) {
    const w = WINKS[kind]; if (!w) return;
    const layer = el('fxLayer'), h = layer.clientHeight + 120;
    for (let i = 0; i < 34; i++) {
      const p = document.createElement('span');
      p.className = 'fx-p' + (w[2] === 'down' ? ' down' : '');
      p.textContent = w[1][i % w[1].length];
      p.style.left = Math.random() * 92 + '%';
      p.style.fontSize = 22 + Math.random() * 30 + 'px';
      p.style.setProperty('--dx', (Math.random() * 120 - 60) + 'px');
      p.style.setProperty('--h', h + 'px');
      p.style.setProperty('--rot', (Math.random() * 80 - 40) + 'deg');
      p.style.setProperty('--t', (2.2 + Math.random() * 1.4) + 's');
      p.style.setProperty('--d', (Math.random() * 1.1) + 's');
      layer.append(p);
      setTimeout(() => p.remove(), 5000);
    }
    tone('wink');
  }
  function nudgeShake() {
    panel.classList.remove('nudging'); void panel.offsetWidth; panel.classList.add('nudging');
    setTimeout(() => panel.classList.remove('nudging'), 800);
    tone('nudge');
  }
  // Called for effects arriving live (not when scrolling through history).
  function playFx(msg) {
    const mine = msg.from === me.username;
    if (!mine && quiet()) return; // busy: nudges and winks don't interrupt
    if (msg.fx === 'nudge') {
      if (!mine && !POPOUT && !popoutAlive()) openPanel(msg.conv); // a nudge pops the conversation open
      else if (!mine && POPOUT) show(msg.conv);
      if (visible()) nudgeShake();
      if (!mine) notify(`${msg.from} sent you a nudge! 📳`, conv(msg.conv)?.title || '', 'nudge');
    } else if (visible() && msg.conv === M.open) playWink(msg.fx.split(':')[1]);
  }
  el('msgs').addEventListener('click', e => { const b = e.target.closest('[data-replay]'); if (b) playWink(b.dataset.replay); });
  el('msgs').addEventListener('click', async e => {
    const b = e.target.closest('[data-del]'); if (!b) return;
    e.preventDefault();
    if (!confirm('Delete this message for everyone?')) return;
    try { await api('DELETE', `/api/chat/${encodeURIComponent(M.open)}/msg/${encodeURIComponent(b.dataset.del)}`); }
    catch (err) { toast(err.message); }
  });

  // ---------- meme maker ----------
  const MEME_BGS = ['#1d1f24', ['#3b6ef5', '#9b4dff'], '#e2533c', ['#11998e', '#38ef7d'], '#f5f5f5'];
  const memeState = { img: null, bg: MEME_BGS[0] };
  el('memeBgs').innerHTML = MEME_BGS.map((b, i) => `<button type="button" class="swatch" data-bg="${i}" style="background:${Array.isArray(b) ? `linear-gradient(135deg, ${b[0]}, ${b[1]})` : b}"></button>`).join('');
  function openMeme(img) {
    togglePop(null);
    memeState.img = img || null; memeState.bg = MEME_BGS[0];
    el('memeTop').value = ''; el('memeBottom').value = '';
    drawMeme(); el('memeDlg').showModal(); el('memeTop').focus();
  }
  function memeLines(ctx, text, maxW) {
    const words = text.split(/\s+/).filter(Boolean), lines = [];
    let line = '';
    for (const w of words) { const t = line ? line + ' ' + w : w; if (ctx.measureText(t).width > maxW && line) { lines.push(line); line = w; } else line = t; }
    if (line) lines.push(line);
    return lines;
  }
  function drawCaption(ctx, text, w, h, top) {
    text = text.trim().toUpperCase(); if (!text) return;
    let size = Math.round(w / 8), lines;
    for (; size > 12; size -= 2) {
      ctx.font = `900 ${size}px Impact, Haettenschweiler, 'Anton', 'Arial Narrow Bold', 'Arial Black', sans-serif`;
      lines = memeLines(ctx, text, w * 0.92);
      if (lines.length <= 3 && lines.every(l => ctx.measureText(l).width <= w * 0.94)) break;
    }
    ctx.textAlign = 'center'; ctx.lineJoin = 'round'; ctx.miterLimit = 2;
    ctx.lineWidth = Math.max(2, size / 7); ctx.strokeStyle = '#000'; ctx.fillStyle = '#fff';
    const lh = size * 1.05, pad = size * 0.25;
    lines.forEach((l, i) => {
      const y = top ? pad + size + i * lh : h - pad - (lines.length - 1 - i) * lh;
      ctx.strokeText(l, w / 2, y); ctx.fillText(l, w / 2, y);
    });
  }
  function drawMeme() {
    const cv = el('memeCanvas'), img = memeState.img;
    let w = 800, h = 600;
    if (img) { const s = Math.min(1, 1200 / img.width, 1200 / img.height); w = Math.round(img.width * s); h = Math.round(img.height * s); }
    cv.width = w; cv.height = h;
    const ctx = cv.getContext('2d');
    if (img) ctx.drawImage(img, 0, 0, w, h);
    else if (Array.isArray(memeState.bg)) { const g = ctx.createLinearGradient(0, 0, w, h); g.addColorStop(0, memeState.bg[0]); g.addColorStop(1, memeState.bg[1]); ctx.fillStyle = g; ctx.fillRect(0, 0, w, h); }
    else { ctx.fillStyle = memeState.bg; ctx.fillRect(0, 0, w, h); }
    drawCaption(ctx, el('memeTop').value, w, h, true);
    drawCaption(ctx, el('memeBottom').value, w, h, false);
  }
  async function memeFromBlob(blob) {
    try { memeState.img = await createImageBitmap(blob); drawMeme(); } catch { toast("Couldn't read that image"); }
  }
  el('memeBtn').addEventListener('click', () => openMeme(null));
  el('memePick').addEventListener('click', () => el('memeFile').click());
  el('memeFile').addEventListener('change', () => { const f = el('memeFile').files[0]; el('memeFile').value = ''; if (f) memeFromBlob(f); });
  el('memeBgs').addEventListener('click', e => { const b = e.target.closest('[data-bg]'); if (b) { memeState.img = null; memeState.bg = MEME_BGS[b.dataset.bg]; drawMeme(); } });
  el('memeDlg').addEventListener('paste', e => { const f = [...(e.clipboardData?.files || [])].find(f => f.type.startsWith('image/')); if (f) { e.preventDefault(); memeFromBlob(f); } });
  for (const id of ['memeTop', 'memeBottom']) el(id).addEventListener('input', drawMeme);
  el('memeCancel').addEventListener('click', () => el('memeDlg').close());
  el('memeSend').addEventListener('click', () => {
    if (!el('memeTop').value.trim() && !el('memeBottom').value.trim()) return toast('Add some text first');
    el('memeCanvas').toBlob(b => {
      if (!b) return toast("Couldn't make the image");
      el('memeDlg').close();
      sendFiles([new File([b], `meme-${stamp()}.jpg`, { type: 'image/jpeg' })]);
    }, 'image/jpeg', 0.9);
  });
  // "😂 Meme" under any photo in the chat: start a meme from it.
  el('msgs').addEventListener('click', async e => {
    const a = e.target.closest('[data-meme]'); if (!a) return;
    e.preventDefault();
    try { const r = await fetch(a.dataset.meme); if (!r.ok) throw 0; openMeme(null); await memeFromBlob(await r.blob()); } catch { toast("Couldn't load that image"); }
  });


  // ---------- the GIF library (our own little GIPHY) ----------
  let gifSort = 'popular', gifCat = '', gifTimer = null;
  // category tags (from the chips) aren't repeated in each tile's caption
  const gifCats = new Set([...document.querySelectorAll('#gifCats [data-gcat]')].map(b => b.dataset.gcat).filter(Boolean));
  const gifUrl = id => `/api/gifs/${encodeURIComponent(id)}`;
  const gifMedia = (id, kind, cls = '') => kind === 'video'
    ? `<video class="${cls}" src="${gifUrl(id)}" autoplay loop muted playsinline preload="auto"></video>`
    : `<img class="${cls}" src="${gifUrl(id)}" alt="GIF" loading="lazy">`;
  async function loadGifs() {
    let r;
    try { r = await api('GET', `/api/gifs?sort=${gifSort}&cat=${encodeURIComponent(gifCat)}&q=${encodeURIComponent(el('gifQ').value)}`); } catch (e) { return toast(e.message); }
    el('gifInfo').textContent = `${r.count} GIFs · ${fmtSize(r.bytes)} of ${fmtSize(r.cap)}`;
    el('gifGrid').innerHTML = r.items.length ? r.items.map(g => `<button type="button" class="gif-tile" data-gif="${esc(g.id)}" title="${esc(g.tags.join(', '))}${g.owner ? ' · added by ' + esc(g.owner) : ''}">
        ${gifMedia(g.id, g.kind)}<span class="gt">${esc((g.tags.filter(t => !gifCats.has(t)).slice(0, 3).join(' ')) || g.tags[0])}</span>
        ${g.owner === me.username || me.admin ? `<span class="gx"><span data-gtag="${esc(g.id)}" data-tags="${esc(g.tags.join(', '))}" title="Edit tags">✎</span><span data-gdel="${esc(g.id)}" title="Delete from the library">✕</span></span>` : ''}
      </button>`).join('')
      : `<div class="who" style="grid-column:1/-1;padding:16px;text-align:center">${el('gifQ').value || gifCat ? 'No GIFs ' + (gifCat ? 'in this category' : 'with that tag') + ' yet.' : 'The library is empty.'}<br>Upload one, save one from a chat (⭐ under a picture or video), or make one with your camera.</div>`;
  }
  el('gifBtn').addEventListener('click', e => { e.stopPropagation(); togglePop('gifPop'); if (!el('gifPop').classList.contains('hidden')) { if (K.src === 'klipy') { if (!el('klipyGrid').children.length) klipyLoad(true); } else loadGifs(); el('gifQ').focus(); } });
  el('gifQ').addEventListener('input', () => { if (typeof K !== 'undefined' && K.src === 'klipy') return; clearTimeout(gifTimer); gifTimer = setTimeout(loadGifs, 250); });
  el('gifTabs').addEventListener('click', e => {
    const b = e.target.closest('[data-gsort]'); if (!b) return;
    gifSort = b.dataset.gsort; el('gifTabs').querySelectorAll('button').forEach(x => x.classList.toggle('on', x === b)); loadGifs();
  });
  el('gifCats').addEventListener('click', e => {
    const b = e.target.closest('[data-gcat]'); if (!b) return;
    gifCat = b.dataset.gcat; el('gifCats').querySelectorAll('button').forEach(x => x.classList.toggle('on', x === b)); loadGifs();
  });
  el('gifGrid').addEventListener('click', async e => {
    const del = e.target.closest('[data-gdel]'), tag = e.target.closest('[data-gtag]');
    if (del) {
      e.stopPropagation();
      if (!confirm('Delete this GIF from the library for everyone?')) return;
      try { await api('DELETE', gifUrl(del.dataset.gdel)); loadGifs(); } catch (err) { toast(err.message); }
      return;
    }
    if (tag) {
      e.stopPropagation();
      const t = prompt('Tags (comma or space separated):', tag.dataset.tags); if (t == null) return;
      try { await api('PUT', gifUrl(tag.dataset.gtag), { tags: t }); loadGifs(); } catch (err) { toast(err.message); }
      return;
    }
    const tile = e.target.closest('[data-gif]'); if (!tile) return;
    if (!M.open) return toast('Open a chat first');
    send({ t: 'gif', conv: M.open, id: tile.dataset.gif });
    togglePop(null);
  });
  // ---------- KLIPY (an outside GIF service an admin can switch on) ----------
  // KLIPY's rules: the browser calls its API and loads its media directly, results are shown
  // in KLIPY's own order in their own grid, and the search box says "Search KLIPY".
  const K = { on: false, src: 'lib', q: '', cat: '', page: 0, more: false, busy: false, cats: null, seq: 0 };
  const klipyApi = path => `https://api.klipy.com/api/v1/${encodeURIComponent(me.klipy.key)}/gifs/${path}`;
  // KLIPY's category names, shown with the same labels as the library's matching categories
  const KLIPY_LABEL = {
    'hello': '👋 Hello',
    'lol': '😂 LOL',
    'happy birthday': '🎂 Happy Birthday',
    'thank you': '🙏 Thank You',
    'excited': '🤩 Excited',
    'yes': '✅ Yes',
    'no': '❌ No',
    'sorry': '😔 Sorry',
    'happy': '😀 Happy',
    'sad': '😢 Sad',
    'thumbs up': '👍 Thumbs Up',
    'scared': '😱 Scared',
  };
  const klipyLabel = name => KLIPY_LABEL[name.toLowerCase()] || name.charAt(0).toUpperCase() + name.slice(1);
  const klipyLocale = () => ((navigator.language || 'en-US').split('-')[1] || 'us').toLowerCase();
  function klipyMsg(m, when) {
    const k = m.klipy;
    if (!K.on) return `<div class="m-klipy-off" title="${when}">🎞 A KLIPY GIF (KLIPY is switched off on this server)</div>`;
    const media = k.kind === 'video'
      ? `<video class="m-gif" src="${esc(k.url)}" autoplay loop muted playsinline preload="auto"></video>`
      : `<img class="m-gif" src="${esc(k.url)}" alt="GIF" loading="lazy">`;
    return `<span data-mid="${m.id}" title="${when} · via KLIPY">${media}</span>`;
  }
  function setSrc(src) {
    K.src = src;
    el('gifSrc').querySelectorAll('button').forEach(b => b.classList.toggle('on', b.dataset.src === src));
    const k = src === 'klipy';
    for (const id of ['gifTabs', 'gifCats', 'gifGrid', 'gifAdd', 'gifMake', 'gifInfo']) el(id).classList.toggle('hidden', k);
    for (const id of ['klipyCats', 'klipyGrid', 'klipyBy']) el(id).classList.toggle('hidden', !k);
    el('gifQ').placeholder = k ? 'Search KLIPY' : 'Search GIFs by tag…';
    el('gifQ').value = k ? K.q : '';
    if (k) { klipyCats(); if (!el('klipyGrid').children.length) klipyLoad(true); } else loadGifs();
  }
  async function klipyCats() {
    if (K.cats) return;
    K.cats = [];
    try {
      const r = await (await fetch(klipyApi('categories') + '?locale=' + encodeURIComponent((navigator.language || 'en-US').replace('-', '_')))).json();
      // a short list, without the kissy/lovey/dancing ones
      K.cats = (r.data?.categories || []).filter(c => !/kiss|love|dance|danc/i.test(c.category + ' ' + c.query)).slice(0, 12);
    } catch { /* categories are optional */ }
    el('klipyCats').innerHTML = `<button type="button" data-kcat="" class="on">🔥 Trending</button>` +
      K.cats.map(c => `<button type="button" data-kcat="${esc(c.query)}">${esc(klipyLabel(c.category))}</button>`).join('');
  }
  async function klipyLoad(fresh) {
    if (K.busy && !fresh) return;
    const seq = ++K.seq, grid = el('klipyGrid');
    if (fresh) { K.page = 0; K.more = false; grid.innerHTML = '<div class="k-more">Loading…</div>'; grid.scrollTop = 0; }
    K.busy = true;
    const q = K.q || K.cat, page = K.page + 1;
    const params = new URLSearchParams({ page, per_page: 24, customer_id: me.klipy.customer_id, locale: klipyLocale(), content_filter: me.klipy.filter || 'medium', format_filter: 'webp,gif' });
    if (q) params.set('q', q);
    let r;
    try { r = await (await fetch(klipyApi(q ? 'search' : 'trending') + '?' + params)).json(); }
    catch { if (seq === K.seq) { K.busy = false; grid.innerHTML = '<div class="k-more">Couldn\'t reach KLIPY.</div>'; } return; }
    if (seq !== K.seq) return; // a newer search started
    K.busy = false;
    if (!r.result) { grid.innerHTML = `<div class="k-more">KLIPY: ${esc(r.errors?.message?.[0] || 'something went wrong')}</div>`; return; }
    const items = (r.data?.data || []).filter(x => (x.type || 'gif') === 'gif' && x.file);
    K.page = page; K.more = !!r.data?.has_next;
    grid.querySelector('.k-more')?.remove();
    const pick = (f, size) => f[size]?.webp || f[size]?.gif;
    grid.insertAdjacentHTML('beforeend', items.map(x => {
      const thumb = pick(x.file, 'sm') || pick(x.file, 'md'), full = pick(x.file, 'md') || pick(x.file, 'hd') || thumb;
      if (!thumb || !full) return '';
      return `<button type="button" class="gif-tile" data-kslug="${esc(x.slug)}" data-kurl="${esc(full.url)}" data-kw="${full.width || 0}" data-kh="${full.height || 0}" title="${esc(x.title || '')}">
        <img src="${esc(thumb.url)}" alt="${esc(x.title || 'GIF')}" loading="lazy"></button>`;
    }).join(''));
    if (!grid.children.length) grid.innerHTML = `<div class="k-more">Nothing on KLIPY for “${esc(q)}”.</div>`;
    else if (K.more) grid.insertAdjacentHTML('beforeend', '<div class="k-more">…</div>');
  }
  function klipyInit() { // after /api/me has loaded
    K.on = !!me.klipy;
    if (!K.on) return;
    el('gifSrc').classList.remove('hidden');
    el('gifSrc').addEventListener('click', e => { const b = e.target.closest('[data-src]'); if (b && b.dataset.src !== K.src) setSrc(b.dataset.src); });
    el('gifQ').addEventListener('input', () => {
      if (K.src !== 'klipy') return;
      K.q = el('gifQ').value.trim(); clearTimeout(K.t); K.t = setTimeout(() => klipyLoad(true), 350);
    });
    el('klipyCats').addEventListener('click', e => {
      const b = e.target.closest('[data-kcat]'); if (!b) return;
      K.cat = b.dataset.kcat; K.q = ''; el('gifQ').value = '';
      el('klipyCats').querySelectorAll('button').forEach(x => x.classList.toggle('on', x === b)); klipyLoad(true);
    });
    // one sideways-scrolling row of categories: let the mouse wheel scroll it too
    el('klipyCats').addEventListener('wheel', e => { if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) { el('klipyCats').scrollLeft += e.deltaY; e.preventDefault(); } }, { passive: false });
    el('klipyGrid').addEventListener('scroll', e => {
      const g = e.target; if (K.more && !K.busy && g.scrollTop + g.clientHeight > g.scrollHeight - 200) klipyLoad(false);
    });
    el('klipyGrid').addEventListener('click', e => {
      const t = e.target.closest('[data-kslug]'); if (!t) return;
      if (!M.open) return toast('Open a chat first');
      send({ t: 'klipy', conv: M.open, slug: t.dataset.kslug, url: t.dataset.kurl, kind: 'image', w: +t.dataset.kw, h: +t.dataset.kh });
      // tell KLIPY it was shared (their analytics/personalisation; anonymous id only)
      fetch(klipyApi('share/' + encodeURIComponent(t.dataset.kslug)), { method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ customer_id: me.klipy.customer_id, q: K.q || K.cat || '' }) }).catch(() => {});
      togglePop(null);
    });
  }
  // Measure a picture/clip (for layout) before adding it.
  const mediaSize = (blob, video) => new Promise(res => {
    const url = URL.createObjectURL(blob), m = document.createElement(video ? 'video' : 'img');
    const done = (w, h) => { URL.revokeObjectURL(url); res([w || 0, h || 0]); };
    if (video) { m.onloadedmetadata = () => done(m.videoWidth, m.videoHeight); } else { m.onload = () => done(m.naturalWidth, m.naturalHeight); }
    m.onerror = () => done(0, 0); m.src = url;
  });
  async function addGif(blob, tags) {
    const [w, h] = await mediaSize(blob, blob.type.startsWith('video/'));
    const r = await fetch(`/api/gifs?tags=${encodeURIComponent(tags)}&w=${w}&h=${h}`, { method: 'POST', body: blob });
    let j = {}; try { j = await r.json(); } catch {}
    if (!r.ok) throw new Error(j.error || r.statusText);
    return j;
  }
  el('gifAdd').addEventListener('click', () => el('gifFile').click());
  el('gifFile').addEventListener('change', async () => {
    const f = el('gifFile').files[0]; el('gifFile').value = ''; if (!f) return;
    const tags = prompt(`Tags for “${f.name}” (so people can find it):`, f.name.replace(/\.[^.]+$/, '').replace(/[_.-]+/g, ' ')); if (tags == null) return;
    try { await addGif(f, tags); toast('Added to the GIF library'); gifSort = 'mine'; el('gifTabs').querySelectorAll('button').forEach(x => x.classList.toggle('on', x.dataset.gsort === 'mine')); loadGifs(); }
    catch (e) { toast(e.message); }
  });
  // "⭐ GIF" under pictures/videos in a chat: keep it in the library.
  el('msgs').addEventListener('click', async e => {
    const a = e.target.closest('[data-savegif]'); if (!a) return;
    e.preventDefault();
    const tags = prompt('Save to the GIF library – tags (so people can find it):'); if (!tags) return;
    try { await api('POST', '/api/gifs/from-chat', { conv: M.open, msg: +a.dataset.savegif, tags }); toast('Saved to the GIF library ⭐'); } catch (err) { toast(err.message); }
  });

  // Make a GIF: camera → canvas (with captions) → short silent clip.
  const G = { stream: null, raf: 0, rec: null, blob: null, url: null };
  const videoSrc = document.createElement('video'); videoSrc.muted = true; videoSrc.playsInline = true;
  function gifDraw() {
    const cv = el('gifCanvas'), ctx = cv.getContext('2d'), v = videoSrc;
    if (v.videoWidth) {
      const s = Math.max(cv.width / v.videoWidth, cv.height / v.videoHeight), w = v.videoWidth * s, h = v.videoHeight * s;
      ctx.save(); ctx.translate(cv.width, 0); ctx.scale(-1, 1); // selfie view
      ctx.drawImage(v, (cv.width - w) / 2, (cv.height - h) / 2, w, h); ctx.restore();
    } else { ctx.fillStyle = '#111'; ctx.fillRect(0, 0, cv.width, cv.height); }
    drawCaption(ctx, el('gifTop').value, cv.width, cv.height, true);
    drawCaption(ctx, el('gifBottom').value, cv.width, cv.height, false);
    G.raf = requestAnimationFrame(gifDraw);
  }
  function gifReset() {
    if (G.url) URL.revokeObjectURL(G.url);
    G.blob = G.url = null;
    el('gifPreview').classList.add('hidden'); el('gifPreview').removeAttribute('src');
    el('gifCanvas').classList.remove('hidden');
    el('gifRec').classList.remove('hidden'); el('gifRetake').classList.add('hidden');
    el('gifSave').disabled = el('gifSaveSend').disabled = true; el('gifStatus').textContent = '';
  }
  async function openGifMaker() {
    togglePop(null);
    if (!window.isSecureContext || !navigator.mediaDevices?.getUserMedia || !('MediaRecorder' in window)) return toast('Making GIFs needs the camera over HTTPS in a current browser');
    gifReset(); el('gifTop').value = el('gifBottom').value = el('gifTags').value = '';
    el('gifDlg').showModal();
    try {
      G.stream = await navigator.mediaDevices.getUserMedia({ video: { width: { ideal: 640 }, height: { ideal: 480 } }, audio: false });
      videoSrc.srcObject = G.stream; await videoSrc.play();
    } catch (e) { el('gifStatus').textContent = "Couldn't use the camera: " + e.message; }
    cancelAnimationFrame(G.raf); gifDraw();
  }
  function closeGifMaker() {
    cancelAnimationFrame(G.raf);
    G.stream?.getTracks().forEach(t => t.stop()); G.stream = null;
    try { G.rec?.stop(); } catch {}
    gifReset(); el('gifDlg').close();
  }
  el('gifMake').addEventListener('click', openGifMaker);
  el('gifCancel').addEventListener('click', closeGifMaker);
  el('gifDlg').addEventListener('cancel', e => { e.preventDefault(); closeGifMaker(); });
  el('gifRetake').addEventListener('click', gifReset);
  el('gifRec').addEventListener('click', () => {
    if (!G.stream) return toast('No camera');
    const type = ['video/webm;codecs=vp8', 'video/webm', 'video/mp4'].find(t => MediaRecorder.isTypeSupported(t)) || '';
    const rec = G.rec = new MediaRecorder(el('gifCanvas').captureStream(15), { ...(type ? { mimeType: type } : {}), videoBitsPerSecond: 700_000 });
    const parts = []; rec.ondataavailable = e => e.data.size && parts.push(e.data);
    const secs = +el('gifLen').value; let left = secs;
    el('gifRec').disabled = true; el('gifStatus').textContent = `Recording… ${left}`;
    const tick = setInterval(() => { left--; el('gifStatus').textContent = left > 0 ? `Recording… ${left}` : ''; }, 1000);
    rec.onstop = () => {
      clearInterval(tick); el('gifRec').disabled = false;
      if (!el('gifDlg').open) return;
      G.blob = new Blob(parts, { type: (rec.mimeType || 'video/webm').split(';')[0] }); G.url = URL.createObjectURL(G.blob);
      el('gifPreview').src = G.url; el('gifPreview').classList.remove('hidden'); el('gifCanvas').classList.add('hidden');
      el('gifRec').classList.add('hidden'); el('gifRetake').classList.remove('hidden');
      el('gifSave').disabled = el('gifSaveSend').disabled = false;
      el('gifStatus').textContent = `${fmtSize(G.blob.size)} – looks good?`;
      el('gifTags').focus();
    };
    rec.start(); setTimeout(() => rec.state === 'recording' && rec.stop(), secs * 1000);
  });
  async function saveGif(andSend) {
    if (!G.blob) return;
    const tags = el('gifTags').value.trim() || [el('gifTop').value, el('gifBottom').value].join(' ').trim();
    if (!tags) { el('gifTags').focus(); return toast('Add a tag or two so people can find it'); }
    try {
      const g = await addGif(G.blob, tags);
      if (andSend && M.open) send({ t: 'gif', conv: M.open, id: g.id });
      toast(andSend ? 'Sent 🎞' : 'Saved to the GIF library');
      closeGifMaker();
    } catch (e) { toast(e.message); }
  }
  el('gifSave').addEventListener('click', () => saveGif(false));
  el('gifSaveSend').addEventListener('click', () => saveGif(true));

  // ---------- the panel: floating, docked, or popped out into its own window ----------
  const panel = el('msgrPanel');
  const P = Object.assign({ open: false, docked: false, dockw: 420 }, JSON.parse(localStorage.getItem('msgrPanel') || '{}'));
  const savePanel = () => localStorage.setItem('msgrPanel', JSON.stringify(P));
  function visible() { return POPOUT || !panel.classList.contains('hidden'); }
  function applyPanel() {
    panel.classList.toggle('hidden', !POPOUT && !P.open);
    panel.classList.toggle('docked', !POPOUT && P.docked);
    document.body.classList.toggle('msgr-docked', !POPOUT && P.open && P.docked);
    document.body.style.setProperty('--dockw', P.dockw + 'px');
    el('chatBtn').classList.toggle('on', !POPOUT && P.open);
    el('mpDock').textContent = P.docked ? '⧉ Float' : '⇥ Dock';
    if (POPOUT) { panel.style.width = panel.style.height = ''; }
    else if (P.docked) { panel.style.width = P.dockw + 'px'; }
    else {
      panel.style.width = P.w ? P.w + 'px' : ''; panel.style.height = P.h ? P.h + 'px' : '';
      if (P.x == null && P.open) { // first time: bottom-right corner, then position by top-left so resizing feels normal
        const r = panel.getBoundingClientRect(); P.x = Math.max(0, r.left); P.y = Math.max(0, r.top);
      }
      if (P.x != null) { panel.style.left = Math.max(0, Math.min(P.x, innerWidth - 120)) + 'px'; panel.style.top = Math.max(0, Math.min(P.y, innerHeight - 60)) + 'px'; panel.style.right = panel.style.bottom = 'auto'; }
    }
    window.dispatchEvent(new Event('resize')); // let serial terminals refit
  }
  function openPanel(convId) {
    if (popoutAlive() && !POPOUT) return popOut(); // already in its own window: bring it forward
    P.open = true; savePanel(); applyPanel();
    show(convId || M.open);
  }
  function closePanel() { P.open = false; savePanel(); applyPanel(); }
  window.msgrOpen = openPanel;
  el('chatBtn').addEventListener('click', () => (P.open && !popoutAlive()) ? closePanel() : openPanel());
  el('mpClose').addEventListener('click', closePanel);
  el('mpDock').addEventListener('click', () => { P.docked = !P.docked; savePanel(); applyPanel(); renderHead(); });
  el('mpPop').addEventListener('click', popOut);
  // Drag the floating panel by its title bar.
  el('mpHead').addEventListener('pointerdown', e => {
    if (P.docked || POPOUT || e.target.closest('button')) return;
    const r = panel.getBoundingClientRect(), dx = e.clientX - r.left, dy = e.clientY - r.top;
    const move = ev => {
      P.x = Math.max(0, Math.min(ev.clientX - dx, innerWidth - 120)); P.y = Math.max(0, Math.min(ev.clientY - dy, innerHeight - 40));
      panel.style.left = P.x + 'px'; panel.style.top = P.y + 'px'; panel.style.right = panel.style.bottom = 'auto';
    };
    const up = () => { removeEventListener('pointermove', move); removeEventListener('pointerup', up); savePanel(); };
    addEventListener('pointermove', move); addEventListener('pointerup', up);
  });
  // Resize: the browser's corner handle when floating, the left edge when docked.
  new ResizeObserver(() => {
    if (panel.classList.contains('hidden')) return;
    if (!P.docked && !POPOUT) { P.w = panel.offsetWidth; P.h = panel.offsetHeight; savePanel(); }
    if (M.open) renderHead();
  }).observe(panel);
  el('mpEdge').addEventListener('pointerdown', e => {
    e.preventDefault();
    const move = ev => {
      P.dockw = Math.max(320, Math.min(innerWidth - ev.clientX, innerWidth - 320));
      panel.style.width = P.dockw + 'px'; document.body.style.setProperty('--dockw', P.dockw + 'px');
    };
    const up = () => { removeEventListener('pointermove', move); removeEventListener('pointerup', up); savePanel(); window.dispatchEvent(new Event('resize')); };
    addEventListener('pointermove', move); addEventListener('pointerup', up);
  });
  // Dropping files on the messenger shouldn't upload them into the file list underneath.
  // Files dropped on the messenger go into the open chat (never into the file list underneath).
  let dropDepth = 0;
  const hasFiles = e => [...(e.dataTransfer?.types || [])].includes('Files');
  const canSend = () => !!conv(M.open);
  panel.addEventListener('dragenter', e => { if (!hasFiles(e)) return; e.stopPropagation(); e.preventDefault(); dropDepth++; panel.classList.toggle('dropping', canSend()); });
  panel.addEventListener('dragover', e => { if (!hasFiles(e)) return; e.stopPropagation(); e.preventDefault(); e.dataTransfer.dropEffect = canSend() ? 'copy' : 'none'; });
  panel.addEventListener('dragleave', e => { if (!hasFiles(e)) return; e.stopPropagation(); if (--dropDepth <= 0) { dropDepth = 0; panel.classList.remove('dropping'); } });
  panel.addEventListener('drop', e => {
    if (!hasFiles(e)) return;
    e.stopPropagation(); e.preventDefault(); dropDepth = 0; panel.classList.remove('dropping');
    const files = [...e.dataTransfer.files].filter(f => f.size || f.type); // folders show up as empty, typeless entries
    if (!canSend()) return toast('Open a chat first, then drop the files on it');
    if (files.length) sendFiles(files);
  });

  // Pop-out window: tells other tabs it's alive, so they don't double up sounds and the
  // Messenger button brings it to the front instead of opening a second copy.
  const bc = 'BroadcastChannel' in window ? new BroadcastChannel('debugshare-messenger') : null;
  let popoutSeen = 0;
  function popoutAlive() { return !POPOUT && Date.now() - popoutSeen < 7000; }
  function popOut() {
    const w = window.open('', 'debugshare-messenger', 'width=1000,height=720');
    if (!w) return toast('Your browser blocked the pop-up – allow pop-ups for this site');
    let blank = true; try { blank = w.location.href === 'about:blank'; } catch {}
    if (blank) w.location.href = '/?popout=1';
    w.focus();
    if (P.open) closePanel();
  }
  if (bc) {
    bc.onmessage = e => {
      if (e.data === 'alive' && !POPOUT) { const first = !popoutAlive(); popoutSeen = Date.now(); if (first && P.open) closePanel(); }
      if (e.data === 'bye') popoutSeen = 0;
    };
    if (POPOUT) { bc.postMessage('alive'); setInterval(() => bc.postMessage('alive'), 3000); addEventListener('pagehide', () => bc.postMessage('bye')); }
  }

  // ---------- start ----------
  (async function boot() {
    while (!me) await sleep(50);
    klipyInit();
    el('mpWho').textContent = POPOUT ? ' · ' + me.username : '';
    M.open = localStorage.getItem('msgrOpenConv') || '';
    applyPanel();
    try { M.ice = await api('GET', '/api/ice'); } catch { M.ice = null; }
    connect();
    if (visible()) show(M.open);
  })();
})();
