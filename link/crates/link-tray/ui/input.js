// Evani.Link window: the Keyboard & mouse tab (shared keyboard and mouse, and
// "Paste from" another PC). Premium, off by default on every PC.
//
// Uses state, api, act, esc, $, toast and OS_NAMES from app.js. Talks to
// GET/PUT /v1/input, POST /v1/input/release, GET /v1/clipboard and
// POST /v1/clipboard/{id}/paste (link/docs/API.md section 7), and follows the
// `input` and `clipboard` events.
'use strict'

const kvm = {
  input: null, // InputState
  clip: null, // ClipboardState
  loading: false,
  error: null,
  pasting: null, // peer id while a paste runs
  drag: null, // the monitor being dragged in the arranger
  renderLater: false, // an update came in mid-drag: draw it after the drop
  advanced: false,
  focusMon: null, // the monitor to focus after the next draw
}

const PLACES = { home: 'Home network', internet: 'Internet' }

const NETWORKS = [
  ['auto', 'Find out from the connection'],
  ['home', 'Always the home network'],
  ['internet', 'Always the internet'],
]

const SIDES = [
  ['right', 'To the right'],
  ['left', 'To the left'],
  ['above', 'Above'],
  ['below', 'Below'],
  ['none', 'Not next to this PC'],
]

async function loadInput() {
  if (kvm.loading) return
  kvm.loading = true
  try {
    const [input, clip] = await Promise.all([api('GET', '/v1/input'), api('GET', '/v1/clipboard')])
    kvm.input = input
    macSetup.version++
    rememberMacListener(input)
    kvm.clip = clip
    kvm.error = null
  } catch (e) {
    kvm.error = e.message
  }
  kvm.loading = false
  if (state.screen === 'home') renderHome()
  renderInput()
}

function onInputEvent(ev) {
  if (typeof home !== 'undefined') home.versions[ev.type] = (home.versions[ev.type] || 0) + 1
  if (ev.type === 'input') {
    macSetup.version++
    kvm.input = ev.input
    if (typeof restoreHomeSound === 'function') restoreHomeSound()
    if (typeof routePointerAudio === 'function') routePointerAudio(ev.input)
    rememberMacListener(ev.input)
  }
  if (ev.type === 'clipboard') kvm.clip = ev.clipboard
  if (state.screen === 'input') renderInput()
  if (state.screen === 'home') renderHome()
  if (ev.type === 'input' && state.screen === 'computers' && state.status?.device.os === 'macos') renderComputers()
}

async function putInput(patch, okText) {
  const r = await act(() => api('PUT', '/v1/input', patch), okText)
  if (r) { kvm.input = r; macSetup.version++; rememberMacListener(r) }
  renderInput()
  return r
}

async function pasteFrom(id, name) {
  if (kvm.pasting) return
  kvm.pasting = id
  if (state.screen === 'home') renderHome()
  else renderInput()
  await act(
    () => api('POST', `/v1/clipboard/${id}/paste`, {}),
    (r) => r.text || `What ${name} copied is ready. Press Ctrl+V to paste it.`,
  )
  kvm.pasting = null
  if (state.screen === 'home') renderHome()
  else renderInput()
}

// ---------------------------------------------------------------- render

function modeDot(i) {
  if (!i.enabled) return 'off'
  if (i.problem || i.capture_ready === false) return 'waiting'
  if (i.mode === 'controlled') return 'waiting'
  if (i.mode === 'controlling') return 'running'
  return 'linked'
}

// The arranger: every PC drawn as a monitor, sized from its live screen (16:9 when
// it isn't known yet). This PC sits in the middle; drag a paired PC (mouse, pen or
// touch) to the side of this PC it sits on, or below the box for "not next to this
// PC". Dropping saves. With the keyboard: select a PC and press an arrow key.
// Each save is stamped (time and PC); linked PCs share one arrangement.

const ARROW_SIDES = { ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'above', ArrowDown: 'below' }
const SIDE_WORDS = { left: 'to the left', right: 'to the right', above: 'above', below: 'below', none: 'not next to this PC' }

// The main monitor of a PC (the one at 0,0, else the first), and how wide its
// desktop is in logical pixels (for sizing the PCs against each other).
function shape(screen) {
  const list = (screen || []).filter((m) => m.w > 0 && m.h > 0)
  if (!list.length) return { w: 16, h: 9, logical: 0, count: 0 }
  const main = list.find((m) => m.x === 0 && m.y === 0) || list[0]
  const scale = (main.scale_pct || 100) / 100
  return { w: main.w, h: main.h, logical: main.w / scale, count: list.length }
}

