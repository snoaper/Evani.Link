// Evani.Link window (BUILD-PLAN M10). Plain JavaScript, no build step.
//
// It talks only to the local API (link/docs/API.md):
// - inside the tray app, through the Tauri command `api` (the Rust side uses
//   link_api::Client over the named pipe or Unix socket) and the `link-event`
//   events the tray forwards from GET /v1/events;
// - in a test browser, through the loopback bridge (link-api's `ui_bridge`
//   example), with fetch() and the same /v1 paths.
'use strict'

const TAURI = window.__TAURI__ || null

// ---------------------------------------------------------------- API access

async function call(method, path, body) {
  if (TAURI) {
    const r = await TAURI.core.invoke('api', { method, path, body: body === undefined ? null : body })
    return { status: r.status, body: r.body }
  }
  const init = { method, headers: {} }
  if (body !== undefined && body !== null) {
    init.headers['content-type'] = 'application/json'
    init.body = JSON.stringify(body)
  }
  const r = await fetch(path, init)
  let json = null
  try {
    json = await r.json()
  } catch (_) {
    json = null
  }
  return { status: r.status, body: json }
}

class ApiError extends Error {
  constructor(status, body) {
    const e = body && body.error
    super((e && e.message) || 'Evani.Link did not answer. Is it running?')
    this.status = status
    this.code = (e && e.code) || 'unavailable'
  }
}

async function api(method, path, body) {
  const r = await call(method, path, body)
  if (r.status >= 200 && r.status < 300) return r.body
  throw new ApiError(r.status, r.body)
}

// ---------------------------------------------------------------- state

const state = {
  status: null,
  peers: [],
  jobs: { sent: [], running_for_others: [] },
  settings: null,
  stats: null,
  pairing: null,
  pairingMode: null, // 'offer' | 'join' | null
  macStartup: null,
  down: null, // a sentence while the agent can't be reached
  screen: 'home',
  adapters: null, // GET /v1/adapters (Settings)
  unknown: [], // fingerprints of computers that aren't paired and knocked (robustness 7)
  refusals: [], // recent link_refused sentences (robustness 9)
}

const dismissed = new Set(JSON.parse(localStorage.getItem('evani-link-dismissed') || '[]'))
function dismiss(key) {
  dismissed.add(key)
  localStorage.setItem('evani-link-dismissed', JSON.stringify([...dismissed]))
  render()
}

// ---------------------------------------------------------------- helpers

const $ = (sel) => document.querySelector(sel)

function esc(s) {
  return String(s === undefined || s === null ? '' : s).replace(
    /[&<>"']/g,
    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c],
  )
}

function gb(bytes) {
  if (bytes === null || bytes === undefined) return ''
  const g = bytes / 1e9
  return g >= 10 ? `${Math.round(g)} GB` : `${g.toFixed(1)} GB`
}

function ago(unix) {
  if (!unix) return ''
  const s = Math.max(0, Math.round(Date.now() / 1000 - unix))
  if (s < 60) return 'just now'
  if (s < 3600) return `${Math.round(s / 60)} min ago`
  if (s < 86400) return `${Math.round(s / 3600)} h ago`
  return `${Math.round(s / 86400)} days ago`
}

let toastTimer = null
function toast(text) {
  const t = $('#toast')
  t.textContent = text
  t.hidden = false
  clearTimeout(toastTimer)
  toastTimer = setTimeout(() => (t.hidden = true), 4500)
}

async function act(fn, okText) {
  try {
    const r = await fn()
    if (okText) toast(typeof okText === 'function' ? okText(r) : okText)
    return r
  } catch (e) {
    toast(e.message)
    return null
  }
}

const OS_NAMES = { windows: 'Windows', macos: 'macOS', linux: 'Linux' }

// ---------------------------------------------------------------- loading

let retryTimer = null
async function loadAll() {
  try {
    const [status, peers, jobs, settings, stats] = await Promise.all([
      api('GET', '/v1/status'),
      api('GET', '/v1/peers'),
      api('GET', '/v1/jobs'),
      api('GET', '/v1/settings'),
      api('GET', '/v1/stats/connections'),
    ])
    Object.assign(state, { status, peers: peers.peers, jobs, settings, stats, down: null, macStartup: null })
    refreshHome()
    if (state.screen !== 'home' && TAURI && status.device.os === 'macos' && typeof checkMacSetup === 'function') {
      checkMacSetup()
    }
    // The adapter list is only for Settings; an older agent may not have it.
    api('GET', '/v1/adapters')
      .then((a) => {
        state.adapters = a
        if (state.screen === 'settings') render()
      })
      .catch(() => {})
  } catch (e) {
    state.down = e.message
    state.macStartup = TAURI && macStartCodes.has(e.code) ? e.code : null
    // A moment's "busy" or a restart must not leave the window red until the
    // 30-second refresh: look again soon.
    if (!retryTimer) retryTimer = setTimeout(() => ((retryTimer = null), loadAll()), 3000)
  }
  render()
}

function upsert(list, item) {
  const i = list.findIndex((x) => x.id === item.id)
  if (i >= 0) list[i] = item
  else list.unshift(item)
}

function onEvent(ev) {
  switch (ev.type) {
    case 'connected':
      state.down = null
      loadAll()
      return
    case 'lagged':
      loadAll()
      return
    case 'status':
      state.status = ev.status
      if (typeof restoreHomeSound === 'function') restoreHomeSound()
      break
    case 'link_state':
      upsert(state.peers, ev.peer)
      if (typeof restoreHomeSound === 'function') restoreHomeSound()
      if (state.status) state.status.peers_linked = state.peers.filter((p) => p.link === 'ready').length
      break
    case 'peer_removed':
      state.peers = state.peers.filter((p) => p.id !== ev.peer_id)
      break
    case 'pairing':
      if (state.pairing && state.pairing.id === ev.pairing.id) state.pairing = ev.pairing
      else if (!state.pairing && ev.pairing.state === 'confirm_needed') {
        state.pairing = ev.pairing
        state.pairingMode = ev.pairing.role
        show('add')
      }
      break
    case 'job': {
      const j = ev.job
      upsert(j.direction === 'sent' ? state.jobs.sent : state.jobs.running_for_others, j)
      break
    }
    case 'open':
      if (state.status) state.status.open = ev.open
      break
    case 'settings':
      state.settings = ev.settings
      break
    case 'unknown_peer':
      // One card per fingerprint; a Dismiss is remembered (no card loop). The
      // card never pairs by itself.
      if (!dismissed.has(`unknown:${ev.fingerprint}`) && !state.unknown.includes(ev.fingerprint)) {
        state.unknown.push(ev.fingerprint)
      }
      break
    case 'link_refused': {
      const key = `${ev.code}:${ev.peer_id || ''}`
      state.refusals = [{ key, sentence: ev.sentence, peer: ev.peer_name || null }]
        .concat(state.refusals.filter((r) => r.key !== key))
        .slice(0, 3)
      break
    }
    case 'peripherals':
    case 'camera':
    case 'mic':
      homeUpdate(ev.type, ev[ev.type])
      return
    case 'screen_share':
    case 'screen_sources':
      // Screen sharing lives in screens.js.
      if (typeof onScreenEvent === 'function') onScreenEvent(ev)
      return
    case 'input':
    case 'clipboard':
      // Shared keyboard and mouse lives in input.js.
      if (typeof onInputEvent === 'function') onInputEvent(ev)
      return
    default:
      return // keepalive, log, update and anything new
  }
  render()
}

