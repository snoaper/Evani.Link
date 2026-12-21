// Home uses the same switches as Screens and Settings. Opening settings or
// remembering a default never starts a stream and never grants another PC access.
'use strict'

function homeGear(kind) {
  const title = deviceNames[kind] + ' settings'
  return `<button type="button" class="home-gear" data-home="prefs-${kind}" aria-label="${esc(title)}" title="${esc(title)}">${homeIcon('gear')}</button>`
}

function screenTarget(share, id) {
  return !!share?.sharing && (!share.screen_to || share.screen_to.id === id)
}

function outgoingSoundNote(share, id, name, attached, separate, offline) {
  if (!separate && !attached) return share?.sound_to
    ? 'Available to ' + share.sound_to.name
    : 'Send apps and games without a picture'
  if (offline) return 'Waiting for ' + name + ' to reconnect'
  switch (share?.sound_status?.[id]) {
    case 'opening': return 'Opening this computer’s audio output…'
    case 'quiet': return name + ' connected · Waiting for sound'
    case 'sending': return 'Sending audio to ' + name
    case 'unavailable': return 'Audio capture failed · Check this computer’s output'
  }
  if (separate) return 'Ready for ' + name + ' · Turn on Computer sound there'
  return share.screen_to ? 'Included when ' + name + ' watches' : 'Included for authorised screen viewers'
}

function quickRows(peer, name) {
  const receive = home.direction === 'receive'
  const id = peer.id
  const share = screens.share
  const other = share?.sharing && share.screen_to && share.screen_to.id !== id
  const target = screenTarget(share, id)
  const viewing = viewer.id === id && !viewer.ended
  const on = receive ? viewing : target
  const offline = peer.link !== 'ready' || state.status.paused
  const include = target ? share.sound : screenSoundDefault(id)
  const audio = screenAudioStates.get(id)
  const fixed = share?.reconnect_to?.id===id ? fixedSpeakerRole(id) : null
  const managed = share?.reconnect_to?.id===id && typeof share.output_here==='boolean'
  const playHere = fixed ? fixed==='listen' : receive
  const attached = target && share.sound
  const sending = share?.sound_to?.id === id
  const sound = playHere ? !!(audio?.standalone || audio?.viewing || wantsSpeaker(id)) && !speakerMuted(id)
    : sending || (fixed ? share?.reconnect_speaker : attached)
  const group = home.peripherals?.peers?.find(p => p.id === id)?.allowed
  const screenNote = receive ? (viewing ? 'Viewing here' : 'Watch ' + name + ' here') :
    !target && group ? 'Also available through Allow peripherals' :
    other ? 'Currently shared with ' + share.screen_to.name :
    target && !share.screen_to ? 'Shared with authorised paired computers' :
    (include ? 'Includes computer sound' : 'Picture only') + ' · ' + name
  const soundNote = managed ? (playHere ? audioText(id) || 'Play through the system default here' :
    outgoingSoundNote(share,id,name,attached,sending,offline)) : playHere ? (fixed && audio?.status==='playing' ? 'Both computers · This Mac’s speakers' :
    audioText(id) || (fixed ? 'Play both computers on this Mac' : 'Use this computer as a speaker')) :
    fixed && sending && !share.sound_status?.[id] ? 'PC audio to Mac · Waiting for playback' :
    outgoingSoundNote(share, id, name, attached, sending, offline)
  const pictureToggle = homeSwitch(receive ? 'view-screen' : 'share-screen', on,
    receive ? 'View the screen from ' + name : 'Share this screen with ' + name,
    !on && (offline || (!receive && (!share || other))))
  const soundToggle = homeSwitch(playHere ? 'play-sound' : 'send-sound', sound,
    managed ? 'Play both computers on ' + (playHere?'this computer':name) :
    fixed ? 'Play both computers on the Mac speakers' :
    playHere ? 'Play computer sound from ' + name : 'Send computer sound to ' + name,
    !sound && (offline || (playHere ? !TAURI : !share || !!share.sound_to && !sending)))
  const job = state.status.open
  const resources = receive ? '' : homeRow('resources',
    homeSwitch('resources', job?.open, 'Let paired computers run approved jobs here', !job),
    job?.conditions?.ask_each_job ? 'Paired computers · Ask before each job' : 'Paired computers · Saved job limits')
  return homeRow('screen',pictureToggle,screenNote) + homeRow('sound',soundToggle,soundNote) + resources
}

function speakerPicker(id) {
  const selected = speakerOutput(id)
  const outputs = home.speakerOutputs || []
  const missing = selected && !outputs.some(d => d.id === selected)
  return `<label class="quality-field">Play through
    <select id="home-speakers" ${!home.speakerOutputs || home.pending.has('home-speakers') ? 'disabled' : ''}>
      <option value="" ${!selected ? 'selected' : ''}>System default</option>
      ${missing ? '<option selected disabled>Saved speakers unavailable</option>' : ''}
      ${outputs.map(d => `<option value="${esc(d.id)}" ${selected === d.id ? 'selected' : ''}>${esc(d.name)}</option>`).join('')}
    </select></label>
    <p>Applies to Link on this computer only. Your system output and Live mix stay the same.</p>`
}

