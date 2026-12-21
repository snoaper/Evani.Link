// Evani.Link window: the Screens tab (screen sharing over the link).
//
// "Share this screen" (off until turned on), and "Receive from Evani PCs": the
// paired computers on this network that share their screen, and a live view of
// the one picked. Uses state, api, act, esc, $ and toast from app.js.
//
// Pictures come as the binary records of GET /v1/screen/sources/{id}/stream
// (link/docs/API.md section 6): through the tray app's `screen_watch` command
// inside the app, or a streaming fetch through the test bridge. H.264 is shown
// with WebCodecs; JPEG (the fallback) as images.
'use strict'

const screens = {
  share: null, // ShareState
  sources: null, // ScreenSources
  looking: false,
  lookError: null,
}

// The live view keeps its own element, moved back in after each render, so the
// picture isn't wiped when an event redraws the tab.
const viewer = {
  el: null,
  canvas: null,
  ctx: null,
  id: null,
  name: '',
  token: null, // screen_watch number (app) or AbortController (bridge)
  generation: 0,
  painter: null,
  decoder: null,
  codec: null,
  waitingForKey: true,
  status: '',
  frames: 0,
  fps: 0,
  lastSeq: 0,
  size: '',
  ended: null,
  lastGood: 0,
  retries: 0,
  retryTimer: null,
  stalled: false,
  buf: new Uint8Array(0),
  timer: null,
}

function viewerElement() {
  if (viewer.el) return viewer.el
  const el = document.createElement('div')
  el.className = 'viewer'
  el.id = 'viewer'
  el.innerHTML = `
    <div class="between viewer-head">
      <div class="grow"><h3 id="viewer-name"></h3><p class="muted small" id="viewer-status" role="status"></p></div>
      <button class="btn" id="viewer-sound" hidden>Mute</button>
      <button class="btn" id="viewer-stop">Stop watching</button>
    </div>
    <div class="viewer-frame"><canvas id="viewer-canvas" width="1280" height="720" aria-label="The other PC's screen"></canvas></div>`
  viewer.el = el
  viewer.canvas = el.querySelector('canvas')
  viewer.ctx = viewer.canvas.getContext('2d')
  el.querySelector('#viewer-stop').onclick = () => {
    if (viewer.id && typeof rememberAudio === 'function') rememberAudio(viewer.id,'view',false)
    stopWatching()
    renderScreens()
  }
  return el
}

function updateViewerText() {
  if (!viewer.el) return
  viewer.el.querySelector('#viewer-name').textContent = viewer.name ? `${viewer.name}'s screen` : ''
  let text = viewer.status
  if (!viewer.ended && !viewer.stalled && viewer.frames > 0) text = `Live · ${viewer.fps} pictures a second · ${viewer.size}`
  if (viewer.ended) text = viewer.ended
  const sound = viewer.ended ? '' : audioText(viewer.id)
  viewer.el.querySelector('#viewer-status').textContent = sound ? text + ' · ' + sound : text
  audioButton(viewer.el.querySelector('#viewer-sound'), viewer.ended ? null : viewer.id)
}

// ---------------------------------------------------------------- loading

async function lookAgain() {
  if (screens.looking) return
  screens.looking = true
  screens.lookError = null
  renderScreens()
  try {
    screens.sources = await api('GET', '/v1/screen/sources')
  } catch (e) {
    screens.lookError = e.message
  }
  screens.looking = false
  renderScreens()
}

// The sharing computer's picture quality (the agent keeps it; Best is the default).
const QUALITIES = [
  ['best', 'Best quality'],
  ['balanced', 'Balanced'],
  ['low_delay', 'Low delay'],
]
function qualityHint(share) {
  // No graphics card video encoder (or it stopped for a moment): picture mode, said in
  // the agent's own words (0.6.3), else as older agents meant it.
  const card = share && share.encoder
    ? `Uses the graphics card (${share.encoder}).`
    : `${(share && share.picture_mode) || 'Using picture mode: this computer has no video chip support'}. Up to 1920 × 1080 at 30 pictures a second.`
  const q = (share && share.quality) || 'best'
  const what =
    q === 'best'
      ? 'Sharp text and smooth motion: the whole screen at 60 pictures a second.'
      : q === 'balanced'
        ? 'Up to 2560 × 1440 at 60 a second, using about half the network.'
        : 'Up to 1920 × 1080 at 60 a second with a small picture, so each one arrives sooner.'
  return `${what} ${card}`
}