async function followEvents() {
  if (TAURI) {
    await TAURI.event.listen('link-event', (e) => onEvent(e.payload))
    await TAURI.event.listen('media-changed', ({payload}) => {
      refreshReceiving()
      if (payload?.message) toast(payload.message)
    })
    await TAURI.event.listen('mac-startup', ({ payload: [code, message] }) => {
      if (!macStartCodes.has(code)) return
      state.macStartup = code
      state.down = message
      render()
    })
    await TAURI.event.listen('agent-down', (e) => {
      state.down = e.payload || 'Evani.Link isn\u2019t running on this computer.'
      render()
    })
    await TAURI.event.listen('show-screen', (e) => show(e.payload))
    // A sentence from the tray menu ("Paste from…" finished or failed).
    await TAURI.event.listen('toast', (e) => toast(e.payload))
    return
  }
  // Test browser: the bridge streams the agent's JSON lines.
  for (;;) {
    try {
      const r = await fetch('/v1/events')
      if (!r.ok || !r.body) throw new Error('no stream')
      const reader = r.body.getReader()
      const dec = new TextDecoder()
      let buf = ''
      for (;;) {
        const { value, done } = await reader.read()
        if (done) break
        buf += dec.decode(value, { stream: true })
        let nl
        while ((nl = buf.indexOf('\n')) >= 0) {
          const line = buf.slice(0, nl).trim()
          buf = buf.slice(nl + 1)
          if (line) {
            try {
              onEvent(JSON.parse(line))
            } catch (_) {}
          }
        }
      }
    } catch (_) {}
    await new Promise((res) => setTimeout(res, 2000))
  }
}

// ---------------------------------------------------------------- navigation

function show(screen) {
  if (['home','screens'].includes(state.screen) && !['home','screens'].includes(screen) && typeof leaveScreens === 'function') leaveScreens()
  if (!document.getElementById('screen-' + screen)) return
  state.screen = screen
  $('#more').open = false
  $('#back-home').hidden = screen === 'home'
  document.body.classList.toggle('at-home', screen === 'home')
  document.querySelectorAll('.tabs button').forEach((b) => b.classList.toggle('on', b.dataset.screen === screen))
  document.querySelectorAll('.screen').forEach((s) => s.classList.toggle('on', s.id === `screen-${screen}`))
  if (screen !== 'home') home.panel = null
  window.scrollTo(0, 0)
  if (location.hash !== `#${screen}`) history.replaceState(null, '', `#${screen}`)
  render()
}

document.querySelectorAll('[data-screen]').forEach((b) => b.addEventListener('click', () => show(b.dataset.screen)))
document.addEventListener('click', (e) => {
  if (!$('#more').contains(e.target)) $('#more').open = false
})
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && $('#more').open) {
    $('#more').open = false
    $('#more summary').focus()
  }
})

// ---------------------------------------------------------------- top bar

function overall() {
  const s = state.status
  if (state.macStartup) return { cls: 'waiting', text: 'Mac setup' }
  if (state.down) return { cls: 'bad', text: 'Not running' }
  if (!s) return { cls: 'off', text: 'Starting…' }
  if (s.paused) return { cls: 'off', text: 'Paused' }
  const running = state.jobs.sent.concat(state.jobs.running_for_others).some((j) => j.state === 'running')
  if (running) return { cls: 'running', text: s.open.text }
  if (s.peers_total > 0 && s.peers_linked === s.peers_total) return { cls: 'linked', text: s.open.text }
  if (s.peers_total > 0) return { cls: 'waiting', text: `${s.peers_linked} of ${s.peers_total} linked · ${s.open.text}` }
  return { cls: 'off', text: s.open.text }
}

function debugOn() {
  return !!(state.settings && state.settings.log_level === 'debug')
}

function renderTop() {
  const o = overall()
  const text = debugOn() ? `${o.text} · Detailed log on` : o.text
  $('#brand-dot').className = `dot ${o.cls}`
  $('#brand-sub').textContent = text
  $('#brand-sub').title = text
  const b = $('#banner')
  if (state.macStartup) {
    b.hidden = true
  } else if (state.down) {
    b.hidden = false
    b.className = 'banner bad'
    b.textContent = state.down
  } else if (state.status && state.status.paused) {
    b.hidden = false
    b.className = 'banner'
    b.innerHTML = `Evani.Link is paused. Your computers stay paired; links and jobs wait. <button class="link" id="resume">Resume</button>`
    $('#resume').onclick = () => act(() => api('PUT', '/v1/paused', { paused: false }), (r) => r.text)
  } else {
    b.hidden = true
  }
}

// ---------------------------------------------------------------- computers

