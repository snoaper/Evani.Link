#!/usr/bin/env node
// Evani.Link screen sharing, measured: the delay stage by stage, pictures a second, dropped pictures.
// Plain Node (18 or later), no dependencies. Everything it starts is stopped by its own PID.
//
// Two ways to run it:
//
// 1. ONE PC, two TEST copies of Evani.Link (the "before and after" numbers, the 30-minute soak):
//
//      node link/scripts/screen-measure.mjs --agent <evani-link-agent.exe> [--screen pattern:1920x1080]
//
//    Each test copy has its own settings folder under --out, is bound to 127.0.0.1 and has
//    introductions off, so the installed Evani.Link (its own settings folder) is never touched and
//    nothing leaves this PC. The sender shares a moving TEST PICTURE, never the real screen (an agent
//    older than 0.3.0 would capture the real screen for an `image:` source, so that is refused here).
//
// 2. TWO PCs, the installed Evani.Link, the real screen (the run on the home network):
//
//      node link/scripts/screen-measure.mjs --installed --minutes 30 [--source "LAPTOP"]
//
//    Run it on the WATCHING PC while the other PC has "Share this screen" on. It watches that screen
//    through the installed Evani.Link's local API, exactly as Evani.Live does, and reads the summary
//    Evani.Link sends once a second (both PCs on 0.4.0 or later). It changes no setting on either PC.
//
// What it reports:
//   - the delay from the screen showing a picture to its hand-over to the viewing program, with each
//     stage on the way (capture and shrink, encode, waiting to go out, network, putting in order):
//     Evani.Link's own once-a-second summary, with the two PCs' clock difference taken out;
//   - pictures a second against what was asked, the gaps between pictures, key pictures, bitrate;
//   - dropped pictures as a share of those expected, stalls and reconnections;
//   - with --ffmpeg <ffmpeg.exe>: the pictures are also fed to ffmpeg the way Evani.Live feeds them, and
//     the time from "written to ffmpeg" to "decoded picture out" is measured; with the test picture the
//     capture time is read back off the decoded picture itself (its two rows of squares), which is the
//     whole way from capture to decoded on one clock.
//
// 3. NO CHOICES (the double-click file "Measure the screen link.cmd" uses it):
//
//      node link/scripts/screen-measure.mjs --auto --minutes 10 --open
//
//    Looks at the installed Evani.Link (0.4.0 or later). When another PC shares its screen it
//    measures that real link (way 2); when none does it measures this PC alone with the installed
//    program's own test copies and the test picture (way 1). It finds Evani.Live's ffmpeg by itself,
//    and --open ends by opening a plain result page (pass or fail against the target: about 100 ms,
//    under 1% dropped, at least 9 in 10 of the pictures asked for). Whatever goes wrong is said on
//    that page too.
//
// Options:
//   --agent <exe>        one PC: the evani-link-agent.exe to test
//   --installed          two PCs: use the installed Evani.Link on this PC   [--config-dir <folder>]
//   --auto               the installed Evani.Link: the real link when a PC is sharing, else this PC alone
//   --open               open the result page (result.html, always written) when done
//   --source <name>      two PCs: which sharing PC, when more than one shares
//   --screen <what>      one PC: pattern | pattern:WxH | image:WxH:<raw BGRA file>   (default pattern:1920x1080)
//   --query <text>       what to ask for (default: full HD at 60, as Evani.Live asks)
//   --seconds N | --minutes N   how long (default 20 seconds)
//   --ffmpeg <exe>       add the ffmpeg stage   [--no-hwaccel] [--aud] [--repeat-key 0] [--buffered]
//   --label <name>  --out <folder>  --env KEY=VALUE (one PC, both test copies; may repeat)

import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const REPO = path.resolve(HERE, '..', '..')
const args = process.argv.slice(2)
const arg = (name, fallback) => {
  const i = args.indexOf(`--${name}`)
  return i >= 0 && args[i + 1] !== undefined ? args[i + 1] : fallback
}
const flag = (name) => args.includes(`--${name}`)
const argAll = (name) => args.flatMap((a, i) => (a === `--${name}` && args[i + 1] !== undefined ? [args[i + 1]] : []))

const AUTO = flag('auto')
const OPEN = flag('open')
let INSTALLED = flag('installed')
let AGENT = arg('agent', '') ? path.resolve(arg('agent', '')) : ''
const SCREEN = arg('screen', 'pattern:1920x1080')
const QUERY = arg('query', 'codec=h264,jpeg&max_fps=60&max_width=1920&max_height=1080')
const SECONDS = arg('minutes', '') ? Number(arg('minutes', '0')) * 60 : Number(arg('seconds', '20'))
const LABEL = arg('label', AUTO ? 'measure' : INSTALLED ? 'two-pcs' : 'run').replace(/[^\w.-]+/g, '-')
const STAMP = new Date().toISOString().replace(/[-:]/g, '').replace(/\..*$/, '')
// Results: in the repository's own scratch folder; for a copy of this file outside it (next to the
// installer), in a folder beside the file.
const IN_REPO = fs.existsSync(path.join(REPO, 'link', 'Cargo.toml'))
const OUT = path.resolve(arg('out', IN_REPO ? path.join(REPO, '.evani', 'tmp', 'screen-measure', `run-${STAMP}-${LABEL}`) : path.join(HERE, 'screen-link-results', `run-${STAMP}-${LABEL}`)))
const EXTRA_ENV = Object.fromEntries(argAll('env').map((kv) => [kv.slice(0, kv.indexOf('=')), kv.slice(kv.indexOf('=') + 1)]))
let FFMPEG = arg('ffmpeg', '') ? path.resolve(arg('ffmpeg', '')) : ''
const HWACCEL = !flag('no-hwaccel')
const AUD = flag('aud')
const KEY_AGAIN = Number(arg('key-again', '0'))
const REPEAT_KEY = Number(arg('repeat-key', '65536'))
const BUFFERED = flag('buffered') // without ffmpeg's "nobuffer" (to compare)
const SOURCE = arg('source', '')

