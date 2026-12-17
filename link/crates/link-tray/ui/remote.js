// Evani.Link: the full-screen view of another PC (0.5.0; at home too since 0.5.3).
//
// A switch hotkey (Alt+Shift+1 for the first other PC ...) moves this PC's mouse
// and keyboard onto the other PC; the agent captures them and sends them over the
// link (link-input), and this window covers the monitor the pointer was on with
// that PC's screen, its pointer drawn in, until the same hotkey brings them back.
// The other monitors keep showing this PC. This window takes no input itself.
//
// Pictures come as the binary records of GET /v1/screen/sources/{id}/stream
// (link/docs/API.md section 6) through the tray app's `screen_watch` command, the
// same as the Screens tab's viewer: H.264 with WebCodecs, JPEG as images.
'use strict'

const TAURI = window.__TAURI__ || null
const canvas = document.getElementById('screen')
const ctx = canvas.getContext('2d')
const hint = document.getElementById('hint')
const msg = document.getElementById('msg')

const view = {
  target: null, // { id, name, back }
  token: null,
  decoder: null,
  codec: null,
  waitingForKey: true,
  frames: 0,
  buf: new Uint8Array(0),
  retry: null,
  hintTimer: null,
}

function showHint(text) {
  hint.textContent = text
  hint.classList.remove('gone')
  if (view.hintTimer) clearTimeout(view.hintTimer)
  view.hintTimer = setTimeout(() => hint.classList.add('gone'), 4000)
}

function say(text) {
  msg.textContent = text || ''
}

async function canShowH264() {
  try {
    if (typeof VideoDecoder === 'undefined') return false
    const r = await VideoDecoder.isConfigSupported({ codec: 'avc1.42E028', optimizeForLatency: true })
    return !!r.supported
  } catch (_) {
    return false
  }
}

function stop() {
  if (view.retry) clearTimeout(view.retry)
  view.retry = null
  const t = view.token
  view.token = null
  if (t !== null && t !== undefined && TAURI) TAURI.core.invoke('screen_unwatch', { watch: t }).catch(() => {})
  if (view.decoder) {
    try {
      view.decoder.close()
    } catch (_) {}
  }
  view.decoder = null
  view.buf = new Uint8Array(0)
}

async function start(target) {
  stop()
  view.target = target
  if (!target) {
    say('')
    ctx.clearRect(0, 0, canvas.width, canvas.height)
    return
  }
  view.frames = 0
  view.waitingForKey = true
  say(`Connecting to ${target.name}…`)
  showHint(hintText(target))
  const h264 = await canShowH264()
  const query = streamQuery(target.query, h264)
  const ch = new TAURI.core.Channel()
  const mine = target
  ch.onmessage = (m) => {
    if (view.target !== mine) return
    feed(new Uint8Array(m))
  }
  try {
    view.token = await TAURI.core.invoke('screen_watch', { id: target.id, query, onRecord: ch })
  } catch (e) {
    ended(String((e && e.message) || e))
  }
}

// The hint at the top for a few seconds.
function hintText(t) {
  const where = t.place === 'internet' ? ' over the internet' : ''
  return `You're using ${t.name}${where}. Press ${t.back} to come back to this PC.`
}

// The agent's query for this view (1080p at 30 over the internet, up to
// 2560x1600 at 60 at home), or pictures only when this window can't show H.264.
function streamQuery(q, h264) {
  const base = q || 'codec=h264,jpeg&max_fps=30&max_width=1920&max_height=1080'
  if (h264) return base
  return base.replace(/codec=[^&]*/, 'codec=jpeg').replace(/max_fps=\d+/, 'max_fps=20')
}

// The picture stream stopped: say why and try again while still wanted.
// The viewer never gives up while the window is wanted: it says "Reconnecting…"
// (with the reason) and asks again every 2 seconds, so a link blip, an encoder
// restart or a path change is only a pause in the pictures.
function ended(text) {
  say(text ? `Reconnecting… (${text})` : 'Reconnecting…')
  const t = view.target
  if (!t) return
  if (view.retry) clearTimeout(view.retry)
  view.retry = setTimeout(() => {
    if (view.target === t) start(t)
  }, 2000)
}

// Records: 4-byte big-endian length, then kind 1 (JSON) or kind 2 (picture).
function feed(chunk) {
  const joined = new Uint8Array(view.buf.length + chunk.length)
  joined.set(view.buf)
  joined.set(chunk, view.buf.length)
  let off = 0
  while (joined.length - off >= 4) {
    const dv = new DataView(joined.buffer, joined.byteOffset + off)
    const len = dv.getUint32(0)
    if (joined.length - off - 4 < len) break
    const body = joined.subarray(off + 4, off + 4 + len)
    off += 4 + len
    if (body[0] === 1) onJson(JSON.parse(new TextDecoder().decode(body.subarray(1))))
    else if (body[0] === 2) onPicture(body)
  }
  view.buf = joined.slice(off)
}

function onJson(m) {
  if (m.type === 'started') {
    view.codec = m.codec
    canvas.width = m.width
    canvas.height = m.height
    if (view.decoder) {
      try {
        view.decoder.close()
      } catch (_) {}
      view.decoder = null
    }
    view.waitingForKey = true
    if (m.codec === 'h264') {
      view.decoder = new VideoDecoder({
        output: (frame) => {
          ctx.drawImage(frame, 0, 0, canvas.width, canvas.height)
          frame.close()
        },
        error: (e) => ended(`This window can't show the picture: ${e.message}`),
      })
      view.decoder.configure({ codec: m.codec_string || 'avc1.42E028', optimizeForLatency: true })
    }
    say(view.target ? `Waiting for ${view.target.name}'s screen…` : '')
  } else if (m.type === 'stalled') {
    say('Reconnecting…')
  } else if (m.type === 'resumed') {
    say('')
  } else if (m.type === 'ended') {
    ended(m.message || 'The other PC stopped sending its screen.')
  }
}

function onPicture(body) {
  const dv = new DataView(body.buffer, body.byteOffset)
  const key = (body[1] & 1) === 1
  const pts = Number(dv.getBigUint64(14))
  const data = body.subarray(30)
  view.frames++
  if (view.frames === 1) say('')
  if (view.codec === 'h264' && view.decoder) {
    if (view.waitingForKey && !key) return
    view.waitingForKey = false
    view.decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: pts, data: data.slice() }))
  } else {
    createImageBitmap(new Blob([data.slice()], { type: 'image/jpeg' }))
      .then((bmp) => {
        ctx.drawImage(bmp, 0, 0, canvas.width, canvas.height)
        bmp.close()
      })
      .catch(() => {})
  }
}

async function boot() {
  if (!TAURI) {
    say('This page is part of the Evani.Link app.')
    return
  }
  await TAURI.event.listen('remote-target', (e) => {
    const t = e.payload || null
    if (t && view.target && t.id === view.target.id && view.token !== null) return
    start(t)
  })
  start(await TAURI.core.invoke('remote_target').catch(() => null))
}

boot()