// A size factor against this PC (0.8 to 1.25, so every name still fits).
function relWidth(s, me) {
  if (!s.logical || !me.logical) return 1
  return Math.min(1.25, Math.max(0.8, Math.sqrt(s.logical / me.logical)))
}

function nameClass(name) {
  const n = [...(name || '')].length
  return n > 22 ? 'longer' : n > 14 ? 'long' : ''
}

function monitorHtml(o) {
  const s = o.shape
  const sub = o.me
    ? `<span>You're here</span>`
    : `<span class="dot ${o.linked ? 'linked' : 'off'}" aria-hidden="true"></span><span>${o.linked ? 'Online' : 'Offline'}</span>`
  const screens = s.count > 1 ? `<span class="mon-sub">${s.count} screens</span>` : ''
  return `<div class="mon ${o.cls}" style="--w:${o.rel.toFixed(3)}" ${o.attrs || ''}>
      <div class="mon-bezel"><div class="mon-screen" style="aspect-ratio:${s.w} / ${s.h}">
        <span class="mon-name ${nameClass(o.name)}">${esc(o.name)}</span>
        <span class="mon-sub">${sub}</span>${screens}
      </div></div>
      <div class="mon-neck" aria-hidden="true"></div><div class="mon-foot" aria-hidden="true"></div>
    </div>`
}

function savedWhen(ms) {
  const d = new Date(ms)
  const time = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
  const day = new Date()
  day.setHours(0, 0, 0, 0)
  const diff = Math.round((day - new Date(d.getFullYear(), d.getMonth(), d.getDate())) / 86400000)
  if (diff === 0) return `today at ${time}`
  if (diff === 1) return `yesterday at ${time}`
  return `${d.toLocaleDateString([], { day: 'numeric', month: 'short', year: diff > 300 ? 'numeric' : undefined })} at ${time}`
}

function savedLine(i) {
  const s = i.last_saved
  if (!s) return `<p class="small arr-saved" id="arr-saved">Not saved yet. Drag a PC to where it sits.</p>`
  const exact = new Date(s.saved_unix_ms).toLocaleString()
  return `<p class="small arr-saved" id="arr-saved" title="${esc(exact)} (save ${s.version})">Last saved ${esc(savedWhen(s.saved_unix_ms))} on ${esc(s.by_name)}</p>`
}

function arranger(i, locked) {
  const meShape = shape(i.screen)
  const at = { left: [], right: [], above: [], below: [], none: [] }
  for (const p of i.peers) (at[p.side] || at.none).push(p)
  const peerMon = (p) => {
    const s = shape(p.screen)
    return monitorHtml({
      shape: s,
      rel: relWidth(s, meShape),
      name: p.name,
      linked: p.linked,
      cls: `peer ${p.linked ? '' : 'offline'} ${p.allowed ? 'allowed' : ''} ${locked ? 'locked' : ''}`,
      attrs: `data-mon="${esc(p.id)}" data-name="${esc(p.name)}" tabindex="0" role="button" title="${esc(p.name)}" aria-label="${esc(p.name)}, ${SIDE_WORDS[p.side] || SIDE_WORDS.none}.${locked ? '' : ' Drag it, or press an arrow key, to move it.'}"`,
    })
  }
  const zone = (where) => `<div class="arr-zone" data-zone="${where}">${at[where].map(peerMon).join('')}</div>`
  const me = monitorHtml({
    shape: meShape,
    rel: 1,
    name: (state.status && state.status.device.name) || 'This PC',
    me: true,
    cls: 'me',
    attrs: `aria-label="This PC"`,
  })
  return `
    <div class="arranger" id="arranger" aria-label="Where your PCs sit">
      <div class="arr-stage" id="arr-stage">
        ${zone('above')}${zone('left')}<div class="arr-me" id="arr-me">${me}</div>${zone('right')}${zone('below')}
      </div>
      <div class="arr-off" data-zone="none">${at.none.length || !locked ? `<span class="muted small arr-off-label">Not next to this PC${at.none.length ? '' : ': drop a PC here'}</span>` : ''}${at.none.map(peerMon).join('')}</div>
      <div class="arr-foot">
        ${savedLine(i)}
        <p class="muted small arr-help">${locked ? 'Turn on Share keyboard and mouse to move them.' : 'Drag a PC to its side of this screen, or select it and press an arrow key. Linked PCs share this arrangement.'}</p>
      </div>
    </div>`
}