function firstRunCards() {
  const s = state.status
  if (!s) return ''
  let out = ''
  if (s.pairings_refused) {
    // Robustness 7: never dismissable; the agent refuses every computer until reset.
    out += `<div class="card warn" id="pairings-refused"><h3>Your computers can't link right now</h3>
      <p>${esc(s.pairings_refused)}</p>
      <div class="row"><button class="btn danger" id="reset-pairings">Remove all pairings</button></div></div>`
  }
  const fw = s.firewall
  if (fw && fw.fix_available && !dismissed.has('firewall')) {
    const linked = s.peers_linked > 0
    out += `<div class="card warn"><h3>${linked ? 'Check new incoming connections' : 'The firewall may block incoming connections'}</h3>
      <p>${esc(fw.text)}</p>
      ${linked ? '<p>At least one computer is linked. Keyboard and mouse permissions are separate. Check them on the receiving computer.</p>' : ''}
      <p class="muted small">Fixing it adds one rule that lets Evani.Link receive links from your own computers. Windows asks once for an administrator's Yes. Without it, this computer can still reach the others, but they may not reach it.</p>
      <div class="row"><button class="btn primary" id="fix-fw">Fix firewall</button><button class="btn" data-dismiss="firewall">Not now</button></div></div>`
  }
  if (s.premium && s.premium.state === 'preview_not_checked' && !dismissed.has('preview')) {
    out += `<div class="card note"><h3>Preview</h3>
      <p>This is a preview of Evani.Link. Evani Premium isn't checked yet, so every feature is on. When Premium checks start, you'll see it here first.</p>
      <div class="row"><button class="btn" data-dismiss="preview">OK</button></div></div>`
  }
  if (s.jobs_refused) {
    out += `<div class="card warn"><h3>This computer won't run jobs for others</h3><p>${esc(s.jobs_refused)}</p></div>`
  }
  for (const fp of state.unknown) {
    if (dismissed.has(`unknown:${fp}`)) continue
    out += `<div class="card note unknown-peer" data-fp="${esc(fp)}"><h3>A computer that isn't paired tried to connect</h3>
      <p>Fingerprint <span class="fingerprint">${esc(fp)}</span>. If it is yours, add it with Add a computer. Otherwise you can ignore this.</p>
      <div class="row"><button class="btn" data-dismiss="unknown:${esc(fp)}">Dismiss</button></div></div>`
  }
  for (const r of state.refusals) {
    if (dismissed.has(`refused:${r.key}`)) continue
    out += `<div class="card warn link-refused"><h3>${r.peer ? `${esc(r.peer)} couldn't link` : 'A link was refused'}</h3>
      <p>${esc(r.sentence)}</p>
      <div class="row"><button class="btn" data-dismiss="refused:${esc(r.key)}">OK</button></div></div>`
  }
  return out
}

// "Trying again in N s" (robustness 2): counts down from the agent's
// next_attempt_at itself, not from a message per second.
function retryText(next) {
  const secs = Math.max(0, Math.ceil((Number(next) - Date.now()) / 1000))
  return secs > 0 ? `Trying again in ${secs} s` : 'Trying again now…'
}

setInterval(() => {
  document.querySelectorAll('[data-next]').forEach((el) => {
    const t = retryText(el.dataset.next)
    if (el.textContent !== t) el.textContent = t
  })
}, 250)

function peerCard(p) {
  const path = p.path || {}
  const waiting = path.kind === 'waiting_for_direct'
  const asleep = path.kind === 'asleep_offline'
  const dotCls = p.link === 'ready' ? 'linked' : asleep ? 'off' : 'waiting'
  let detail = ''
  if (waiting || asleep) {
    detail += `<p>${esc(path.reason_text || '')}</p>`
    if (p.link === 'asleep') detail += `<p class="muted small retry">Asleep or off</p>`
    else if (p.next_attempt_at) detail += `<p class="muted small retry" data-next="${esc(p.next_attempt_at)}">${esc(retryText(p.next_attempt_at))}</p>`
    else if (p.link === 'reconnecting' || p.link === 'connecting') detail += `<p class="muted small retry">Trying again…</p>`
    if (path.what_to_try && path.what_to_try.length) {
      detail += `<p class="muted small">What to try:</p><ul class="try">${path.what_to_try.map((t) => `<li>${esc(t)}</li>`).join('')}</ul>`
    }
  }
  const res = p.resources ? `<dt>Resources</dt><dd>${esc(p.resources.text)}</dd>` : ''
  return `<div class="card">
    <div class="between">
      <div class="peer-head"><span class="dot ${dotCls}" aria-hidden="true"></span><h3 title="${esc(p.name)}">${esc(p.name)}</h3></div>
      <button class="btn danger" data-remove="${esc(p.id)}" data-name="${esc(p.name)}">Remove</button>
    </div>
    <dl class="facts">
      <dt>Link</dt><dd>${p.link_text === path.text ? esc(path.text) : `${esc(p.link_text)} · ${esc(path.text)}`}</dd>
      <dt>Signalling</dt><dd title="${esc(p.signalling && p.signalling.explanation)}">${esc(p.signalling && p.signalling.text)}</dd>
      <dt>Jobs</dt><dd>${esc(p.open && p.open.text)}</dd>
      <dt>Version</dt><dd>${esc(p.version || 'Not known yet')}</dd>
      <dt>System</dt><dd>${esc(OS_NAMES[p.os] || p.os)}</dd>
      <dt>Fingerprint</dt><dd class="fingerprint">${esc(p.fingerprint)}</dd>
      ${res}
      ${p.last_seen_unix && p.link !== 'ready' ? `<dt>Last seen</dt><dd>${esc(ago(p.last_seen_unix))}</dd>` : ''}
    </dl>
    ${detail}
  </div>`
}

function renderComputers() {
  const el = $('#screen-computers')
  const s = state.status
  if (!s) {
    el.innerHTML = `<div class="empty">${esc(state.down || 'Starting…')}</div>`
    return
  }
  const me = s.device
  const open = s.open
  el.innerHTML = `
    ${typeof macSetupCard === 'function' ? macSetupCard() : ''}
    ${firstRunCards()}
    <div class="card">
      <div class="between">
        <div class="grow">
          <h3>This computer: ${esc(me.name)}</h3>
          <p class="muted small">Fingerprint <span class="fingerprint">${esc(me.fingerprint)}</span> · Evani.Link ${esc(s.agent_version)}</p>
        </div>
        <label class="switch"><input type="checkbox" id="open-switch" ${open.open ? 'checked' : ''} aria-label="Open to jobs"><span>${esc(open.text)}</span></label>
      </div>
      <p class="muted small">${esc(s.premium.text)} · ${esc(s.firewall.text)}</p>
    </div>
    <h2>My computers</h2>
    ${
      state.peers.length
        ? `<div class="grid">${state.peers.map(peerCard).join('')}</div>`
        : `<div class="card empty"><p>No computers yet.</p><p><button class="btn primary" id="go-add">Add my other computer</button></p></div>`
    }`
  const setup = $('#mac-setup')
  if (setup) setup.onclick = () => { show('input'); loadInput() }
  const sw = $('#open-switch')
  sw.onchange = () =>
    act(
      () => api('PUT', '/v1/open', { open: sw.checked }),
      (r) => r.text,
    ).then((r) => {
      if (!r) sw.checked = !sw.checked
      else state.status.open = r
      render()
    })
  const fix = $('#fix-fw')
  if (fix) fix.onclick = fixFirewall
  const reset = $('#reset-pairings')
  if (reset)
    reset.onclick = async () => {
      if (!confirm('Remove all pairings? Then pair your computers again with a new code.')) return
      const r = await act(() => api('DELETE', '/v1/peers'), (r) => r.text)
      if (r) {
        state.peers = []
        if (state.status) state.status.pairings_refused = null
        render()
      }
    }
  el.querySelectorAll('[data-dismiss]').forEach((b) => (b.onclick = () => dismiss(b.dataset.dismiss)))
  const go = $('#go-add')
  if (go) go.onclick = () => show('add')
  el.querySelectorAll('[data-remove]').forEach((b) => {
    b.onclick = async () => {
      const name = b.dataset.name
      if (!confirm(`Remove ${name}? The two computers won't link any more until you pair them again.`)) return
      const r = await act(() => api('DELETE', `/v1/peers/${b.dataset.remove}`), (r) => r.text)
      if (r) {
        state.peers = state.peers.filter((p) => p.id !== b.dataset.remove)
        render()
      }
    }
  })
}

async function fixFirewall() {
  if (!TAURI) {
    toast('Fix firewall runs the firewall helper from the tray app.')
    return
  }
  try {
    const text = await TAURI.core.invoke('fix_firewall')
    toast(text)
    loadAll()
  } catch (e) {
    toast(String(e))
  }
}

// ---------------------------------------------------------------- pairing

let pairingPoll = null

function pairingActive(p) {
  return p && !['paired', 'failed', 'cancelled', 'expired'].includes(p.state)
}

function followPairing() {
  clearInterval(pairingPoll)
  pairingPoll = setInterval(async () => {
    const p = state.pairing
    if (!pairingActive(p)) {
      clearInterval(pairingPoll)
      return
    }
    try {
      state.pairing = await api('GET', `/v1/pairing/${p.id}`)
      if (state.pairing.state === 'paired') {
        const peers = await api('GET', '/v1/peers')
        state.peers = peers.peers
      }
    } catch (_) {}
    render()
  }, 1000)
}

async function startOffer() {
  const r = await act(() => api('POST', '/v1/pairing/offer'))
  if (!r) return
  state.pairing = r
  state.pairingMode = 'offer'
  followPairing()
  render()
}

async function startJoin(code, ticket) {
  const r = await act(() => api('POST', '/v1/pairing/join', { code, ticket: ticket || null }))
  if (!r) return
  state.pairing = r
  state.pairingMode = 'join'
  followPairing()
  render()
}