async function loadShare() {
  try {
    const version = screens.shareVersion = (screens.shareVersion || 0) + 1
    const share = await api('GET', '/v1/screen/share')
    if (version === screens.shareVersion) {
      screens.share = share
      const id = share.reconnect_to?.id
      if (id && typeof rememberedAudio === 'function' && rememberedAudio(id,'view') &&
          !viewer.id && state.screen==='home' && !document.hidden) await lookAgain()
      if (typeof restoreHomeSound === 'function') restoreHomeSound()
    }
  } catch (_) {}
  renderScreens()
}

function onScreenEvent(ev) {
  if (ev.type === 'screen_share') {
    screens.shareVersion = (screens.shareVersion || 0) + 1
    screens.share = ev.share
  }
  if (ev.type === 'screen_sources') {
    const id=viewer.id
    const returned=id && !screens.sources?.sources?.some(p=>p.peer?.id===id) &&
      ev.sources?.sources?.some(p=>p.peer?.id===id)
    screens.sources = ev.sources
    if (returned && viewer.ended && typeof rememberedAudio==='function' && rememberedAudio(id,'view')) stopWatching()
  }
  if (typeof restoreHomeSound === 'function') restoreHomeSound()
  if (state.screen === 'screens' || state.screen === 'home') renderScreens()
}

function leaveScreens() {
  stopWatching()
}

// ---------------------------------------------------------------- watching

async function canShowH264() {
  try {
    if (typeof VideoDecoder === 'undefined') return false
    const r = await VideoDecoder.isConfigSupported({ codec: 'avc1.42E028', optimizeForLatency: true })
    return !!r.supported
  } catch (_) {
    return false
  }
}

async function watch(id, name) {
  stopWatching()
  viewerElement()
  Object.assign(viewer, {
    id,
    name,
    status: 'Connecting…',
    frames: 0,
    fps: 0,
    lastSeq: 0,
    stalled: false,
    ended: null,
    size: '',
    waitingForKey: true,
    buf: new Uint8Array(0),
  })
  viewer.lastGood = Date.now()
  viewer.retries = 0
  renderScreens()
  let counted = 0
  viewer.timer = setInterval(() => {
    viewer.fps = Math.max(0, viewer.frames - counted)
    counted = viewer.frames
    updateViewerText()
  }, 1000)
  await connect(id)
}

// Temporary watches time out. A saved Home view follows its named pairing.
const RECONNECT_FOR_MS = 30000

// Opens the picture stream once. A failure or an end that a short link blip
// explains is not final: the viewer says "Reconnecting…" and asks again by itself.
async function connect(id) {
  const generation = ++viewer.generation
  const current = () => generation === viewer.generation && viewer.id === id
  const h264 = await canShowH264()
  if (!current()) return
  // The sharing computer caps this by its own picture quality (older ones get 1080p30).
  const query = h264 ? 'codec=h264,jpeg&max_fps=60&max_width=2560&max_height=1600' : 'codec=jpeg&max_fps=30&max_width=1920&max_height=1080'
  try {
    if (TAURI) {
      const ch = new TAURI.core.Channel()
      ch.onmessage = (m) => {
        if (current()) feed(new Uint8Array(m))
      }
      const token = await TAURI.core.invoke('screen_watch', { id, query, onRecord: ch, muted: monitorMuted(id), output: speakerOutput(id) || null })
      // Stop, a different PC or an early error may have won the race.
      if (current()) viewer.token = token
      else releaseScreenWatch(token)
    } else {
      const ctl = new AbortController()
      viewer.token = ctl
      const r = await fetch(`/v1/screen/sources/${id}/stream?${query}`, { signal: ctl.signal })
      if (!r.ok) {
        let msg = 'The other PC didn’t answer.'
        let code = ''
        let wait = 0
        try {
          const err = (await r.json()).error
          msg = err.message
          code = err.code
          wait = err.retry_after_ms || 0
        } catch (_) {}
        // `link_not_ready` (409) passes by itself; so does a server that is busy.
        throw Object.assign(new Error(msg), { retryable: code === 'link_not_ready' || r.status >= 500, wait })
      }
      const reader = r.body.getReader()
      for (;;) {
        const { value, done } = await reader.read()
        if (done) break
        if (!current()) return
        feed(value)
      }
      if (current() && !viewer.ended) retryOrEnd('The picture stream stopped.', true)
    }
  } catch (e) {
    if (current() && !(e && e.name === 'AbortError')) {
      // A refusal that needs a person to change something (not paired, not
      // sharing, nothing there) stays final; everything else is the link, which
      // comes back. The window's own errors say so with `retryable`.
      const text = (e && e.message) || String(e)
      const final = /not sharing|isn.t sharing|paired|unknown|no such|turned off/i.test(text)
      const retryable = e && typeof e.retryable === 'boolean' ? e.retryable : !final
      retryOrEnd(text, retryable, e && e.wait)
    }
  }
}

