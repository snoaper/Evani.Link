// The native monitor follows the desktop output. Only preferences are stored
// here. Link asks the agent about active grants and listeners every time.
'use strict'
const screenAudioStates = new Map()
const audioLabels = {
  connecting: 'Connecting…', reconnecting: 'Reconnecting…', playing: 'Playing on this computer',
  waiting: 'Waiting for the other computer to share sound', muted: 'Muted on this computer',
  unsupported: 'Update Evani.Link on the other computer for sound',
  output: 'Waiting for your speakers · Retrying automatically', source: 'Waiting for the sound source · Retrying automatically',
  feedback: 'Return audio paused to prevent an echo', disconnected: 'Reconnecting sound…',
}
function screenPreference(key, fallback, value) {
  try {
    const name = 'evani.screen.' + key
    if (value !== undefined) localStorage.setItem(name, value ? 'on' : 'off')
    const saved = localStorage.getItem(name)
    return saved === null ? fallback : saved === 'on'
  } catch (_) {
    return value ?? fallback
  }
}
function screenSoundDefault(id) { return screenPreference('include.' + (id || 'all'), true) }
function speakerOutput(id, value) {
  try {
    const key = 'evani.screen.output.' + id
    if (value !== undefined) localStorage.setItem(key, value)
    return localStorage.getItem(key) || ''
  } catch (_) {
    return value || ''
  }
}
function monitorMuted(id) {
  const state = screenAudioStates.get(id)
  if (state?.viewing || state?.standalone) return state.muted
  // A fresh native monitor reports an idle default until a viewer attaches.
  return screenPreference('muted.' + id, !!state?.muted)
}
function audioText(id) { return audioLabels[screenAudioStates.get(id)?.status] || '' }
function needsAudioRetry(id) {
  return ['source','disconnected','output','unsupported'].includes(screenAudioStates.get(id)?.status)
}
function updateScreenAudio(value) {
  if (!value?.id) return
  screenAudioStates.set(value.id, value)
  if (typeof viewer !== 'undefined' && viewer.id === value.id) updateViewerText()
  if (typeof view !== 'undefined' && view.target?.id === value.id) remoteSoundButton()
  if (typeof renderHome === 'function' && state.screen === 'home') renderHome()
}
async function controlScreenAudio(id, action, output = speakerOutput(id)) {
  if (!id || !TAURI) return
  const state = await TAURI.core.invoke('screen_audio', {id, action, output: output || null})
  if (action === 'output') speakerOutput(id, output)
  if (state && (['mute','unmute'].includes(action) || action === 'stop' && state.viewing)) {
    screenPreference('muted.' + id, false, state.muted)
    if (state.standalone) rememberAudio(id,'speakerMuted',state.muted)
  }
  updateScreenAudio(state)
}
function audioButton(button, id) {
  if (!button) return
  button.hidden = !TAURI || !id
  if (button.hidden) return
  const retry = needsAudioRetry(id)
  const muted = monitorMuted(id)
  button.textContent = retry ? 'Retry sound' : muted ? 'Unmute' : 'Mute'
  button.title = audioText(id) || 'Computer sound'
  button.setAttribute('aria-label', button.textContent + ' on this computer')
  button.onclick = () => controlScreenAudio(id, retry ? 'retry' : muted ? 'unmute' : 'mute').catch(() => {})
}
function followScreenAudio() {
  if (TAURI?.event) TAURI.event.listen('screen-audio', e => updateScreenAudio(e.payload))
}

// Playback is a local choice. Bind it to this exact pairing, never a name
// or the first available computer. A mute always takes priority.
function audioChoiceKey(id,kind) {
  const peer = state.peers?.find(p => p.id === id)
  return peer ? 'home.' + state.status?.device?.id + '.' + id + '.' + peer.paired_unix + '.' + kind : null
}
function rememberedAudio(id,kind,fallback=false) {
  const key = audioChoiceKey(id,kind)
  return key ? screenPreference(key,fallback) : false
}
function rememberAudio(id,kind,on) {
  const key = audioChoiceKey(id,kind)
  if (key) screenPreference(key,false,on)
}

