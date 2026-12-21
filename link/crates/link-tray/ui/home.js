// Home uses the authenticated local API and native receiver windows. Merely
// selecting a computer, switching direction or opening help never grants access.
'use strict'

const home = {
  keychain: null, granting: {},
  micSetup: null, macInput: null, micDraft: null, micVersion: 0, pickerVersion: 0,
  peer: null, direction: 'send', panel: null, pending: new Set(), advanced: false,
  camera: null, mic: null, speakerOutputs: null, peripherals: null, receiving: {}, outputs: null, output: '',
  versions: {}, receiverVersion: 0, error: '', loaded: false, lastView: null,
}
const deviceNames = { keyboard: 'Keyboard & mouse', clipboard: 'Clipboard', mic: 'Microphone', camera: 'Camera', screen:'Screen', sound:'Computer sound', resources:'Share resources' }

function homeIcon(kind) {
  const shape = {
    keyboard: '<rect x="1.5" y="6" width="21" height="12" rx="2.5"/><path d="M5 9.5h.1m3.4 0h.1m3.4 0h.1m3.4 0h.1m3.4 0h.1M5 12.2h.1m3.4 0h.1m3.4 0h.1m3.4 0h.1m3.4 0h.1M9 15h6"/>',
    clipboard: '<path d="M9 4.5H6.5a2 2 0 0 0-2 2V20a2 2 0 0 0 2 2h11a2 2 0 0 0 2-2V6.5a2 2 0 0 0-2-2H15"/><rect x="9" y="2" width="6" height="4" rx="2"/>',
    mic: '<rect x="8.5" y="1.7" width="7" height="13" rx="3.5"/><path d="M5 11.5a7 7 0 0 0 14 0M12 18.5V22"/>',
    camera: '<rect x="1.5" y="5.8" width="15" height="12.4" rx="2.2"/><path d="m16.5 10 5.7-3.8v11.6L16.5 14"/>',
    screen: '<rect x="2" y="3.5" width="20" height="14" rx="2"/><path d="M12 17.5V21m-5 0h10"/>',
    sound: '<path d="M3 9h4l5-4v14l-5-4H3zM16 8a6 6 0 0 1 0 8m3-11a10 10 0 0 1 0 14"/>',
    resources: '<rect x="5" y="5" width="14" height="14" rx="3"/><rect x="9" y="9" width="6" height="6" rx="1"/><path d="M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3"/>',
    gear: '<path d="m9.7 3 .5-1h3.6l.6 2.4 2 .9 2.2-1.2 2.5 2.5-1.2 2.2.9 2 2.2.5v3.4l-2.3.6-.9 2 1.2 2.1-2.5 2.5-2.2-1.2-2 .9-.5 2.4h-3.6l-.6-2.4-2-.9-2.2 1.2L3 19.4l1.2-2.1-.9-2-2.3-.6v-3.4l2.3-.6.9-2L3 6.6l2.5-2.5 2.2 1.2 2-.9Z" transform="translate(1 1) scale(.91)"/><circle cx="12" cy="12.8" r="3.25"/>',
    arrange: '<rect x="9" y="9" width="14" height="10" rx="1.8"/><path d="M6 14H3a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2"/>',
    down: '<path d="m5 9 7 7 7-7"/>',
  }
  return `<svg class="home-icon" aria-hidden="true" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.7" viewBox="0 0 24 24">${shape[kind]}</svg>`
}

function deviceDrawing(os, id) {
  const mac = os === 'macos'
  const windows = os === 'windows'
  const mark = mac ? `<g transform="translate(57 35) scale(1.58)" fill="currentColor">
      <path d="M17.3 1c.1 1.6-.6 3.2-1.6 4.3-1 1.1-2.6 1.9-4 1.8-.2-1.4.5-3 1.6-4.1 1-1.1 2.7-1.9 4-2Z"/>
      <path d="M20.5 9.8c-2.1 1.4-2.8 3.5-2.1 5.6.4 1.4 1.4 2.6 2.9 3.2-.6 1.9-1.7 3.6-3 5.1-1.1 1.3-2.3 1.5-3.8.9-1.4-.7-3-.8-4.7 0-1.4.6-2.4.3-3.5-.8C3.4 20.7 1.5 15.3 3 11.3c1.2-3.4 4.4-5.1 7.4-3.9 1.2.5 1.7.7 2.9.2 2.9-1.2 5.5-.6 7.2 2.2Z"/>
    </g>` : windows ? '<path fill="#0984fa" d="m57 34 15-2.1v15H57zm17-2.4 18-2.5v17.8H74zM57 49h15v14.8l-15-2zm17 0h18v17.5L74 64z"/>' :
    '<g fill="currentColor"><circle cx="64" cy="48" r="3"/><circle cx="75" cy="48" r="3"/><circle cx="86" cy="48" r="3"/></g>'
  const frame = mac ? `<path d="M16 93V25q0-9 9-9h100q9 0 9 9v68" fill="url(#${id})"/>
    <path d="M3 93h144q-1 10-10 10H13Q4 103 3 93Z" fill="var(--card)"/>` :
    `<rect x="4" y="4" width="142" height="86" rx="7" fill="url(#${id})"/>
    <path d="M69 90h12v13H69z" fill="currentColor"/><path d="M46 104h58"/>`
  return `<svg class="computer-drawing" viewBox="0 0 150 108" aria-hidden="true">
      <defs><linearGradient id="${id}" x1="0" x2="1" y1="0" y2="1">
        <stop stop-color="var(--screen-top)"/><stop offset="1" stop-color="var(--screen-base)"/>
      </linearGradient></defs>
      <g stroke="currentColor" stroke-width="4.3" stroke-linejoin="round" stroke-linecap="round">${frame}</g>${mark}
    </svg>`
}

function homePeerName(peer, all) {
  const label = p => {
    const name = p.name?.trim()
    if (name && !/^(?:macos|windows|linux) computer$/i.test(name)) return name
    return ({ macos: 'Mac', windows: 'Windows PC', linux: 'Linux PC' })[p.os] || name || 'Computer'
  }
  const name = label(peer)
  const duplicate = all.some(other => other.id !== peer.id && label(other).toLowerCase() === name.toLowerCase())
  if (!duplicate) return name
  // Use only as much of the paired ID as needed to disambiguate equal names.
  let n = 4
  while (n < peer.id.length && all.some(p => p.id !== peer.id && p.id.slice(0,n) === peer.id.slice(0,n))) n += 2
  return name + ' · ' + peer.id.slice(0,n).toUpperCase()
}

function selectedComputer() {
  const all = state.peers
  return all.find(p => p.id === home.peer) ||
    all.find(p => p.id === screens.share?.reconnect_to?.id) ||
    all.find(p => p.link === 'ready') || all[0]
}

function diagram(peer, name, local, input) {
  const others = state.peers.map(p => `<option value="${esc(p.id)}" ${p.id === peer.id ? 'selected' : ''}>${esc(homePeerName(p, state.peers))} · ${p.link === 'ready' ? 'Connected' : 'Offline'}</option>`).join('')
  const there = `<div class="drawn-peer">
    ${deviceDrawing(peer.os || input?.os, 'other-display')}
    <label class="computer-label choose-peer" title="${esc(name)}">
      <span>${esc(name)}</span>${homeIcon('down')}
      <select aria-label="Choose computer" id="home-peer">${others}<option value="+">Add computer…</option></select>
    </label>
  </div>`
  const here = `<div class="drawn-peer">
    ${deviceDrawing(state.status.device.os, 'own-display')}
    <span class="computer-label" title="${esc(state.status.device.name)}">${local}</span>
  </div>`
  const linked = peer.link === 'ready' && !state.status.paused
  const saved = screens.share?.reconnect_to?.id === peer.id
  const txt = state.status.paused ? 'Paused' : linked ? (saved ? 'Connected' : 'Available') : saved ? 'Reconnecting' : peer.link === 'connecting' ? 'Connecting' : 'Offline'
  const remoteFirst = input?.side !== 'right' && input?.side !== 'below'
  return `<div class="diagram">
    ${remoteFirst ? there : here}
    <button class="connection ${linked ? 'online' : ''}" data-home="computers" title="Connection details" aria-label="${linked ? 'Connected' : txt}. Show connection details"><i></i>${txt}</button>
    ${remoteFirst ? here : there}
  </div>`
}