const usage = (why) => {
  console.error(`${why}\n\nOne PC:  node screen-measure.mjs --agent <evani-link-agent.exe> [--screen pattern:1920x1080] [--seconds 20 | --minutes 30]\nTwo PCs: node screen-measure.mjs --installed [--minutes 30] [--source <the sharing PC's name>]   (run on the watching PC)`)
  process.exit(2)
}
if (flag('help') || flag('h')) usage('Evani.Link screen sharing, measured.')
if (!AUTO && INSTALLED === !!AGENT) usage('Give either --agent <evani-link-agent.exe> (one PC, test picture), --installed (two PCs, the real screen) or --auto.')
if (AGENT && !fs.existsSync(AGENT)) usage(`There is no agent at ${AGENT}.`)
if (!INSTALLED && !/^(pattern(:\d+x\d+)?|image:\d+x\d+:.+)$/.test(SCREEN)) usage('--screen must be pattern, pattern:WxH or image:WxH:<raw BGRA file>: a test copy never shares the real screen.')
if (AUTO && !/^pattern/.test(SCREEN)) usage('--auto measures this PC alone with the test picture only (--screen pattern:WxH).')
if (!(SECONDS >= 3)) usage('Measure for at least 3 seconds.')
if (FFMPEG && !fs.existsSync(FFMPEG)) usage(`There is no ffmpeg at ${FFMPEG}.`)
fs.mkdirSync(OUT, { recursive: true })

// ---- small helpers ----
const started = []
const alive = (p) => p && p.exitCode === null && p.signalCode === null
const stopAll = () => {
  for (const p of started) if (alive(p)) try { process.kill(p.pid) } catch {}
}
process.on('exit', stopAll)
process.on('SIGINT', () => process.exit(130))
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const until = async (what, fn, ms) => {
  const t0 = Date.now()
  for (;;) {
    let v = null
    try {
      v = await fn()
    } catch {}
    if (v) return v
    if (Date.now() - t0 > ms) throw new Error(`timed out: ${what}`)
    await sleep(250)
  }
}
const sorted = (xs) => [...xs].sort((a, b) => a - b)
const pct = (xs, f) => (xs.length ? xs[Math.min(xs.length - 1, Math.floor(xs.length * f))] : null)
const spread = (xs) => {
  const s = sorted(xs.filter((x) => Number.isFinite(x)))
  return s.length ? { median: pct(s, 0.5), p95: pct(s, 0.95), max: s.at(-1) } : null
}
const round = (v, digits = 1) => (v === null || v === undefined || !Number.isFinite(v) ? null : +v.toFixed(digits))
const mean = (xs) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null)
// ---- the result page (result.html): plain words, pass or fail against the target ----
// The target agreed for the screen link: about 100 ms from the other PC's screen to the picture ready
// to show, under 1% of the pictures dropped, and a smooth picture (at least 9 in 10 of those asked for).
const TARGET = { delayMs: 100, droppedPercent: 1, shareOfRate: 0.9 }
// What Evani.Live adds after Evani.Link hands a picture over, when it could not be measured in this
// run (a real screen carries no test marks): decoding, about one picture's time at 60 a second plus
// the work itself, as measured with the test picture on 2026-11-16.
const DECODE_ALLOWANCE_MS = 25
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c])
const pageOf = (body) => `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Evani.Link screen link: result</title><style>
body{font:16px/1.5 "Segoe UI",system-ui,sans-serif;margin:0;background:#0f1115;color:#e8eaf0}
main{max-width:860px;margin:0 auto;padding:28px 20px 48px}
h1{font-size:22px;margin:0 0 4px}.sub{color:#a3a9b8;margin:0 0 20px}
.verdict{border-radius:12px;padding:16px 20px;font-size:20px;font-weight:600;margin:0 0 20px}
.pass{background:#103d26;border:1px solid #2f9e62}.fail{background:#4a1820;border:1px solid #d0505f}.none{background:#2a2f3b;border:1px solid #596075}
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(220px,1fr));gap:12px;margin:0 0 20px}
.card{background:#181b22;border:1px solid #2a2f3b;border-radius:12px;padding:14px 16px}
.card .what{color:#a3a9b8;font-size:14px}.card .value{font-size:28px;font-weight:600;margin:2px 0}.card .target{font-size:14px}
.ok{color:#5fd08f}.bad{color:#ff8b98}.muted{color:#a3a9b8}
p{margin:0 0 12px}pre{background:#181b22;border:1px solid #2a2f3b;border-radius:12px;padding:14px 16px;overflow:auto;font:13px/1.45 Consolas,monospace;white-space:pre-wrap}
details{margin-top:16px}summary{cursor:pointer;color:#a3a9b8}
</style></head><body><main>${body}</main></body></html>`
const openPage = (file) => {
  if (!OPEN) return
  try {
    const p = process.platform === 'win32' ? spawn('cmd', ['/c', 'start', '', file], { detached: true, stdio: 'ignore', windowsHide: true }) : spawn(process.platform === 'darwin' ? 'open' : 'xdg-open', [file], { detached: true, stdio: 'ignore' })
    p.on('error', () => undefined)
    p.unref()
  } catch {}
}
const fail = (text) => {
  console.error(text)
  stopAll()
  // Whatever went wrong is said on the page too (the double-click file shows nothing else).
  try {
    const file = path.join(OUT, 'result.html')
    fs.writeFileSync(file, pageOf(`<h1>Evani.Link screen link</h1><p class="sub">Nothing was measured.</p><div class="verdict none">${esc(text)}</div><p class="muted">Nothing was changed on this PC. Put that right, then run the measurement again.</p>`))
    openPage(file)
  } catch {}
  process.exit(1)
}

// ---- Evani.Link's local API (address and token only from the agent's own settings folder;
//      the token is never printed or saved) ----
function endpoint(dir) {
  const info = JSON.parse(fs.readFileSync(path.join(dir, 'api-endpoint.json'), 'utf8'))
  const token = fs.readFileSync(path.join(dir, 'api-token'), 'utf8').trim()
  return { address: info.address, token, version: String(info.agent_version ?? '') }
}
const send = (dir, method, route, body) =>
  new Promise((resolve, reject) => {
    let ep
    try {
      ep = endpoint(dir)
    } catch {
      return reject(new Error('no endpoint yet'))
    }
    const data = body === undefined ? undefined : JSON.stringify(body)
    const req = http.request({ socketPath: ep.address, path: route, method, headers: { Host: 'evani-link', Authorization: `Bearer ${ep.token}`, ...(data ? { 'Content-Type': 'application/json' } : {}) } }, (res) => {
      let t = ''
      res.setEncoding('utf8')
      res.on('data', (c) => (t += c))
      res.on('end', () => {
        if ((res.statusCode ?? 0) < 300) return resolve(t ? JSON.parse(t) : null)
        const e = new Error(`${res.statusCode} ${t.slice(0, 300)}`)
        e.status = res.statusCode
        reject(e)
      })
    })
    req.on('error', reject)
    if (data) req.write(data)
    req.end()
  })