// Which side a point is on: past the "Not next to this PC" box, else the side of
// this PC's monitor it is furthest towards (measured against the monitor's size).
function zoneAt(x, y) {
  const off = document.querySelector('#arranger .arr-off')
  if (off) {
    const r = off.getBoundingClientRect()
    if (y >= r.top - 4) return 'none'
  }
  const me = document.querySelector('#arr-me .mon-screen')
  if (!me) return null
  const r = me.getBoundingClientRect()
  const nx = (x - (r.left + r.width / 2)) / (r.width / 2)
  const ny = (y - (r.top + r.height / 2)) / (r.height / 2)
  if (Math.abs(nx) < 1 && Math.abs(ny) < 1) return null
  if (Math.abs(nx) >= Math.abs(ny)) return nx < 0 ? 'left' : 'right'
  return ny < 0 ? 'above' : 'below'
}

function markTarget(zone) {
  document.querySelectorAll('#arranger [data-zone]').forEach((z) => z.classList.toggle('target', z.dataset.zone === zone))
}

async function placePeer(id, name, side) {
  kvm.focusMon = id
  await putInput({ peers: [{ id, side }] }, `Saved: ${name} is ${SIDE_WORDS[side]}.`)
}

function wireArranger(el, locked) {
  const box = el.querySelector('#arranger')
  if (!box) return
  if (kvm.focusMon) {
    const f = box.querySelector(`[data-mon="${CSS.escape(kvm.focusMon)}"]`)
    kvm.focusMon = null
    if (f) f.focus()
  }
  if (locked) return
  box.querySelectorAll('[data-mon]').forEach((m) => {
    const id = m.dataset.mon
    const name = m.dataset.name
    m.onkeydown = (e) => {
      const side = ARROW_SIDES[e.key] || (e.key === 'Delete' || e.key === 'Backspace' ? 'none' : null)
      if (!side) return
      e.preventDefault()
      placePeer(id, name, side)
    }
    m.onpointerdown = (e) => {
      if (e.button !== 0 || kvm.drag) return
      e.preventDefault()
      m.focus({ preventScroll: true })
      try {
        m.setPointerCapture(e.pointerId)
      } catch (_) {}
      kvm.drag = { id, name, pointer: e.pointerId, x0: e.clientX, y0: e.clientY, moved: false, zone: null }
    }
    m.onpointermove = (e) => {
      const d = kvm.drag
      if (!d || d.id !== id || d.pointer !== e.pointerId) return
      const dx = e.clientX - d.x0
      const dy = e.clientY - d.y0
      if (!d.moved && Math.hypot(dx, dy) < 5) return
      if (!d.moved) {
        d.moved = true
        m.classList.add('lifted')
        box.classList.add('dragging')
      }
      m.style.transform = `translate(${dx}px, ${dy}px)`
      d.zone = zoneAt(e.clientX, e.clientY)
      markTarget(d.zone)
    }
    const end = (e, drop) => {
      const d = kvm.drag
      if (!d || d.id !== id || d.pointer !== e.pointerId) return
      kvm.drag = null
      const zone = drop && d.moved ? zoneAt(e.clientX, e.clientY) : null
      m.style.transform = ''
      m.classList.remove('lifted')
      box.classList.remove('dragging')
      markTarget(null)
      if (zone) placePeer(id, name, zone)
      else if (kvm.renderLater) {
        kvm.renderLater = false
        renderInput()
      }
    }
    m.onpointerup = (e) => end(e, true)
    m.onpointercancel = (e) => end(e, false)
  })
}

// Home and Keyboard & mouse use one recovery flow. There is intentionally
// no browser confirm() call. The Mac webview may not implement that dialog.
const macSetup = {
  pending: false, busy: false, confirm: false, repaired: false, requested: false,
  approved: false, error: '', version: 0, deadline: 0, timer: null, savedBuild: null,
}

function needsMacAccess(i) {
  return !!TAURI && state.status?.device.os === 'macos' && i?.enabled && i.premium &&
    i.accessibility_trusted === false && i.capture_ready === false && i.mode === 'waiting_permission'
}

// A local build label is only a hint for choosing the help text. The agent
// and native app independently check the live permission before any reset.
function rememberMacListener(i) {
  if (!TAURI || state.status?.device.os !== 'macos') return
  const healthy = i?.enabled && i.accessibility_trusted === true && i.capture_ready === true
  const key = 'evani.mac.lastWorkingBuild'
  if (macSetup.savedBuild === null) {
    try { macSetup.savedBuild = localStorage.getItem(key) || '' } catch { macSetup.savedBuild = '' }
  }
  if (healthy && state.status.build && macSetup.savedBuild !== state.status.build) {
    macSetup.savedBuild = state.status.build
    try { localStorage.setItem(key, state.status.build) } catch { /* Optional display hint. */ }
  }
  if (!needsMacAccess(i)) macSetup.confirm = false
  if (healthy || i?.enabled === false) {
    const recovered = healthy && macSetup.requested
    Object.assign(macSetup, { requested: false, approved: false, error: '', deadline: 0 })
    if (macSetup.timer) clearTimeout(macSetup.timer)
    macSetup.timer = null
    if (recovered && typeof toast === 'function') toast('Keyboard and mouse are ready on this Mac.')
  }
}