// Ignore stale refreshes after a newer stream event or a local change.
function homeUpdate(key, data) {
  home.versions[key] = (home.versions[key] || 0) + 1
  if (key === 'input') {
    kvm.input = data
    if (typeof rememberMacListener === 'function') {
      macSetup.version++
      rememberMacListener(data)
    }
  }
  else if (key === 'clipboard') kvm.clip = data
  else home[key] = data
  if (key === 'camera' || key === 'mic') renderMediaActive()
  if (state.screen === 'home') renderHome()
}
async function refreshReceiving() {
  if (!TAURI) return
  const version = ++home.receiverVersion
  const result = await TAURI.core.invoke('receiving').catch(() => null)
  if (version !== home.receiverVersion || !result) return
  home.receiving = result
  renderMediaActive()
  if (state.screen === 'home') renderHome()
}

async function refreshHome() {
  if (state.status?.device.os === 'macos' && TAURI && state.peers.length && home.keychain !== 'single') {
    // Status reads only the running agent's mode, never Keychain itself.
    api('POST','/v1/setup/keychain',{action:'status'}).then(mode => {
      if (home.keychain !== 'single' && mode !== home.keychain) {
        home.keychain = mode
        if (state.screen === 'settings') render()
        else renderHome()
      }
    }).catch(() => {})
  }
  refreshMicSetup().catch(() => {})
  loadShare()
  if (TAURI && selectedComputer()) controlScreenAudio(selectedComputer().id,'status').catch(() => {})
  const keys = ['input', 'clipboard', 'peripherals', 'mic', 'camera']
  await Promise.all(keys.map(async key => {
    const version = home.versions[key] = (home.versions[key] || 0) + 1
    try {
      const data = await api('GET', '/v1/' + key)
      if (home.versions[key] === version) homeUpdate(key, data)
    } catch (e) {
      if (home.versions[key] !== version) return
      if (key === 'peripherals') home.peripherals = null
      if (key === 'input') home.error = e.message
    }
  }))
  home.loaded = true
  if (TAURI) refreshReceiving()
  restoreHomeSound()
  renderMediaActive()
  if (state.screen === 'home') renderHome()
}

function renderMediaActive() {
  const bar = $('#media-active')
  let rows = ''
  for (const kind of ['mic','camera']) {
    const source = home[kind]?.in_use_by
    const owner = source && state.peers.find(p => p.id === source.id)
    if (source) rows += `<div><span>${homeIcon(kind)}${esc(owner ? homePeerName(owner, state.peers) : source.name)} is using your ${deviceNames[kind].toLowerCase()}</span><button class="btn" data-revoke="${kind}" data-id="${esc(source.id)}">Stop sharing</button></div>`
    const id = home.receiving[kind]
    const peer = state.peers.find(p => p.id === id)
    if (id) rows += `<div><span>${homeIcon(kind)}${deviceNames[kind]} from ${esc(peer ? homePeerName(peer, state.peers) : 'paired computer')}</span><button class="btn" data-stop="${kind}">Stop</button></div>`
  }
  if (rows === bar.lastView) return
  bar.lastView = rows
  bar.hidden = !rows
  bar.innerHTML = rows
  for (const button of bar.querySelectorAll('button')) {
    button.onclick = () => {
      const {revoke, stop, id} = button.dataset
      if (stop) endMedia(stop)
      else if (TAURI) saveChoice('revoke-' + revoke + '-' + id, async () => {
        await TAURI.core.invoke('stop_sharing', {kind: revoke, id})
        await refreshHome()
      })
      else setMedia(id, revoke, false)
    }
  }
}

function homeRow(kind, action, note = '') {
  if (kind!=='resources' && action.includes('role="switch"') && editingChoices(home.peer)) note='Saved for the next connection'
  return `<div class="home-row">
    ${homeIcon(kind)}<div class="device-label"><strong>${esc(deviceNames[kind])}</strong>${note ? `<small>${esc(note)}</small>` : ''}</div>
    <div class="row-control">${action}</div>${homeGear(kind)}</div>${quickSettings(kind)}`
}

function homeSwitch(kind, on, label, disabled = false) {
  const saved=editingChoices(home.peer)
  const field=choiceField[kind]
  if (saved && field) {
    on=kind==='keyboard_mouse' ? saved.keyboard && saved.control :
      saved[field] || (kind==='send-sound' && saved.speaker)
    disabled=false
  }
  return `<button class="home-switch" role="switch" aria-label="${esc(label)}" aria-checked="${!!on}" data-toggle="${kind}" ${disabled || home.pending.has(kind) ? 'disabled' : ''}><span></span></button>`
}
function homeAction(action, label, disabled = false) {
  return `<button class="btn device-action" data-home="${action}" ${disabled ? 'disabled' : ''}>${esc(label)}</button>`
}
function mediaAvailable(kind, id) {
  return !!home[kind]?.sources?.some(p => p.id === id)
}

function shareRows(peer, name, input, mobile) {
  const receive = home.direction === 'receive'
  const role = 'keyboard_mouse'
  const narrow = !!input?.sharing
  const on = kvm.input?.enabled && input?.allowed && input?.sharing?.keyboard
  const unavailable = !narrow || !kvm.input?.premium
  const waiting = input?.state === 'refused' && on && kvm.input?.mode !== 'controlled'
  const label = 'Use one keyboard and mouse in both directions with ' + name
  const hint = unavailable ? (narrow ? 'Requires Evani Premium' : 'Update Evani.Link on this computer') :
    waiting ? input.text || 'Check keyboard and mouse access on ' + name :
    on ? 'Both directions · Typing follows the pointer' :
    input?.allowed || input?.sharing?.keyboard ? 'One direction enabled · Turn on for both' : 'Use either mouse and keyboard'
  let rows = quickRows(peer,name) + homeRow('keyboard', homeSwitch(role, on, label, unavailable && !on), hint)
  const copied = kvm.clip?.peers?.find(x => x.peer.id === peer.id)
  if (receive) {
    rows += homeRow('clipboard', homeAction('paste', 'Copy here', !copied || !!kvm.pasting), copied?.text || 'Nothing shared yet')
  } else {
    rows += homeRow('clipboard', homeSwitch('clipboard', input?.sharing?.clipboard, 'Share clipboard with ' + name, unavailable && !input?.sharing?.clipboard))
  }
  rows += micControls(peer, name, receive, mobile)
  const kind = 'camera'
  const item = deviceNames[kind].toLowerCase()
  const active = home.receiving[kind]
  if (receive) {
    const available = mediaAvailable(kind, peer.id)
    const action = active === peer.id ? homeAction('stop-' + kind, 'Stop') :
      active ? homeAction('stop-' + kind, 'Stop other') :
      !available ? homeAction('help-' + kind, 'Set up') :
      homeAction(kind, 'Open camera', home.pending.has(kind))
    const note = active && active !== peer.id ? 'In use from another computer' :
      active ? 'Connected' : available ? 'Available' : mobile ? 'Use the same local network' : 'Off on ' + name
    rows += homeRow(kind, action, note)
  } else {
    const granted = home.peripherals?.peers?.find(p => p.id === peer.id)?.media?.[kind]
    const old = typeof granted !== 'boolean'
    const supported = home.peripherals?.supports?.[kind] !== false
    const enabled = granted && home[kind]?.sharing !== false
    const pending = home.granting[kind]
    if (pending?.id === peer.id && !pending.cancelled) {
      rows += homeRow(kind, homeAction('cancel-' + kind, 'Cancel'), 'Waiting for permission…')
      return rows
    }
    const note = old ? 'Update Evani.Link on this computer' :
      enabled && home[kind]?.in_use_by?.id === peer.id ? 'In use' :
      !supported ? 'Connect a physical ' + item : mobile ? 'Local network only' : ''
    rows += homeRow(kind, homeSwitch(kind, enabled, 'Share ' + item + ' with ' + name, old || (!supported && !enabled)), note)
  }
  return rows
}