// Reconnecting…: closes this stream, keeps the picture on screen and tries again
// after a moment, for up to RECONNECT_FOR_MS since the last good picture.
function retryOrEnd(message, retryable, wait) {
  if (viewer.id === null || viewer.ended || viewer.retryTimer) return
  const saved = typeof rememberedAudio === 'function' && rememberedAudio(viewer.id,'view')
  if (!retryable || (!saved && Date.now() - viewer.lastGood > RECONNECT_FOR_MS)) {
    end(message)
    return
  }
  const id = viewer.id
  closeViewerStream()
  viewer.waitingForKey = true
  viewer.retries++
  setReconnecting()
  viewer.retryTimer = setTimeout(() => {
    viewer.retryTimer = null
    if (viewer.id === id) connect(id)
  }, Math.max(saved ? Math.min(5000,1000*viewer.retries) : 1000, wait || 0))
}

// Closes the viewer's H.264 decoder, if there is one.
function closeViewerDecoder() {
  if (viewer.painter) viewer.painter.close()
  viewer.painter = null
  if (viewer.decoder) {
    try {
      viewer.decoder.close()
    } catch (_) {}
  }
  viewer.decoder = null
}

function setReconnecting() {
  viewer.status = 'Reconnecting…'
  viewer.frames = 0
  viewer.fps = 0
  updateViewerText()
}

function closeViewerStream() {
  viewer.generation++
  if (viewer.retryTimer) clearTimeout(viewer.retryTimer)
  viewer.retryTimer = null
  releaseScreenWatch(viewer.token)
  viewer.token = null
  closeViewerDecoder()
  viewer.buf = new Uint8Array(0)
}

function stopWatching() {
  if (viewer.timer) clearInterval(viewer.timer)
  viewer.timer = null
  closeViewerStream()
  if (viewer.ctx) viewer.ctx.clearRect(0, 0, viewer.canvas.width, viewer.canvas.height)
  viewer.id = null
}

function end(message) {
  const id = viewer.id
  stopWatching()
  // Keep the reason in the viewer, with Watch available for a fresh attempt.
  viewer.id = id
  viewer.ended = message
  renderScreens()
  updateViewerText()
}

// Records: 4-byte big-endian length, then kind 1 (JSON) or kind 2 (picture).
function feed(chunk) {
  const generation = viewer.generation
  const joined = new Uint8Array(viewer.buf.length + chunk.length)
  joined.set(viewer.buf)
  joined.set(chunk, viewer.buf.length)
  let off = 0
  while (joined.length - off >= 4) {
    const dv = new DataView(joined.buffer, joined.byteOffset + off)
    const len = dv.getUint32(0)
    if (joined.length - off - 4 < len) break
    const body = joined.subarray(off + 4, off + 4 + len)
    off += 4 + len
    if (body[0] === 1) onJson(JSON.parse(new TextDecoder().decode(body.subarray(1))))
    else if (body[0] === 2) onPicture(body)
    if (viewer.generation !== generation) return
  }
  viewer.buf = joined.slice(off)
}

