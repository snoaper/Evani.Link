// The native monitor follows the desktop output. Only preferences are stored
// here. Link asks the agent about active grants and listeners every time.
'use strict'
const screenAudioStates = new Map()
const audioLabels = {
  quiet: 'Connected · Waiting for sound',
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
  if(value===undefined && typeof screens!=='undefined' && screens.share?.reconnect_to?.id===id &&
      screens.share?.output_here===true) return ''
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

// The PC shares its output and the Mac plays it alongside its own apps.
// Never choose an arbitrary peer and never switch devices on pointer events.
function deskSpeakerRole(id) {
  const local=state.status?.device?.os
  const other=state.peers?.find(p=>p.id===id)?.os
  if(local==='windows' && other==='macos') return 'send'
  if(local==='macos' && other==='windows') return 'listen'
  return null
}
function fixedSpeakerRole(id) {
  if(typeof screens!=='undefined' && screens.share?.reconnect_to?.id===id &&
     typeof screens.share.output_here==='boolean') return screens.share.output_here?'listen':'send'
  return rememberedAudio(id,'macSpeakers',true) ? deskSpeakerRole(id) : null
}
function wantsSpeaker(id) {
  const role=fixedSpeakerRole(id)
  const share=screens.share
  const saved=share?.reconnect_to?.id===id
  if(saved && typeof share.output_here==='boolean')
    return share.output_here && !rememberedAudio(id,'manualStop') && !rememberedAudio(id,'disconnected')
  if(saved && role==='send' && share.reconnect_speaker) return false
  // Existing named Home sessions that already opted into computer sound
  // keep it on the Mac. An explicit Stop, Disconnect or mute always wins.
  const enabled=saved && role==='listen' && !!(share.reconnect_sound || share.reconnect_speaker)
  return rememberedAudio(id,'listen',enabled)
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
    if (!wantsSpeaker(id) || speakerMuted(id) || state.status?.paused ||
        !state.peers.some(p=>p.id===id && p.link==='ready') ||
        !kvm.input?.peers?.some(p=>p.id===id && p.place==='home') ||
        screenAudioStates.get(id)?.standalone) return
    await controlScreenAudio(id,'listen')
    if (!wantsSpeaker(id)) await controlScreenAudio(id,'stop')
  } finally { restoringSpeakers.delete(id) }
}

function restoreHomeSound() {
  if (!TAURI || typeof screens==='undefined' || typeof kvm==='undefined' || !state.status) return
  const id = screens.share?.reconnect_to?.id
  const live = key => !state.status.paused && !state.down &&
    state.peers?.some(p=>p.id===key && p.link==='ready') &&
    kvm.input?.peers?.some(p=>p.id===key && p.place==='home')
  if (id && !rememberedAudio(id,'disconnected')) {
    for(const device of ['output','microphone']) {
      const here=screens.share[device+'_here']
      if(typeof here==='boolean' && rememberedAudio(id,'simple.'+device,null)!==here)
        rememberAudio(id,'simple.'+device,here)
    }
  }
  if(id && live(id) && wantsSpeaker(id) && screens.share.output_here===true &&
      screenAudioStates.get(id)?.standalone && screenAudioStates.get(id).system_output===false &&
      !restoringSpeakers.has(id)) {
    restoringSpeakers.add(id)
    controlScreenAudio(id,'output','').catch(()=>{}).finally(()=>restoringSpeakers.delete(id))
  }
  if(id && screens.share.output_here===false && screenAudioStates.get(id)?.standalone &&
      !restoringSpeakers.has(id)) {
    restoringSpeakers.add(id)
    controlScreenAudio(id,'stop').catch(()=>{}).finally(()=>restoringSpeakers.delete(id))
  }
  for (const p of state.peers || []) {
    if ((!id || p.id===id) && live(p.id) && wantsSpeaker(p.id) && !speakerMuted(p.id))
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