function outputPanel() {
  const outputs = home.outputs
  return `<div class="device-panel"><label for="listen-output">Play the microphone through</label>
    <div class="output-picker">
      <select id="listen-output">
      <option value="">${!outputs ? 'Loading…' : outputs.length ? 'Select an output' : 'Connect an audio output'}</option>
      ${(outputs || []).map(o => `<option value="${esc(o.id)}" ${home.output === o.id ? 'selected' : ''}>${esc(o.name)}</option>`).join('')}
      </select>
      ${homeAction('play', 'Start', !home.output || home.pending.has('mic'))}
      ${homeAction('mic', 'Refresh')}
    </div>
    <p>Choose headphones for a private preview. For calls, turn on Microphone above.</p>
  </div>`
}
// The switch opens a local draft. Choosing a device and granting another
// computer access are distinct so Cancel cannot expose the system microphone.
function micControls(peer, name, receive, mobile) {
  const setup = home.micSetup
  const prefs = setup?.preferences || {}
  const id = peer.id
  const offered = mediaAvailable('mic', id)
  const granted = home.peripherals?.peers?.find(x => x.id === id)?.media?.mic
  const share = granted && home.mic?.sharing !== false
  const picking = home.micDraft?.peer === id && home.panel === 'choose-mic'
  const inApps = prefs.receive === id
  if (receive) {
    const busy = home.receiving.mic
    const action = busy ? homeAction('stop-mic', busy === id ? 'Stop preview' : 'Stop other') :
      offered ? homeAction('mic', 'Listen', home.pending.has('mic')) : ''
    const hint = inApps ? (setup.live ? 'In use' : !offered ? 'Waiting for ' + name :
      home.macInput?.selected ? 'Mac default input' : setup.text || 'Choose Evani.Link Microphone in your app') :
      !offered ? (mobile ? 'Local network only' : 'Off on ' + name) :
      busy ? 'Playing a preview' : prefs.receive ? 'Another mic is selected for calls' : 'Use in call apps'
    const toggle = homeSwitch('use-mic', inApps, 'Use the microphone from ' + name + ' in apps', home.pending.has('mac-input'))
    const options = home.macInput && (inApps || home.macInput.selected)
      ? homeAction('mic-setup',home.panel === 'mic-setup' ? 'Done' : 'Mac input') : ''
    return homeRow('mic', '<div class="mic-actions">' + action + options + toggle + '</div>', hint) +
      (home.panel === 'mic-setup' ? receivePanel(peer, name) : '')
  }
  const pending = home.granting.mic
  if (pending?.id === id && !pending.cancelled) {
    return homeRow('mic', homeAction('cancel-mic', 'Cancel'), 'Waiting for permission…')
  }
  const chosen = setup?.inputs?.find(x => x.id === prefs.input)
  const hint = typeof granted !== 'boolean' ? 'Update Evani.Link on this computer' :
    picking && !share ? (home.micDraft.setupOnly ? 'Choose your default' : 'Choose a mic to finish sharing') :
    share ? [(chosen?.name || (prefs.input ? 'Mic disconnected' : 'System microphone')),
      prefs.follow ? 'Follow mouse' : 'Both computers',
      home.mic?.in_use_by?.id === id ? 'In use' : prefs.local && setup?.live ? 'In use here' : ''].filter(Boolean).join(' · ') :
    mobile ? 'Local network only' : ''
  const change = ''
  const toggle = homeSwitch('mic', share || (picking && !home.micDraft?.setupOnly), 'Share microphone with ' + name, typeof granted !== 'boolean')
  return homeRow('mic', '<div class="mic-actions">' + change + toggle + '</div>', hint) +
    (picking ? pickerPanel(peer, name, share) : '')
}

function driverControls() {
  const windows = state.status.device.os === 'windows'
  if (windows && home.micSetup?.can_install === false) {
    return '<p>This Windows preview needs a Microsoft-signed Evani.Link Microphone driver for call apps. You can still share this computer’s mic or choose Listen.</p>'
  }
  return '<p>Set up <b>Evani.Link Microphone</b> once on this computer. ' +
    (windows ? 'Windows will ask for approval.' : 'Finish any calls first. macOS will ask for approval and audio will pause briefly while it reloads.') +
    '</p><div class="mic-actions">' +
    homeAction('setup-mic', windows ? 'Set up microphone' : 'Set up microphone and reload audio', home.pending.has('setup-mic')) +
    homeAction('check-mic', 'Check again') + '</div>'
}

function macMicControls(peer, enabled, offered) {
  const d = home.macInput
  if (state.status.device.os !== 'macos' || !d || !TAURI) return ''
  const pending = home.pending.has('mac-input') || home.pending.has('use-mic')
  if (d.selected) {
    const note = home.micSetup?.preferences.receive || home.micSetup?.preferences.local
      ? 'Apps using the Mac default hear Evani.Link Microphone.'
      : 'Evani.Link is still the Mac default. Apps will hear silence until you connect a mic or choose another input.'
    return '<p>' + note + '</p>' + (d.restore ?
      homeAction('restore-input', 'Switch back to ' + d.restore, pending) :
      '<p>To change it, go to System Settings → Sound → Input.</p>')
  }
  if (!enabled || !offered || home.micSetup?.preferences.receive !== peer.id) return ''
  return '<p>Codex dictation uses the Mac default, currently <b>' + esc(d.name) + '</b>. If you switch, apps hear silence when ' + esc(homePeerName(peer,state.peers)) + ' disconnects.</p>' +
    homeAction('default-input','Use Evani.Link as Mac default input', pending)
}

async function readMacInput(setup) {
  if (!TAURI || !setup?.installed || state.status.device.os !== 'macos') return null
  return TAURI.core.invoke('mac_input_choice', {action:'status'}).catch(() => null)
}

function changeMacInput(id, restore) {
  const d = home.macInput
  if (!d || state.status.device.os !== 'macos' || !TAURI ||
      home.direction !== 'receive' || home.peer !== id || !['mic-setup','calls'].includes(home.panel) ||
      home.pending.has('use-mic') || home.pending.has('mac-input')) return
  if (restore ? !d.selected || !d.restore : d.selected ||
      home.micSetup?.preferences.receive !== id || !mediaAvailable('mic',id)) return
  return saveChoice('mac-input',async () => {
    const request = {action:restore ? 'restore' : 'use',expected:d.current}
    if (!restore) request.id = id
    try {
      home.macInput = await TAURI.core.invoke('mac_input_choice',request)
      home.micVersion++
    } catch (e) {
      await refreshMicSetup().catch(() => {})
      throw e
    }
  })
}

function receivePanel(peer, name) {
  const setup = home.micSetup
  let body
  if (!mediaAvailable('mic', peer.id)) {
    body = 'On <b>' + esc(name) + '</b>, turn on Microphone under Share from and choose a mic.'
  } else if (!setup?.installed) {
    body = driverControls()
  } else {
    const replace = setup.preferences.receive && setup.preferences.receive !== peer.id
    body = home.macInput?.selected ? '' : '<p>Choose <b>Evani.Link Microphone</b> in your call app. This choice stays on until you switch it off.</p>'
    if (setup.preferences.receive !== peer.id) {
      body += homeAction('enable-mic', (replace ? 'Switch to ' : 'Use mic from ') + name, home.pending.has('use-mic'))
    }
  }
  body += macMicControls(peer, setup?.preferences.receive === peer.id, mediaAvailable('mic', peer.id))
  return '<div class="device-panel mic-setup">' + body + '</div>'
}

function pickerPanel(peer, name, sharing) {
  const d = home.micDraft, setup = home.micSetup
  const inputs = setup?.inputs || []
  const hasInput = inputs.some(x => x.id === d.input)
  const disabled = !hasInput || (d.follow && !setup?.installed) || home.pending.has('save-mic')
  const labels = new Map()
  const choices = inputs.map(x => {
    const number = (labels.get(x.name) || 0) + 1
    labels.set(x.name,number)
    const suffix = inputs.filter(other => other.name === x.name).length > 1 ? ' (' + number + ')' : ''
    return `<option value="${esc(x.id)}" ${x.id === d.input ? 'selected' : ''}>${esc(x.name + suffix)}${x.system_default ? ' · Default' : ''}</option>`
  }).join('')
  const devices = state.peers.map(p => `<option value="${esc(p.id)}" ${d.mouse === p.id ? 'selected' : ''}>${esc(homePeerName(p,state.peers))}</option>`).join('')
  return `<div class="device-panel mic-picker">
      <label for="physical-mic">Which microphone?</label>
      <div class="output-picker">
        <select id="physical-mic">
          <option value="">${inputs.length ? 'Choose a microphone' : 'Connect a physical microphone'}</option>
          ${choices}
        </select>
        ${homeAction('check-mic','Refresh')}
      </div>
      <div class="direction" role="group" aria-label="Where to use this microphone">
        <button data-home="both-mic" aria-pressed="${!d.follow}">Both computers</button>
        <button data-home="follow-mic" aria-pressed="${d.follow}">Follow mouse</button>
      </div>
      ${d.follow ? `<div class="output-picker"><label for="mouse-origin">Mouse connected to</label>
        <select id="mouse-origin"><option value="">This computer</option>${devices}</select></div>
        <p>Use <b>Evani.Link Microphone</b> in both apps. Only the computer under your pointer gets sound. Apps using the physical mic directly stay live.</p>
        ${!setup?.installed ? driverControls() : ''}` :
        '<p>Use this mic here as usual. On <b>' + esc(name) + '</b>, turn on Microphone under Use from. Moving the mouse won’t interrupt a call.</p>'}
      ${home.peripherals?.peers?.some(p=>p.id!==peer.id && p.media?.mic) ? '<p>This choice also applies to the other computers you share your mic with.</p>' : ''}
      <div class="mic-actions mic-footer">
        ${homeAction('dismiss-mic','Cancel')}
        <button class="btn primary" data-home="save-mic" ${disabled ? 'disabled' : ''}>${sharing || d.setupOnly ? 'Save' : 'Share microphone'}</button>
      </div>
    </div>`
}

