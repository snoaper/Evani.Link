'use strict'
const {core,event} = window.__TAURI__
const root = document.querySelector('main')
let changed = false
function draw(active) {
  root.replaceChildren()
  for (const kind of ['mic','camera']) {
    const peer = active[kind]
    if (!peer) continue
    const row = document.createElement('section')
    const info = document.createElement('div')
    info.setAttribute('data-tauri-drag-region','')
    const title = document.createElement('strong')
    const device = kind === 'mic' ? 'Microphone' : 'Camera'
    title.textContent = device + ' in use'
    const name = document.createElement('span')
    const label = peer.name + ' · ' + peer.id.slice(0,6).toUpperCase()
    name.textContent = 'Evani.Link · ' + label
    name.title = label
    for (const part of [title, name]) part.setAttribute('data-tauri-drag-region','')
    const stop = document.createElement('button')
    stop.textContent = 'Stop'
    stop.setAttribute('aria-label','Stop sharing ' + device.toLowerCase() + ' with ' + label)
    stop.onclick = async () => {
      stop.disabled = true
      try { await core.invoke('stop_sharing',{kind,id:peer.id}) }
      catch (e) { name.textContent = String(e); stop.disabled = false }
    }
    info.append(title,name)
    row.append(info,stop)
    root.append(row)
  }
}
event.listen('capture-update', e => { changed = true; draw(e.payload) }).then(async () => {
  const active = await core.invoke('active_captures')
  if (!changed) draw(active)
})
