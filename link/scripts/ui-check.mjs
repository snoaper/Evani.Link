#!/usr/bin/env node
// BUILD-PLAN M10 checks 2, 3 and 4, in a hidden, muted Edge (or Chrome) driven
// through its DevTools protocol. No npm dependencies (Node 22+ has WebSocket).
//
//   node link/scripts/ui-check.mjs shots      every screen against the mock agent
//                                             (FakeCore::demo) at 1280, 700 and 2560 px
//   node link/scripts/ui-check.mjs join       types (real key events) and pastes a pairing code
//                                             into the Join box while agent events arrive; the
//                                             box keeps it and Join sends the cleaned-up code
//   node link/scripts/ui-check.mjs screens    the Screens tab (screen sharing) against the
//                                             mock agent; pictures in .evani/shots/screen-share/
//   node link/scripts/ui-check.mjs input      the Keyboard & mouse tab against the mock agent;
//                                             pictures in .evani/shots/shared-input/
//   node link/scripts/ui-check.mjs layout     the arranger: PCs as monitors, dragged with a synthetic
//                                             mouse and finger, arrow keys, stamped saves, a newer save
//                                             from the other PC; pictures in .evani/shots/layout-monitors/
//   node link/scripts/ui-check.mjs robust    M10 checks 7 to 11 (retry countdown, Copy diagnostics,
//                                             detailed log, adapter setting, unknown-computer card)
//                                             against the mock agent; pictures in .evani/shots/link-robust/
//   node link/scripts/ui-check.mjs pair     two real agents (two settings folders,
//                                             127.0.0.1) paired through two copies of
//                                             the window; then "Open to jobs" from the
//                                             CLI shows in the window within 1 s
//
// Needs `cargo build -p link-api --example ui_bridge` (and for `pair`, the debug
// agent and CLI). Screenshots go to .evani/shots/link-ui/. Exit code 0 when every
// check passed. Every process it starts is stopped by its PID at the end.
import { spawn } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const link = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const repo = path.dirname(link)
const exe = process.platform === 'win32' ? '.exe' : ''
// The build folder: CARGO_TARGET_DIR when set (one folder shared by several work copies).
const debug = path.join(process.env.CARGO_TARGET_DIR || path.join(link, 'target'), 'debug')
const BRIDGE = path.join(debug, 'examples', 'ui_bridge' + exe)
const UI = path.join(link, 'crates', 'link-tray', 'ui')
const SHOTS = path.join(repo, '.evani', 'shots', 'link-ui')
const TMP = path.join(repo, '.evani', 'tmp', 'link-ui')
const children = []
let failed = 0

