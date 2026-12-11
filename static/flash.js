// ESP32 / ESP8266 firmware flasher (the "ESP32" tab). Runs entirely in the browser: Web Serial
// plus Espressif's esptool-js (vendored). The firmware comes from this computer or from your
// DebugShare files; nothing is sent to the device by the server.
//
// Shares globals with index.html's script: $, api, esc, toast, fmtSize, encPath, joinPath, and
// the Serial tab's port / openPort / closePort / myTerm.
(() => {
  const ESPTOOL_URL = document.currentScript.src.replace('flash.js', 'esptool.js');
  const MAX_PART = 32 * 1024 * 1024;
  const SECTOR = 0x1000;

  let parts = [];       // {name, data: Uint8Array, offset: text}
  let chosen = null;    // port picked on this tab (null = use the Serial tab's)
  let busy = false;

  const flashPort = () => chosen || port;
  const hex = n => '0x' + n.toString(16);

  // ---------- log & progress ----------
  const logEl = $('#flLog');
  let logText = '';
  function logWrite(s) {
    logText = (logText + s).slice(-60000);
    logEl.textContent = logText;
    logEl.scrollTop = logEl.scrollHeight;
    logEl.classList.remove('hidden');
  }
  const logLine = s => logWrite(s + '\n');
  const espTerminal = { clean() {}, writeLine: logLine, write: logWrite };
  function progress(fraction, label) {
    $('#flProgress').classList.toggle('hidden', fraction == null);
    if (fraction == null) return;
    $('#flBar').style.width = (100 * fraction).toFixed(1) + '%';
    $('#flPct').textContent = label;
  }
  function result(ok, text) {
    const el = $('#flResult');
    el.className = text ? (ok ? 'flok' : 'hint') : 'hidden';
    el.textContent = text || '';
  }

  // ---------- firmware list ----------
  // A "merged" image already contains the partition table (magic AA 50) at 0x8000.
  const isMerged = d => d.length > 0x8002 && d[0x8000] === 0xaa && d[0x8001] === 0x50;

  // Usual offsets for Arduino, PlatformIO and ESP-IDF build outputs. "auto" = the chip's
  // bootloader address, known once connected.
  function guessOffset(name, data) {
    const n = name.toLowerCase();
    if (/merged|factory/.test(n) || isMerged(data)) return '0x0';
    if (n.includes('bootloader')) return 'auto';
    if (n.includes('partition')) return '0x8000';
    if (/boot_app0|ota_data/.test(n)) return '0xe000';
    if (/spiffs|littlefs|fatfs/.test(n)) return ''; // depends on the partition table
    return '0x10000';
  }

  function addPart(name, data) {
    if (!data.length) return toast(`${name} is empty`);
    if (data.length > MAX_PART) return toast(`${name} is too big to be a firmware image`);
    parts = parts.filter(p => p.name !== name); // adding a rebuilt file replaces the old one
    parts.push({ name, data, offset: guessOffset(name, data) });
    result();
    render();
  }

  function render() {
    $('#flParts').innerHTML = parts.length ? parts.map((p, i) => `<tr>
        <td>${esc(p.name)}</td>
        <td class="num">${fmtSize(p.data.length)}</td>
        <td><input type="text" class="floff" data-off="${i}" value="${esc(p.offset)}" placeholder="0x…" aria-label="Flash offset" ${busy ? 'disabled' : ''}></td>
        <td class="act"><button data-del="${i}" class="danger" ${busy ? 'disabled' : ''}>Remove</button></td>
      </tr>`).join('') : '<tr><td colspan="4" class="empty">No firmware yet. Add the .bin file(s) from your build, or drop them here.</td></tr>';
    ui();
  }

  function ui() {
    const p = flashPort();
    let name = 'no port chosen';
    if (p) {
      const i = p.getInfo?.() || {};
      name = i.usbVendorId != null ? `USB ${i.usbVendorId.toString(16).padStart(4, '0')}:${(i.usbProductId || 0).toString(16).padStart(4, '0')}` : 'serial port';
      if (p === port) name += ' (attached on the Serial tab)';
    }
    $('#flPortName').textContent = name;
    $('#flGo').disabled = busy || !p || !parts.length;
    for (const id of ['#flChoose', '#flBaud', '#flErase', '#flAddLocal', '#flAddServer', '#flEraseOnly']) $(id).disabled = busy;
    $('#flEraseOnly').disabled = busy || !p;
  }

  $('#flParts').addEventListener('input', e => { const i = e.target.dataset.off; if (i != null) parts[i].offset = e.target.value.trim(); });
  $('#flParts').addEventListener('click', e => { const i = e.target.dataset.del; if (i != null) { parts.splice(i, 1); render(); } });

  async function addLocal(files) {
    if (busy) return;
    for (const f of files) {
      if (f.size > MAX_PART) { toast(`${f.name} is too big to be a firmware image`); continue; }
      addPart(f.name, new Uint8Array(await f.arrayBuffer()));
    }
  }
  $('#flAddLocal').addEventListener('click', () => $('#flFile').click());
  $('#flFile').addEventListener('change', e => { addLocal([...e.target.files]); e.target.value = ''; });
  const zone = $('#flZone');
  zone.addEventListener('dragover', e => { e.preventDefault(); e.stopPropagation(); });
  zone.addEventListener('drop', e => { e.preventDefault(); e.stopPropagation(); addLocal([...e.dataTransfer.files]); });

  // ---------- picking from DebugShare (own files and shared with you) ----------
  const dlg = $('#flDlg');
  let at = null; // null = top level, else {root, dir, title}
  let items = [];
  async function browse(where) {
    at = where;
    try {
      if (!at) {
        const shared = await api('GET', '/api/shared-with-me');
        items = [{ label: 'My files', dir: true, root: 'me', path: '' },
          ...shared.map(s => ({ label: `${s.owner}: ${s.name}`, name: s.name, dir: s.dir, root: s.id, path: '' }))];
      } else {
        const res = await api('GET', `/api/files?root=${encodeURIComponent(at.root)}&dir=${encodeURIComponent(at.dir)}`);
        items = res.entries.map(e => ({ label: e.name, name: e.name, dir: e.dir, size: e.size, root: at.root, path: joinPath(at.dir, e.name) }));
      }
    } catch (e) { return toast(e.message); }
    items = items.filter(i => i.dir || /\.bin$/i.test(i.name));
    $('#flDlgPath').textContent = at ? at.title : 'Folders and .bin files';
    $('#flDlgUp').classList.toggle('hidden', !at);
    $('#flDlgList').innerHTML = items.length ? items.map((i, n) => `<tr>
        <td><a href="#" data-n="${n}"><span class="ico">${i.dir ? '📁' : '📄'}</span>${esc(i.label)}</a></td>
        <td class="num">${i.size != null && !i.dir ? fmtSize(i.size) : ''}</td></tr>`).join('')
      : '<tr><td class="empty">No folders or .bin files here</td></tr>';
  }
  $('#flAddServer').addEventListener('click', () => { browse(null); dlg.showModal(); });
  $('#flDlgClose').addEventListener('click', () => dlg.close());
  $('#flDlgUp').addEventListener('click', () => {
    if (!at.dir) return browse(null);
    const dir = at.dir.split('/').slice(0, -1).join('/');
    browse({ root: at.root, dir, title: at.title.split(' / ').slice(0, -1).join(' / ') });
  });
  $('#flDlgList').addEventListener('click', async e => {
    const a = e.target.closest('[data-n]');
    if (!a) return;
    e.preventDefault();
    const i = items[a.dataset.n];
    if (i.dir) return browse({ root: i.root, dir: i.path, title: at ? `${at.title} / ${i.label}` : i.label });
    if (i.size > MAX_PART) return toast(`${i.name} is too big to be a firmware image`);
    try {
      const r = await fetch(`/files/${encodeURIComponent(i.root)}${i.path ? '/' + encPath(i.path) : ''}`);
      if (!r.ok) throw new Error(r.statusText);
      addPart(i.name, new Uint8Array(await r.arrayBuffer()));
      toast(`Added ${i.name}`);
    } catch (err) { toast('Could not load it: ' + err.message); }
  });

  // ---------- port ----------
  $('#flChoose').addEventListener('click', async () => {
    try { chosen = await navigator.serial.requestPort(); } catch { return; } // picker cancelled
    result(); ui();
  });
  navigator.serial?.addEventListener('disconnect', e => { if (!busy && e.target === chosen) { chosen = null; ui(); } });

  // ---------- checks ----------
  // Resolve offsets for the connected chip and refuse anything that clearly can't work.
  function plan(loader, flashBytes) {
    const chip = loader.chip;
    const out = parts.map(p => {
      const text = p.offset.toLowerCase();
      const address = text === 'auto' ? chip.BOOTLOADER_FLASH_OFFSET
        : /^(0x[0-9a-f]+|\d+)$/.test(text) ? Number(text) : NaN;
      if (!Number.isInteger(address)) throw new Error(`${p.name}: set the flash offset (e.g. 0x10000)`);
      if (address % SECTOR) throw new Error(`${p.name}: offset ${hex(address)} is not a multiple of 0x1000`);
      if (flashBytes > 0 && address + p.data.length > flashBytes) throw new Error(`${p.name} doesn't fit in this board's ${fmtSize(flashBytes)} flash`);
      // ESP image header: magic E9, chip id at byte 12 (not on the ESP8266). A merged image
      // has its first header at the bootloader offset.
      if (chip.CHIP_NAME !== 'ESP8266') {
        for (const at of [0, address === 0 ? chip.BOOTLOADER_FLASH_OFFSET : 0]) {
          if (p.data.length < at + 24 || p.data[at] !== 0xe9) continue;
          const id = p.data[at + 12] | (p.data[at + 13] << 8);
          if (id !== chip.IMAGE_CHIP_ID) throw new Error(`${p.name} was built for a different chip than the connected ${chip.CHIP_NAME}`);
        }
      }
      return { name: p.name, data: p.data, address };
    }).sort((a, b) => a.address - b.address);
    for (let i = 1; i < out.length; i++) {
      const prev = out[i - 1];
      if (prev.address + prev.data.length > out[i].address) throw new Error(`${prev.name} and ${out[i].name} overlap – check the offsets`);
    }
    return out;
  }

  // ---------- flashing ----------
  const sleepMs = ms => new Promise(r => setTimeout(r, ms));

  async function run(eraseOnly) {
    const target = flashPort();
    if (!target || busy) return;
    const erase = eraseOnly || $('#flErase').checked;
    if (eraseOnly && !confirm('Erase the whole flash of the connected board? Firmware and stored settings are lost.')) return;

    busy = true; render();
    logText = ''; logLine(eraseOnly ? 'Erasing…' : 'Starting…');
    result(); progress(0, 'connecting…');

    // The Serial tab holds this port: borrow it, and give it back afterwards.
    const borrowed = target === port;
    let reopen = false, transport = null, stage = 'connect';
    window.flashingPort = target;
    try {
      if (borrowed) {
        reopen = isOpen || !!waitingFor;
        waitingFor = null;
        await closePort('flashing firmware – the port comes back when it is done');
        serialUi();
      }
      const { ESPLoader, Transport } = await import(ESPTOOL_URL);
      transport = new Transport(target, false);
      const loader = new ESPLoader({ transport, baudrate: +$('#flBaud').value, terminal: espTerminal, debugLogging: false });
      await loader.main();
      stage = 'check';
      const size = await loader.detectFlashSize().catch(() => null);
      const files = eraseOnly ? [] : plan(loader, size ? loader.flashSizeBytes(size) : -1);

      stage = 'write';
      if (erase) { progress(1, 'erasing the whole flash…'); await loader.eraseFlash(); }
      if (files.length) {
        const total = files.reduce((n, f) => n + f.data.length, 0);
        for (const f of files) logLine(`${f.name} → ${hex(f.address)}`);
        await loader.writeFlash({
          fileArray: files.map(f => ({ data: f.data, address: f.address })),
          flashSize: 'keep', flashMode: 'keep', flashFreq: 'keep', eraseAll: false, compress: true,
          calculateMD5Hash: md5, // read back and compared by esptool-js after each file
          reportProgress: (i, written, size) => {
            const before = files.slice(0, i).reduce((n, f) => n + f.data.length, 0);
            const done = (before + (written / size) * files[i].data.length) / total;
            progress(done, `${files[i].name} – ${Math.round(100 * done)}%`);
          },
        });
      }
      // Reset into the new firmware: IO0 high (DTR off), pulse EN (RTS).
      await transport.setDTR(false);
      await transport.setRTS(true);
      await sleepMs(100);
      await transport.setRTS(false);
      progress(null);
      result(true, eraseOnly ? 'Flash erased.' : 'Done – the firmware was written, verified and the board reset. (If it stays quiet, press its RESET button.)');
      logLine('Finished.');
    } catch (e) {
      console.error(e);
      progress(null);
      const tip = stage === 'connect'
        ? ' Put the board in download mode (hold BOOT, tap RESET, release BOOT) and try again; a board with native USB may then need choosing again. Also close any other program using the port.'
        : stage === 'write' ? ' The board may be partly written – just flash it again (a slower speed can help).' : ' Nothing was written.';
      const msg = String(e.message || e).replace(/\.$/, '');
      logLine('Failed: ' + msg);
      result(false, `Failed: ${msg}.${tip}`);
    } finally {
      try { await transport?.disconnect(); } catch {}
      window.flashingPort = null;
      busy = false; render();
      if (borrowed && port === target && reopen) {
        await sleepMs(300);
        // Native-USB boards re-enumerate on reset: wait for the device like after an unplug.
        if (!await openPort(true)) deviceGone();
        serialUi();
      }
    }
  }
  $('#flGo').addEventListener('click', () => run(false));
  $('#flEraseOnly').addEventListener('click', () => run(true));
  window.addEventListener('beforeunload', e => { if (busy) e.preventDefault(); });

  // ---------- MD5 (WebCrypto has none; used only to verify what was written) ----------
  function md5(bytes) {
    const S = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    const K = Array.from({ length: 64 }, (_, i) => Math.floor(Math.abs(Math.sin(i + 1)) * 2 ** 32) | 0);
    const len = (((bytes.length + 8) >> 6) + 1) * 64;
    const buf = new Uint8Array(len);
    buf.set(bytes); buf[bytes.length] = 0x80;
    const view = new DataView(buf.buffer);
    view.setUint32(len - 8, (bytes.length * 8) >>> 0, true);
    view.setUint32(len - 4, Math.floor(bytes.length / 0x20000000), true);
    const h = [0x67452301, 0xefcdab89 | 0, 0x98badcfe | 0, 0x10325476];
    const w = new Int32Array(16);
    for (let o = 0; o < len; o += 64) {
      for (let j = 0; j < 16; j++) w[j] = view.getInt32(o + j * 4, true);
      let [a, b, c, d] = h;
      for (let i = 0; i < 64; i++) {
        const r = i >> 4;
        const f = r === 0 ? (b & c) | (~b & d) : r === 1 ? (d & b) | (~d & c) : r === 2 ? b ^ c ^ d : c ^ (b | ~d);
        const g = r === 0 ? i : r === 1 ? (5 * i + 1) % 16 : r === 2 ? (3 * i + 5) % 16 : (7 * i) % 16;
        const s = S[r * 4 + (i % 4)];
        const x = (a + f + K[i] + w[g]) | 0;
        a = d; d = c; c = b;
        b = (b + ((x << s) | (x >>> (32 - s)))) | 0;
      }
      h[0] = (h[0] + a) | 0; h[1] = (h[1] + b) | 0; h[2] = (h[2] + c) | 0; h[3] = (h[3] + d) | 0;
    }
    return h.map(v => Array.from({ length: 4 }, (_, i) => ((v >>> (i * 8)) & 255).toString(16).padStart(2, '0')).join('')).join('');
  }

  if (!('serial' in navigator)) { $('#flNoSerial').classList.remove('hidden'); $('#flPortRow').classList.add('hidden'); $('#flRunRow').classList.add('hidden'); }
  window.flashUi = ui;
  render();
})();