function quickSettings(kind) {
  if (home.panel !== 'prefs-' + kind) return ''
  const peer = selectedComputer()
  if (!peer) return ''
  const name = esc(homePeerName(peer,state.peers))
  const receive = home.direction === 'receive'
  const id = peer.id
  let body = ''
  if (kind === 'screen' && receive) {
    body = `<label class="check"><input type="checkbox" id="home-monitor-default" ${monitorMuted(id) ? '' : 'checked'}> Play sound when I watch ${name}</label>
      <p>Mute here to silence just this computer. Evani Live has a separate mixer.</p>
      ${homeAction('wide-screen','Open Screens')}`
  } else if (kind === 'screen') {
    const share = screens.share
    const active = screenTarget(share,id)
    const include = active ? share.sound : screenSoundDefault(id)
    const group = home.peripherals?.peers?.find(p => p.id === id)?.allowed
    body = `<label class="check"><input type="checkbox" id="home-screen-default" ${include ? 'checked' : ''} ${share ? '' : 'disabled'}> Include computer sound with the screen</label>
      <p>Includes apps, games and alerts. Microphone access is separate. Stopping this screen leaves independent sound and other device permissions alone.</p>
      ${group ? '<p>Allow peripherals also gives this computer screen access when this switch is off.</p>' : ''}
      ${active && !share.screen_to ? '<p>This session applies to all authorised viewers. Stop it and start from Home to select just this computer.</p>' : ''}
      <label class="quality-field">Picture quality <select id="home-quality" ${share ? '' : 'disabled'}>
        ${QUALITIES.map(([value,label])=>`<option value="${value}" ${(share?.quality || 'best') === value ? 'selected' : ''}>${label}</option>`).join('')}
      </select></label>`
  } else if (kind === 'sound') {
    const fixed = screens.share?.reconnect_to?.id===id ? fixedSpeakerRole(id) : null
    if (fixed ? fixed==='listen' : receive) {
      const current = screenAudioStates.get(id)
      body = `${speakerPicker(id)}${fixed ? '' : '<p>On ' + name + ', choose this computer and turn on <b>Computer sound</b> under Share from.</p>'}
        ${current?.viewing || current?.standalone ? homeAction('local-mute',monitorMuted(id) ? 'Unmute here' : 'Mute here') : ''}
        ${needsAudioRetry(id) ? homeAction('retry-sound','Retry sound') : ''}
        ${current?.viewing && !current.standalone ? homeAction('speaker-only','Keep playing without the screen') : ''}`
    } else {
      body = `${fixed ? '' : '<p>On ' + name + ', open <b>Use from → Computer sound</b> and choose speakers with the cog.</p>'}
        <p>Screen sharing is optional. Apps, games and alerts are included. The microphone stays separate.</p>
        ${screens.share?.sound_to ? homeAction('stop-speaker','Stop separate sound to ' + screens.share.sound_to.name) : homeAction('send-speaker','Send without a picture',peer.link !== 'ready')}`
    }
    if (screens.share?.reconnect_to?.id===id && typeof screens.share.output_here==='boolean') {
      body = '<p>Both computers play through the default output on ' +
        (screens.share.output_here ? 'this computer' : name) + '. Choose either computer in simple view.</p>' + body
    } else if (screens.share?.reconnect_to?.id===id && deskSpeakerRole(id)) {
      body = `<label class="check"><input type="checkbox" id="home-mac-speakers" ${fixed?'checked':''}> Use Mac speakers for both computers</label>
        <p>Moving the pointer never changes playback. Turn this off to choose each direction separately.</p>` + body
    }
  } else if (kind === 'camera') {
    body = receive ? `<p>Turn on Camera on ${name} to preview it here.</p>${homeAction('calls','Camera setup for apps')}` :
      `<p>The Camera switch controls access for ${name} only. Stop sharing here at any time. The microphone is separate.</p>`
  }
  return body ? `<div class="device-panel quick-settings">${body}</div>` : ''
}

async function shareChange(body,path='/v1/screen/share') {
  const result = await api('PUT',path,body)
  onScreenEvent({type:'screen_share',share:result})
}
function sendSpeaker(to, temporary = false) { return shareChange(temporary ? {to,temporary:true} : {to},'/v1/screen/sound') }