function renderMacAccess() {
  if (['home','input','computers'].includes(state.screen)) render()
}

async function checkMacSetup() {
  if (!TAURI || state.status?.device.os !== 'macos' || macSetup.pending) return
  const version = macSetup.version
  macSetup.pending = true
  try {
    const input = await api('GET', '/v1/input')
    if (typeof input.accessibility_trusted !== 'boolean' || macSetup.version !== version) return
    if (typeof home !== 'undefined') home.versions.input = (home.versions.input || 0) + 1
    kvm.input = input
    rememberMacListener(input)
    renderMacAccess()
  } catch {
    // The local socket may be restarting. Never repair on a transport error.
  } finally { macSetup.pending = false }
}

// Poll the local listener only after the owner asks for access. Focus changes
// and this timer never issue a reset, re-open Settings or touch Keychain.
function waitForMacListener() {
  if (macSetup.timer || !macSetup.requested || Date.now() >= macSetup.deadline) return
  macSetup.timer = setTimeout(async () => {
    macSetup.timer = null
    if (!macSetup.requested) return
    await checkMacSetup()
    waitForMacListener()
  }, 2000)
}

function macSetupCard() {
  const i = kvm.input
  if (!TAURI || state.status?.device.os !== 'macos' || !i?.premium || typeof i.accessibility_trusted !== 'boolean') return ''
  if (i.enabled && i.capture_ready) return ''
  if (!i.enabled && dismissed.has('mac-input-setup')) return ''
  return `<div class="card ${i.enabled ? 'warn' : 'note'}">
    <h3>${i.enabled ? 'Finish keyboard and mouse setup' : 'Use one keyboard and mouse'}</h3>
    <p>${i.enabled ? 'The Mac listener is waiting. Check access before moving the pointer across.' : 'To move between paired computers, choose which devices may control this Mac. Sharing stays off until you enable it.'}</p>
    <div class="row"><button id="mac-setup" class="btn primary">${i.enabled ? 'Finish setup' : 'Set up keyboard and mouse'}</button>
    ${!i.enabled ? '<button class="btn" data-dismiss="mac-input-setup">Not now</button>' : ''}</div>
  </div>`
}

async function macAccessAction(action) {
  if (macSetup.busy || !TAURI || state.down || state.macStartup ||
      state.status?.device.os !== 'macos' || !['home','input'].includes(state.screen)) return
  const i = kvm.input
  if (action === 'cancel') {
    macSetup.confirm = false
    return renderMacAccess()
  }
  if (!i?.enabled || !i.premium || i.capture_ready || typeof i.accessibility_trusted !== 'boolean') return
  if (action === 'repair' || action === 'replace') {
    if (!needsMacAccess(i) || macSetup.repaired || macSetup.approved) return
    if (action === 'repair') {
      macSetup.confirm = true
      macSetup.error = ''
      return renderMacAccess()
    }
    if (!macSetup.confirm) return
  } else if (action !== 'settings' && action !== 'check') return
  if (action === 'settings' && i.accessibility_trusted) return
  macSetup.confirm = false
  macSetup.busy = true
  macSetup.error = ''
  macSetup.version++
  renderMacAccess()
  try {
    if (action === 'check') {
      const current = await TAURI.core.invoke('check_mac_accessibility')
      if (typeof current === 'boolean') macSetup.approved = current
    } else {
      const repair = action === 'replace'
      const opened = await TAURI.core.invoke('open_accessibility', { repair })
      if (repair) macSetup.repaired = true
      if (opened === false) macSetup.error = 'Open System Settings → Privacy & Security → Accessibility.'
    }
    macSetup.requested = true
    macSetup.deadline = Date.now() + 120000
  } catch (e) {
    macSetup.error = String(e)
  } finally {
    macSetup.busy = false
    await checkMacSetup()
    renderMacAccess()
    waitForMacListener()
  }
}

window.addEventListener('focus', () => {
  if (macSetup.requested && !macSetup.confirm && !macSetup.busy &&
      needsMacAccess(kvm.input) && ['home','input'].includes(state.screen)) {
    macAccessAction('check')
  }
})

