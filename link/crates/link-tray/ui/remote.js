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
  generation: 0,
  painter: null,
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
  view.generation++
  releaseScreenWatch(view.token)
  view.token = null
  closeDecoder()
  view.buf = new Uint8Array(0)
}

function closeDecoder() {
  if (view.painter) view.painter.close()
  view.painter = null
  if (view.decoder) {
    try {
      view.decoder.close()
    } catch (_) {}
  }
  view.decoder = null
}

function remoteSoundButton() {
  audioButton(document.getElementById('remote-sound'), view.target?.id)
}

async function start(target) {
  stop()
  const generation = view.generation
  if (target && target.id !== view.target?.id) ctx.clearRect(0, 0, canvas.width, canvas.height)
  view.target = target
  remoteSoundButton()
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
  if (view.generation !== generation) return
  const query = streamQuery(target.query, h264)
  const ch = new TAURI.core.Channel()
  ch.onmessage = (m) => {
    if (view.generation !== generation) return
    feed(new Uint8Array(m))
  }
  try {
    const token = await TAURI.core.invoke('screen_watch', { id: target.id, query, onRecord: ch, muted: monitorMuted(target.id), output: speakerOutput(target.id) || null })
    if (view.generation === generation) view.token = token
    else releaseScreenWatch(token)
  } catch (e) {
    if (view.generation === generation) ended(String((e && e.message) || e))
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
  stop()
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
  const generation = view.generation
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
    if (view.generation !== generation) return
  }
  view.buf = joined.slice(off)
}

function onJson(m) {
  if (m.type === 'started') {
    view.codec = m.codec
    closeDecoder()
    view.frames = 0
    view.waitingForKey = true
    const painter = new ScreenPainter(canvas, m, () => {
      if (++view.frames === 1) say('')
    })
    view.painter = painter
    if (m.codec === 'h264') {
      try {
        view.decoder = new VideoDecoder({
          output: frame => painter.draw(frame),
          error: e => {
            if (!painter.closed) ended(`This window can't show the picture: ${e.message}`)
          },
        })
        view.decoder.configure({ codec: m.codec_string || 'avc1.42E028', optimizeForLatency: true })
      } catch (e) {
        ended(`This window can't show the picture: ${e.message}`)
        return
      }
    }
    say(view.target ? `Waiting for ${view.target.name}'s screen…` : '')
  } else if (m.type === 'stalled') {
    say('Reconnecting…')
  } else if (m.type === 'resumed') {
    say('')
  } else if (m.type === 'ended') {
    if (m.reason === 'sharing_stopped' || m.reason === 'viewer_stopped') {
      stop()
      ctx.clearRect(0, 0, canvas.width, canvas.height)
      say(m.message || 'Screen sharing stopped.')
      return
    }
    ended(m.message || 'The other PC stopped sending its screen.')
  }
}

function onPicture(body) {
  const dv = new DataView(body.buffer, body.byteOffset)
  const key = (body[1] & 1) === 1
  const pts = Number(dv.getBigUint64(14))
  const data = body.subarray(30)
  if (!view.painter) return
  if (view.codec === 'h264' && view.decoder) {
    if (view.waitingForKey && !key) return
    view.waitingForKey = false
    try {
      view.decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: pts, data }))
    } catch (e) {
      ended(`This window can't show the picture: ${e.message}`)
    }
  } else {
    view.painter.jpeg(data)
  }
}

async function boot() {
  if (!TAURI) {
    say('This page is part of the Evani.Link app.')
    return
  }
  followScreenAudio()
  await TAURI.event.listen('remote-target', (e) => {
    const t = e.payload || null
    if (t && view.target && t.id === view.target.id && view.token !== null) return
    start(t)
  })
  const generation = view.generation
  const target = await TAURI.core.invoke('remote_target').catch(() => null)
  if (view.generation === generation) start(target)
}

boot()