async function refreshMicSetup() {
  const version = ++home.micVersion
  const setup = await api('GET', '/v1/mic/setup')
  const macInput = await readMacInput(setup)
  if (version === home.micVersion && setup?.preferences) {
    home.macInput = macInput
    home.micSetup = setup
    renderHome()
  }
}

function chooseMicrophone(id, setupOnly=false) {
  const request = ++home.pickerVersion
  return saveChoice('pick-mic', async () => {
    await refreshMicSetup()
    if (request !== home.pickerVersion || home.peer !== id || home.direction !== 'send') return
    const prefs = home.micSetup?.preferences
    if (!prefs) throw new Error('Update Evani.Link on this computer to choose a microphone.')
    home.micDraft = {peer:id, setupOnly, input:prefs.input || '', follow:prefs.follow, mouse:prefs.mouse || ''}
    home.panel = 'choose-mic'
  })
}

function dismissMic() {
  home.pickerVersion++
  home.micDraft = null
  home.panel = null
}

async function configureMic(body) {
  const setup = await api('PUT', '/v1/mic/setup', body)
  home.micVersion++
  home.micSetup = setup
}

function saveMicrophone(id) {
  const d = home.micDraft
  if (home.panel !== 'choose-mic' || d?.peer !== id || !home.micSetup?.inputs.some(x => x.id === d.input)) return
  const update = home.peripherals?.peers?.find(x => x.id === id)?.media?.mic && home.mic?.sharing
  return saveChoice('save-mic', async () => {
    await configureMic({action:'choose',input:d.input,follow:d.follow,mouse:d.follow && d.mouse || null})
    if (home.micDraft !== d || home.peer !== id || home.panel !== 'choose-mic') return
    dismissMic()
    if (!update && !d.setupOnly) await setMedia(id,'mic',true)
  })
}

function useMicrophone(id, allowed, confirmed = false) {
  return saveChoice('use-mic', async () => {
    if (allowed) {
      await refreshMicSetup()
      if (home.peer !== id || home.direction !== 'receive') return
      const setup = home.micSetup
      if (!setup?.installed || !mediaAvailable('mic', id) || (setup.preferences.receive && !confirmed)) {
        home.panel = 'mic-setup'
        return
      }
    } else if (home.micSetup?.preferences.receive !== id) return
    await configureMic({action:'receive',source:allowed ? id : null})
    if (home.peer === id) home.panel = allowed || home.macInput?.selected ? 'mic-setup' : null
  })
}

function callSetup(peer, name) {
  const windows = state.status.device.os === 'windows'
  const mic = receivePanel(peer, name)
  const camera = home.camera
  const native = camera?.virtual_camera
  const setup = windows && ['update_needed','not_set_up','unsafe'].includes(camera?.setup)
  const ready = windows && camera?.setup === 'ready'
  const chosen = native?.source?.id === peer.id
  const offered = mediaAvailable('camera', peer.id)
  const busy = native?.state === 'in_use' || native?.state === 'no_picture'
  let video = ''
  if (!offered) {
    video = 'Turn on Camera on <b>' + esc(name) + '</b> to use it here.'
  } else if (setup) {
    video = 'Windows 11 can add a camera to your call apps. Windows will ask for administrator approval.' +
      '<div>' + homeAction('setup-camera', home.pending.has('setup') ? 'Checking setup…' : 'Set up camera', home.pending.has('setup')) + '</div>'
  } else if (ready && !chosen) {
    video = busy ? 'Close the camera in your call app before switching.' :
      'Use <b>' + esc(name) + '</b> for calls on this PC until Evani.Link quits.' +
      '<div>' + homeAction('select-camera', 'Use for calls', home.pending.has('select-camera')) + '</div>'
  } else if (ready) {
    video = native.name && !['failed','no_picture'].includes(native.state) ?
      'Close the preview, then select <b>' + esc(native.name) + '</b> in your call app.' :
      esc(native.text || 'Check camera access on ' + name + '.')
  } else {
    video = 'Open camera to see the picture here. This build cannot add a camera to call apps on this computer.'
  }
  return '<div class="device-panel call-setup"><strong>Microphone</strong><div>' + mic +
    '</div><strong>Camera</strong><div>' + video +
    '</div></div>'
}

function homePanel(peer, name) {
  if (home.direction !== 'receive') return ''
  const help = home.panel?.startsWith('help-') && deviceNames[home.panel.slice(5)]
  let panel = ''
  if (help) panel = `<div class="device-panel">On <b>${esc(name)}</b>, open Evani.Link and select this computer. Under <b>Share from</b>, turn on <b>${help}</b> and allow access if asked. Keep both computers on the same local network.</div>`
  if (home.panel === 'outputs' && mediaAvailable('mic', peer.id)) panel = outputPanel()
  if (home.panel === 'calls') panel = callSetup(peer, name)
  return panel + `<button class="home-link call-link" data-home="calls" aria-expanded="${home.panel === 'calls'}">Use in Zoom, Discord or other apps ${homeIcon('down')}</button>`
}

function keychainCard(inSettings = false) {
  if (state.status?.device.os !== 'macos') return ''
  if (inSettings && home.keychain === 'single') {
    return '<div class="card"><h3>Mac Keychain</h3><p>Link will read your saved connections from one Keychain item at startup.</p></div>'
  }
  if (home.keychain !== 'separate' || (!inSettings && dismissed.has('keychain-choice'))) return ''
  return `<div class="card keychain-choice">
    <h3>Reduce Keychain prompts</h3>
    <p>Save both connection keys in one new Mac Keychain item. Link will read it once at startup. The two original items stay available for older versions.</p>
    <div class="row"><button class="btn primary" data-keys="combine" ${home.pending.has('keys') ? 'disabled' : ''}>Use one Keychain item</button>
    ${inSettings ? '' : '<button class="btn" data-keys="later">Not now</button>'}</div>
  </div>`
}
async function keychainAction(action) {
  if (action === 'later') return dismiss('keychain-choice')
  if (action !== 'combine' || home.keychain !== 'separate' || state.status?.device.os !== 'macos') return
  await saveChoice('keys',async () => {
    const mode = await api('POST','/v1/setup/keychain',{action:'combine'})
    if (mode !== 'single') throw new Error('Keychain setup is unavailable. Your original items are unchanged.')
    home.keychain = mode
    toast('Saved. Evani.Link will use one Keychain item next time.')
  })
  if (state.screen === 'settings') {
    const card=$('#screen-settings .keychain-choice')
    if (card && home.keychain === 'single') card.outerHTML=keychainCard(true)
  }
}

// The user's last Advanced selection is distinct from the current availability
// of the other computer. Store only booleans scoped to both IDs and pairing.
const connectionChoices = new Map()
const choiceField = {keyboard_mouse:'keyboard',keyboard:'keyboard',control:'control',clipboard:'clipboard',camera:'camera',
  mic:'mic','use-mic':'receiveMic','share-screen':'screen','view-screen':'view',
  'send-sound':'sound','play-sound':'listen'}