function countdown(unix) {
  const s = Math.max(0, Math.round(unix - Date.now() / 1000))
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`
}

// Reads a code the way a person types it: any case, spaces or dashes between
// the parts, stray spaces at the ends ("62 Kettle  fox" -> "62-kettle-fox").
function normaliseCode(text) {
  return String(text || '').trim().toLowerCase().split(/[\s\-_.]+/).filter(Boolean).join('-')
}

// Paint a screen's HTML only when what it shows has changed. Every agent event
// calls render(); rebuilding the Join form each time wiped what was being typed.
function paint(el, sig, html) {
  if (el.dataset.sig === sig && el.firstElementChild) return false
  el.dataset.sig = sig
  el.innerHTML = html
  return true
}

function renderAdd() {
  const el = $('#screen-add')
  const p = state.pairing
  if (!state.pairingMode) {
    if (
      !paint(
        el,
        'choices',
        `
      <h1>Add a computer</h1>
      <p class="muted">Pair once, and your two computers find each other by themselves from then on.</p>
      <div class="choices">
        <button class="card choice" id="choose-offer"><h3>Add my other computer</h3>
          <p class="muted">Shows a short code. Type it on your other computer.</p></button>
        <button class="card choice" id="choose-join"><h3>Join my other computer</h3>
          <p class="muted">Type the code your other computer shows.</p></button>
      </div>`,
      )
    )
      return
    $('#choose-offer').onclick = startOffer
    $('#choose-join').onclick = () => {
      state.pairingMode = 'join'
      render()
    }
    return
  }
  if (state.pairingMode === 'join' && !p) {
    const fresh = paint(
      el,
      'join',
      `
      <h1>Join my other computer</h1>
      <div class="card">
        <div class="field"><label for="join-code">The code on your other computer</label>
          <input type="text" id="join-code" placeholder="4-amber-kite" autocomplete="off" autocapitalize="off" spellcheck="false"></div>
        <details><summary>The other computer is on a different network</summary>
          <div class="field"><label for="join-ticket">Ticket</label>
            <span class="hint">Copy the ticket shown under the code on your other computer and paste it here. Not needed on the same network.</span>
            <textarea class="ticket" id="join-ticket" spellcheck="false"></textarea></div>
        </details>
        <div class="row"><button class="btn primary" id="join-go">Join</button><button class="btn" id="join-back">Back</button></div>
      </div>`,
    )
    if (!fresh) return // keep what the person has typed or pasted so far
    $('#join-go').onclick = () => {
      const code = normaliseCode($('#join-code').value)
      if (!code) return toast('Type the code first.')
      startJoin(code, $('#join-ticket').value.trim())
    }
    // Not `onkeydown = (e) => e.key === 'Enter' && …`: an on… handler that returns
    // false cancels the key, so every key but Enter (and Ctrl+V) was swallowed.
    $('#join-code').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') $('#join-go').click()
    })
    $('#join-back').onclick = resetPairing
    if (state.screen === 'add') $('#join-code').focus()
    return
  }
  if (!p) {
    paint(el, 'starting', `<div class="empty">Starting…</div>`)
    return
  }
  let body = ''
  if (p.state === 'confirm_needed' && p.peer) {
    body = `<div class="card note">
      <h2 style="margin-top:0">${esc(p.question || `Pair with ${p.peer.name}?`)}</h2>
      <dl class="facts"><dt>Name</dt><dd>${esc(p.peer.name)}</dd>
        <dt>System</dt><dd>${esc(OS_NAMES[p.peer.os] || p.peer.os)}</dd>
        <dt>Fingerprint</dt><dd class="fingerprint">${esc(p.peer.fingerprint)}</dd></dl>
      <p class="muted small">Check that the same fingerprint shows on your other computer, then choose Pair on both.</p>
      <div class="row"><button class="btn primary" id="pair-yes">Pair</button><button class="btn" id="pair-no">Don't pair</button></div>
    </div>`
  } else if (p.state === 'paired') {
    body = `<div class="card note"><h2 style="margin-top:0">Paired${p.peer ? ` with ${esc(p.peer.name)}` : ''}</h2>
      <p>${esc(p.text)}</p><div class="row"><button class="btn primary" id="pair-done">Choose what to share</button></div></div>`
  } else if (['failed', 'cancelled', 'expired'].includes(p.state)) {
    body = `<div class="card bad"><h2 style="margin-top:0">Not paired</h2>
      <p>${esc((p.error && p.error.message) || p.text)}</p>
      <div class="row"><button class="btn primary" id="pair-again">Start again</button></div></div>`
  } else if (p.role === 'offer' && p.code) {
    body = `<div class="card">
      <p>${esc(p.text)}</p>
      <div class="code" id="pair-code">${esc(p.code)}</div>
      <p class="muted small">The code works once, for <span id="pair-left">${countdown(p.expires_unix)}</span> more.</p>
      <h3 style="margin-top:16px">On a different network?</h3>
      <div class="row" style="align-items:flex-start">
        <div class="qr" id="pair-qr">${p.ticket ? QR.svg(p.ticket) : ''}</div>
        <div class="grow">
          <p class="muted small">Then the other computer needs this ticket as well as the code. Scan it, or copy it and send it to yourself.</p>
          <textarea class="ticket" id="pair-ticket" readonly>${esc(p.ticket || '')}</textarea>
          <div class="row"><button class="btn" id="copy-ticket">Copy ticket</button></div>
        </div>
      </div>
      <div class="row" style="margin-top:12px"><button class="btn" id="pair-cancel">Cancel</button></div>
    </div>`
  } else {
    body = `<div class="card"><p>${esc(p.text)}</p><div class="row"><button class="btn" id="pair-cancel">Cancel</button></div></div>`
  }
  // Same words as last time: leave the screen alone (keeps a selected ticket selected).
  if (!paint(el, 'pairing:' + JSON.stringify(p), `<h1>${p.role === 'offer' ? 'Add my other computer' : 'Join my other computer'}</h1>${body}`)) return
  const on = (id, fn) => {
    const b = document.getElementById(id)
    if (b) b.onclick = fn
  }
  on('pair-yes', async () => {
    const r = await act(() => api('POST', `/v1/pairing/${p.id}/confirm`))
    if (r) {
      state.pairing = r
      followPairing()
      render()
    }
  })
  on('pair-no', async () => {
    await act(() => api('DELETE', `/v1/pairing/${p.id}`))
    resetPairing()
  })
  on('pair-cancel', async () => {
    await act(() => api('DELETE', `/v1/pairing/${p.id}`))
    resetPairing()
  })
  on('pair-done', () => {
    const selected = state.pairing?.peer?.id
    resetPairing()
    if (selected) home.peer = selected
    show('home')
    loadAll()
  })
  on('pair-again', resetPairing)
  on('copy-ticket', () => copyText(p.ticket || '', 'The ticket was copied.'))
}

function resetPairing() {
  clearInterval(pairingPoll)
  state.pairing = null
  state.pairingMode = null
  render()
}

async function copyText(text, done) {
  try {
    await navigator.clipboard.writeText(text)
    toast(done)
  } catch (_) {
    const t = document.createElement('textarea')
    t.value = text
    document.body.appendChild(t)
    t.select()
    document.execCommand('copy')
    t.remove()
    toast(done)
  }
}

setInterval(() => {
  const left = document.getElementById('pair-left')
  if (left && state.pairing) left.textContent = countdown(state.pairing.expires_unix)
}, 1000)

// ---------------------------------------------------------------- jobs

function jobCard(j) {
  const bad = ['declined', 'failed', 'cancelled'].includes(j.state)
  const pct = j.progress_permille === null || j.progress_permille === undefined ? null : j.progress_permille / 10
  const why = j.declined || j.failed
  const parts = (j.parts || [])
    .map((x) => `<li>${esc(x.peer.name)}: ${x.parts_done} of ${x.parts_total} parts</li>`)
    .join('')
  return `<div class="card job">
    <div class="between"><h3 class="ellipsis" title="${esc(j.title)}">${esc(j.title)}</h3>
      <span class="muted small">${esc(ago(j.updated_unix))}</span></div>
    <div class="state ${j.state === 'done' ? 'done' : bad ? 'bad' : ''}">${esc(j.state_text)}</div>
    ${pct !== null && !bad && j.state !== 'done' ? `<div class="bar" role="progressbar" aria-valuenow="${pct}"><span style="width:${pct}%"></span></div>` : ''}
    ${j.note ? `<p class="muted small">${esc(j.note)}</p>` : ''}
    ${why ? `<p>${esc(why.message)}</p>` : ''}
    ${j.cancelled ? `<p class="muted small">${esc(j.cancelled.reason)}</p>` : ''}
    ${parts ? `<ul class="try">${parts}</ul>` : ''}
    ${j.relayed ? `<p class="muted small">Relayed (your relay)</p>` : ''}
    ${j.result_folder ? `<p class="small">Result: <span class="fingerprint">${esc(j.result_folder)}</span></p>` : ''}
    <div class="row">
      ${j.can_cancel ? `<button class="btn" data-cancel="${esc(j.id)}">Cancel</button>` : ''}
      ${j.can_retry ? `<button class="btn" data-retry="${esc(j.id)}">Try again</button>` : ''}
      ${j.result_folder && TAURI ? `<button class="btn" data-open="${esc(j.result_folder)}">Open the result</button>` : ''}
    </div>
  </div>`
}

function renderJobs() {
  const el = $('#screen-jobs')
  const linked = state.peers.filter((p) => p.link === 'ready')
  const sent = state.jobs.sent || []
  const ran = state.jobs.running_for_others || []
  el.innerHTML = `
    <h1>Jobs</h1>
    <div class="card">
      <h3>Send a test job</h3>
      ${
        linked.length
          ? `<div class="inline">
              <select id="job-peer" aria-label="Computer">${linked.map((p) => `<option value="${esc(p.id)}">${esc(p.name)}</option>`).join('')}</select>
              <select id="job-kind" aria-label="Test">
                <option value="sleep">Run for 60 seconds</option>
                <option value="gpu">Check its graphics card</option>
                <option value="hash">Send a folder and check it arrived</option>
              </select>
              <button class="btn primary" id="job-send">Send</button>
            </div>
            <div class="field" id="job-folder-field" hidden><label for="job-folder">Folder on this computer</label>
              <input type="text" id="job-folder" placeholder="C:\\Users\\me\\Videos\\test" spellcheck="false"></div>`
          : `<p class="muted">Jobs can go to a computer once it is linked.</p>`
      }
    </div>
    <h2>Jobs I sent</h2>
    ${sent.length ? `<div class="grid">${sent.map(jobCard).join('')}</div>` : `<div class="card empty">No jobs sent yet.</div>`}
    <h2>Jobs I am running for my other computers</h2>
    ${ran.length ? `<div class="grid">${ran.map(jobCard).join('')}</div>` : `<div class="card empty">None right now.</div>`}`
  const kind = $('#job-kind')
  if (kind) {
    kind.onchange = () => ($('#job-folder-field').hidden = kind.value !== 'hash')
    $('#job-send').onclick = sendTestJob
  }
  el.querySelectorAll('[data-cancel]').forEach(
    (b) => (b.onclick = () => act(() => api('POST', `/v1/jobs/${b.dataset.cancel}/cancel`), 'Cancelled.').then(loadAll)),
  )
  el.querySelectorAll('[data-retry]').forEach(
    (b) => (b.onclick = () => act(() => api('POST', `/v1/jobs/${b.dataset.retry}/retry`), 'Sent again.').then(loadAll)),
  )
  el.querySelectorAll('[data-open]').forEach(
    (b) => (b.onclick = () => TAURI.core.invoke('open_folder', { path: b.dataset.open }).catch((e) => toast(String(e)))),
  )
}

async function sendTestJob() {
  const run_on = $('#job-peer').value
  const kind = $('#job-kind').value
  let job
  if (kind === 'sleep') {
    job = { job_type: 'selftest.sleep', title: 'Test job: run for 60 seconds', params: [{ name: 'secs', value: { int: 60 } }], inputs: [], run_on }
  } else if (kind === 'gpu') {
    job = { job_type: 'selftest.gpu-info', title: 'Test job: check the graphics card', params: [], inputs: [], run_on }
  } else {
    const folder = $('#job-folder').value.trim()
    if (!folder) return toast('Type the folder to send first.')
    job = { job_type: 'selftest.hash', title: 'Test job: send a folder and check it', params: [], inputs: [folder], run_on }
  }
  const r = await act(() => api('POST', '/v1/jobs', job), (j) => j.state_text)
  if (r) {
    upsert(state.jobs.sent, r)
    render()
  }
}

// ---------------------------------------------------------------- settings

function connectionScope(s) {
  if (s.link_scope === 'local') {
    return '<p class="small"><strong>Same network only.</strong> Internet linking, introductions and relays are off.</p>'
  }
  if (s.link_scope === 'internet') {
    return `<p class="small"><strong>Over the internet is on.</strong> Even direct connections can cross the internet.</p>
      <button class="btn" id="s-local-only">Use same network only</button>
      <p class="hint">This reconnects Link and disconnects computers outside this network.</p>`
  }
  return '<p class="small">Network setting unavailable. Check that Evani.Link is up to date.</p>'
}

async function restrictToLocalNetwork() {
  const r = await act(() => api('PUT', '/v1/settings', { link_scope: 'local' }))
  if (!r) return
  state.settings = r
  if (state.screen==='settings') renderSettings()
  else render()
  toast(r.link_scope === 'local' ? 'Same network only. Link is reconnecting.' : 'Check the network setting again.')
}

function pairedReleaseRows(peers) {
  return peers.map(({peer, version, text, update}) => {
    const build = update && version ? ' · ' + esc(version) : ''
    const allowed = ['ready', 'failed'].includes(update)
    return `<div class="row"><div><strong>${esc(peer.name)}${build}</strong>
      <div class="hint" role="status">${esc(text)}</div></div>
      ${allowed ? `<button class="btn" data-update-peer="${esc(peer.id)}">Update ${esc(peer.name)}</button>` : ''}</div>`
  }).join('') || '<span class="hint">No paired computers.</span>'
}

function settingsIcon(key) {
  const paths = {
    connections: '<path d="M9 15l6-6m-2 -3 2-2a4.25 4.25 0 0 1 6 6l-4 4a4.3 4.3 0 0 1-6 0m2-4a4.3 4.3 0 0 0-6 0l-4 4a4.25 4.25 0 0 0 6 6l2-2"/>',
    updates: '<path d="M3 10a9 9 0 0 1 15-5l2 2m.5-5v5h-5M21 14a9 9 0 0 1-15 5l-2-2m-.5 5v-5h5"/>',
    jobs: '<rect x="5" y="5" width="14" height="14" rx="3"/><rect x="9" y="9" width="6" height="6" rx="1"/><path d="M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3"/>',
    storage: '<path d="M3 14l2-9h14l2 9"/><rect x="3" y="13" width="18" height="7" rx="2"/><path d="M7 16.5h.2M11 16.5h.2"/>',
  }
  return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${paths[key]}</svg>`
}