function onJson(msg) {
  if (msg.type === 'started') {
    viewer.codec = msg.codec
    viewer.size = `${msg.width} × ${msg.height}`
    viewer.stalled = true
    viewer.status = 'Waiting for the first picture…'
    // A second `started` (the other computer made the watch again): the old decoder
    // goes first, so decoders don't pile up.
    closeViewerDecoder()
    viewer.waitingForKey = true
    const painter = new ScreenPainter(viewer.canvas, msg, () => {
      const wasWaiting = viewer.stalled
      viewer.lastGood = Date.now()
      viewer.stalled = false
      viewer.frames++
      if (wasWaiting || viewer.frames === 1) updateViewerText()
    })
    viewer.painter = painter
    if (msg.codec === 'h264') {
      try {
        viewer.decoder = new VideoDecoder({
          output: frame => painter.draw(frame),
          error: e => {
            if (!painter.closed) end(`This window can't show the picture: ${e.message}`)
          },
        })
        viewer.decoder.configure({ codec: msg.codec_string || 'avc1.42E028', optimizeForLatency: true })
      } catch (e) {
        end(`This window can't show the picture: ${e.message}`)
      }
    }
    updateViewerText()
  } else if (msg.type === 'stalled') {
    // The other computer is making the watch again by itself (`retrying`): the
    // last picture stays and the window says so.
    if (msg.retrying === false) end(msg.message || 'The picture stopped.')
    else {
      viewer.status = 'Reconnecting…'
      viewer.stalled = true
      updateViewerText()
    }
  } else if (msg.type === 'resumed') {
    viewer.stalled = false
    viewer.lastGood = Date.now()
    viewer.status = 'Waiting for the first picture…'
    updateViewerText()
  } else if (msg.type === 'ended') {
    // Only these end for good; any other reason (an error, a stopped encoder) is
    // tried again for up to 30 seconds.
    const final = msg.reason === 'sharing_stopped' || msg.reason === 'viewer_stopped'
    retryOrEnd(msg.message || 'The other PC stopped sharing.', !final)
  }
}

function onPicture(body) {
  const dv = new DataView(body.buffer, body.byteOffset)
  const key = (body[1] & 1) === 1
  const seq = Number(dv.getBigUint64(6))
  const pts = Number(dv.getBigUint64(14))
  const data = body.subarray(30)
  if (!viewer.painter) return
  viewer.lastSeq = seq
  if (viewer.codec === 'h264' && viewer.decoder) {
    if (viewer.waitingForKey && !key) return
    viewer.waitingForKey = false
    try {
      viewer.decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: pts, data }))
    } catch (e) {
      end(`This window can't show the picture: ${e.message}`)
    }
  } else {
    viewer.painter.jpeg(data)
  }
}

// ---------------------------------------------------------------- render

function emptyCard() {
  return `
    <div class="card dashed" id="no-sources">
      <h3>No Evani PC is sharing its screen</h3>
      <p class="small">Open Evani on the other PC and turn on <b>Share this screen</b>. It shows up here within a few seconds.</p>
      <p class="small">Both PCs need to be paired and on the same network. Nothing else on this PC changes.</p>
      <div class="row"><button class="btn round" id="look-again" ${screens.looking ? 'disabled' : ''}>${screens.looking ? 'Looking…' : 'Look again'}</button></div>
    </div>`
}

function sourceRow(s) {
  const on = viewer.id === s.peer.id && !viewer.ended
  return `
    <div class="card source ${on ? 'picked' : ''}">
      <div class="between">
        <div class="grow peer-head"><span class="dot linked" aria-hidden="true"></span>
          <div class="grow"><h3 class="ellipsis">${esc(s.peer.name)}</h3>
          <p class="muted small">${s.width && s.height ? `${s.width} × ${s.height} · ` : ''}Sharing its screen</p></div></div>
        <button class="btn ${on ? '' : 'primary'}" data-watch="${esc(s.peer.id)}" data-name="${esc(s.peer.name)}">${on ? 'Watching' : 'Watch'}</button>
      </div>
    </div>`
}