function macInputStatus(i, onHome = false) {
  if (!i?.enabled || !i.premium || typeof i.accessibility_trusted !== 'boolean') return ''
  const ready = i.accessibility_trusted && i.capture_ready
  if (ready && onHome) return ''
  const button = (action, label, primary = false) =>
    `<button type="button" class="btn${primary ? ' primary' : ''}" data-mac-access="${action}" ${macSetup.busy ? 'disabled' : ''}>${label}</button>`
  const changed = macSetup.savedBuild && state.status?.build && macSetup.savedBuild !== state.status.build
  const canRepair = needsMacAccess(i) && !macSetup.repaired && !macSetup.approved
  let title = 'Keyboard and mouse need Mac access'
  let text = 'Turn on Evani.Link in Accessibility. If it already looks on, macOS may still be using an older copy.'
  let buttons = ''
  if (ready) {
    title = 'Accessibility granted · Listener active'
    text = ''
  } else if (i.accessibility_trusted || macSetup.approved) {
    title = 'Accessibility granted · Listener starting'
    text = 'Link is checking the listener. If it stays inactive, quit Evani.Link from the menu bar and reopen it from Applications.'
    buttons = button('check','Check again')
  } else if (canRepair && macSetup.confirm) {
    title = 'Replace the old approval for Evani.Link?'
    text = 'This clears only Evani.Link’s Accessibility entry. Your pairings and Keychain stay in place. Turn on Evani.Link in System Settings to finish.'
    buttons = button('cancel','Cancel') + button('replace','Reset Evani.Link and open Settings',true)
  } else if (macSetup.repaired) {
    title = 'Turn on the new Evani.Link entry'
    text = 'In Accessibility, enable Evani.Link. If it’s missing, click + and select Evani.Link in Applications. Link checks again automatically.'
    buttons = button('settings','Open Accessibility',true) + button('check','Check again')
  } else {
    if (canRepair && (changed || macSetup.requested)) {
      title = changed ? 'Reconnect keyboard and mouse after the update' : 'Is the Evani.Link switch already on?'
      text = 'macOS can show a previous copy as enabled. Replace its approval if the switch is on. Otherwise turn on Evani.Link in Accessibility.'
      buttons = button('repair','Replace old approval…',true) + button('settings','Open Accessibility')
    } else {
      buttons = button('settings','Open Accessibility',true)
      if (canRepair) buttons += button('repair','Replace old approval…')
    }
    if (macSetup.requested) buttons += button('check','Check again')
  }
  return `<section class="card mac-access ${ready ? 'note' : 'warn'}" aria-label="Mac keyboard and mouse">
    <h3 aria-live="polite">${title}</h3>
    ${text ? `<p>${text}</p>` : ''}
    ${!ready && macSetup.error ? `<p role="alert">${esc(macSetup.error)}</p>` : ''}
    ${buttons && TAURI ? `<div class="row">${buttons}</div>` : ''}
    </section>`
}

function peerRow(p, i, n) {
  const off = !i.enabled && !i.clipboard
  const place = PLACES[p.place] ? ` · <b>${PLACES[p.place]}</b>` : ''
  const isMac = typeof i.accessibility_trusted === 'boolean'
  const here = isMac ? 'This Mac' : 'This PC'
  const waiting = i.enabled && (i.capture_ready === false || i.problem)
  const outgoing = waiting && p.state === 'ready' ? 'Waiting for the local keyboard and mouse listener.' : p.text
  return `
    <div class="card kvm-peer">
      <div class="between">
        <div class="grow peer-head"><span class="dot ${p.linked ? 'linked' : 'off'}" aria-hidden="true"></span>
          <div class="grow"><h3 class="ellipsis" title="${esc(p.name)}">${esc(p.name)}</h3>
          <p class="muted small">${esc(OS_NAMES[p.os] || p.os)}${place}</p></div></div>
        <div class="inline">
          <label class="sr" for="side-${esc(p.id)}">Where ${esc(p.name)} sits</label>
          <select class="side" id="side-${esc(p.id)}" data-side="${esc(p.id)}" ${off ? 'disabled' : ''}>
            ${SIDES.map(([v, t]) => `<option value="${v}" ${p.side === v ? 'selected' : ''}>${t}</option>`).join('')}
          </select>
        </div>
      </div>
      <p class="small"><b>${here} → ${esc(p.name)}</b><br>${esc(outgoing)}</p>
      <p class="small"><b>${esc(p.name)} → ${here}</b><br>${!p.allowed ? 'Not allowed here' : !i.enabled ? 'Sharing off' : waiting ? 'Allowed, waiting for local access' : p.linked ? 'Allowed here' : 'Allowed, offline'}</p>
      <label class="check"><input type="checkbox" data-allow="${esc(p.id)}" ${p.allowed ? 'checked' : ''}><span>Let ${esc(p.name)} use ${isMac ? 'this Mac' : 'this PC'}
        <span class="hint">Its keyboard and mouse can work here. Untick to stop control.</span></span></label>
      <div class="inline field">
        <label class="small" for="switch-${esc(p.id)}">Show ${esc(p.name)} full screen with</label>
        <input type="text" class="hk" id="switch-${esc(p.id)}" data-switch="${esc(p.id)}" value="${esc(p.switch_hotkey || '')}" placeholder="Alt+Shift+${n + 1}" spellcheck="false" autocomplete="off">
        <button class="btn" data-save-switch="${esc(p.id)}">Save</button>
      </div>
    </div>`
}