function jobSummary(open) {
  return !open.open ? 'Off' : open.conditions?.ask_each_job ? 'Ask for each job' : 'On'
}

function storageSummary(settings) {
  const cap = settings.cache_cap_bytes
  return cap ? Math.round(cap / 1e9) + ' GB cache limit' : 'Cache and speed limits'
}

function renderSettings() {
  const el = $('#screen-settings')
  const s = state.settings
  const st = state.status
  if (!s || !st) {
    el.innerHTML = `<div class="empty">${esc(state.down || 'Loading…')}</div>`
    return
  }
  const c = st.open.conditions || {}
  const hours = c.hours || null
  const servers = (s.introductions && s.introductions.servers) || []
  const expanded = new Set([...(el.querySelectorAll?.('details[open]') || [])].map(item => item.id))
  const section = (key, title, status, content) => `
    <details class="settings-group" id="settings-${key}" ${expanded.has('settings-'+key)?'open':''}>
      <summary>
        <span class="settings-icon">${settingsIcon(key)}</span>
        <span class="settings-title">${title}</span>
        <span class="settings-status" id="${key}-summary">${esc(status)}</span>
        <svg class="settings-chevron" viewBox="0 0 16 16" aria-hidden="true"><path d="M3 6l5 5 5-5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>
      </summary>
      <div class="settings-body">${content}</div>
    </details>`

  const scope = s.link_scope==='local' ? 'Same network only' : s.link_scope==='internet' ? 'Internet enabled' : 'Unavailable'
  const internet = s.link_scope==='internet'
  const connect = `
    ${connectionScope(s)}
    <div class="field"><label for="s-adapter">Network adapter</label>
      <select id="s-adapter">${adapterOptions(s.bind_adapter)}</select>
      <span class="hint">Only change this if a VPN or virtual network interferes. Restart Link to apply.</span></div>
    <div class="row"><button class="btn" id="save-adapter">Save adapter</button></div>
    ${internet ? `<details id="settings-internet" ${expanded.has('settings-internet')?'open':''}>
      <summary>Relays and discovery</summary>
      <label class="check"><input type="checkbox" id="s-direct" ${s.direct_only ? 'checked' : ''}><span>Direct connections only
        <span class="hint">Keep files and jobs off relays. A direct connection can still cross the internet.</span></span></label>
      <div class="field" id="relay-field" ${s.direct_only ? 'hidden' : ''}><label for="s-relay">Your own relay</label>
        <input type="url" id="s-relay" value="${esc(s.own_relay_url || '')}" placeholder="https://relay.example.net"></div>
      <label class="check"><input type="checkbox" id="s-never" ${s.never_use_signalling ? 'checked' : ''}><span>Never use the signalling service
        <span class="hint">Find computers on the local network or at a known address.</span></span></label>
      <div class="field"><label for="s-intro">Introductions server</label>
        <select id="s-intro"><option value="built_in" ${s.introductions?.choice === 'built_in' ? 'selected' : ''}>Built in (recommended)</option>
          <option value="own" ${s.introductions?.choice === 'own' ? 'selected' : ''}>My own servers</option></select>
        <textarea class="input ticket" id="s-servers" ${s.introductions?.choice === 'own' ? '' : 'hidden'} placeholder="One server URL per line">${esc(servers.join('\n'))}</textarea></div>
      <div class="row"><button class="btn primary" id="save-conn">Save connections</button></div>
    </details>` : ''}`

  const updates = `
    <label class="check"><input type="checkbox" id="s-auto-release" disabled><span>Download signed updates automatically
      <span class="hint">Downloads install when you quit Link. Approved computers on the home network can also request an update.</span></span></label>
    <label class="check"><input type="checkbox" id="s-restart-release" disabled><span>Install and reopen Link when idle
      <span class="hint">Your pairings and saved settings stay in place.${st.device?.os==='macos'?' macOS may ask for permission again.':''}</span></span></label>
    <div class="row"><button class="btn" id="s-check-release">Check for updates</button>
      <button class="btn" id="s-install-release">Update and reopen</button></div>
    <p id="s-release-note" class="hint" role="status"></p>
    <h3>Paired computers</h3>
    <label class="check"><input type="checkbox" id="s-ask-update" ${s.ask_before_peer_update ? 'checked' : ''}><span>Ask before another computer updates this one</span></label>
    <div class="row"><button class="btn" id="s-check-peers">Check paired computers</button>
      <button class="btn primary" id="save-update-policy" hidden>Save preference</button></div>
    <div id="s-peer-releases" aria-live="polite"></div>`

  const jobs = `
    <label class="check"><input type="checkbox" id="o-open" ${st.open.open ? 'checked' : ''}><span>Let paired computers run jobs here</span></label>
    <label class="check"><input type="checkbox" id="o-ask" ${c.ask_each_job ? 'checked' : ''}><span>Ask me before each job</span></label>
    <label class="check"><input type="checkbox" id="o-mains" ${c.mains_only ? 'checked' : ''}><span>Only when plugged in</span></label>
    <label class="check"><input type="checkbox" id="s-awake" ${s.keep_awake_for_jobs ? 'checked' : ''}><span>Stay awake during jobs when plugged in</span></label>
    <details id="settings-limits" ${expanded.has('settings-limits')?'open':''}>
      <summary>Schedule and resource limits</summary>
      <div class="inline field"><label for="o-idle">Wait until idle for</label>
        <input type="number" id="o-idle" min="0" max="1440" value="${c.idle_minutes ?? ''}" placeholder="Any"> minutes</div>
      <div class="inline field"><label for="o-start">Run between</label>
        <input type="number" id="o-start" min="0" max="23" value="${hours ? hours.start : ''}" placeholder="Any" aria-label="From hour"> and
        <input type="number" id="o-end" min="0" max="23" value="${hours ? hours.end : ''}" placeholder="Any" aria-label="To hour"> <span class="hint">24-hour clock</span></div>
      <div class="settings-limits">
        <label>Processor (%)<input type="number" id="o-cpu" min="1" max="100" value="${c.max_cpu_percent ?? ''}"></label>
        <label>Graphics (%)<input type="number" id="o-gpu" min="1" max="100" value="${c.max_gpu_percent ?? ''}"></label>
        <label>Memory (%)<input type="number" id="o-ram" min="1" max="100" value="${c.max_ram_percent ?? ''}"></label>
        <label>Disk (GB)<input type="number" id="o-disk" min="0" value="${c.max_disk_bytes ? Math.round(c.max_disk_bytes / 1e9) : ''}" placeholder="Any"></label>
      </div>
    </details>
    <div class="row"><button class="btn primary" id="save-open">Save job settings</button></div>`

  const storage = `
    <div class="inline field"><label for="s-keep">Keep uncollected results for</label>
      <input type="number" id="s-keep" min="1" max="365" value="${s.retention_days}"> days</div>
    <div class="inline field"><label for="s-cache">Cache limit</label>
      <input type="number" id="s-cache" min="0" value="${Math.round(s.cache_cap_bytes / 1e9)}"> GB
      <button class="btn" id="clear-cache">Clear cache</button></div>
    <div class="inline field"><label for="s-speed">Transfer speed limit</label>
      <input type="number" id="s-speed" min="0" value="${s.speed_limit_bytes_per_sec ? Math.round(s.speed_limit_bytes_per_sec / 1e6) : ''}" placeholder="None"> MB/s</div>
    <div class="row"><button class="btn primary" id="save-more">Save limits</button></div>`

  el.innerHTML = `
    <h1>Settings</h1>
    <div class="settings-list">
      ${section('connections','Connections',scope,connect)}
      ${section('updates','Updates','',updates)}
      ${section('jobs','Background jobs',jobSummary(st.open),jobs)}
      ${section('storage','Storage &amp; transfers',storageSummary(s),storage)}
    </div>
    ${keychainCard()}`
  if (typeof TAURI !== 'undefined' && TAURI?.core) {
    const auto = $('#s-auto-release'), check = $('#s-check-release'), note = $('#s-release-note')
    const restart = $('#s-restart-release'), install = $('#s-install-release')
    const update = async action => {
      auto.disabled = check.disabled = restart.disabled = install.disabled = true
      note.textContent = action === 'status' ? '' : 'Checking…'
      try {
        const result = await TAURI.core.invoke('release_updates', {action})
        auto.checked = result.automatic
        restart.checked = result.restart
        if (!note.isConnected) return
        $('#updates-summary').textContent = !result.automatic ? 'Manual' : result.restart ? 'Automatic when idle' : 'Install on quit'
        note.textContent = result.message
      } catch (e) {
        note.textContent = e.message || String(e)
        if (action === 'enable' || action === 'disable') auto.checked = !auto.checked
        if (action === 'restart-on' || action === 'restart-off') restart.checked = !restart.checked
      } finally {
        auto.disabled = check.disabled = install.disabled = false
        restart.disabled = !auto.checked
      }
    }
    auto.onchange = () => update(auto.checked ? 'enable' : 'disable')
    restart.onchange = () => update(restart.checked ? 'restart-on' : 'restart-off')
    install.onclick = () => update('install')
    check.onclick = () => update('check')
    update('status')
    const refresh = $('#s-check-peers'), rows = $('#s-peer-releases')
    refresh.onclick = async () => {
      refresh.disabled = true
      rows.textContent = 'Checking running builds…'
      try {
        const result = await api('POST', '/v1/updates/check')
        rows.innerHTML = pairedReleaseRows(result.peers)
        for (const button of rows.querySelectorAll('[data-update-peer]')) {
          button.onclick = async () => {
            button.disabled = true
            const message = button.parentElement.querySelector('[role=status]')
            try {
              const answer = await api('POST', '/v1/peers/' + encodeURIComponent(button.dataset.updatePeer) + '/update')
              message.textContent = answer.text
            } catch (e) {
              message.textContent = e.message || String(e)
            }
          }
        }
      } catch (e) {
        rows.textContent = e.message || String(e)
      } finally { refresh.disabled = false }
    }
  }
  const single = el.querySelector('[data-keys="combine"]')
  if (single) single.onclick = () => keychainAction('combine')
  const changed = input => input.type==='checkbox' ? input.checked !== input.defaultChecked : input.value !== input.defaultValue
  const markSaved = input => {
    if (input.type==='checkbox') input.defaultChecked = input.checked
    else input.defaultValue = input.value
  }
  const num = (id) => {
    const v = $(id).value.trim()
    return v === '' ? null : Number(v)
  }
  const localOnly = $('#s-local-only')
  if (localOnly) localOnly.onclick = restrictToLocalNetwork
  if (internet) {
    $('#s-direct').onchange = () => ($('#relay-field').hidden = $('#s-direct').checked)
    $('#s-intro').onchange = () => ($('#s-servers').hidden = $('#s-intro').value !== 'own')
  }
  const ask = $('#s-ask-update')
  const savePolicy = $('#save-update-policy')
  ask.onchange = () => { savePolicy.hidden = ask.checked === !!state.settings.ask_before_peer_update }
  savePolicy.onclick = async () => {
    const r = await act(() => api('PUT', '/v1/settings', {ask_before_peer_update:ask.checked}), 'Saved.')
    if (r) {
      state.settings = r
      savePolicy.hidden = true
    }
  }
  $('#save-open').onclick = async () => {
    const start = num('#o-start')
    const end = num('#o-end')
    const disk = num('#o-disk')
    const conditions = {
      mains_only: $('#o-mains').checked,
      idle_minutes: num('#o-idle') || null,
      hours: start !== null && end !== null ? { start, end } : null,
      max_cpu_percent: num('#o-cpu') ?? 100,
      max_gpu_percent: num('#o-gpu') ?? 100,
      max_ram_percent: num('#o-ram') ?? 100,
      max_disk_bytes: changed($('#o-disk')) ? (disk ? disk * 1e9 : null) : state.status.open.conditions?.max_disk_bytes ?? null,
      ask_each_job: $('#o-ask').checked,
    }
    // Keep power changes separate from permissions and limits.
    const awake = $('#s-awake').checked
    if (awake !== !!state.settings.keep_awake_for_jobs) {
      const r = await act(() => api('PUT', '/v1/settings', {keep_awake_for_jobs:awake}), 'Saved.')
      if (!r) return
      state.settings = r
    }
    const jobFields = el.querySelectorAll('input[id^="o-"]')
    if (![...jobFields].some(changed)) return
    const r = await act(() => api('PUT', '/v1/open', { open: $('#o-open').checked, conditions }), (r) => `Saved. ${r.text}.`)
    if (r) {
      state.status.open = r
      $('#jobs-summary').textContent = jobSummary(r)
      jobFields.forEach(markSaved)
    }
  }
  if (internet) $('#save-conn').onclick = async () => {
    const own = $('#s-intro').value === 'own'
    const patch = {
      direct_only: $('#s-direct').checked,
      never_use_signalling: $('#s-never').checked,
      introductions: {
        choice: own ? 'own' : 'built_in',
        servers: own ? $('#s-servers').value.split(/\s+/).filter(Boolean) : [],
      },
      own_relay_url: $('#s-relay').value.trim(),
    }
    const r = await act(() => api('PUT', '/v1/settings', patch), 'Saved.')
    if (r) {
      state.settings = r
      render()
    }
  }
  $('#save-more').onclick = async () => {
    const patch = {}
    if (changed($('#s-keep'))) patch.retention_days = num('#s-keep') || 7
    if (changed($('#s-cache'))) patch.cache_cap_bytes = (num('#s-cache') || 0) * 1e9
    if (changed($('#s-speed'))) patch.speed_limit_bytes_per_sec = (num('#s-speed') || 0) * 1e6
    if (!Object.keys(patch).length) return
    const r = await act(() => api('PUT', '/v1/settings', patch), 'Saved.')
    if (r) {
      state.settings = r
      $('#storage-summary').textContent = storageSummary(r)
      for (const id of ['s-keep','s-cache','s-speed']) markSaved($('#'+id))
    }
  }
  $('#clear-cache').onclick = () => act(() => api('POST', '/v1/cache/clear'), (r) => r.text)
  $('#save-adapter').onclick = async () => {
    const r = await act(() => api('PUT', '/v1/settings', { bind_adapter: $('#s-adapter').value }), 'Saved. It takes effect the next time Evani.Link starts.')
    if (r) {
      state.settings = r
      render()
    }
  }
}

