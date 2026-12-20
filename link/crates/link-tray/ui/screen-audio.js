// The native monitor follows the desktop output. Only preferences are stored
// here. Link asks the agent about active grants and listeners every time.
'use strict'
const screenAudioStates = new Map()
const audioLabels = {
  connecting: 'Connecting…', reconnecting: 'Reconnecting…', playing: 'Playing on this computer',
  waiting: 'Waiting for the other computer to share sound', muted: 'Muted on this computer',
  unsupported: 'Update Evani.Link on the other computer for sound',
  output: 'Choose available speakers in Computer sound settings', source: 'Check sound on the sharing computer',
  feedback: 'Return audio paused to prevent an echo', disconnected: 'Sound disconnected',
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

// Simplified is a live session. It can start a speaker feed only for the
// peer explicitly chosen for this screen and sound. Keep independent players
// and manual mutes intact and serialize changes during fast crossings.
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
      if (screens.share?.sound_to?.id === was) await sendSpeaker(null)
    }
    if (!current() || !id || !screens.share?.sound || screens.share?.screen_to?.id !== id) return
    if (mode === 'controlled' && !screens.share.sound_to) {
      await sendSpeaker(id)
      a.sending = id
    } else if (mode === 'controlling' && !monitorMuted(id)) {
      await controlScreenAudio(id,'status')
      const audio = screenAudioStates.get(id)
      if (!current() || audio?.viewing || audio?.standalone || monitorMuted(id)) return
      await controlScreenAudio(id,'listen')
      a.playing = id
    }
  }).catch(e => { home.error = 'Computer sound — ' + (e.message || String(e)); renderHome() })
  return a.work
}
function stopFollowingSound(id) {
  if (pointerAudio.peer !== id) return Promise.resolve()
  pointerAudio.peer = null
  return routePointerAudio(null)
}