function renderScreens() {
  if (state.screen === 'home') {
    if (typeof renderHome === 'function') renderHome()
    return
  }
  const el = $('#screen-screens')
  if (!el || state.screen !== 'screens') return
  if (!screens.share && !screens.loadingShare) {
    screens.loadingShare = true
    loadShare()
  }
  if (!screens.sources && !screens.looking && !screens.lookError) {
    // Opening the tab looks at once.
    setTimeout(lookAgain, 0)
  }
  const share = screens.share
  const list = (screens.sources && screens.sources.sources) || []
  const include = share?.sharing ? share.sound : screenSoundDefault(null)
  // A new or broad screen share must still expose its own audio consent.
  const managed = share?.sharing && share.reconnect_to && typeof share.output_here==='boolean' &&
    share.screen_to?.id===share.reconnect_to.id
  el.innerHTML = `
    <h1>Screens</h1>
    <div class="card">
      <div class="between">
        <div class="grow">
          <h3>Share this screen</h3>
          <p class="muted small">${esc(share ? share.text : 'Loading…')} Only your paired computers on this network can watch. Nothing is recorded.</p>
        </div>
        <label class="switch"><input type="checkbox" id="share-switch" ${share && share.sharing ? 'checked' : ''} ${share ? '' : 'disabled'} aria-label="Share this screen"><span>${share && share.sharing ? 'Sharing' : 'Off'}</span></label>
      </div>
      ${managed ? '<p class="hint">Choose where sound plays on Home.</p>' :
        `<label class="check share-sound"><input type="checkbox" id="share-sound" ${include ? 'checked' : ''} ${share ? '' : 'disabled'}>
        <span>Include computer sound <small>Apps, games and alerts. Microphone stays separate.</small></span></label>`}
      <div class="field"><label for="share-quality">Picture quality</label>
        <span class="hint">${esc(qualityHint(share))}</span>
        <select id="share-quality" ${share ? '' : 'disabled'} data-test="share-quality">
          ${QUALITIES.map(([v, label]) => `<option value="${v}" ${share && (share.quality || 'best') === v ? 'selected' : ''}>${esc(label)}</option>`).join('')}
        </select></div>
    </div>
    <section class="panel" aria-label="Receive from Evani PCs">
      <div class="panel-head">
        <span class="panel-title">Receive from Evani PCs</span>
        <span class="muted small">Another PC's screen, from your network</span>
      </div>
      ${screens.lookError ? `<div class="card bad"><p>${esc(screens.lookError)}</p></div>` : ''}
      ${
        list.length
          ? `<div class="grid sources">${list.map(sourceRow).join('')}</div>
             <div class="row"><button class="btn round" id="look-again" ${screens.looking ? 'disabled' : ''}>${screens.looking ? 'Looking…' : 'Look again'}</button></div>`
          : emptyCard()
      }
      <div id="viewer-slot"></div>
    </section>`
  const sound = $('#share-sound')
  if (sound) sound.onchange = () => {
    const include = sound.checked
    const remember = () => screenPreference('include.' + (share?.screen_to?.id || 'all'), true, include)
    if (!share?.sharing) return remember()
    act(() => api('PUT', '/v1/screen/share', { sharing: true, sound: include }), r => r.text)
      .then(result => {
        if (result) { screens.share = result; remember() }
        renderScreens()
      })
  }
  const sw = $('#share-switch')
  if (sw)
    sw.onchange = () =>
      act(
        () => api('PUT', '/v1/screen/share', { sharing: sw.checked, sound: sw.checked && !!(sound?.checked ?? include) }),
        (r) => r.text,
      ).then((r) => {
        if (r) screens.share = r
        renderScreens()
      })
  const qs = $('#share-quality')
  if (qs)
    qs.onchange = () =>
      act(
        () => api('PUT', '/v1/screen/share', { sharing: !!(screens.share && screens.share.sharing), quality: qs.value }),
        () => 'Picture quality changed.',
      ).then((r) => {
        if (r) screens.share = r
        renderScreens()
      })
  const look = $('#look-again')
  if (look) look.onclick = lookAgain
  el.querySelectorAll('[data-watch]').forEach((b) => {
    b.onclick = () => {
      if (viewer.id === b.dataset.watch && !viewer.ended) return
      watch(b.dataset.watch, b.dataset.name)
    }
  })
  if (viewer.id) {
    $('#viewer-slot').replaceWith(viewerElement())
    updateViewerText()
  }
}

// Closing the main window hides the app in the tray. Release this view
// without interrupting an independent viewer such as Evani Live.
followScreenAudio()
if (TAURI && TAURI.event) TAURI.event.listen('close-screen-view', () => {
  if (!viewer.id) return
  stopWatching()
  renderScreens()
})

if (state.screen === 'screens') render()