function adapterOptions(chosen) {
  const list = (state.adapters && state.adapters.adapters) || []
  const opts = [`<option value="" ${chosen ? '' : 'selected'}>Any (recommended)</option>`]
  for (const a of list) {
    opts.push(`<option value="${esc(a.name)}" ${chosen === a.name ? 'selected' : ''}>${esc(a.name)} (${esc(a.kind_text)})</option>`)
  }
  if (chosen && !list.some((a) => a.name === chosen)) {
    opts.push(`<option value="${esc(chosen)}" selected>${esc(chosen)} (not connected now)</option>`)
  }
  return opts.join('')
}

// ---------------------------------------------------------------- about

let licences = null

// The generated third-party notices (scripts/make-licences.mjs copies them from
// link/notices and THIRD-PARTY-NOTICES.md into ui/notices/). Each is fetched when asked for.
const NOTICE_FILES = [
  ['overview', 'Overview'],
  ['tray', 'This window'],
  ['agent', 'Background agent'],
  ['cli', 'Command line'],
  ['firewall', 'Firewall helper'],
  ['codex', 'Codex bridge'],
  ['jobhost', 'Job host'],
]
let noticeShown = ''
const noticeText = {}

async function showNotice(id) {
  noticeShown = id
  if (noticeText[id] === undefined) {
    noticeText[id] = 'Loading…'
    paintNotice()
    try {
      const r = await fetch('notices/' + id + '.txt')
      noticeText[id] = r.ok ? await r.text() : 'This notice file could not be read. It is also in the licences folder next to the programs.'
    } catch {
      noticeText[id] = 'This notice file could not be read. It is also in the licences folder next to the programs.'
    }
  }
  paintNotice()
}