function editingChoices(id) {
  if (!id || !home.advanced || home.pending.has('disconnect') || screens.share?.reconnect_to ||
      !rememberedAudio(id,'disconnected')) return null
  return readChoices(id)
}
function editSavedSwitch(id, kind, enabled) {
  const prior=editingChoices(id)
  const field=choiceField[kind]
  if (!field || !prior) return false
  const next={...prior,[field]:enabled}
  if(kind==='keyboard_mouse') next.control=enabled
  if (kind==='send-sound') {
    next.speaker=enabled
    next.follow=false
  } else if (kind==='play-sound') next.follow=false
  else if (kind==='share-screen' && !enabled && next.sound) next.speaker=true
  saveChoices(id,next)
  renderHome()
  return true
}
const connectionFields = ['keyboard','control','clipboard','screen','sound','speaker','listen','view','camera','mic','receiveMic','follow']
function readChoices(id) {
  const key = audioChoiceKey(id,'choices')
  if (!key) return null
  if (connectionChoices.has(key)) return connectionChoices.get(key)
  try {
    const saved = JSON.parse(localStorage.getItem('evani.'+key))
    if (saved && connectionFields.every(k=>typeof saved[k]==='boolean')) return saved
  } catch (_) {}
  return null
}
function saveChoices(id, values) {
  const key = audioChoiceKey(id,'choices')
  if (!key) return
  const selection = Object.fromEntries(connectionFields.map(k=>[k,!!values[k]]))
  connectionChoices.set(key,selection)
  try { localStorage.setItem('evani.'+key,JSON.stringify(selection)) } catch (_) {}
}
function currentChoices(id,share=screens.share) {
  const item=kvm.input?.peers?.find(x=>x.id===id)
  const grants=home.peripherals?.peers?.find(x=>x.id===id)?.media
  if (!item?.sharing || !grants || !share) return null
  const saved=share.reconnect_to?.id===id
  const screen=saved ? share.reconnect_screen : share.sharing && share.screen_to?.id===id
  const speaker=saved ? share.reconnect_speaker : share.sound_to?.id===id
  const listen=wantsSpeaker(id) || screenAudioStates.get(id)?.standalone
  return {keyboard:item.sharing.keyboard,control:item.allowed,clipboard:item.sharing.clipboard,
    screen,sound:screen && (saved ? share.reconnect_sound : share.sound),speaker,listen,
    view:rememberedAudio(id,'view'),camera:grants.camera && home.camera?.sharing!==false,
    mic:grants.mic && home.mic?.sharing!==false,receiveMic:home.micSetup?.preferences?.receive===id,
    follow:false}
}
async function keepAdvanced(id) {
  if (selectedComputer()?.id!==id || state.down || state.status?.paused || home.pending.has('disconnect')) return
  const share=screens.share
  const choice=currentChoices(id)
  if (!choice) return
  saveChoices(id,choice)
  if (!share.reconnect_to && (!share.sharing || share.screen_to?.id===id) &&
      (!share.sound_to || share.sound_to.id===id) &&
      kvm.input.peers.some(p=>p.id===id && p.place==='home') &&
      state.peers.some(p=>p.id===id && p.link==='ready')) {
    await shareChange({to:id,sharing:!!choice.screen,sound:!!choice.sound,reconnect:true})
  }
}

// The individual device grants are made once, on this computer only.
// Reconnection restores only the owner's saved screen and sound choices.
function simplifiedButton(settings = false) {
  const peer = selectedComputer()
  if (!peer || state.status?.pairings_refused) return ''
  const id = peer.id
  const p = kvm.input?.peers?.find(x => x.id === id)
  const info = home.peripherals?.peers?.find(x => x.id === id)
  const name = esc(homePeerName(peer,state.peers))
  const ready = p?.allowed && p.sharing?.keyboard && p.sharing.clipboard &&
    screens.share?.screen_to?.id === id && (screens.share?.sound || wantsSpeaker(id)) && screens.share?.sharing &&
    ['camera','mic'].every(kind => home.peripherals?.supports?.[kind] === false || info?.media?.[kind])
  const busy = home.pending.has('simplified')
  const offline = peer.link !== 'ready' || state.status?.paused || info?.state === 'not_home_network'
  const note = busy ? 'Applying sharing choices…' : editingChoices(id) ?
    'Your choices are saved. Connect to apply them.' : ready ?
    'All supported devices are on. Changes are saved for ' + name + '.' :
    'Changes are saved for ' + name + '. Connect will use these settings next time.'
  return '<div class="simple-share' + (settings ? ' card' : '') + '">' +
    '<button type="button" class="btn" aria-pressed="' + !!ready + '" data-home="simplified" data-target="' + esc(id) + '" ' +
    (busy || offline ? 'disabled' : '') + '>' + (settings ? 'Simplified' : 'Enable all') + '</button>' +
    '<span class="muted small" role="status">' + (offline ? 'Both computers must be connected on the home network.' : note) +
    (settings ? ' Files and websites follow the pointer. Use the individual switches on Home to stop sharing. Job limits and temporary Codex control stay separate.' : '') +
    '</span></div>'
}

async function simplified(id, remember = false, choices = null) {
  const valid = () => state.peers.some(p => p.id === id && p.link === 'ready') &&
    selectedComputer()?.id === id && !state.status?.paused && !state.down && !state.status?.pairings_refused
  if (!valid()) return
  await saveChoice('simplified', async () => {
    const [input, per, share] = await Promise.all(['/v1/input','/v1/peripherals','/v1/screen/share'].map(path => api('GET',path)))
    const peer = input.peers.find(p => p.id === id)
    const info = per.peers.find(p => p.id === id)
    if (!valid() || !peer?.sharing || !info?.media || !input.premium || !share ||
        peer.place === 'internet' || info.state === 'not_home_network' || info.state === 'update_needed')
      throw new Error('Connect both computers on the home network and update Link before sharing.')
    if (info.chosen && !info.allowed) throw new Error('This computer is blocked under Allow peripherals. Review it in Computers first.')
    if ((share.sharing && share.screen_to?.id !== id) || (share.sound_to && share.sound_to.id !== id) ||
        (share.reconnect_to && share.reconnect_to.id !== id))
      throw new Error('Stop the previous screen or sound share first. Its viewers have not changed.')
    const errors = []
    const step = async (label, run) => {
      if (!valid()) throw new Error('The selected computer changed. Check the switches on Home.')
      try { await run() } catch (e) { errors.push(label + ' — ' + (e.message || String(e))) }
    }
    const both = !choices || (choices.keyboard && choices.control)
    const devices = both ? ['keyboard_mouse','clipboard'] : ['keyboard','control','clipboard']
    for (const device of devices) {
      if (device==='keyboard_mouse') {
        if (!(peer.allowed && input.enabled && peer.sharing.keyboard)) {
          await step('Keyboard and mouse',async()=>{
            homeUpdate('input',await api('PUT','/v1/input',{share:{id,device,allowed:true}}))
          })
        }
        continue
      }
      if (choices && !choices[device]) continue
      if (device === 'control' ? peer.allowed && input.enabled : peer.sharing[device]) continue
      await step(device === 'control' ? 'Remote mouse' : deviceNames[device], async () => {
        homeUpdate('input', await api('PUT','/v1/input',{share:{id,device,allowed:true}}))
      })
    }
    const preselected = rememberedAudio(id,'simple.output',null)
    const role=preselected===null?fixedSpeakerRole(id):preselected?'listen':'send'
    const screen = choices ? choices.screen : true
    const sound = choices ? choices.sound : role!=='listen'
    const speaker = choices ? choices.speaker || (choices.follow && choices.sound && role==='send') : role==='send'
    const listen = choices ? choices.listen || (choices.follow && choices.sound && role==='listen') : role==='listen'
    if (remember || !share.sharing || !share.sound) await step('Screen and sound', () =>
      shareChange({sharing:screen, to:id, sound:screen && sound, ...(remember ? {reconnect:true} : {})}))
    if (speaker && share.sound_to?.id!==id) await step('Computer sound',()=>sendSpeaker(id))
    const micChoice=rememberedAudio(id,'simple.microphone',null)
    const borrowMic = micChoice!==null ? !micChoice && home.micSetup?.installed && mediaAvailable('mic',id) : choices ? choices.receiveMic :
      deskSpeakerRole(id)==='listen' && home.micSetup?.installed && mediaAvailable('mic',id) &&
      !home.micSetup?.preferences?.receive && !home.micSetup?.preferences?.follow
    if (borrowMic && home.micSetup?.preferences?.receive!==id) {
      await step('Microphone for calls',async()=>{
        await refreshMicSetup()
        const current=home.micSetup?.preferences?.receive
        if (!valid() || !home.micSetup?.installed || (current && current!==id))
          throw new Error('Your saved microphone for calls is unavailable.')
        await configureMic({action:'receive',source:id})
      })
    }
    for (const device of ['camera','mic']) {
      if (choices && !choices[device]) continue
      if (per.supports?.[device] === false) continue
      await step(deviceNames[device], async () => {
        if (device === 'mic') {
          const setup = await api('GET','/v1/mic/setup')
          const prefs = setup?.preferences || {}
          if (choices && prefs.input && !setup?.inputs?.some(x=>x.id===prefs.input))
            throw new Error('Waiting for your saved microphone.')
          const source = setup?.inputs?.find(x => x.id === prefs.input) ||
            setup?.inputs?.find(x => x.system_default) || setup?.inputs?.[0]
          if (!source) throw new Error('Choose a microphone on Home.')
          if (!valid()) throw new Error('The selected computer changed.')
          // Both computers keep the same mic irrespective of pointer location.
          // An explicit Advanced choice remains available for other setups.
          const follow = !!choices && !!prefs.follow
          if (source.id !== prefs.input || follow !== prefs.follow)
            await configureMic({action:'choose', input:source.id, follow, mouse:follow ? prefs.mouse || null : null})
        }
        if (!valid()) throw new Error('The selected computer changed.')
        if (!info.media[device] || home[device]?.sharing === false)
          homeUpdate('peripherals', await api('PUT','/v1/peripherals/media',{id,device,allowed:true}))
      })
    }
    if (remember && valid()) {
      rememberAudio(id,'disconnected',false)
      rememberAudio(id,'listen',!!listen)
      for (const device of ['output','microphone']) {
        const picked=rememberedAudio(id,'simple.'+device,null)
        const manual=rememberedAudio(id,'manual.'+device)
        if (!manual && (picked!==null || !choices && peer?.place==='home')) {
          const here=picked??simpleAudioHere(id,device)
          await step(device==='output'?'Sound':'Microphone',()=>applyAudioOwner(id,device,here))
        }
      }
      if (choices?.view) rememberAudio(id,'view',true)
      const current=currentChoices(id)
      if (current) saveChoices(id,current)
      if (choices?.view && state.screen==='home') await lookAgain()
      restoreHomeSound()
    }
    if (errors.length) throw new Error('Check these switches. ' + errors.join(' · '))
    if (state.screen !== 'home') toast('Sharing enabled for this computer.')
  })
  if (state.screen === 'settings') renderSettings()
}