function quickToggle(kind, on, peer) {
  const id = peer.id
  const share = screens.share
  if (kind === 'view-screen') {
    rememberAudio(id,'view',on)
    if (!on) { stopWatching(); renderHome() }
    else watch(id, homePeerName(peer,state.peers)).catch(e => { home.error=String(e); renderHome() })
    if (home.advanced) return keepAdvanced(id).catch(e=>{home.error=e.message;renderHome()})
    return
  }
  return saveChoice(kind, async () => {
    if (kind==='play-sound') {
      rememberAudio(id,'manualStop',!on)
      rememberAudio(id,'listen',on)
      if (on) rememberAudio(id,'speakerMuted',false)
    }
    if (kind === 'resources') {
      // Omitting conditions keeps every existing limit and approval rule.
      state.status.open = await api('PUT','/v1/open',{open:on})
    } else if (kind === 'share-screen') {
      if (on && share?.sharing && share.screen_to?.id !== id) throw new Error('Stop the current share first.')
      await shareChange(on ? {sharing:true, to:id, sound:screenSoundDefault(id)} : {sharing:false})
    } else if (kind === 'send-sound') {
      if (!on && share?.sound_to?.id === id) await sendSpeaker(null)
      if (screenTarget(share,id)) {
        if (share.sound !== on) await shareChange({sharing:true,sound:on})
        if (home.advanced && on && !share.sound_to && share.screen_to?.id===id) await sendSpeaker(id)
        screenPreference('include.' + (share.screen_to?.id || 'all'),true,on)
      } else if (on) {
        if (share?.sound_to && share.sound_to.id !== id) throw new Error('Stop sending sound to the other computer first.')
        await sendSpeaker(id)
      }
    } else if (kind === 'play-sound') {
      const current = screenAudioStates.get(id)
      await controlScreenAudio(id,on ? (current?.viewing || current?.standalone ? 'unmute' : 'listen') : 'stop')
    }
  })
}

function quickClick(action,id) {
  if (action === 'wide-screen') return show('screens')
  if (action === 'local-mute') return saveChoice('play-sound', () => controlScreenAudio(id,monitorMuted(id) ? 'unmute' : 'mute'))
  if (action === 'retry-sound') return saveChoice('play-sound', () => controlScreenAudio(id,'retry'))
  if (action === 'speaker-only') return saveChoice('play-sound', async () => {
    await controlScreenAudio(id,'listen')
    rememberAudio(id,'listen',true)
    rememberAudio(id,'speakerMuted',false)
  })
  if (action === 'send-speaker' || action === 'stop-speaker') return saveChoice('send-sound',async()=>{
    await sendSpeaker(action === 'send-speaker' ? id : null)
  })
  if (action === 'prefs-resources') return show('settings')
  if (action === 'prefs-keyboard' || action === 'prefs-clipboard') return show('input')
  if (action === 'prefs-mic') {
    if (home.direction === 'receive') {
      home.panel = home.panel === 'mic-setup' ? null : 'mic-setup'
      return saveChoice('check-mic',refreshMicSetup)
    }
    if (home.panel !== 'choose-mic') return chooseMicrophone(id,true)
  }
  const closing = home.panel === action || action === 'prefs-mic'
  dismissMic()
  if (!closing) home.panel = action
  if (!closing && action === 'prefs-sound' && (home.direction === 'receive' || fixedSpeakerRole(id)==='listen')) {
    home.speakerOutputs = null
    return saveChoice('load-speakers',async () => {
      const outputs = await api('GET','/v1/mic/outputs')
      home.speakerOutputs = Array.isArray(outputs) ? outputs : []
    })
  }
  renderHome()
}
function quickDefault(control) {
  const id = home.peer
  if (!id) return
  const share = screens.share
  const enabled = control.checked
  const value = control.value
  return saveChoice(control.id, async () => {
    if (control.id === 'home-mac-speakers') {
      const role=deskSpeakerRole(id)
      if (!role || share?.reconnect_to?.id!==id || selectedComputer()?.id!==id) return
      rememberAudio(id,'macSpeakers',enabled)
      if (!enabled) return
      if (role==='send') {
        if (share.sound_to && share.sound_to.id!==id) throw new Error('Stop sending sound to the other computer first.')
        rememberAudio(id,'listen',false)
        if (screenAudioStates.get(id)?.standalone) await controlScreenAudio(id,'stop')
        if (!share.sound_to) await sendSpeaker(id)
      } else {
        if (share.sound_to?.id===id) await sendSpeaker(null)
        rememberAudio(id,'listen',true)
        rememberAudio(id,'speakerMuted',false)
        await controlScreenAudio(id,'listen')
      }
    } else if (control.id === 'home-speakers') {
      if (!value || home.speakerOutputs?.some(d => d.id === value)) {
        if(value && share?.reconnect_to?.id===id && share.output_here===true) {
          rememberAudio(id,'listen',true)
          rememberAudio(id,'macSpeakers',false)
          await sendSpeaker(null)
        }
        await controlScreenAudio(id,'output',value)
      }
    } else if (control.id === 'home-monitor-default') {
      await controlScreenAudio(id,enabled ? 'unmute' : 'mute')
    } else if (control.id === 'home-screen-default') {
      if (screenTarget(share,id)) await shareChange({sharing:true,sound:enabled})
      screenPreference('include.' + id,true,enabled)
    } else if (control.id === 'home-quality' && QUALITIES.some(([v]) => v === value)) {
      await shareChange({sharing:!!share?.sharing,quality:value})
    }
  })
}