function copyRow(o) {
  const busy = kvm.pasting === o.peer.id
  return `
    <div class="card copy">
      <div class="between">
        <div class="grow"><h3 class="ellipsis">${esc(o.peer.name)} copied ${esc(o.text)}</h3>
          <p class="muted small">${esc(ago(Math.round(o.copied_unix_ms / 1000)))}</p></div>
        <button class="btn primary" data-paste="${esc(o.peer.id)}" data-name="${esc(o.peer.name)}" ${kvm.pasting ? 'disabled' : ''}>${busy ? 'Fetching…' : `Paste from ${esc(o.peer.name)}`}</button>
      </div>
    </div>`
}

function renderInput() {
  const el = $('#screen-input')
  if (!el || state.screen !== 'input') return
  // Never redraw under a monitor being dragged: draw after the drop.
  if (kvm.drag) {
    kvm.renderLater = true
    return
  }
  kvm.renderLater = false
  // Keep the keyboard on the selected monitor through every redraw.
  // (Not named `act`: that is the window's own helper, which the buttons wired
  // below call. Named so, "Stop it now" did nothing.)
  const focused = document.activeElement
  if (focused && focused.dataset && focused.dataset.mon) kvm.focusMon = focused.dataset.mon
  const typing = document.activeElement && el.contains(document.activeElement)
  if (typing && (document.activeElement.id === 'hotkey' || document.activeElement.classList.contains('hk'))) return
  if (!kvm.input && !kvm.loading && !kvm.error) setTimeout(loadInput, 0)
  const i = kvm.input
  if (!i) {
    el.innerHTML = `<h1>Keyboard &amp; mouse</h1><div class="empty">${esc(kvm.error || state.down || 'Loading…')}</div>
      ${kvm.error ? '<div class="row"><button class="btn round" id="kvm-retry">Try again</button></div>' : ''}`
    const r = $('#kvm-retry')
    if (r) r.onclick = loadInput
    return
  }
  const clip = kvm.clip || { sharing: false, own: null, peers: [] }
  // The effective state (0.6.5): the saved switch, or sharing that comes with
  // "Share keyboard and mouse". An older agent has only the saved switch.
  const sharingCopies = i.sharing_copies ?? i.clipboard
  const busy = i.mode === 'controlled' || i.mode === 'controlling'
  const premiumOff = !i.premium
  el.innerHTML = `
    <h1>Arrange displays</h1>
    ${macInputStatus(i)}
    ${
      premiumOff
        ? `<div class="card note" id="kvm-premium"><h3>Evani Premium</h3><p>Sharing one keyboard and mouse between your PCs is part of Evani Premium. It isn't on for this PC.</p></div>`
        : ''
    }
    ${i.mode === 'controlled' && i.other ? `<div class="card warn" id="kvm-controlled"><h3>${esc(i.other.name)} is using this PC</h3><p>${esc(i.text)}</p><div class="row"><button class="btn primary" data-release>Stop it now</button></div></div>` : ''}
    ${i.peers.length ? arranger(i, false) : '<div class="empty">Add a computer to arrange your displays.</div>'}
    <details id="kvm-advanced" ${kvm.advanced ? 'open' : ''}>
    <summary>Keyboard &amp; mouse settings</summary>
    <div class="card">
      <div class="between">
        <div class="grow peer-head"><span class="dot ${modeDot(i)}" aria-hidden="true"></span>
          <div class="grow"><h3>Share keyboard and mouse</h3>
          <p class="small" id="kvm-text" role="status">${esc(i.text)}</p></div></div>
        <label class="switch"><input type="checkbox" id="kvm-switch" ${i.enabled ? 'checked' : ''} ${premiumOff && !i.enabled ? 'disabled' : ''} aria-label="Share keyboard and mouse"><span>${i.enabled ? 'On' : 'Off'}</span></label>
      </div>
      ${i.problem && i.mode !== 'waiting_permission' ? `<p class="kvm-problem">${esc(i.problem)}</p>` : ''}
      ${i.notice ? `<p class="muted small">${esc(i.notice)}</p>` : ''}
      ${i.mode === 'controlling' ? `<div class="row"><button class="btn" data-release>Bring my mouse and keyboard back</button></div>` : ''}
      <p class="muted small">Enable sharing on both computers. Allow the controller on the receiving computer. Physical input needs no Codex grant or screen sharing.</p>
    </div>

    <section class="panel" aria-label="Your PCs">
      <div class="panel-head">
        <span class="panel-title">Where your PCs sit</span>
        <span class="muted small">Choose who can control this computer. Manage the clipboard separately on Home.</span>
      </div>
      ${
        i.peers.length
          ? `<div class="kvm-layout"><div class="kvm-peers">${i.peers.map((p, n) => peerRow(p, i, n)).join('')}</div></div>`
          : `<div class="card dashed"><h3>No paired PCs yet</h3><p class="small">Pair your other PC on <b>Add a computer</b> first. It shows up here.</p></div>`
      }
    </section>

    <div class="card" id="kvm-internet">
      <h3>Full screen with a hotkey</h3>
      <p class="muted small">Press a PC's hotkey (Alt+Shift+1 for the first, Alt+Shift+2 for the next …) to show its screen full screen on the monitor you're looking at and use it with this mouse and keyboard. Your other monitors keep showing this PC. Press the same hotkey again to come back; another PC's hotkey goes straight to that PC. Change each PC's hotkey on its card above.</p>
      <p class="muted small">At home the pointer still crosses the screen edge as before. Over the internet it doesn't, and files can't be dragged across; copy and paste (text, pictures and files) still works.</p>
      <p class="muted small" id="kvm-altshift">Alt+Shift on its own switches the keyboard language when you have more than one. Evani.Link stops the hotkey from doing that; if the language still changes on your PC, pick another hotkey, like Ctrl+Shift+1.</p>
      <div class="inline field">
        <label class="small" for="own-switch">Back to this PC (optional)</label>
        <input type="text" class="hk" id="own-switch" value="${esc(i.own_switch_hotkey || '')}" placeholder="None" spellcheck="false" autocomplete="off">
        <button class="btn" id="save-own-switch">Save</button>
      </div>
      <div class="inline field">
        <label class="small" for="kvm-network">How the link counts</label>
        <select id="kvm-network">
          ${NETWORKS.map(([v, t]) => `<option value="${v}" ${(i.network || 'auto') === v ? 'selected' : ''}>${t}</option>`).join('')}
        </select>
      </div>
    </div>

    <div class="card">
      <h3>Release hotkey</h3>
      <p class="muted small">Press it on either PC to bring the mouse and keyboard back at once. Ctrl+Alt+Delete always stays on the PC you're at.</p>
      <div class="inline field">
        <label class="sr" for="hotkey">Release hotkey</label>
        <input type="text" id="hotkey" value="${esc(i.hotkey)}" placeholder="Ctrl+Alt+Esc" spellcheck="false" autocomplete="off">
        <button class="btn" id="save-hotkey">Save</button>
      </div>
      <label class="check"><input type="checkbox" id="kvm-swap" ${i.swap_ctrl_cmd ? 'checked' : ''}><span>Swap Ctrl and Command between a Mac and a Windows PC
        <span class="hint">So Ctrl+C on Windows is Command+C on the Mac, and the other way round.</span></span></label>
      <p class="muted small">Controlling a Mac from Windows? Press Print Screen or Win+Shift+S and drag to copy an area to the Mac clipboard. Press Esc to cancel. Clipboard sharing can stay off.</p>
    </div>

    <div class="card">
      <div class="between">
        <div class="grow"><h3>Share what I copy</h3>
          <p class="muted small">What you copy here (text with its formatting, pictures and files) can be pasted on the PCs you ticked straight away. Choose which computers can share your clipboard on Home. Copied files are fetched as they are pasted.</p></div>
        <label class="switch"><input type="checkbox" id="clip-switch" ${sharingCopies ? 'checked' : ''} ${premiumOff && !sharingCopies ? 'disabled' : ''} aria-label="Share what I copy"><span>${sharingCopies ? 'On' : 'Off'}</span></label>
      </div>
      ${clip.own ? `<p class="small">You copied ${esc(clip.own.text)} here.</p>` : ''}
      ${clip.why ? `<p class="small warn">${esc(clip.why)}</p>` : ''}
    </div>

    <section class="panel" aria-label="Paste from another PC">
      <div class="panel-head">
        <span class="panel-title">Paste from another PC</span>
        <span class="muted small">What your other PCs copied last. Nothing is fetched until you choose it.</span>
      </div>
      ${
        clip.peers.length
          ? `<div class="grid">${clip.peers.map(copyRow).join('')}</div>`
          : `<div class="card dashed" id="no-copies"><p class="small">Nothing copied on your other PCs yet. Turn on <b>Share what I copy</b> there and allow this PC.</p></div>`
      }
      <p class="muted small">You can also right-click a folder or the desktop and choose <b>Paste from another PC</b>, or use <b>Paste from…</b> in the tray menu.</p>
    </section>

    <div class="card kvm-limits">
      <h3>What can't be done yet</h3>
      <ul class="try">${(i.limits || []).map((t) => `<li class="small">${esc(t)}</li>`).join('')}</ul>
    </div>
    </details>`

  const advanced = $('#kvm-advanced')
  advanced.ontoggle = () => { if (advanced.isConnected) kvm.advanced = advanced.open }
  const sw = $('#kvm-switch')
  el.querySelectorAll('[data-mac-access]').forEach(button => {
    button.onclick = () => macAccessAction(button.dataset.macAccess)
  })
  sw.onchange = () => putInput({ enabled: sw.checked }, (r) => r.text)
  const cs = $('#clip-switch')
  cs.onchange = () => putInput({ clipboard: cs.checked }, cs.checked ? 'Sharing what you copy with the PCs you allowed.' : 'No longer sharing what you copy.')
  $('#kvm-swap').onchange = () => putInput({ swap_ctrl_cmd: $('#kvm-swap').checked }, 'Saved.')
  $('#save-hotkey').onclick = () => {
    const v = $('#hotkey').value.trim()
    $('#hotkey').blur()
    putInput({ hotkey: v }, `Saved. Press ${v} to bring the mouse and keyboard back.`)
  }
  $('#hotkey').onkeydown = (e) => {
    if (e.key === 'Enter') $('#save-hotkey').click()
  }
  const saveOwn = () => {
    const v = $('#own-switch').value.trim()
    $('#own-switch').blur()
    putInput({ own_switch_hotkey: v }, v ? `Saved. Press ${v} to come back to this PC.` : 'Saved. No hotkey of its own: the same PC’s hotkey again comes back.')
  }
  $('#save-own-switch').onclick = saveOwn
  $('#own-switch').onkeydown = (e) => {
    if (e.key === 'Enter') saveOwn()
  }
  $('#kvm-network').onchange = () => putInput({ network: $('#kvm-network').value }, 'Saved.')
  el.querySelectorAll('[data-save-switch]').forEach((b) => {
    const id = b.dataset.saveSwitch
    const box = el.querySelector(`[data-switch="${id}"]`)
    const save = () => {
      const v = box.value.trim()
      box.blur()
      putInput({ peers: [{ id, switch_hotkey: v }] }, v ? `Saved. Press ${v} to use that PC full screen.` : 'Saved. That PC uses its default hotkey again.')
    }
    b.onclick = save
    box.onkeydown = (e) => {
      if (e.key === 'Enter') save()
    }
  })
  wireArranger(el, false)
  el.querySelectorAll('[data-side]').forEach((s) => {
    s.onchange = () => putInput({ peers: [{ id: s.dataset.side, side: s.value }] }, 'Saved.')
  })
  el.querySelectorAll('[data-allow]').forEach((c) => {
    c.onchange = () => putInput({ peers: [{ id: c.dataset.allow, allowed: c.checked }] }, 'Saved.')
  })
  el.querySelectorAll('[data-release]').forEach((b) => {
    b.onclick = () =>
      act(() => api('POST', '/v1/input/release'), 'Your mouse and keyboard are back on this PC.').then((r) => {
        if (r) kvm.input = r
        renderInput()
      })
  })
  el.querySelectorAll('[data-paste]').forEach((b) => {
    b.onclick = () => pasteFrom(b.dataset.paste, b.dataset.name)
  })
}

if (state.screen === 'input') render()

// Returning from System Settings must work even if an event was missed.
window.addEventListener('focus', () => {
  if (['input','home'].includes(state.screen) && state.status?.device.os === 'macos') loadInput()
})
if (state.status?.device.os === 'macos') checkMacSetup()