function simpleAudioHere(id,device) {
  const share=screens.share
  const active=share?.reconnect_to?.id===id
  const chosen=active ? share[device+'_here'] : undefined
  if(typeof chosen==='boolean') return chosen
  const remembered=rememberedAudio(id,'simple.'+device,null)
  if(remembered!==null) return remembered
  if(device==='microphone' && home.micSetup?.preferences?.receive===id) return false
  if(device==='output' && active && share.reconnect_speaker) return false
  const role=deskSpeakerRole(id)
  if(role) return device==='output' ? role==='listen' : role==='send'
  return String(state.status.device.id || '')<id
}

function simpleAudioPanel(peer,name,active,busy) {
  const id=peer.id
  const here=state.status.device.os==='macos'?'This Mac':'This PC'
  const side=kvm.input?.peers?.find(x=>x.id===id)?.side
  const order=side==='right'||side==='below'?[true,false]:[false,true]
  const row=(device,label,icon)=>{
    const selected=simpleAudioHere(id,device)
    const buttons=order.map(local=>{
      const checked=selected===local
      const title=esc(local?here:name)
      const disabled=busy || home.pending.has('audio-owner') || state.status.paused ||
        (active && peer.link!=='ready')
      return `<button type="button" class="owner-choice" id="owner-${device}-${local?'here':'there'}" data-home="audio-owner" data-target="${esc(id)}" data-device="${device}" data-here="${local}" title="${title}" aria-pressed="${checked}" ${disabled?'disabled':''}>
        ${checked?'<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 8.5 6.4 12 13 4.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>':''}<span>${title}</span></button>`
    }).join('')
    return `<div class="owner-row"><span class="owner-label" id="label-${device}">${homeIcon(icon)}${label}</span>
      <div class="owner-options" role="group" aria-labelledby="label-${device}">${buttons}</div></div>`
  }
  let help=''
  if(active && screens.share.microphone_here===false && home.micSetup && !home.micSetup.installed)
    help=`<div class="owner-note">Call apps on ${here==='This PC'?'this PC':'this Mac'} need Evani.Link Microphone. ${homeAction('owner-setup','Microphone setup')}</div>`
  return `<section class="owner-panel" aria-label="Sound and microphone">${row('output','Play sound on','sound')}${row('microphone','Use microphone from','mic')}${help}</section>`
}

async function applyAudioOwner(id,device,here) {
  if(selectedComputer()?.id!==id || screens.share?.reconnect_to?.id!==id ||
      state.down || state.status?.paused || !state.peers.some(p=>p.id===id && p.link==='ready')) return
  const next=await api('PUT','/v1/screen/sound',{home:{peer:id,device,here}})
  if(next?.reconnect_to?.id!==id || next[device+'_here']!==here) throw new Error('Waiting for both computers to support this choice.')
  if(screens.share?.reconnect_to?.id!==id) return
  rememberAudio(id,'simple.'+device,here)
  rememberAudio(id,'manual.'+device,false)
  if(device==='output') {
    rememberAudio(id,'listen',here)
    rememberAudio(id,'speakerMuted',false)
    rememberAudio(id,'manualStop',false)
    screenPreference('muted.'+id,false,false)
    if(here) speakerOutput(id,'')
  }
  onScreenEvent({type:'screen_share',share:next})
  if(device==='microphone') await refreshMicSetup()
  else if(TAURI && here && screenAudioStates.get(id)?.standalone)
    await controlScreenAudio(id,'listen','')
  restoreHomeSound()
}

function chooseAudioOwner(button,peer) {
  const {target,device,here}=button.dataset
  const id=peer.id
  if(target!==id || !['output','microphone'].includes(device) || !['true','false'].includes(here) ||
     home.pending.has('simplified') || home.pending.has('disconnect') || state.status.paused) return
  if(screens.share?.reconnect_to?.id!==id) {
    rememberAudio(id,'manual.'+device,false)
    rememberAudio(id,'simple.'+device,here==='true')
    renderHome()
    return
  }
  return saveChoice('audio-owner',async()=>{
    if(device==='microphone' && here==='true' && peer.link==='ready' &&
        home.peripherals?.peers?.find(p=>p.id===id)?.media?.mic===false) {
      homeUpdate('peripherals',await api('PUT','/v1/peripherals/media',{id,device:'mic',allowed:true}))
    }
    await applyAudioOwner(id,device,here==='true')
  })
}

function connectionPanel(peer, name) {
  const id = peer.id
  const active = screens.share?.reconnect_to?.id === id
  const saved = readChoices(id)
  const offline = peer.link !== 'ready' || state.status.paused
  const busy = home.pending.has('simplified') || home.pending.has('disconnect')
  const available = !offline && !state.down && screens.share && kvm.input && home.peripherals
  const action = active ? 'disconnect' : 'connect'
  const caption = busy ? (home.pending.has('disconnect') ? 'Disconnecting…' : 'Connecting…')
    : active ? 'Disconnect' : 'Connect to ' + name
  const audio = screenAudioStates.get(id)
  const recovering = ['disconnected','source','output','reconnecting'].includes(audio?.status)
  const message = active
    ? state.status.paused ? 'Sharing paused' : offline ? 'Waiting for ' + name
      : recovering ? 'Reconnecting sound…' : 'Connected to ' + name
    : 'Use both computers together'
  const note = active
    ? state.status.paused ? 'Your settings are saved. Resume Link to reconnect.'
      : offline ? 'Link will reconnect automatically when both computers are available.'
      : recovering ? 'Link will keep trying. Your speaker choice is saved.'
      : (typeof screens.share.output_here==='boolean' || typeof screens.share.microphone_here==='boolean') &&
          screens.share.audio_confirmed===false ? 'Waiting for ' + name + ' to confirm the audio settings.'
      : typeof screens.share.output_here==='boolean'
        ? 'Link reconnects these devices automatically.'
      : fixedSpeakerRole(id)==='send' && screens.share.reconnect_speaker
        ? 'Auto-reconnect is on. Both computers use the Mac’s speakers.'
      : fixedSpeakerRole(id)==='listen' && wantsSpeaker(id) && !speakerMuted(id)
        ? 'Auto-reconnect is on. Both computers use this Mac’s speakers.'
      : screens.share.reconnect_speaker ? 'Auto-reconnect is on. Computer sound is shared with ' + name + '.'
      : audio?.standalone && !audio.muted ? 'Auto-reconnect is on. Sound from ' + name + ' plays here.'
      : 'Auto-reconnect is on. Your sound settings are saved.'
    : saved ? 'Use your last Advanced settings. Link reconnects automatically on your home network.'
      : 'Share your keyboard, mouse, clipboard, files, screen, sound, camera and microphone. Reconnect automatically on your home network.'
  return `<section class="pair-action ${active?'is-saved':''}" aria-label="Full connection">
    <h1>${esc(message)}</h1>
    <p role="status">${esc(note)}</p>
    ${simpleAudioPanel(peer,name,active,busy)}
    <button class="connect-button" type="button" data-home="${action}" data-target="${esc(id)}" ${busy || (!active && !available) ? 'disabled' : ''}>${esc(caption)}</button>
  </section>`
}