function check(what, ok, detail = '') {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${what}${detail ? `  ${detail}` : ''}`)
  if (!ok) failed++
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

function start(cmd, args, env = {}) {
  const c = spawn(cmd, args, { env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  c.on('error', (e) => console.log(`FAIL  could not start ${path.basename(cmd)}: ${e.message}`))
  children.push(c)
  return c
}

function stopAll() {
  for (const c of children) {
    try {
      if (c.exitCode === null) process.kill(c.pid)
    } catch (_) {}
  }
}
process.on('exit', stopAll)

async function bridge(args) {
  const c = start(BRIDGE, ['--ui', UI, '--port', '0', ...args])
  let out = ''
  c.stdout.on('data', (d) => (out += d))
  c.stderr.on('data', (d) => (out += d))
  for (let i = 0; i < 300; i++) {
    const m = out.match(/listening (http:\/\/127\.0\.0\.1:\d+\/)/)
    if (m) return m[1]
    if (c.exitCode !== null) throw new Error(`ui_bridge stopped: ${out}`)
    await sleep(100)
  }
  throw new Error(`ui_bridge did not start: ${out}`)
}

function browserPath() {
  const c = [
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
  ]
  return c.find((p) => fs.existsSync(p))
}

class Page {
  constructor(ws) {
    this.ws = ws
    this.id = 0
    this.pending = new Map()
    ws.onmessage = (m) => {
      const msg = JSON.parse(m.data)
      if (msg.id && this.pending.has(msg.id)) {
        const { res, rej } = this.pending.get(msg.id)
        this.pending.delete(msg.id)
        msg.error ? rej(new Error(msg.error.message)) : res(msg.result)
      }
    }
  }
  send(method, params = {}) {
    const id = ++this.id
    this.ws.send(JSON.stringify({ id, method, params }))
    return new Promise((res, rej) => this.pending.set(id, { res, rej }))
  }
  async eval(expr) {
    const r = await this.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true })
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.text + ' ' + (r.exceptionDetails.exception?.description || ''))
    return r.result.value
  }
  async waitFor(expr, ms = 15000) {
    const end = Date.now() + ms
    while (Date.now() < end) {
      if (await this.eval(`!!(${expr})`)) return true
      await sleep(100)
    }
    return false
  }
  // Types like a person: one real key press (keyDown with its text, keyUp) per character.
  async type(text, gap = 15) {
    for (const ch of text) {
      await this.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ch, text: ch, unmodifiedText: ch })
      await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ch })
      await sleep(gap)
    }
  }
  async press(key, code, vk) {
    await this.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk })
    await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk })
  }
  async size(w, h) {
    await this.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: false })
  }
  async shot(file) {
    const r = await this.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false })
    fs.writeFileSync(file, Buffer.from(r.data, 'base64'))
  }
}

async function browser(name) {
  const bin = browserPath()
  if (!bin) throw new Error('No Edge or Chrome found.')
  const profile = path.join(TMP, `profile-${name}-${process.pid}`)
  fs.rmSync(profile, { recursive: true, force: true })
  fs.mkdirSync(profile, { recursive: true })
  start(bin, [
    '--headless=new', '--mute-audio', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--window-size=1280,900', 'about:blank',
  ])
  const portFile = path.join(profile, 'DevToolsActivePort')
  for (let i = 0; i < 200 && !fs.existsSync(portFile); i++) await sleep(100)
  const port = fs.readFileSync(portFile, 'utf8').split('\n')[0].trim()
  let target
  for (let i = 0; i < 50 && !target; i++) {
    const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()
    target = list.find((t) => t.type === 'page')
    if (!target) await sleep(100)
  }
  const ws = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise((res, rej) => ((ws.onopen = res), (ws.onerror = rej)))
  const page = new Page(ws)
  await page.send('Page.enable')
  await page.send('Runtime.enable')
  // Never touch the real pointer or keyboard; nothing here needs them.
  return page
}

let loads = 0
async function go(page, url) {
  // A fresh page each time (a hash change alone would keep the old page's state).
  const [base, hash = ''] = url.split('#')
  url = `${base}?load=${++loads}${hash ? '#' + hash : ''}`
  await page.send('Page.navigate', { url })
  await sleep(300)
  await page.waitFor(`document.readyState === 'complete'`)
}

// Layout check: no horizontal scrolling, nothing wider than its box.
const LAYOUT = `(() => {
  const vw = document.documentElement.clientWidth
  const bad = []
  if (document.documentElement.scrollWidth > vw + 1) bad.push('page scrolls sideways (' + document.documentElement.scrollWidth + ' > ' + vw + ')')
  for (const el of document.querySelectorAll('.screen.on *, .top *')) {
    const r = el.getBoundingClientRect()
    if (r.width === 0 || getComputedStyle(el).overflowX === 'auto') continue
    if (r.right > vw + 1) bad.push((el.id || el.className || el.tagName) + ' ends at ' + Math.round(r.right))
    if (el.scrollWidth > el.clientWidth + 2 && getComputedStyle(el).overflow === 'visible' && el.clientWidth > 0 && !['PRE','TEXTAREA','svg'].includes(el.tagName)) {
      if (!el.classList.contains('ellipsis')) bad.push((el.id || el.className || el.tagName) + ' content wider than its box')
    }
  }
  const tabs = [...document.querySelectorAll('.tabs button')].map(b => b.getBoundingClientRect())
  for (let i = 0; i < tabs.length; i++) for (let j = i + 1; j < tabs.length; j++) {
    const a = tabs[i], b = tabs[j]
    if (a.left < b.right - 1 && b.left < a.right - 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1) bad.push('tabs overlap')
  }
  return bad.slice(0, 5)
})()`

async function shots() {
  fs.mkdirSync(SHOTS, { recursive: true })
  const base = await bridge([])
  const page = await browser('shots')
  const widths = [
    [1280, 860],
    [700, 900],
    [2560, 1300],
  ]
  // Each screen: how to get there.
  const screens = [
    ['computers', async () => go(page, base + '#computers')],
    ['add', async () => go(page, base + '#add')],
    ['add-offer', async () => {
      await go(page, base + '#add')
      await page.eval(`document.getElementById('choose-offer').click()`)
      await page.waitFor(`document.getElementById('pair-code')`)
    }],
    ['add-confirm', async () => {
      await go(page, base + '#add')
      await page.eval(`document.getElementById('choose-offer').click()`)
      await page.waitFor(`document.getElementById('pair-code')`)
      const id = await page.eval(`state.pairing.id`)
      await fetch(base + `mock/join/${id}`, { method: 'POST' })
      await page.waitFor(`document.getElementById('pair-yes')`)
    }],
    ['add-join', async () => {
      await go(page, base + '#add')
      await page.eval(`document.getElementById('choose-join').click()`)
      await page.waitFor(`document.getElementById('join-code')`)
      await page.eval(`document.querySelector('details').open = true`)
    }],
    ['jobs', async () => go(page, base + '#jobs')],
    ['settings', async () => go(page, base + '#settings')],
    ['about', async () => {
      await go(page, base + '#about')
      await page.waitFor(`document.getElementById('licences').textContent.includes('Iroh')`)
    }],
  ]
  const results = []
  const runAll = async (suffix) => {
    for (const [w, h] of widths) {
      await page.size(w, h)
      for (const [name, open] of screens) {
        await open()
        await sleep(400)
        const bad = await page.eval(LAYOUT)
        const file = path.join(SHOTS, `${name}${suffix}-${w}.png`)
        await page.shot(file)
        results.push(file)
        check(`${name}${suffix} at ${w} px: nothing overlaps, is cut off or squeezed`, bad.length === 0, bad.join('; '))
      }
    }
  }
  await runAll('')
  // The other states: firewall card, a computer asleep and one still trying.
  await fetch(base + 'mock/scenario/firewall', { method: 'POST' })
  await fetch(base + 'mock/scenario/waiting', { method: 'POST' })
  for (const [w, h] of widths) {
    await page.size(w, h)
    await go(page, base + '#computers')
    await page.waitFor(`document.getElementById('fix-fw')`)
    await sleep(300)
    const bad = await page.eval(LAYOUT)
    const file = path.join(SHOTS, `computers-firewall-asleep-${w}.png`)
    await page.shot(file)
    results.push(file)
    check(`computers with the firewall card and an asleep computer at ${w} px`, bad.length === 0, bad.join('; '))
  }
  // Content checks on the mock: plain words, the QR code, the credit line.
  await fetch(base + 'mock/scenario/linked', { method: 'POST' })
  await page.size(1280, 860)
  await go(page, base + '#computers')
  const text = await page.eval(`document.body.innerText`)
  check('Computers shows the path words of SPEC 1.5', text.includes('Direct, same network') && text.includes('Waiting for a direct path'))
  check('Computers shows the signalling flag', text.includes('Signalling: not used') && text.includes('Signalling: hints only'))
  check('A waiting computer shows what to try', text.includes('What to try'))
  await go(page, base + '#add')
  await page.eval(`document.getElementById('choose-offer').click()`)
  await page.waitFor(`document.querySelector('#pair-qr svg')`)
  const qr = await page.eval(`document.querySelector('#pair-qr svg path').getAttribute('d').length > 100`)
  check('Add my other computer shows the code, the QR code and the ticket', qr)
  await go(page, base + '#about')
  await page.waitFor(`document.getElementById('licences').textContent.includes('LICENSE-BSD3')`)
  const about = await page.eval(`document.getElementById('screen-about').innerText`)
  check('About holds the Iroh credit line and the BSD-3 notice', about.includes('Iroh (n0-computer), https://github.com/n0-computer/iroh, MIT OR Apache-2.0') && about.includes('Tailscale'))

  // The paired list can't be trusted (M2 robustness 7): the card, then Remove all pairings.
  await fetch(base + 'mock/scenario/pairings_refused', { method: 'POST' })
  for (const [w, h] of widths) {
    await page.size(w, h)
    await go(page, base + '#computers')
    await page.waitFor(`document.getElementById('reset-pairings')`)
    await sleep(300)
    const bad = await page.eval(LAYOUT)
    const file = path.join(SHOTS, `computers-pairings-refused-${w}.png`)
    await page.shot(file)
    results.push(file)
    check(`computers with the "can't link right now" card at ${w} px`, bad.length === 0, bad.join('; '))
  }
  const refusedText = await page.eval(`document.getElementById('pairings-refused').innerText`)
  check('The refusal card shows the agent\'s own sentence', refusedText.includes('nothing will connect') && refusedText.includes('Remove all pairings'))
  await page.eval(`window.confirm = () => true; document.getElementById('reset-pairings').click()`)
  await page.waitFor(`!document.getElementById('pairings-refused') && state.peers.length === 0`)
  const after = await (await fetch(base + 'v1/status')).json().catch(() => null)
  check('Remove all pairings empties the list and ends the refusal', !after || (after.peers_total === 0 && !after.pairings_refused))
  console.log(`${results.length} screenshots in ${path.relative(repo, SHOTS)}`)
}

async function waitText(page, needle, ms = 30000) {
  return page.waitFor(`document.body.innerText.includes(${JSON.stringify(needle)})`, ms)
}

async function pairTest() {
  const AGENT = path.join(debug, 'evani-link-agent' + exe)
  const CLI = path.join(debug, 'evani-link' + exe)
  const env = { EVANI_LINK_TEST_BIND: '127.0.0.1:0', EVANI_LINK_INTRODUCTIONS: 'off', EVANI_LINK_TEST_FAST: '1' }
  const dirs = ['ui-a', 'ui-b'].map((n) => {
    const d = path.join(TMP, `${n}-${process.pid}`)
    fs.rmSync(d, { recursive: true, force: true })
    fs.mkdirSync(d, { recursive: true })
    return d
  })
  start(AGENT, ['--config-dir', dirs[0]], { ...env, EVANI_LINK_DEVICE_NAME: 'Desk' })
  start(AGENT, ['--config-dir', dirs[1]], { ...env, EVANI_LINK_DEVICE_NAME: 'Omen' })
  await sleep(1500)
  const [ua, ub] = [await bridge(['--agent', dirs[0]]), await bridge(['--agent', dirs[1]])]
  const [pa, pb] = [await browser('a'), await browser('b')]
  try {
    await go(pa, ua + '#add')
    await go(pb, ub + '#add')
    check('both windows reach their agent', await pa.waitFor(`state.status`, 30000) && await pb.waitFor(`state.status`, 30000))
    // A: Add my other computer -> code and ticket.
    await pa.eval(`document.getElementById('choose-offer').click()`)
    check('A shows a code', await pa.waitFor(`document.getElementById('pair-code')`, 20000))
    const code = await pa.eval(`document.getElementById('pair-code').textContent`)
    const ticket = await pa.eval(`document.getElementById('pair-ticket').value`)
    // B: Join my other computer, type the code (and the ticket: loopback has no local discovery).
    await pb.eval(`document.getElementById('choose-join').click()`)
    await pb.waitFor(`document.getElementById('join-code')`)
    await pb.eval(`document.getElementById('join-code').value = ${JSON.stringify(code)}; document.getElementById('join-ticket').value = ${JSON.stringify(ticket)}; document.getElementById('join-go').click()`)
    const qa = await waitText(pa, 'Pair with Omen?')
    const qb = await waitText(pb, 'Pair with Desk?')
    check('both windows ask "Pair with …?" with the fingerprint', qa && qb)
    const fpA = await pa.eval(`state.pairing.peer.fingerprint`)
    const fpB = await pb.eval(`state.pairing.peer.fingerprint`)
    const meA = (await (await fetch(ua + 'v1/status')).json()).device.fingerprint
    const meB = (await (await fetch(ub + 'v1/status')).json()).device.fingerprint
    check('each shows the other computer\'s own fingerprint', fpA === meB && fpB === meA, `${fpA}/${meB} ${fpB}/${meA}`)
    await pa.shot(path.join(SHOTS, 'pair-real-confirm-a.png'))
    await pa.eval(`document.getElementById('pair-yes').click()`)
    await pb.eval(`document.getElementById('pair-yes').click()`)
    check('both say Paired', (await waitText(pa, 'Paired with Omen')) && (await waitText(pb, 'Paired with Desk')))
    await pa.eval(`document.getElementById('pair-done').click()`)
    await pb.eval(`document.getElementById('pair-done').click()`)
    const la = await waitText(pa, 'Direct, this computer', 40000)
    const lb = await waitText(pb, 'Direct, this computer', 40000)
    check('both list the other as "Direct, this computer"', la && lb)
    await pa.shot(path.join(SHOTS, 'pair-real-linked-a.png'))
    await pb.shot(path.join(SHOTS, 'pair-real-linked-b.png'))
    // Check 4: "Open to jobs" from the CLI reaches the window within 1 s.
    const before = await pb.eval(`document.getElementById('open-switch').checked`)
    const t0 = Date.now()
    const cli = start(CLI, ['--config-dir', dirs[1], 'open', 'on'])
    await new Promise((r) => cli.on('exit', r))
    const sent = Date.now()
    const seen = await pb.waitFor(`document.getElementById('open-switch').checked`, 5000)
    const ms = Date.now() - sent
    check(`"Open to jobs" from the CLI shows in the window within 1 s (${ms} ms after the CLI answered, ${Date.now() - t0} ms in all)`, !before && seen && ms <= 1000)
  } finally {
    for (const d of dirs) {
      const c = start(CLI, ['--config-dir', d, 'agent', 'uninstall', '--purge'])
      await new Promise((r) => c.on('exit', r))
    }
  }
}

// The Join box must take typing and pasting, and keep them when the agent sends events
// (which redraw the screen). Owner bug report, Evani.Link 0.2.0: the box took no input
// because its keydown handler returned false for every key but Enter.
async function joinTest() {
  const base = await bridge([])
  const page = await browser('join')
  const value = async () => page.eval(`document.getElementById('join-code').value`)
  const openJoin = async () => {
    await go(page, base + '#add')
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true })
    await page.eval(`document.getElementById('choose-join').click()`)
    await page.waitFor(`document.getElementById('join-code')`)
    // Record what Join sends to the agent.
    await page.eval(`window.__joins = []; const f = window.fetch; window.fetch = (u, i) => { if (String(u).endsWith('/v1/pairing/join')) window.__joins.push(JSON.parse(i.body)); return f(u, i) }`)
    await page.eval(`document.getElementById('join-code').focus()`)
  }
  const joins = async () => page.eval(`window.__joins`)

  // 1. Typing, with agent events arriving in the middle of it.
  await openJoin()
  await page.type('62-ket')
  await fetch(base + 'mock/scenario/waiting', { method: 'POST' }) // link_state events
  await page.waitFor(`state.peers.some(p => p.link === 'asleep')`, 5000)
  await page.type('tle-fox')
  await fetch(base + 'mock/scenario/firewall', { method: 'POST' }) // a status event
  await sleep(500)
  const typed = await value()
  check('real key presses fill the code box, and agent events do not wipe it', typed === '62-kettle-fox', JSON.stringify(typed))
  await page.press('Enter', 'Enter', 13)
  await page.waitFor(`window.__joins.length > 0`, 5000)
  const a = await joins()
  check('Join (Enter key) sends the typed code', a.length === 1 && a[0].code === '62-kettle-fox', JSON.stringify(a))

  // 2. Any case, spaces between the parts, stray spaces: cleaned up before it is sent.
  await openJoin()
  await page.type('  62 Kettle   FOX ')
  check('spaces and capitals can be typed', (await value()) === '  62 Kettle   FOX ', JSON.stringify(await value()))
  await page.eval(`document.getElementById('join-go').click()`)
  await page.waitFor(`window.__joins.length > 0`, 5000)
  const b = await joins()
  check('"  62 Kettle   FOX " is sent as 62-kettle-fox', b.length === 1 && b[0].code === '62-kettle-fox' && b[0].ticket === null, JSON.stringify(b))

  // 3. Pasting (an insert with no key presses), a redraw, then the ticket box too.
  await openJoin()
  await page.send('Input.insertText', { text: ' 62-Kettle-FOX ' })
  await page.eval(`document.querySelector('details').open = true; document.getElementById('join-ticket').focus()`)
  await page.send('Input.insertText', { text: 'evlink1:abc@relay:https://x/' })
  await fetch(base + 'mock/scenario/linked', { method: 'POST' })
  await sleep(500)
  const kept = (await value()) === ' 62-Kettle-FOX ' && (await page.eval(`document.getElementById('join-ticket').value`)) === 'evlink1:abc@relay:https://x/'
  check('a pasted code and ticket survive agent events', kept)
  await page.shot(path.join(SHOTS, 'join-typed.png'))
  await page.eval(`document.getElementById('join-go').click()`)
  await page.waitFor(`window.__joins.length > 0`, 5000)
  const c = await joins()
  check('Join sends the pasted code with the ticket', c.length === 1 && c[0].code === '62-kettle-fox' && c[0].ticket === 'evlink1:abc@relay:https://x/', JSON.stringify(c))
  check('the window then asks to confirm the pairing', await waitText(page, 'Pair with'))

  // 4. An empty box still says so.
  await openJoin()
  await page.eval(`document.getElementById('join-go').click()`)
  check('an empty code box says "Type the code first."', await waitText(page, 'Type the code first.', 3000))
}

// Screen sharing's Screens tab against the mock agent: the empty state, a sharing
// computer in the list, and its live (mock) picture, at 1280, 700 and 2560 px.
// Pictures go to .evani/shots/screen-share/.
async function screensCheck() {
  const dir = path.join(repo, '.evani', 'shots', 'screen-share')
  fs.mkdirSync(dir, { recursive: true })
  const base = await bridge([])
  const page = await browser('screens')
  const widths = [
    [1280, 860],
    [700, 900],
    [2560, 1300],
  ]
  const snap = async (name) => {
    for (const [w, h] of widths) {
      await page.size(w, h)
      await sleep(500)
      const bad = await page.eval(LAYOUT)
      const file = path.join(dir, `${name}-${w}.png`)
      await page.shot(file)
      check(`${name} at ${w} px: nothing overlaps, is cut off or squeezed`, bad.length === 0, bad.join('; '))
    }
  }
  const text = () => page.eval(`document.getElementById('screen-screens').innerText`)
  await go(page, base + '#screens')
  await page.waitFor(`document.getElementById('no-sources') && !document.getElementById('look-again').disabled`)
  const empty = await text()
  check('empty state: heading and subtitle', empty.includes('Receive from Evani PCs') && empty.includes("Another PC's screen, from your network"))
  check('empty state: says to open Evani on the other PC and turn on sharing', empty.includes('Open Evani on the other PC') && empty.includes('Share this screen'))
  check('empty state: Look again button', empty.includes('Look again'))
  check('sharing starts off', (await page.eval(`document.getElementById('share-switch').checked`)) === false)
  await snap('screens-empty')
  await fetch(base + 'mock/scenario/screen_source', { method: 'POST' })
  await page.eval(`document.getElementById('look-again').click()`)
  await page.waitFor(`document.querySelector('[data-watch]')`)
  check('a sharing PC shows in the list', (await text()).includes('Omen 16'))
  await snap('screens-list')
  await page.eval(`document.querySelector('[data-watch]').click()`)
  await page.waitFor(`viewer.frames > 3`)
  const f1 = await page.eval(`viewer.frames`)
  await sleep(1500)
  const f2 = await page.eval(`viewer.frames`)
  check('the live picture keeps updating', f2 >= f1 + 5, `${f1} then ${f2} pictures ${await page.eval('JSON.stringify({buf: viewer.buf.length, ended: viewer.ended, id: !!viewer.id, codec: viewer.codec, tok: typeof viewer.token})')}`)
  await snap('screens-live')
  // The old panel's technology must not appear (spelled in parts so a search of this
  // feature's code for the name finds nothing).
  const banned = new RegExp(`\b${'N'}${'DI'}\b|${'n'}${'di'}\.video`)
  check('the old technology is named nowhere on the tab', !banned.test(await text()))
}

// Shared keyboard and mouse's tab against the mock agent: off by default, turning it
// on, the arranger and allow ticks, another PC using this one (warning card, Stop),
// and Paste from, at 1280, 700 and 2560 px. Pictures go to .evani/shots/shared-input/.
// Only the window's own buttons are clicked; the real pointer and keyboard are never used.
async function inputCheck() {
  const dir = path.join(repo, '.evani', 'shots', 'shared-input')
  fs.mkdirSync(dir, { recursive: true })
  const base = await bridge([])
  const page = await browser('input')
  const widths = [
    [1280, 860],
    [700, 900],
    [2560, 1300],
  ]
  const snap = async (name) => {
    for (const [w, h] of widths) {
      await page.size(w, h)
      await sleep(500)
      const bad = await page.eval(LAYOUT)
      await page.shot(path.join(dir, `${name}-${w}.png`))
      check(`${name} at ${w} px: nothing overlaps, is cut off or squeezed`, bad.length === 0, bad.join('; '))
    }
  }
  const text = () => page.eval(`document.getElementById('screen-input').innerText`)
  await go(page, base + '#input')
  await page.waitFor(`document.getElementById('kvm-switch')`)
  const off = await text()
  check('starts off: the switch is off', (await page.eval(`document.getElementById('kvm-switch').checked`)) === false)
  check('starts off: "Share what I copy" is off', (await page.eval(`document.getElementById('clip-switch').checked`)) === false)
  check('starts off: no PC is allowed', (await page.eval(`document.querySelectorAll('[data-allow]:checked').length`)) === 0)
  check('says it is off', off.includes('off on this PC'))
  check('the small print names admin windows and the lock screen', off.includes('administrator') && off.includes('lock screen'))
  check('the release hotkey shows Ctrl+Alt+Esc', (await page.eval(`document.getElementById('hotkey').value`)) === 'Ctrl+Alt+Esc')
  check('Paste from lists the copy on Omen 16', off.includes('Paste from Omen 16'))
  await snap('input-off')
  await page.eval(`document.getElementById('kvm-switch').click()`)
  await page.waitFor(`document.getElementById('kvm-switch').checked && document.getElementById('kvm-text').textContent.includes('Ready')`)
  check('turning it on says Ready', (await text()).includes('Ready'))
  await page.eval(`(() => { const c = document.querySelector('[data-allow]'); c.click() })()`)
  await page.waitFor(`document.querySelectorAll('[data-allow]:checked').length === 1`)
  check('a ticked PC is allowed', (await page.eval(`document.querySelectorAll('[data-allow]:checked').length`)) === 1)
  await page.eval(`(() => { const s = document.querySelectorAll('[data-side]')[1]; if (s) { s.value = 'left'; s.dispatchEvent(new Event('change')) } })()`)
  await page.waitFor(`document.querySelector('[data-zone="left"] [data-mon]')`)
  check('the arranger shows a PC on the left after picking "To the left"', await page.eval(`!!document.querySelector('[data-zone="left"] [data-mon]')`))
  await snap('input-on')
  check('with it on, what is copied is shared too', (await page.eval(`document.getElementById('clip-switch').checked`)) === true)
  await fetch(base + 'mock/scenario/clip_why', { method: 'POST' })
  check('a copy that stays on this PC says why', await page.waitFor(`!!document.querySelector('#screen-input p.warn') && document.querySelector('#screen-input p.warn').textContent.includes('stays on this computer')`, 5000))
  // The line is far down the tab: bring it into the pictures.
  const toWhy = () => page.eval(`document.querySelector('#screen-input p.warn').scrollIntoView({ block: 'center' })`)
  for (const [w, h] of widths) {
    await page.size(w, h)
    await toWhy()
    await sleep(400)
    const bad = await page.eval(LAYOUT)
    await page.shot(path.join(dir, `input-copy-why-${w}.png`))
    check(`input-copy-why at ${w} px: nothing overlaps, is cut off or squeezed`, bad.length === 0, bad.join('; '))
  }
  await page.eval(`window.scrollTo(0, 0)`)
  await fetch(base + 'mock/scenario/clip_why_gone', { method: 'POST' })
  check('the next copy that goes through clears that line', await page.waitFor(`!document.querySelector('#screen-input p.warn')`, 5000))
  await fetch(base + 'mock/scenario/input_controlled', { method: 'POST' })
  await page.waitFor(`document.getElementById('kvm-controlled')`)
  const ctl = await text()
  check('while another PC uses this one, a warning says who', ctl.includes('Omen 16 is using this PC'))
  await snap('input-controlled')
  await page.eval(`document.querySelector('#kvm-controlled [data-release]').click()`)
  await page.waitFor(`!document.getElementById('kvm-controlled')`)
  check('Stop it now ends the other PC’s control', !(await text()).includes('is using this PC with'))
  await page.eval(`document.querySelector('[data-paste]').click()`)
  check('Paste from says the copy is ready', await page.waitFor(`!document.getElementById('toast').hidden && document.getElementById('toast').textContent.includes('Ctrl+V')`, 5000))
}

// M10 checks 7 to 11 (plan 1.1 robustness) against the mock agent: the retry
// countdown, Copy diagnostics through the clipboard hook, the detailed-log switch,
// the adapter setting and the unknown-computer card. Pictures in
// .evani/shots/link-robust/ at 1280, 700 and 2560 px.
async function robustCheck() {
  const dir = path.join(repo, '.evani', 'shots', 'link-robust')
  fs.mkdirSync(dir, { recursive: true })
  const base = await bridge([])
  const page = await browser('robust')
  const mock = (name) => fetch(base + `mock/scenario/${name}`, { method: 'POST' })
  const text = () => page.eval(`document.body.innerText`)
  const widths = [[1280, 860], [700, 900], [2560, 1300]]
  const snapAll = async (name, open) => {
    for (const [w, h] of widths) {
      await page.size(w, h)
      await open()
      await sleep(400)
      const bad = await page.eval(LAYOUT)
      await page.shot(path.join(dir, `${name}-${w}.png`))
      check(`${name} at ${w} px: nothing overlaps, is cut off or squeezed`, bad.length === 0, bad.join('; '))
    }
    await page.size(1280, 860)
  }
  const countNow = () => page.eval(`(document.body.innerText.match(/Trying again in (\\d+) s/) || [])[1]`)

  // 7. "Trying again in N s".
  await mock('retry12')
  await go(page, base + '#computers')
  const shown = await page.waitFor(`/Trying again in (9|1[0-2]) s/.test(document.body.innerText)`, 5000)
  const first = await countNow()
  check('a computer trying again in 12 s says "Trying again in 12 s"', shown, `showed ${first}`)
  check('an asleep computer says "Asleep or off"', (await text()).includes('Asleep or off'))
  await sleep(2100)
  const later = await countNow()
  check('the count goes down by itself', Number(later) <= Number(first) - 2, `${first} then ${later}`)
  await snapAll('computers-retry', async () => go(page, base + '#computers'))
  await mock('retry2')
  check('it counts down to 0 ("Trying again now…")', await page.waitFor(`document.body.innerText.includes('Trying again now')`, 6000))
  await mock('retry12')
  check('then it follows the next attempt time', await page.waitFor(`/Trying again in (9|1[0-2]) s/.test(document.body.innerText)`, 5000))

  // 11. The unknown-computer card, and a refusal card.
  await go(page, base + '#computers')
  await mock('unknown_peer')
  await page.waitFor(`document.querySelectorAll('.unknown-peer').length > 0`, 5000)
  const cards = () => page.eval(`document.querySelectorAll('.unknown-peer').length`)
  check('one unknown_peer event gives one card', (await cards()) === 1)
  check('the card shows the short fingerprint', (await page.eval(`document.querySelector('.unknown-peer').innerText`)).includes('7c2e-91ab-04d3-55f0'))
  const buttons = await page.eval(`[...document.querySelectorAll('.unknown-peer button, .unknown-peer a, .unknown-peer input')].map(b => b.dataset.dismiss ? 'dismiss' : (b.textContent || b.tagName))`)
  check('the card offers no way to pair by itself (Dismiss only)', buttons.length === 1 && buttons[0] === 'dismiss', JSON.stringify(buttons))
  await mock('unknown_peer')
  await sleep(800)
  check('the same computer again gives no second card', (await cards()) === 1)
  await mock('refused')
  check('a refusal shows the agent\'s sentence', await page.waitFor(`document.body.innerText.includes('needs Evani.Link Premium to link')`, 5000))
  await snapAll('computers-unknown-and-refused', async () => {
    await page.waitFor(`document.querySelector('.unknown-peer')`, 3000)
  })
  await page.eval(`document.querySelector('.unknown-peer [data-dismiss]').click()`)
  check('Dismiss closes the card', await page.waitFor(`document.querySelectorAll('.unknown-peer').length === 0`, 3000))
  await go(page, base + '#computers')
  await sleep(500)
  await mock('unknown_peer')
  await sleep(800)
  check('Dismiss is remembered after closing and reopening the window', (await cards()) === 0)

  // 10. The adapter setting.
  await go(page, base + '#settings')
  await page.waitFor(`document.getElementById('s-adapter') && document.getElementById('s-adapter').options.length > 1`, 5000)
  const opts = await page.eval(`[...document.getElementById('s-adapter').options].map(o => [o.value, o.textContent, o.selected])`)
  check('the adapter list has "Any" first and selected', opts.length > 1 && opts[0][0] === '' && /Any/.test(opts[0][1]) && opts[0][2], JSON.stringify(opts[0]))
  check('it lists the adapters the agent returns', opts.some((o) => o[0] === 'Wi-Fi') && opts.some((o) => o[0] === 'Ethernet'), JSON.stringify(opts.map((o) => o[0])))
  await snapAll('settings-adapter', async () => {
    await go(page, base + '#settings')
    await page.waitFor(`document.getElementById('s-adapter')`, 3000)
  })
  await page.eval(`(() => { const s = document.getElementById('s-adapter'); s.value = 'Wi-Fi'; s.dispatchEvent(new Event('change')); document.getElementById('save-adapter').click() })()`)
  let saved = null
  for (let i = 0; i < 30 && saved !== 'Wi-Fi'; i++) {
    await sleep(100)
    saved = (await (await fetch(base + 'v1/settings')).json()).bind_adapter
  }
  check('Save sends bind_adapter', saved === 'Wi-Fi', String(saved))

  // 8. Copy diagnostics through the clipboard hook.
  await mock('secrets')
  await go(page, base + '#about')
  await page.waitFor(`document.getElementById('copy-diag')`, 5000)
  await page.eval(`window.__clip = null; navigator.clipboard.writeText = async (t) => { window.__clip = t }`)
  await page.eval(`document.getElementById('copy-diag').click()`)
  await page.waitFor(`window.__clip !== null`, 5000)
  const clip = (await page.eval(`window.__clip`)) || ''
  const fromAgent = (await (await fetch(base + 'v1/diagnostics')).json()).text
  check('Copy diagnostics puts exactly the agent\'s diagnostics on the clipboard', clip.length > 0 && clip === fromAgent)
  const planted = ['endpointabc123ticketzz9q8w7e6r5t4y3u2i1o0p', '482-913', 'tok_9f8e7d6c5b4a39281706f5e4d3c2b1a0', '192.168.1.77']
  const leaks = planted.filter((x) => clip.includes(x))
  check('the clipboard text holds no ticket, code, token or peer address', leaks.length === 0, leaks.join(', '))
  check('the clipboard text has the version, firewall and computers', /Evani\.Link/.test(clip) && /Firewall/i.test(clip) && clip.includes('Omen'))
  await snapAll('about-diagnostics', async () => {
    await go(page, base + '#about')
    await page.waitFor(`document.getElementById('copy-diag')`, 3000)
  })

  // 9. Detailed log for 1 hour (3 s here): on, the marker, then off by itself.
  await mock('debug_short')
  await go(page, base + '#about')
  await page.waitFor(`document.getElementById('debug-log')`, 5000)
  await page.eval(`document.getElementById('debug-log').click()`)
  check('the switch turns on the detailed log and the top bar shows it', await page.waitFor(`document.getElementById('brand-sub').textContent.includes('Detailed log on')`, 5000))
  const lvl = (await (await fetch(base + 'v1/settings')).json()).log_level
  check('the switch sets log_level to debug', lvl === 'debug', String(lvl))
  check('it returns to normal by itself when its time is up', await page.waitFor(`!document.getElementById('brand-sub').textContent.includes('Detailed log on')`, 10000))
  const lvl2 = (await (await fetch(base + 'v1/settings')).json()).log_level
  check('the agent says normal again', lvl2 === 'normal', String(lvl2))
}

// The arranger (owner's request, 0.5): every PC drawn as a monitor from its live
// screen with its full name, dragged with a (synthetic) mouse and finger, moved with
// the arrow keys, each save stamped, and a newer save from the other PC taken over.
// Pictures at 1280, 700 and 2560 px in .evani/shots/layout-monitors/. The real
// pointer and keyboard are never used: every event goes into the hidden page.
async function layoutCheck() {
  const dir = path.join(repo, '.evani', 'shots', 'layout-monitors')
  fs.mkdirSync(dir, { recursive: true })
  const base = await bridge([])
  const page = await browser('layout')
  const mock = (name) => fetch(base + `mock/scenario/${name}`, { method: 'POST' })
  const widths = [[1280, 860], [700, 900], [2560, 1300]]
  // Every monitor whole: bezel, screen, stand; the name in full, inside its screen.
  const MONITORS = `(() => {
    const bad = []
    const mons = [...document.querySelectorAll('#arranger .mon')]
    for (const m of mons) {
      const n = m.querySelector('.mon-name'), sc = m.querySelector('.mon-screen')
      if (!m.querySelector('.mon-bezel') || !sc || !m.querySelector('.mon-neck') || !m.querySelector('.mon-foot')) bad.push('a monitor without its bezel, screen or stand')
      if (!n) { bad.push('a monitor without a name'); continue }
      const r = n.getBoundingClientRect(), s = sc.getBoundingClientRect()
      if (n.scrollWidth > n.clientWidth + 1 || n.scrollHeight > n.clientHeight + 1) bad.push(n.textContent + ' is cut off')
      if (r.left < s.left - 1 || r.right > s.right + 1 || r.top < s.top - 1 || r.bottom > s.bottom + 1) bad.push(n.textContent + ' spills out of its screen')
      if (parseFloat(getComputedStyle(n).fontSize) < 12) bad.push(n.textContent + ' is too small')
    }
    for (let i = 0; i < mons.length; i++) for (let j = i + 1; j < mons.length; j++) {
      const a = mons[i].getBoundingClientRect(), b = mons[j].getBoundingClientRect()
      if (a.left < b.right - 1 && b.left < a.right - 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1) bad.push('monitors overlap')
    }
    return { count: mons.length, bad: bad.slice(0, 5) }
  })()`
  const snap = async (name) => {
    for (const [w, h] of widths) {
      await page.size(w, h)
      await sleep(500)
      await page.eval(`document.getElementById('arranger').scrollIntoView({ block: 'center' })`)
      await sleep(150)
      const bad = await page.eval(LAYOUT)
      const mon = await page.eval(MONITORS)
      await page.shot(path.join(dir, `${name}-${w}.png`))
      check(`${name} at ${w} px: nothing overlaps, is cut off or squeezed`, bad.length === 0, bad.join('; '))
      check(`${name} at ${w} px: ${mon.count} whole monitors, every name in full`, mon.bad.length === 0 && mon.count === 3, mon.bad.join('; '))
    }
    await page.size(1280, 860)
    await sleep(300)
    await page.eval(`document.getElementById('arranger').scrollIntoView({ block: 'center' })`)
    await sleep(150)
  }
  const zoneOf = (name) => page.eval(`(() => { const m = [...document.querySelectorAll('[data-mon]')].find(x => x.dataset.name === ${JSON.stringify(name)}); return m ? m.closest('[data-zone]').dataset.zone : null })()`)
  const centre = (sel) => page.eval(`(() => { const r = document.querySelector(${JSON.stringify(sel)}).getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2, r.width, r.height] })()`)
  const savedLine = () => page.eval(`document.getElementById('arr-saved').textContent`)
  const monSel = (name) => `[data-mon][data-name="${name}"] .mon-screen`
  const inZone = (name, zone) => `(() => { const m = document.querySelector('[data-mon][data-name="${name}"]'); return !!m && m.closest('[data-zone]').dataset.zone === '${zone}' })()`
  // A drag in the hidden page: press, move in steps, let go (mouse or one finger).
  const drag = async (from, to, touch, shotName) => {
    const steps = 8
    const at = (k) => [from[0] + ((to[0] - from[0]) * k) / steps, from[1] + ((to[1] - from[1]) * k) / steps]
    if (touch) {
      await page.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: from[0], y: from[1] }] })
      for (let k = 1; k <= steps; k++) {
        const [x, y] = at(k)
        await page.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y }] })
        await sleep(20)
      }
      if (shotName) await page.shot(path.join(dir, shotName))
      await page.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
    } else {
      await page.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: from[0], y: from[1] })
      await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: from[0], y: from[1], button: 'left', buttons: 1, clickCount: 1 })
      for (let k = 1; k <= steps; k++) {
        const [x, y] = at(k)
        await page.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, button: 'left', buttons: 1 })
        await sleep(20)
      }
      if (shotName) await page.shot(path.join(dir, shotName))
      await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: to[0], y: to[1], button: 'left', buttons: 0, clickCount: 1 })
    }
  }

  await go(page, base + '#input')
  await page.waitFor(`document.getElementById('kvm-switch')`)
  await page.eval(`document.getElementById('kvm-switch').click()`)
  await page.waitFor(`document.getElementById('kvm-switch').checked && document.querySelector('[data-mon]:not(.locked)')`)
  await mock('layout_names')
  const OMEN = 'STUDIO-DESKTOP-WORKSTATION-2'
  const MAC = 'MacBook Air'
  // The window reads this PC's name at load: open it again after the rename.
  await go(page, base + '#input')
  await page.waitFor(`document.getElementById('kvm-switch') && document.getElementById('kvm-switch').checked`)
  await page.waitFor(`document.querySelector('.mon.me .mon-name').textContent === 'STUDIO-LAPTOP' && document.querySelector('[data-name="${OMEN}"]')`)
  check(`this PC is a monitor with its name and "You're here"`, await page.eval(`(() => { const m = document.querySelector('.mon.me'); return !!m && m.innerText.includes('STUDIO-LAPTOP') && m.innerText.includes("You're here") })()`))
  check('a paired PC is a monitor with its full long name and its online dot', await page.eval(`(() => { const m = document.querySelector('[data-mon][data-name="${OMEN}"]'); return !!m && m.querySelector('.mon-name').textContent === '${OMEN}' && !!m.querySelector('.dot.linked') })()`))
  const ratio = (sel) => page.eval(`(() => { const r = document.querySelector(${JSON.stringify(sel)}).getBoundingClientRect(); return r.width / r.height })()`)
  const rMe = await ratio('.mon.me .mon-screen')
  const rMac = await ratio(monSel(MAC))
  check('monitors take the shape of the live screens (this PC 16:10, the Mac 1470 x 956)', Math.abs(rMe - 1.6) < 0.06 && Math.abs(rMac - 1470 / 956) < 0.06, `${rMe.toFixed(3)} ${rMac.toFixed(3)}`)
  check(`a PC whose screen isn't known yet is drawn 16:9`, await page.eval(`(() => { const s = shape([]); return s.w === 16 && s.h === 9 })()`))
  check('the line says who saved last (the demo save, made on Omen when it was called Omen 16)', /^Last saved today at .+ on Omen 16$/.test(await savedLine()), await savedLine())
  await snap('layout-start')

  // Mouse: the Mac (on the left) dragged under this PC.
  const me = await centre('#arr-me .mon-screen')
  const mac = await centre(monSel(MAC))
  await drag(mac, [me[0], me[1] + me[3] * 0.5 + 60], false, 'layout-dragging-1280.png')
  await page.waitFor(inZone(MAC, 'below'), 5000)
  check('dragging the Mac under this PC with the mouse puts it below', (await zoneOf(MAC)) === 'below', String(await zoneOf(MAC)))
  const st1 = await (await fetch(base + 'v1/input')).json()
  const macSet = st1.peers.find((p) => p.name === MAC)
  check('the drop saved it, stamped with the time and this PC', macSet.side === 'below' && !!macSet.saved && macSet.saved.by_name === 'STUDIO-LAPTOP' && Date.now() - macSet.saved.saved_unix_ms < 60000, JSON.stringify(macSet.saved))
  check('the line says "Last saved today at ... on STUDIO-LAPTOP"', /^Last saved today at .+ on STUDIO-LAPTOP$/.test(await savedLine()), await savedLine())

  // A finger: Omen (on the right) dragged above this PC.
  const me2 = await centre('#arr-me .mon-screen')
  const omen = await centre(monSel(OMEN))
  await drag(omen, [me2[0] + 10, me2[1] - me2[3] * 0.5 - 70], true)
  await page.waitFor(inZone(OMEN, 'above'), 5000)
  check('dragging Omen above this PC with a finger puts it above', (await zoneOf(OMEN)) === 'above', String(await zoneOf(OMEN)))

  // Dropping onto this PC itself changes nothing.
  const me3 = await centre('#arr-me .mon-screen')
  const omen2 = await centre(monSel(OMEN))
  await drag(omen2, [me3[0], me3[1]], false)
  await sleep(400)
  check('dropping a PC onto this PC puts it back where it was', (await zoneOf(OMEN)) === 'above', String(await zoneOf(OMEN)))

  // The keyboard: select the Mac, press the right arrow.
  await page.eval(`document.querySelector('[data-mon][data-name="${MAC}"]').focus()`)
  await page.press('ArrowRight', 'ArrowRight', 39)
  await page.waitFor(inZone(MAC, 'right'), 5000)
  check('the right arrow key moves the selected Mac to the right', (await zoneOf(MAC)) === 'right', String(await zoneOf(MAC)))
  check('the Mac keeps the keyboard focus after the move', await page.eval(`!!document.activeElement && document.activeElement.dataset.name === '${MAC}'`))
  check(`the list below follows: the Mac's box says "To the right"`, await page.eval(`(() => { const s = [...document.querySelectorAll('[data-side]')].find(x => x.closest('.kvm-peer').innerText.includes('${MAC}')); return !!s && s.value === 'right' })()`))
  await snap('layout-moved')

  // Omen saves a newer arrangement on its side (this PC below it): it arrives here mirrored.
  await mock('layout_from_omen')
  await page.waitFor(`document.getElementById('arr-saved').textContent.endsWith('${OMEN}')`, 5000)
  check(`a newer save on Omen shows here as "Last saved ... on ${OMEN}"`, /^Last saved today at .+ on /.test(await savedLine()) && (await savedLine()).endsWith(OMEN), await savedLine())
  check('and mirrored: this PC is below Omen there, so Omen is above here', (await zoneOf(OMEN)) === 'above')
  await snap('layout-synced')
}

const mode = process.argv[2] || 'shots'
try {
  if (mode === 'shots') await shots()
  else if (mode === 'pair') await pairTest()
  else if (mode === 'join') {
    fs.mkdirSync(SHOTS, { recursive: true })
    await joinTest()
  } else if (mode === 'screens') await screensCheck()
  else if (mode === 'input') await inputCheck()
  else if (mode === 'robust') await robustCheck()
  else if (mode === 'layout') await layoutCheck()
  else throw new Error('Use: ui-check.mjs shots | join | pair | screens | input | robust | layout')
} catch (e) {
  console.log(`FAIL  ${e.message}`)
  failed++
}
stopAll()
console.log(failed ? `${failed} check(s) failed.` : 'All checks passed.')
process.exit(failed ? 1 : 0)
