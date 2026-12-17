// Evani.Link: the small on-screen notice (a file drag refused over the internet).
'use strict'
const T = window.__TAURI__ || null
const el = document.getElementById('text')
const set = (t) => {
  el.textContent = t || ''
  el.title = t || ''
}
if (T) {
  T.event.listen('notice-text', (e) => set(e.payload))
  T.core.invoke('notice_text').then(set).catch(() => {})
}