function paintNotice() {
  const pre = $('#notice-text')
  if (!pre) return
  pre.hidden = !noticeShown
  pre.textContent = noticeShown ? noticeText[noticeShown] || '' : ''
  document.querySelectorAll('[data-notice]').forEach((b) => b.classList.toggle('primary', b.dataset.notice === noticeShown))
}

function renderAbout() {
  const el = $('#screen-about')
  const s = state.status
  if (licences === null) {
    licences = ''
    fetch('licences.txt')
      .then((r) => r.text())
      .then((t) => {
        licences = t
        if (state.screen === 'about') render()
      })
      .catch(() => {})
  }
  el.innerHTML = `
    <h1>About Evani.Link</h1>
    <div class="card">
      ${s ? `<p>App build 0.7.20 · Link protocol ${esc(s.agent_version)}${s.build ? ` <span class="muted">(${esc(s.build)})</span>` : ''} · ${esc(s.device.name)} · ${esc(OS_NAMES[s.device.os] || s.device.os)} ${esc(s.device.os_version)}</p>
      <p class="muted small">${esc(s.introductions.text)}</p>` : ''}
      ${state.stats ? `<p class="muted small">Connection record: ${esc(state.stats.text)}</p>` : ''}
      <p class="small">Evani.Link uses Iroh (n0-computer), https://github.com/n0-computer/iroh, MIT OR Apache-2.0.</p>
    </div>
    <div class="card">
      <h3>Help with a problem</h3>
      <p class="muted small">Copy diagnostics puts a short report on the clipboard: the version, the operating system, the firewall, how each computer is connected and the last connection attempts. Keys, codes, tokens and addresses are left out.</p>
      <div class="row"><button class="btn primary" id="copy-diag">Copy diagnostics</button></div>
      <label class="check"><input type="checkbox" id="debug-log" ${debugOn() ? 'checked' : ''}><span>Detailed log for 1 hour
        <span class="hint">${debugOn() && state.settings.log_level_until_unix ? `On until ${esc(new Date(state.settings.log_level_until_unix * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }))}. It switches back by itself.` : 'Writes more detail to the log, for one hour. Passwords and keys stay hidden.'}</span></span></label>
    </div>
    <details class="card">
      <summary>Browser sign-ins</summary>
      <p class="muted small">Dragging a website opens its address in your default browser. Use iCloud Passwords for Safari and Edge or browser sync for two Edge profiles. Turn off clipboard sharing before copying a password.</p>
    </details>
    <h2>Licences and credits</h2>
    <pre class="licences" id="licences">${esc(licences || 'Loading…')}</pre>
    <h2>Third-party software notices</h2>
    <div class="card">
      <p class="small">Evani.Link's programs contain software written by other people. Their licences and notices are listed here, one list for each program. The same files are in the <b>licences</b> folder next to the programs (<code>THIRD-PARTY-NOTICES.md</code> and <code>notices\\*.txt</code>).</p>
      <div class="row">${NOTICE_FILES.map(([id, label]) => `<button class="btn" data-notice="${id}">${esc(label)}</button>`).join('')}</div>
    </div>
    <pre class="licences" id="notice-text" hidden></pre>`
  document.querySelectorAll('[data-notice]').forEach((b) => {
    b.onclick = () => showNotice(b.dataset.notice)
  })
  paintNotice()
  $('#copy-diag').onclick = async () => {
    const d = await act(() => api('GET', '/v1/diagnostics'))
    if (d) await copyText(d.text, d.contains)
  }
  const dbg = $('#debug-log')
  dbg.onchange = async () => {
    const r = await act(
      () => api('PUT', '/v1/settings', { log_level: dbg.checked ? 'debug' : 'normal' }),
      dbg.checked ? 'Detailed log is on for 1 hour.' : 'Detailed log is off.',
    )
    if (r) state.settings = r
    else dbg.checked = !dbg.checked
    render()
  }
}

