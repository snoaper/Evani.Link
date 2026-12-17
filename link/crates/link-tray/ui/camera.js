// A clean, local video surface for viewing or OBS Window Capture.
// Ask for the next image after decoding the last. No files or recordings.
'use strict'
const picture = document.querySelector('img')
let activeURL
function release() {
  picture.hidden = true
  picture.removeAttribute('src')
  if (activeURL) URL.revokeObjectURL(activeURL)
  activeURL = null
}
window.addEventListener('pagehide', release)
async function showCamera() {
  try {
    for (;;) {
      const bytes = await window.__TAURI__.core.invoke('camera_frame')
      const url = URL.createObjectURL(new Blob([bytes], { type: 'image/jpeg' }))
      const previous = activeURL
      activeURL = url
      picture.src = url
      if (previous) URL.revokeObjectURL(previous)
      await picture.decode()
      picture.hidden = false
    }
  } catch (_) {
    release()
    document.querySelector('#status').textContent = 'Camera stopped.'
    await window.__TAURI__.core.invoke('preview_failed').catch(() => {
      document.querySelector('#status').textContent = 'Close this window to disconnect.'
    })
  }
}
showCamera()