const restoringSpeakers = new Set()
function speakerMuted(id) {
  return rememberedAudio(id,'speakerMuted',monitorMuted(id))
}
async function restoreSpeaker(id) {
  if (restoringSpeakers.has(id) || screenAudioStates.get(id)?.standalone) return
  restoringSpeakers.add(id)
  try {
    await controlScreenAudio(id,'status')
    if (!rememberedAudio(id,'listen') || speakerMuted(id) || state.status?.paused ||
        !state.peers.some(p=>p.id===id && p.link==='ready') ||
        !kvm.input?.peers?.some(p=>p.id===id && p.place==='home') ||
        screenAudioStates.get(id)?.standalone) return
    await controlScreenAudio(id,'listen')
    if (!rememberedAudio(id,'listen')) await controlScreenAudio(id,'stop')
  } finally { restoringSpeakers.delete(id) }
}

function restoreHomeSound() {
  if (!TAURI || typeof screens==='undefined' || typeof kvm==='undefined' || !state.status) return
  const id = screens.share?.reconnect_to?.id
  const live = key => !state.status.paused && !state.down &&
    state.peers?.some(p=>p.id===key && p.link==='ready') &&
    kvm.input?.peers?.some(p=>p.id===key && p.place==='home')
  if (id && live(id) && screens.share?.screen_to?.id===id && screens.share?.sound &&
      !screens.share.reconnect_speaker && rememberedAudio(id,'follow',true)) {
    pointerAudio.peer=id
  }
  if (pointerAudio.peer) routePointerAudio(live(pointerAudio.peer) ? kvm.input : null)
  for (const p of state.peers || []) {
    if ((!id || p.id===id) && live(p.id) && rememberedAudio(p.id,'listen') && !speakerMuted(p.id))
      restoreSpeaker(p.id).catch(()=>{}) // A later peer event or refresh retries.
  }
  if (id && live(id) && rememberedAudio(id,'view') && typeof viewer!=='undefined' &&
      !viewer.id && state.screen==='home' && selectedComputer()?.id===id &&
      !home.pending.has('disconnect') && !document.hidden &&
      screens.sources?.sources?.some(p=>p.peer?.id===id)) {
    const peer=state.peers.find(p=>p.id===id)
    watch(id,homePeerName(peer,state.peers)).catch(e=>{home.error=e.message;renderHome()})
  }
}

// Keep independent players and explicit mutes intact and serialize fast crossings.
const pointerAudio = { peer:null, mode:null, sending:null, playing:null, work:Promise.resolve() }
function routePointerAudio(input) {
  const a = pointerAudio
  const id = a.peer
  const target = id && input?.other?.id === id && !input.remote_view &&
    input.peers?.some(p => p.id === id && p.place === 'home') &&
    !state.status?.paused && screens.share?.screen_to?.id === id && screens.share?.sound && screens.share?.sharing
  const mode = target ? input.mode : 'idle'
  if (a.mode === mode && a.target === id) return a.work
  a.mode = mode
  a.target = id
  a.work = a.work.then(async () => {
    const current = () => a.mode === mode && a.peer === id
    if (!current()) return
    if (a.playing && (a.playing !== id || mode !== 'controlling')) {
      const was = a.playing
      a.playing = null
      await controlScreenAudio(was,'stop')
    }
    if (a.sending && (a.sending !== id || mode !== 'controlled')) {
      const was = a.sending
      a.sending = null
      if (screens.share?.sound_to?.id === was) await sendSpeaker(null,true)
    }
    if (!current() || !id || !screens.share?.sound || screens.share?.screen_to?.id !== id) return
    if (mode === 'controlled' && !screens.share.sound_to) {
      await sendSpeaker(id,true)
      a.sending = id
    } else if (mode === 'controlling' && !monitorMuted(id)) {
      await controlScreenAudio(id,'status')
      const audio = screenAudioStates.get(id)
      if (!current() || audio?.viewing || audio?.standalone || monitorMuted(id)) return
      await controlScreenAudio(id,'listen')
      a.playing = id
    }
  }).catch(e => {
    if (a.mode === mode && a.peer === id) a.mode=null
    home.error = 'Computer sound — ' + (e.message || String(e))
    renderHome()
  })
  return a.work
}
function stopFollowingSound(id) {
  if (pointerAudio.peer !== id) return Promise.resolve()
  pointerAudio.peer = null
  return routePointerAudio(null)
}