// Detailed logging ends by itself: look again when its hour is up.
setInterval(() => {
  const until = state.settings && state.settings.log_level === 'debug' && state.settings.log_level_until_unix
  if (until && Date.now() / 1000 >= until) {
    state.settings.log_level_until_unix = null
    loadAll()
  }
}, 1000)

// ---------------------------------------------------------------- render

function render() {
  renderTop()
  if (renderMacStartup()) return
  switch (state.screen) {
    case 'home':
      return renderHome()
    case 'computers':
      return renderComputers()
    case 'add':
      return renderAdd()
    case 'jobs':
      return renderJobs()
    case 'settings':
      // Don't wipe what the user is typing when an event arrives.
      if (document.activeElement && $('#screen-settings').contains(document.activeElement)) return
      return renderSettings()
    case 'about':
      return renderAbout()
    case 'screens':
      return typeof renderScreens === 'function' ? renderScreens() : undefined
    case 'codex':
      return typeof renderCodex === 'function' ? renderCodex() : undefined
    case 'input':
      return typeof renderInput === 'function' ? renderInput() : undefined
  }
}

window.addEventListener('DOMContentLoaded', () => {
  const start = (location.hash || '#home').slice(1)
  show(['home', 'computers', 'add', 'jobs', 'screens', 'input', 'codex', 'settings', 'about'].includes(start) ? start : 'home')
  loadAll()
  followEvents()
  // The events carry changes. Refresh on a timer as a safety net.
  setInterval(loadAll, 30000)
})