// ---- --auto: no choices to make ----
const installedDir = () => path.resolve(arg('config-dir', process.env.EVANI_LINK_CONFIG_DIR || (process.platform === 'win32' ? path.join(process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local'), 'Evani.Link') : path.join(os.homedir(), 'Library', 'Application Support', 'Evani.Link'))))
const atLeast = (v, major, minor) => {
  const m = /^(\d+)\.(\d+)/.exec(String(v))
  return !!m && (Number(m[1]) > major || (Number(m[1]) === major && Number(m[2]) >= minor))
}
// Evani.Live's own ffmpeg (Evani.App keeps it in its tools folder), when it is there.
const evaniFfmpeg = () => {
  const base = path.join(process.env.APPDATA ?? '', 'Evani.App', 'tools', 'ffmpeg-lgpl')
  try {
    for (const d of fs.readdirSync(base)) {
      const f = path.join(base, d, 'bin', 'ffmpeg.exe')
      if (fs.existsSync(f)) return f
    }
  } catch {}
  return ''
}
if (AUTO) {
  const dir = installedDir()
  let running = null
  try {
    running = await send(dir, 'GET', '/v1/status')
  } catch {}
  if (!running) fail('Evani.Link is not running on this PC (or is not installed). Start it from the Start menu, then run this again.')
  const have = endpoint(dir).version
  if (!atLeast(have, 0, 4)) fail(`This PC runs Evani.Link ${have || '(an old version)'}. Install Evani.Link 0.4.0 or later on this PC, and on the other PC too, then run this again.`)
  const sharing = (await send(dir, 'GET', '/v1/screen/sources').catch(() => null))?.sources ?? []
  if (sharing.length) INSTALLED = true
  else {
    // This PC alone: two test copies of the installed program itself, with the test picture.
    const exe = path.join(process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local'), 'Programs', 'Evani.Link', 'evani-link-agent.exe')
    AGENT = AGENT || exe
    if (!fs.existsSync(AGENT)) fail(`No other PC is sharing its screen, and Evani.Link's own program was not found at ${AGENT}, so this PC could not be measured alone.`)
  }
  if (!FFMPEG) FFMPEG = evaniFfmpeg()
}

// ---- set-up: who watches, and whose screen ----
let viewerDir = ''
let senderLog = ''
let deviceId = ''
let sourceName = ''
let version = ''
if (INSTALLED) {
  viewerDir = installedDir()
  try {
    await send(viewerDir, 'GET', '/v1/status')
    version = endpoint(viewerDir).version
  } catch {
    fail('Evani.Link is not running on this PC (or is not installed). Start it, then run this again.')
  }
  const list = (await send(viewerDir, 'GET', '/v1/screen/sources'))?.sources ?? []
  const wanted = SOURCE ? list.filter((s) => String(s.peer?.name ?? '').toLowerCase().includes(SOURCE.toLowerCase())) : list
  if (!wanted.length) fail(SOURCE ? `No PC called "${SOURCE}" is sharing its screen (sharing now: ${list.map((s) => s.peer.name).join(', ') || 'none'}).` : 'No PC is sharing its screen. On the other PC open Evani.Link, turn on "Share this screen", then run this again.')
  // (--auto takes the first one: there is nobody to ask)
  if (wanted.length > 1 && !AUTO) fail(`More than one PC is sharing (${wanted.map((s) => s.peer.name).join(', ')}): say which with --source <name>.`)
  deviceId = wanted[0].peer.id
  sourceName = wanted[0].peer.name
} else {
  const startAgent = (name, screen) => {
    const dir = path.join(OUT, name.replace(/\W+/g, '-').toLowerCase())
    fs.mkdirSync(dir, { recursive: true })
    const log = path.join(OUT, `${path.basename(dir)}.log`)
    const p = spawn(AGENT, ['--config-dir', dir], {
      windowsHide: true,
      stdio: ['ignore', 'ignore', fs.openSync(log, 'w')],
      env: { ...process.env, EVANI_LINK_TEST_BIND: '127.0.0.1:0', EVANI_LINK_INTRODUCTIONS: 'off', EVANI_LINK_DEVICE_NAME: name, EVANI_LINK_TEST_FAST: '1', ...(screen ? { EVANI_LINK_TEST_SCREEN: screen } : {}), ...EXTRA_ENV }
    })
    started.push(p)
    return { name, dir, log, p }
  }
  const sender = startAgent('Test Sender PC', SCREEN)
  const viewer = startAgent('Test Viewer PC', null)
  viewerDir = viewer.dir
  senderLog = sender.log
  try {
    await until('the sender answers', () => send(sender.dir, 'GET', '/v1/status'), 90_000)
    await until('the viewer answers', () => send(viewer.dir, 'GET', '/v1/status'), 90_000)
    version = endpoint(sender.dir).version
    // The guard: an agent before 0.3.0 would capture the real screen for an image: source.
    const m = /^(\d+)\.(\d+)/.exec(version)
    const knowsImage = !!m && (Number(m[1]) > 0 || Number(m[2]) >= 3)
    if (SCREEN.startsWith('image:') && !knowsImage) throw new Error(`this agent (${version || 'unknown version'}) doesn't know image: sources and would capture the real screen; use pattern:WxH`)
    const offer = await send(sender.dir, 'POST', '/v1/pairing/offer', {})
    const join = await send(viewer.dir, 'POST', '/v1/pairing/join', { code: offer.code, ticket: offer.ticket })
    await until('both ask to confirm', async () => (await send(sender.dir, 'GET', `/v1/pairing/${offer.id}`)).state === 'confirm_needed' && (await send(viewer.dir, 'GET', `/v1/pairing/${join.id}`)).state === 'confirm_needed', 30_000)
    await send(sender.dir, 'POST', `/v1/pairing/${offer.id}/confirm`, {})
    await send(viewer.dir, 'POST', `/v1/pairing/${join.id}/confirm`, {})
    await until('paired', async () => (await send(sender.dir, 'GET', `/v1/pairing/${offer.id}`)).state === 'paired', 30_000)
    await until('sharing on', () => send(sender.dir, 'PUT', '/v1/screen/share', { sharing: true }), 30_000)
    const srcs = await until('the sender is listed', async () => {
      const list = (await send(viewer.dir, 'GET', '/v1/screen/sources'))?.sources ?? []
      return list.length ? list : null
    }, 30_000)
    deviceId = srcs[0].peer.id
    sourceName = srcs[0].peer.name
  } catch (e) {
    fail(`Set-up failed: ${e.message}`)
  }
}

// ---- the ffmpeg stage (optional): the pictures go to ffmpeg as Evani.Live sends them ----
const AUD_NAL = Buffer.from([0, 0, 0, 1, 9, 0xf0])
const ff = { on: false, sock: null, waitKey: true, inAt: [], inCaptured: [], outAt: [], outStamp: [], stampDelay: [], stampBad: 0, frameBytes: 0, cell: 0, cropW: 0, cropH: 0, err: '', proc: null, started: 0 }
function startFfmpeg(msg) {
  if (!FFMPEG || ff.on || msg.codec !== 'h264') return
  ff.on = true
  ff.started = Date.now()
  const name = `evani-link-measure-${process.pid}-${randomBytes(6).toString('hex')}`
  const listenAt = process.platform === 'win32' ? `\\\\.\\pipe\\${name}` : path.join(os.tmpdir(), `${name}.sock`)
  const input = process.platform === 'win32' ? listenAt : `unix:${listenAt}`
  const server = net.createServer((sock) => {
    sock.on('error', () => undefined)
    ff.sock = sock
    ff.waitKey = true
    const askKey = () => send(viewerDir, 'POST', `/v1/screen/sources/${deviceId}/key`).catch(() => undefined)
    askKey()
    // --key-again <ms>: one more key picture that long after ffmpeg opened the pipe (ffmpeg throws away
    // what it reads while it works out what the stream is, the first key picture with it).
    if (KEY_AGAIN > 0) setTimeout(askKey, KEY_AGAIN).unref?.()
  })
  server.on('error', (e) => (ff.err = String(e.message)))
  server.listen(listenAt)
  // With the test picture: only its two rows of squares come out (bottom-left), full size, so the
  // capture time can be read off the decoded picture. Otherwise a tiny picture: only its timing counts.
  const pattern = !INSTALLED && /^pattern/.exec(SCREEN)
  let graph
  if (pattern) {
    const srcW = Number(/^pattern:(\d+)x\d+/.exec(SCREEN)?.[1] ?? msg.width)
    ff.cell = (Math.max(2, Math.floor(srcW / 40)) * msg.width) / srcW
    ff.cropW = Math.min(msg.width, Math.ceil((32 * ff.cell) / 2) * 2)
    ff.cropH = Math.min(msg.height, Math.ceil((2 * ff.cell) / 2) * 2)
    graph = `[0:v]crop=${ff.cropW}:${ff.cropH}:0:ih-${ff.cropH},format=gray[v]`
  } else {
    ff.cropW = 32
    ff.cropH = 18
    graph = '[0:v]scale=32:18:flags=fast_bilinear,format=gray[v]'
  }
  ff.frameBytes = ff.cropW * ff.cropH
  const hw = HWACCEL && process.platform === 'win32' ? ['-hwaccel', 'd3d11va'] : []
  // The input options are Evani.Live's own (src/main/liveLinkCore.ts, encodedIn).
  const ffArgs = ['-hide_banner', '-nostdin', '-loglevel', 'warning', '-thread_queue_size', '64', '-probesize', '32768', '-analyzeduration', '0', ...(BUFFERED ? [] : ['-fflags', 'nobuffer']), '-flags', 'low_delay', '-threads', '1', ...hw, '-f', 'h264', '-i', input, '-filter_threads', '1', '-filter_complex', graph, '-map', '[v]', '-fps_mode', 'passthrough', '-flush_packets', '1', '-f', 'rawvideo', '-pix_fmt', 'gray', 'pipe:1']
  const p = spawn(FFMPEG, ffArgs, { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] })
  started.push(p)
  ff.proc = p
  let pending = Buffer.alloc(0)
  p.stdout.on('data', (chunk) => {
    pending = pending.length ? Buffer.concat([pending, chunk]) : chunk
    while (pending.length >= ff.frameBytes) {
      const frame = pending.subarray(0, ff.frameBytes)
      pending = pending.subarray(ff.frameBytes)
      const now = Date.now()
      ff.outAt.push(now)
      if (pattern) {
        // Top row of squares: when the picture was made (Unix milliseconds, low 32 bits, lowest first).
        let ms = 0
        const y = Math.min(ff.cropH - 1, Math.floor(0.5 * ff.cell))
        for (let bit = 0; bit < 32; bit++) {
          const x = Math.min(ff.cropW - 1, Math.floor((bit + 0.5) * ff.cell))
          if (frame[y * ff.cropW + x] > 128) ms += 2 ** bit
        }
        const delay = (now - ms) % 2 ** 32
        const d = delay < 0 ? delay + 2 ** 32 : delay
        if (d < 60_000) {
          ff.stampDelay.push({ at: now, ms: d })
          ff.outStamp.push(ms)
        } else {
          ff.stampBad++
          ff.outStamp.push(null)
        }
      }
    }
  })
  // What ffmpeg says is kept beside the result (ffmpeg.log), with how it ended.
  const said = fs.createWriteStream(path.join(OUT, 'ffmpeg.log'))
  said.write(`${FFMPEG} ${ffArgs.join(' ')}\n`)
  p.stderr.on('data', (c) => {
    said.write(c)
    ff.err = (ff.err + c.toString('utf8')).slice(-600)
  })
  p.on('exit', (code, signal) => {
    said.end(`\nffmpeg ended: ${code ?? signal}\n`)
    server.close()
  })
}
const feedFfmpeg = (key, data, capturedMs) => {
  if (!ff.sock || ff.sock.destroyed) return
  if (ff.waitKey && !key) return
  // --repeat-key <bytes> (65536 unless said otherwise, as Evani.Live does it): the first key picture is
  // written again and again until that many bytes went in, then once more. ffmpeg throws away what it
  // reads while it works out what the stream is, and a later, whole copy of the same key picture lets
  // it start without a second one being asked for. --repeat-key 0 shows what happens without.
  if (ff.waitKey && REPEAT_KEY > 0 && data.length) for (let sent = 0; sent < REPEAT_KEY; sent += data.length) ff.sock.write(data)
  ff.waitKey = false
  ff.sock.write(data)
  if (AUD) ff.sock.write(AUD_NAL)
  ff.inAt.push(Date.now())
  ff.inCaptured.push(capturedMs)
}

// Which picture that went into ffmpeg is this decoded one? Counting from the start does not tell
// (ffmpeg throws the first ones away and decodes the repeated key picture more than once). After the
// start every picture that goes in comes out once, in order, so decoded picture j is picture j - shift
// that went in, for one shift: the commonest one when each decoded picture is set against the picture
// that went in nearest to the capture time written on it (the test picture's top row of squares).
// `share`: how many decoded pictures agree with that shift to within one picture.
function pairDecoded() {
  const lowMs = (v) => v % 2 ** 32
  const votes = new Map()
  let i = 0
  const nearest = []
  for (let j = 0; j < ff.outAt.length; j++) {
    const s = ff.outStamp[j]
    if (s === null || s === undefined || !ff.inCaptured.length) {
      nearest.push(-1)
      continue
    }
    while (i + 1 < ff.inCaptured.length && Math.abs(lowMs(ff.inCaptured[i + 1]) - s) <= Math.abs(lowMs(ff.inCaptured[i]) - s)) i++
    nearest.push(i)
    votes.set(j - i, (votes.get(j - i) ?? 0) + 1)
  }
  if (!votes.size) return { pairs: [], share: 0 }
  const shift = [...votes.entries()].sort((a, b) => b[1] - a[1])[0][0]
  const pairs = []
  let agree = 0
  for (let j = 0; j < ff.outAt.length; j++) {
    const at = j - shift
    if (at < 0 || at >= ff.inAt.length) continue
    if (nearest[j] >= 0 && Math.abs(nearest[j] - at) <= 1) agree++
    pairs.push({ in: ff.inAt[at], out: ff.outAt[j] })
  }
  return { pairs, share: ff.outAt.length ? agree / ff.outAt.length : 0 }
}

// ---- watch, as Evani.Live does ----
const ep = endpoint(viewerDir)
const route = `/v1/screen/sources/${deviceId}/stream?${QUERY}`
const pics = []
const stats = []
const notes = []
let startedMsg = null
let endedMsg = null
let buf = Buffer.alloc(0)
const onChunk = (chunk) => {
  buf = buf.length ? Buffer.concat([buf, chunk]) : chunk
  while (buf.length >= 4) {
    const len = buf.readUInt32BE(0)
    if (buf.length < 4 + len) break
    const body = buf.subarray(4, 4 + len)
    buf = buf.subarray(4 + len)
    const at = Date.now()
    if (body[0] === 1) {
      const m = JSON.parse(body.subarray(1).toString('utf8'))
      if (m.type === 'started') {
        startedMsg = m
        startFfmpeg(m)
      } else if (m.type === 'ended') endedMsg = m
      else if (m.type === 'stats') stats.push({ at, ...m })
      else if (m.type === 'stalled' || m.type === 'resumed') notes.push({ at, type: m.type })
    } else if (body[0] === 2 && body.length >= 30) {
      const key = (body[1] & 1) === 1
      const capturedMs = Number(body.readBigUInt64BE(22))
      const seq = Number(body.readBigUInt64BE(6))
      pics.push({ at, key, seq, capturedMs, bytes: body.length - 30 })
      if (ff.on) feedFfmpeg(key, Buffer.from(body.subarray(30)), capturedMs)
    }
  }
}
const req = http.request({ socketPath: ep.address, path: route, method: 'GET', headers: { Host: 'evani-link', Authorization: `Bearer ${ep.token}` } }, (res) => {
  if ((res.statusCode ?? 0) >= 300) {
    let t = ''
    res.setEncoding('utf8')
    res.on('data', (c) => (t += c))
    res.on('end', () => {
      let message = t.slice(0, 300)
      try {
        message = JSON.parse(t).message ?? message
      } catch {}
      fail(`${sourceName}'s screen could not be watched: ${message}`)
    })
    return
  }
  res.on('data', onChunk)
})
req.on('error', () => undefined)
req.end()
try {
  await until('pictures arrive', () => pics.length > 0, 30_000)
} catch (e) {
  fail(`No pictures: ${e.message}${endedMsg ? ` (${endedMsg.message})` : ''}`)
}
const cpuSnap = () => os.cpus().reduce((a, c) => ({ idle: a.idle + c.times.idle, total: a.total + c.times.user + c.times.nice + c.times.sys + c.times.idle + c.times.irq }), { idle: 0, total: 0 })
const cpu0 = cpuSnap()
const t0 = Date.now()
const mode = INSTALLED ? `two PCs, ${sourceName}'s real screen` : `one PC, test picture ${SCREEN}`
console.log(`Measuring for ${SECONDS >= 120 ? `${round(SECONDS / 60)} minutes` : `${SECONDS} seconds`}: ${mode}; Evani.Link ${version || '?'}; ${startedMsg ? `${startedMsg.codec} ${startedMsg.width}x${startedMsg.height} at ${startedMsg.fps}, ${startedMsg.transport ?? 'no transport named'}${startedMsg.encoder ? `, ${startedMsg.encoder}` : ''}` : '?'}`)
// A line a minute on a long run, so a watcher of the log sees it is alive.
let nextLine = 60
while (Date.now() - t0 < SECONDS * 1000 && !endedMsg) {
  await sleep(Math.min(1000, SECONDS * 1000 - (Date.now() - t0)))
  const gone = (Date.now() - t0) / 1000
  if (SECONDS >= 120 && gone >= nextLine) {
    nextLine += 60
    const last = stats.at(-1)
    console.log(`${String(Math.round(gone / 60)).padStart(3)} min: ${last ? `${last.fps} a second, delay ${last.latency_ms?.p50 ?? '?'} ms, ${last.dropped_percent ?? '?'}% dropped so far, ${last.reconnects ?? 0} reconnection(s)` : `${pics.length} pictures so far`}`)
  }
}
const cpu1 = cpuSnap()
const t1 = Date.now()
req.destroy()
await sleep(300)
stopAll()

// ---- the numbers ----
const win = pics.filter((p) => p.at >= t0 && p.at <= t1)
const askedFps = Number(/max_fps=(\d+)/.exec(QUERY)?.[1] ?? 30)
const fpsSaid = Number(startedMsg?.fps ?? askedFps)
const secs = Math.max(0.001, (t1 - t0) / 1000)
const gaps = []
for (let i = 1; i < win.length; i++) gaps.push(win[i].at - win[i - 1].at)
const frameMs = 1000 / fpsSaid
const keys = win.filter((p) => p.key)
const others = win.filter((p) => !p.key)
const avgBytes = (xs) => (xs.length ? Math.round(mean(xs.map((p) => p.bytes))) : null)

// Evani.Link's own summaries: the first one covers the start, so it is left out.
const sw = stats.filter((s) => s.at >= t0 + 1000 && s.at <= t1)
const sum = (k) => sw.reduce((a, s) => a + (Number(s[k]) || 0), 0)
const delivered = sum('delivered')
const weighted = (get) => {
  const rows = sw.filter((s) => Number.isFinite(get(s)) && s.delivered > 0)
  const n = rows.reduce((a, s) => a + s.delivered, 0)
  return n ? rows.reduce((a, s) => a + get(s) * s.delivered, 0) / n : null
}
const haveDelay = sw.filter((s) => s.latency_ms && Number.isFinite(s.latency_ms.p50))
const fast = sw.some((s) => s.transport === 'fast')
const expected = sum('expected')
const summary = sw.length
  ? {
      seconds: sw.length,
      transport: sw.at(-1).transport ?? null,
      delayMs: haveDelay.length
        ? {
            typical: round(pct(sorted(haveDelay.map((s) => s.latency_ms.p50)), 0.5)),
            p95InATypicalSecond: round(pct(sorted(haveDelay.map((s) => s.latency_ms.p95)), 0.5)),
            p95InTheWorstSecond: round(Math.max(...haveDelay.map((s) => s.latency_ms.p95))),
            worstPicture: round(Math.max(...haveDelay.map((s) => s.latency_ms.max))),
            secondsOver100: haveDelay.filter((s) => s.latency_ms.p50 > 100).length
          }
        : null,
      stagesMs: fast
        ? { capture: round(weighted((s) => s.stages_ms?.capture), 2), encode: round(weighted((s) => s.stages_ms?.encode), 2), send: round(weighted((s) => s.stages_ms?.send), 2), network: round(weighted((s) => s.stages_ms?.network), 2), receive: round(weighted((s) => s.stages_ms?.receive), 2) }
        : null,
      picturesASecond: { mean: round(mean(sw.map((s) => s.fps))), lowest: Math.min(...sw.map((s) => s.fps)), secondsUnder90Percent: sw.filter((s) => s.fps < 0.9 * fpsSaid).length },
      expected: fast ? expected : null,
      delivered,
      dropped: fast ? sum('dropped') : null,
      late: fast ? sum('late') : null,
      skipped: fast ? sum('skipped') : null,
      repeated: fast ? sum('repeated') : null,
      keyPictures: sum('keys'),
      droppedPercent: fast && expected ? round((100 * (expected - delivered)) / expected, 3) : null,
      rttMs: fast ? round(pct(sorted(sw.map((s) => Number(s.rtt_ms)).filter(Number.isFinite)), 0.5), 2) : null,
      clockOffsetMs: fast ? sw.at(-1).clock_offset_ms ?? null : null,
      reconnects: fast ? Number(sw.at(-1).reconnects ?? 0) - Number(sw[0].reconnects ?? 0) : null,
      stalledNotes: notes.filter((n) => n.type === 'stalled' && n.at >= t0).length,
      resumedNotes: notes.filter((n) => n.type === 'resumed' && n.at >= t0).length
    }
  : null

// The ffmpeg stage: the first 2 seconds are its start (it reads ahead before the first picture).
let ffmpeg = null
if (ff.on) {
  const from = ff.started + 2000
  // Only with the test picture: its number says which picture that went in each decoded one is.
  const matched = pairDecoded()
  const pairs = matched.pairs.filter((p) => p.in >= from && p.in >= t0).map((p) => p.out - p.in)
  ffmpeg = {
    hwaccel: HWACCEL && process.platform === 'win32' ? 'd3d11va' : 'none',
    endOfPictureMark: AUD,
    keyPictureRepeatedBytes: REPEAT_KEY,
    picturesIn: ff.inAt.length,
    picturesOut: ff.outAt.length,
    decodedPicturesMatched: round(matched.share, 3),
    inToDecodedMs: spread(pairs),
    captureToDecodedMs: spread(ff.stampDelay.filter((s) => s.at >= from && s.at >= t0).map((s) => s.ms)),
    stampsNotRead: ff.stampBad,
    error: ff.outAt.length ? '' : ff.err.trim() || 'no picture came out'
  }
}

const result = {
  label: LABEL,
  mode,
  agentVersion: version,
  screen: INSTALLED ? `${sourceName}'s screen` : SCREEN,
  query: QUERY,
  arrivedAs: startedMsg ? `${startedMsg.codec} ${startedMsg.width}x${startedMsg.height}${startedMsg.codec_string ? ` (${startedMsg.codec_string})` : ''}${startedMsg.fps ? ` at ${startedMsg.fps}` : ''}` : '?',
  transport: startedMsg?.transport ?? 'classic (an Evani.Link before 0.4.0 does not say)',
  encoder: startedMsg?.encoder ?? null,
  hardwareEncoder: startedMsg?.hardware ?? null,
  seconds: round(secs),
  pictures: win.length,
  picturesAskedFor: Math.round(secs * fpsSaid),
  shareOfAskedRate: round(win.length / (secs * fpsSaid), 3),
  fps: round(win.length / secs),
  kbps: Math.round((win.reduce((a, p) => a + p.bytes, 0) * 8) / secs / 1000),
  // one PC only: the sender's capture time against this tool's clock (the same clock)
  delayMsOneClock: INSTALLED ? null : spread(win.map((p) => p.at - p.capturedMs)),
  gapMs: { ...(spread(gaps) ?? {}), over2Frames: gaps.filter((g) => g > 2 * frameMs).length, over250ms: gaps.filter((g) => g > 250).length, over1s: gaps.filter((g) => g > 1000).length },
  keyPictures: { count: keys.length, avgBytes: avgBytes(keys) },
  otherPictures: { count: others.length, avgBytes: avgBytes(others) },
  summary,
  ffmpeg,
  ended: endedMsg ? endedMsg.message ?? endedMsg.reason ?? 'ended' : null,
  thisPcCpuBusy: round(1 - (cpu1.idle - cpu0.idle) / Math.max(1, cpu1.total - cpu0.total), 2),
  cores: os.cpus().length
}

// ---- the table ----
const ms = (v, digits = 1) => (v === null || v === undefined ? 'not measured' : `${Number(v).toFixed(digits)} ms`)
const lines = []
const row = (what, value, note = '') => lines.push(`  ${what.padEnd(46)} ${String(value).padEnd(16)} ${note}`.trimEnd())
lines.push(`Evani.Link screen sharing: ${mode}`)
lines.push(`Evani.Link ${version || '?'} · asked for "${QUERY}" · got ${result.arrivedAs} · ${result.transport}${result.encoder ? ` · ${result.encoder}` : ''}`)
lines.push(`Measured for ${round(secs)} s · this PC ${Math.round(result.thisPcCpuBusy * 100)}% busy, ${result.cores} cores`)
lines.push('')
lines.push('Delay, stage by stage (typical picture):')
const st = summary?.stagesMs
row('1 Capture, shrink, convert (sharing PC)', ms(st?.capture, 2))
row('2 Encode (sharing PC)', ms(st?.encode, 2))
row('3 Waiting to go out (sharing PC)', ms(st?.send, 2))
row('4 Network', ms(st?.network, 2), summary?.rttMs !== null && summary?.rttMs !== undefined ? `(round trip ${summary.rttMs} ms)` : '')
row('5 Put in order (watching PC)', ms(st?.receive, 2))
const d = summary?.delayMs
row('= Screen showed it -> handed to the viewer', ms(d?.typical), d ? `95th ${d.p95InATypicalSecond} ms in a typical second, ${d.p95InTheWorstSecond} ms in the worst; worst picture ${d.worstPicture} ms` : '(needs Evani.Link 0.4.0 on both PCs)')
if (ffmpeg) {
  const f = ffmpeg.inToDecodedMs
  row('6 Into ffmpeg and decoded', f ? `${f.median} ms` : 'not measured', f ? `95th ${f.p95} ms, worst ${f.max} ms (${ffmpeg.hwaccel}${ffmpeg.endOfPictureMark ? ', end-of-picture mark' : ''}; ${ffmpeg.picturesOut} pictures out for ${ffmpeg.picturesIn} in)` : ffmpeg.error || `${ffmpeg.picturesOut} pictures out for ${ffmpeg.picturesIn} in; the time each took needs the test picture (its number tells them apart)`)
  const c = ffmpeg.captureToDecodedMs
  if (c) row('= Capture -> decoded picture (read off it)', `${c.median} ms`, `95th ${c.p95} ms, worst ${c.max} ms; one clock`)
} else row('6 Into ffmpeg and decoded', 'not measured', '(run with --ffmpeg <ffmpeg.exe>)')
row('7 Shown', `up to ${round(1000 / 60)} ms`, 'the wait for the stream\'s next frame at 60 a second (its own clock; not measured here)')
if (result.delayMsOneClock) row('  (capture -> this tool, one clock)', `${result.delayMsOneClock.median} ms`, `95th ${result.delayMsOneClock.p95} ms, worst ${result.delayMsOneClock.max} ms; whole milliseconds`)
lines.push('')
lines.push('Smoothness:')
row('Pictures a second', `${result.fps}`, `asked ${fpsSaid}; ${summary ? `lowest second ${summary.picturesASecond.lowest}, ${summary.picturesASecond.secondsUnder90Percent} of ${summary.seconds} seconds under 90%` : ''}`)
row('Gap between pictures', result.gapMs.median === undefined ? 'not measured' : `${result.gapMs.median} ms`, result.gapMs.median === undefined ? '' : `95th ${result.gapMs.p95} ms, longest ${result.gapMs.max} ms; ${result.gapMs.over250ms} over a quarter second, ${result.gapMs.over1s} over a second`)
row('Dropped pictures', summary?.droppedPercent === null || summary?.droppedPercent === undefined ? 'not counted' : `${summary.droppedPercent}%`, summary?.expected ? `${summary.expected - summary.delivered} of ${summary.expected} expected (given up on the way ${summary.dropped}, of them late ${summary.late}; not made because the network was behind ${summary.skipped})` : '(needs Evani.Link 0.4.0 on both PCs)')
row('Stalls and reconnections', summary ? `${summary.stalledNotes} / ${summary.reconnects ?? 0}` : 'not counted')
row('Key pictures', `${result.keyPictures.count}`, `about ${result.keyPictures.avgBytes ?? '?'} bytes each; the others about ${result.otherPictures.avgBytes ?? '?'} bytes; ${result.kbps} kbit/s`)
if (summary?.repeated) row('Same picture again (still screen)', `${summary.repeated}`)
if (result.ended) lines.push('', `The watch ended early: ${result.ended}`)
const table = lines.join('\n')

fs.writeFileSync(path.join(OUT, 'result.json'), JSON.stringify(result, null, 2))
fs.writeFileSync(path.join(OUT, 'summary.txt'), `${table}\n`)
fs.writeFileSync(
  path.join(OUT, 'seconds.csv'),
  ['second,fps,kbps,delay_p50_ms,delay_p95_ms,delay_max_ms,capture_ms,encode_ms,send_ms,network_ms,receive_ms,expected,delivered,dropped,late,skipped,repeated,keys,rtt_ms,reconnects', ...sw.map((s) => [Math.round((s.at - t0) / 1000), s.fps, s.kbps, s.latency_ms?.p50 ?? '', s.latency_ms?.p95 ?? '', s.latency_ms?.max ?? '', s.stages_ms?.capture ?? '', s.stages_ms?.encode ?? '', s.stages_ms?.send ?? '', s.stages_ms?.network ?? '', s.stages_ms?.receive ?? '', s.expected ?? '', s.delivered ?? '', s.dropped ?? '', s.late ?? '', s.skipped ?? '', s.repeated ?? '', s.keys ?? '', s.rtt_ms ?? '', s.reconnects ?? ''].join(','))].join('\n')
)
// ---- the result page ----
{
  const linkDelay = summary?.delayMs?.typical ?? null // the other PC's screen -> this PC's Evani.Link
  const decoded = ffmpeg?.captureToDecodedMs?.median ?? null // one PC: read off the decoded test picture
  const endToEnd = decoded !== null ? decoded : linkDelay !== null ? linkDelay + DECODE_ALLOWANCE_MS : null
  const droppedPct = summary?.droppedPercent ?? null
  const minutes = round(secs / 60)
  const long = secs >= 120 ? `${minutes} minutes` : `${Math.round(secs)} seconds`
  const checks = [
    {
      what: 'Delay',
      value: endToEnd === null ? 'Not measured' : `${Math.round(endToEnd)} ms`,
      ok: endToEnd === null ? null : endToEnd <= TARGET.delayMs,
      target: `Target: about ${TARGET.delayMs} ms or less`,
      note:
        decoded !== null
          ? 'From the picture being made to decoded and ready to show, read off the test picture itself.'
          : linkDelay !== null
            ? `${Math.round(linkDelay)} ms from the other PC's screen to this PC, plus about ${DECODE_ALLOWANCE_MS} ms to decode it (decoding was measured earlier with a test picture).`
            : 'Both PCs need Evani.Link 0.4.0 or later for this.'
    },
    {
      what: 'Pictures a second',
      value: `${result.fps}`,
      ok: result.shareOfAskedRate >= TARGET.shareOfRate,
      target: `Target: at least ${Math.round(TARGET.shareOfRate * fpsSaid)} of the ${fpsSaid} asked for`,
      note: summary ? `The slowest second had ${summary.picturesASecond.lowest}.` : ''
    },
    {
      what: 'Dropped pictures',
      value: droppedPct === null ? 'Not counted' : `${droppedPct}%`,
      ok: droppedPct === null ? null : droppedPct < TARGET.droppedPercent,
      target: `Target: under ${TARGET.droppedPercent}%`,
      note: summary?.expected ? `${summary.expected - summary.delivered} of ${summary.expected} pictures.` : 'Both PCs need Evani.Link 0.4.0 or later for this.'
    }
  ]
  const verdict = checks.some((c) => c.ok === false) ? 'fail' : checks.every((c) => c.ok === true) ? 'pass' : 'none'
  const said = { pass: 'Pass: the screen link meets the target.', fail: 'Not yet: the screen link misses the target.', none: 'Not everything could be measured.' }[verdict]
  const how = INSTALLED
    ? `The real link: ${esc(sourceName)}'s screen to this PC over your network, for ${long}.`
    : `This PC alone, for ${long}: two test copies of Evani.Link sent a moving test picture to each other. No network was involved, so this shows what the program itself adds.`
  const more = []
  if (secs < 29 * 60) more.push(`The agreed test is 30 minutes. This run was ${long}.`)
  if (!INSTALLED) more.push('To measure the real link: on the other PC open Evani.Link, turn on Share this screen, then run this again on this PC.')
  if (INSTALLED && !summary?.delayMs) more.push('The other PC seems to run an older Evani.Link, so the delay and dropped pictures were not measured. Install the same version on both PCs.')
  if (summary && (summary.stalledNotes || summary.reconnects)) more.push(`The link stalled ${summary.stalledNotes} time(s) and reconnected ${summary.reconnects ?? 0} time(s) by itself.`)
  more.push('Showing a picture adds up to 17 ms more: the wait for the stream’s next frame.')
  const body = `<h1>Evani.Link screen link</h1><p class="sub">${how} Evani.Link ${esc(version || '?')}${result.encoder ? `, video made by ${esc(result.encoder)}` : ''}.</p>
<div class="verdict ${verdict}">${said}</div>
<div class="cards">${checks.map((c) => `<div class="card"><div class="what">${c.what}</div><div class="value">${esc(c.value)}</div><div class="target ${c.ok === null ? 'muted' : c.ok ? 'ok' : 'bad'}">${c.ok === null ? '' : c.ok ? 'Meets it. ' : 'Misses it. '}${esc(c.target)}</div>${c.note ? `<div class="what">${esc(c.note)}</div>` : ''}</div>`).join('')}</div>
${more.map((m) => `<p>${esc(m)}</p>`).join('\n')}
<details><summary>The details, stage by stage</summary><pre>${esc(table)}</pre><p class="muted">Saved in ${esc(OUT)}</p></details>`
  const file = path.join(OUT, 'result.html')
  fs.writeFileSync(file, pageOf(body))
  result.verdict = verdict
  fs.writeFileSync(path.join(OUT, 'result.json'), JSON.stringify(result, null, 2))
  openPage(file)
}
// Every picture only for a short run (a 30-minute run is over 100,000 lines).
if (secs <= 180) fs.writeFileSync(path.join(OUT, 'pictures.csv'), ['at_ms,seq,key,bytes,gap_ms', ...win.map((p, i) => `${p.at - t0},${p.seq},${p.key ? 1 : 0},${p.bytes},${i ? p.at - win[i - 1].at : ''}`)].join('\n'))
console.log(`\n${table}\n`)
console.log(`RESULT ${JSON.stringify(result)}`)
if (senderLog) {
  console.log('--- sender log (screen lines) ---')
  console.log(fs.readFileSync(senderLog, 'utf8').split(/\r?\n/).filter((l) => /screen:|Screen |sharing/i.test(l)).slice(-12).map((l) => l.replace(/^(\S+)\s+/, (_, t) => `${t.slice(11, 23)} `)).join('\n'))
}
console.log(`saved: ${OUT}`)
process.exit(0)