async function disconnectHome(id) {
  if (home.pending.has('simplified') || screens.share?.reconnect_to?.id !== id) return
  await saveChoice('disconnect',async()=>{
    const same = () => state.peers.some(p=>p.id === id) && selectedComputer()?.id === id
    const share = await api('GET','/v1/screen/share')
    if (!same() || share.reconnect_to?.id !== id || (share.screen_to && share.screen_to.id !== id)) return
    const current=currentChoices(id,share)
    if (!current) throw new Error('Waiting for the current device settings.')
    saveChoices(id,current)
    rememberAudio(id,'disconnected',true)
    rememberAudio(id,'listen',false)
    rememberAudio(id,'view',false)
    if (viewer.id === id) stopWatching()
    if (kvm.input?.other?.id === id) homeUpdate('input', await api('POST','/v1/input/release'))
    if (TAURI && screenAudioStates.get(id)?.standalone) await controlScreenAudio(id,'stop')
    if (share.sound_to?.id === id) await sendSpeaker(null)
    await shareChange({sharing:false,reconnect:false,to:id})
    const errors = []
    const attempt = async fn => {
      try { await fn() } catch(e) { errors.push(e.message || String(e)) }
    }
    if (current.receiveMic) await attempt(()=>configureMic({action:'receive',source:null}))
    for (const kind of ['camera','mic']) {
      if (home.receiving[kind] === id) await attempt(()=>endMedia(kind))
      if (home.peripherals?.peers?.find(p=>p.id===id)?.media?.[kind])
        await attempt(async()=>homeUpdate('peripherals',await api('PUT','/v1/peripherals/media',{id,device:kind,allowed:false})))
    }
    for (const device of ['keyboard_mouse','clipboard']) {
      await attempt(async()=>homeUpdate('input',await api('PUT','/v1/input',{share:{id,device,allowed:false}})))
    }
    if (home.peripherals?.peers?.find(p=>p.id===id)?.allowed)
      await attempt(async()=>homeUpdate('peripherals',await api('GET','/v1/peripherals')))
    if (errors.length) throw new Error(errors.join(' · '))
  })
}

function drawHome() {
  if (state.down) return ''
  if (!state.status || !home.loaded) return '<div class="empty" role="status">Connecting…</div>'
  if (state.status.pairings_refused) return '<div class="home-empty"><h1>Check your paired computers</h1><p>Evani.Link paused access because the saved pairing list could not be verified.</p>' + homeAction('computers','Review connections') + '</div>'
  const peer = selectedComputer()
  if (!peer) {
    home.peer = null
    return `<div class="home-empty">${deviceDrawing(state.status.device.os, 'own-display')}
      <h1>Connect another computer</h1>
      <p>Use one keyboard and mouse, share your clipboard or borrow a camera and microphone.</p>
      <button class="btn primary" data-home="add">Add computer</button></div>`
  }
  if (home.peer !== peer.id) {
    home.peer = peer.id
    home.panel = null
    home.output = ''
  }
  const input = kvm.input?.peers?.find(p => p.id === peer.id)
  const info = home.peripherals?.peers?.find(p => p.id === peer.id)
  const name = homePeerName(peer,state.peers)
  const mac = state.status.device.os === 'macos'
  const local = mac ? 'This Mac' : 'This PC'
  const receive = home.direction === 'receive'
  const setup = mac && kvm.input?.enabled && kvm.input.premium && kvm.input.capture_ready === false
  let notice = ''
  if (setup) notice = macInputStatus(kvm.input, true)
  else if (info?.state === 'update_needed') notice = `<div class="home-warning">${esc(info.text)}${homeAction('computers','Details')}</div>`
  else if (peer.link !== 'ready' && state.status.firewall?.fix_available) notice = '<div class="home-warning">Windows may be blocking new connections.' + homeAction('computers', 'Check firewall') + '</div>'
  else if (peer.link !== 'ready' && !state.status.paused && screens.share?.reconnect_to?.id !== peer.id) notice = `<div class="home-warning">Open Evani.Link on ${esc(name)}.${homeAction('computers','Details')}</div>`
  else if (kvm.input?.other && ['controlled','controlling'].includes(kvm.input.mode)) {
    const controller = state.peers.find(p => p.id === kvm.input.other.id)
    const other = esc(controller ? homePeerName(controller, state.peers) : kvm.input.other.name)
    notice = `<div class="home-warning">${kvm.input.mode === 'controlled' ? other + ' is controlling this computer' : 'Controlling ' + other}${homeAction('release','Stop control')}</div>`
  }
  return `<div class="home-mode ${home.advanced?'advanced-mode':'simple-mode'}">
    ${diagram(peer, name, local, input)}
    ${notice}
    ${home.error ? `<div class="home-error" role="alert"><span>${esc(home.error)}</span>${homeAction('dismiss','Dismiss')}</div>` : ''}
    ${viewer.id ? `<div id="home-preview" data-view="${esc(viewer.id)}"></div>` : ''}
    ${home.advanced ? '' : connectionPanel(peer,name)}
    <button class="home-link advanced-link" type="button" data-home="advanced" aria-controls="home-advanced" aria-expanded="${!!home.advanced}">${home.advanced?'Back to simple view':'Advanced'}${homeIcon('down')}</button>
    <div id="home-advanced" ${home.advanced?'':'hidden'}>
    ${simplifiedButton()}
    ${keychainCard()}
    <section class="share-card" aria-label="Share devices">
      <div class="direction" role="group" aria-label="Sharing direction">
        <button data-home="send" aria-pressed="${!receive}">Share from ${mac ? 'this Mac' : 'this PC'}</button>
        <button data-home="receive" aria-pressed="${receive}" title="Use from ${esc(name)}">Use from ${esc(name)}</button>
      </div>
      ${shareRows(peer, name, input, info?.state === 'not_home_network')}
      ${homePanel(peer,name)}
    </section>
    <button class="home-link arrange-link" data-home="input">${homeIcon('arrange')}Arrange displays</button></div></div>`
}

function renderHome() {
  if (state.screen !== 'home' || state.macStartup) return
  const el = $('#screen-home')
  const html = drawHome()
  if (home.lastView === html && (!viewer.id || el.contains(viewer.el))) return
  const current = el.contains(document.activeElement) ? document.activeElement : null
  const focus = current?.id ? '#' + current.id :
    current?.dataset.macAccess ? '[data-mac-access="' + current.dataset.macAccess + '"]' :
    current?.dataset.home ? '[data-home="' + current.dataset.home + '"]' :
    current?.dataset.toggle ? '[data-toggle="' + current.dataset.toggle + '"]' : null
  home.lastView = html
  el.innerHTML = html
  if (viewer.id && el.querySelector('#home-preview')) {
    el.querySelector('#home-preview').appendChild(viewerElement())
    updateViewerText()
  }
  if (focus) el.querySelector(focus)?.focus({ preventScroll: true })
}

async function saveChoice(key, action) {
  if (home.pending.has(key)) return
  const owner=home.peer
  home.pending.add(key)
  home.error = ''
  renderHome()
  try {
    await action()
    if (home.advanced && owner && selectedComputer()?.id===owner) {
      if(['play-sound','send-sound','home-speakers','home-mac-speakers'].includes(key)) rememberAudio(owner,'manual.output',true)
      if(['save-mic','use-mic','mic','revoke-mic-'+owner].includes(key)) rememberAudio(owner,'manual.microphone',true)
    }
    if (home.advanced && owner && selectedComputer()?.id===owner &&
        ['keyboard_mouse','keyboard','control','clipboard','share-screen','play-sound','send-sound','camera','mic','revoke-camera-'+owner,'revoke-mic-'+owner,'save-mic','use-mic','home-screen-default','home-mac-speakers'].includes(key)) {
      await keepAdvanced(owner)
    }
  } catch (e) {
    home.error = e.message || String(e)
    if (state.screen !== 'home') toast(home.error)
  } finally {
    home.pending.delete(key)
    renderHome()
  }
}

function setMedia(id, kind, allowed) {
  // A stop must remain available while another OS authorization is pending.
  if (allowed && home.pending.has(kind)) return
  const request = allowed ? {id, cancelled: false} : null
  if (request) home.granting[kind] = request
  else if (home.granting[kind]?.id === id) home.granting[kind].cancelled = true
  return saveChoice(allowed ? kind : 'revoke-' + kind + '-' + id, async () => {
    try {
      const changed = await api('PUT', '/v1/peripherals/media', { id, device: kind, allowed })
      if (request?.cancelled) return
      homeUpdate('peripherals', changed)
      const version = home.versions[kind]
      const current = await api('GET', '/v1/' + kind)
      if (home.versions[kind] === version) homeUpdate(kind, current)
    } catch (e) {
      if (!request?.cancelled) throw e
    } finally {
      if (request && home.granting[kind] === request) delete home.granting[kind]
    }
  })
}
function setInputChoice(id, kind, allowed) {
  return saveChoice(kind, async () => {
    const result = await api('PUT', '/v1/input', { share: { id, device: kind, allowed } })
    homeUpdate('input', result)
  })
}
function endMedia(kind) {
  return saveChoice('stop-' + kind, async () => {
    await TAURI.core.invoke('stop_media', {kind})
    await refreshReceiving()
  })
}
function startMedia(id, kind) {
  return saveChoice(kind, async () => {
    if (!TAURI) throw new Error('Open the Evani.Link desktop app to use this device.')
    if (!mediaAvailable(kind, id)) throw new Error('The other computer is no longer sharing this device.')
    if (kind === 'mic' && !home.outputs?.some(o => o.id === home.output)) throw new Error('Choose an output first.')
    await TAURI.core.invoke('start_media', {kind, id, output: kind === 'mic' ? home.output : null})
    if (home.peer === id) home.panel = null
    await refreshReceiving()
  })
}

async function homeClick(button) {
  const {home: action, toggle} = button.dataset
  if (['add','computers','input'].includes(action)) return show(action)
  if (action === 'dismiss') { home.error = ''; renderHome(); return }
  const peer = selectedComputer()
  if (!peer || peer.id !== home.peer || state.down) return
  const {id} = peer
  if (action === 'audio-owner') return chooseAudioOwner(button,peer)
  if (action === 'owner-setup') {
    home.advanced=true
    home.direction='receive'
    home.panel='calls'
    return saveChoice('calls', refreshMicSetup)
  }
  if (action === 'advanced') {
    home.advanced = !home.advanced
    dismissMic()
    home.panel = null
    renderHome()
    return
  }
  if (action === 'connect' || action === 'disconnect') {
    if (button.dataset.target !== id || home.pending.has('disconnect') || home.pending.has('simplified')) return
    return action === 'connect' ? simplified(id,true,readChoices(id)) : disconnectHome(id)
  }
  if (action === 'simplified') {
    if (button.dataset.target === id) return simplified(id,true)
    return
  }
  if (action?.startsWith('prefs-') || ['wide-screen','retry-sound','speaker-only','local-mute','send-speaker','stop-speaker'].includes(action)) return quickClick(action,id)
  if (toggle) {
    const allowed = button.getAttribute('aria-checked') !== 'true'
    if (editSavedSwitch(id,toggle,allowed)) return
    if (['view-screen','share-screen','play-sound','send-sound','resources'].includes(toggle)) return quickToggle(toggle, allowed, peer)
    if (toggle === 'mic') {
      if (allowed) {
        const saved = home.micSetup?.preferences?.input
        if (saved && home.micSetup.inputs?.some(x => x.id === saved) && !home.micDraft) return setMedia(id,'mic',true)
        return chooseMicrophone(id)
      }
      dismissMic()
      if (!home.peripherals?.peers?.find(x => x.id === id)?.media?.mic || !home.mic?.sharing) return renderHome()
      return setMedia(id, 'mic', false)
    }
    if (toggle === 'use-mic') return useMicrophone(id, allowed)
    if (toggle === 'camera') return setMedia(id, toggle, allowed)
    return setInputChoice(id, toggle, allowed)
  }
  if (action === 'default-input' || action === 'restore-input') return changeMacInput(id,action === 'restore-input')
  if (action === 'send' || action === 'receive') {
    home.direction = action
    dismissMic()
    home.output = ''
    home.error = ''
  } else if (action === 'calls') {
    home.panel = home.panel === 'calls' ? null : 'calls'
    if (home.panel) return saveChoice('calls', refreshMicSetup)
  } else if (action === 'choose-mic') {
    return chooseMicrophone(id)
  } else if (action === 'dismiss-mic') {
    dismissMic()
  } else if (action === 'save-mic') {
    return saveMicrophone(id)
  } else if (action === 'follow-mic' || action === 'both-mic') {
    if (home.micDraft?.peer !== id) return
    home.micDraft.follow = action === 'follow-mic'
  } else if (action === 'enable-mic') {
    return useMicrophone(id, true, true)
  } else if (action === 'check-mic') {
    return saveChoice('check-mic',refreshMicSetup)
  } else if (action === 'setup-mic') {
    if (!TAURI || home.micSetup?.can_install === false || home.micSetup?.installed) return
    return saveChoice('setup-mic', async () => {
      await TAURI.core.invoke('setup_microphone')
      await refreshMicSetup()
      if (!home.micSetup?.installed) toast('Finish setup, then choose Check again.')
    })
  } else if (action === 'mic') {
    home.panel = 'outputs'
    home.outputs = null
    home.output = ''
    return saveChoice('outputs', async () => {
      const outputs = await api('GET', '/v1/mic/outputs')
      if (home.peer === id && home.panel === 'outputs') home.outputs = outputs
    })
  } else if (action === 'cancel-camera' || action === 'cancel-mic') {
    const kind = action.slice(7)
    if (home.granting[kind]?.id === id) return setMedia(id, kind, false)
  } else if (action === 'play') return startMedia(id, 'mic')
  else if (action === 'camera') return startMedia(id, 'camera')
  else if (action === 'stop-camera' || action === 'stop-mic') return endMedia(action.slice(5))
  else if (action === 'select-camera') {
    if (state.status.device.os !== 'windows' || !mediaAvailable('camera', id)) return
    return saveChoice(action, async () => {
      homeUpdate('camera', await api('PUT', '/v1/camera/source', {id}))
    })
  } else if (action === 'setup-camera') {
    if (state.status.device.os !== 'windows' || !TAURI) return
    return saveChoice('setup', async () => {
      await TAURI.core.invoke('setup_camera')
      // The agent caches the read-only Windows component check for five seconds.
      for (let attempt = 0; attempt < 8; attempt++) {
        const version = home.versions.camera
        const camera = await api('GET', '/v1/camera')
        if (version === home.versions.camera) homeUpdate('camera', camera)
        if (camera.setup === 'ready') {
          toast('Windows camera setup finished.')
          return
        }
        await new Promise(resolve => setTimeout(resolve, 1000))
      }
      throw new Error('Windows has not confirmed the camera setup. Close the call app and check again.')
    })
  } else if (action === 'paste') {
    await pasteFrom(id, peer.name)
  } else if (action === 'release') {
    return saveChoice(action, async () => homeUpdate('input', await api('POST','/v1/input/release')))
  } else home.panel = action === home.panel ? null : action
  renderHome()
}
window.addEventListener('DOMContentLoaded', () => {
  const el = $('#screen-home')
  el.addEventListener('click', e => {
    const target = e.target.closest('button')
    if (target?.dataset.macAccess) return macAccessAction(target.dataset.macAccess)
    if (target?.dataset.keys) return keychainAction(target.dataset.keys)
    if (target && !target.disabled) homeClick(target)
  })
  window.addEventListener('focus', () => {
    if (state.screen === 'home' && home.loaded && !state.down) refreshMicSetup().catch(() => {})
    if (state.screen === 'home' && home.loaded && !state.down && home.peer &&
        rememberedAudio(home.peer,'view') && !viewer.id) loadShare()
  })
  setInterval(() => {
    if (state.screen === 'home' && !document.hidden && !state.down &&
        (home.micSetup?.preferences.receive || home.micSetup?.preferences.local) && !home.pending.size) {
      refreshMicSetup().catch(() => {})
    }
  }, 3000)
  el.addEventListener('change', e => {
    if (['home-screen-default','home-monitor-default','home-quality','home-speakers','home-mac-speakers'].includes(e.target.id)) return quickDefault(e.target)
    if (e.target.id === 'home-peer') {
      if (e.target.value === '+') {
        e.target.value = home.peer
        return show('add')
      }
      dismissMic()
      if (viewer.id && viewer.id !== e.target.value) stopWatching()
      home.peer = e.target.value
      if (TAURI) controlScreenAudio(home.peer,'status').catch(() => {})
      home.output = ''
      home.panel = null
      home.error = ''
      renderHome()
    } else if (e.target.id === 'physical-mic' && home.micDraft) {
      home.micDraft.input = e.target.value
      renderHome()
    } else if (e.target.id === 'mouse-origin' && home.micDraft) {
      home.micDraft.mouse = e.target.value
      renderHome()
    } else if (e.target.id === 'listen-output') {
      home.output = e.target.value
      renderHome()
    }
  })
})
