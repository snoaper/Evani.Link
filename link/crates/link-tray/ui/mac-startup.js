// The native child reports only its startup phase. Accessibility is checked
// on Home once the agent is connected. It never blocks other features.
'use strict'

const macStartCodes = new Set([
  'mac_starting', 'mac_single', 'mac_identity', 'mac_pairings',
  'mac_connecting', 'mac_start_stopped',
])
const macStart = { busy: false, error: '' }

function macStartupContent(code) {
  const stopped = code === 'mac_start_stopped'
  const connecting = code === 'mac_connecting'
  const single = code === 'mac_single'
  const second = code === 'mac_pairings'
  const step = code === 'mac_identity' ? 1 : second ? 2 : 0
  const label = stopped ? 'Setup paused' : connecting ? 'Finishing setup' :
    single ? 'Mac Keychain' : step ? `Keychain · Item ${step} of 2` : 'Mac setup'
  const title = stopped ? 'Evani.Link stopped during startup' :
    connecting ? 'Connecting to your computers' : second ? 'Checking your paired computers' :
    step ? 'Reading this Mac’s identity' : 'Opening your saved connections'
  const guide = `
    <div class="key-guide">
      <strong>${second ? 'This is a different Keychain item' : 'Look for the macOS Keychain dialog'}</strong>
      <p>Check that <b>evani-link-agent</b> is asking for <b>Evani.Link</b>. Enter your login keychain password only in the macOS dialog.</p>
      <p>If you trust this copy, <b>Always Allow</b> remembers this item for this build. <b>Allow</b> works once.</p>
    </div>`
  return `<div class="mac-panel">
    <div class="mac-heading">
      <svg viewBox="0 0 24 24" width="30" height="30" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round">
        <rect x="4" y="10" width="16" height="12" rx="3"/><path d="M7 10V7a5 5 0 0 1 10 0v3M12 15v2"/>
      </svg>
      <div><div class="mac-label">${label}</div><h1>${title}</h1></div>
    </div>
    <div class="mac-body">
    ${stopped ? `
      <p>If you dismissed a Keychain request, choose <b>Try again</b> when you’re ready. Evani.Link won’t keep asking automatically.</p>
      <button class="btn primary" id="retry-start">Try again</button>
    ` : connecting ? '<p>Keychain checks finished. Link will open automatically.</p>' :
      single ? '<p>Checking the Keychain item for this Mac and its paired computers.</p>' :
      !step ? '<p>Evani.Link will open automatically when the Mac finishes checking access.</p>' : `
      <p>Earlier versions kept two items under the same name. Two prompts can appear even when the first password was correct.</p>
      <ol class="key-steps">
        <li ${step === 1 ? 'aria-current="step"' : ''}><b>1</b> This Mac’s identity</li>
        <li ${step === 2 ? 'aria-current="step"' : ''}><b>2</b> Paired computers</li>
      </ol>
    `}
    ${macStart.error ? `<p role="alert">${esc(macStart.error)}</p>` : ''}
    ${connecting ? '' : guide}
    </div>
  </div>`
}

async function retryMacStartup() {
  if (macStart.busy || state.macStartup !== 'mac_start_stopped') return
  macStart.busy = true
  macStart.error = ''
  renderMacStartup()
  try {
    await TAURI.core.invoke('retry_mac_startup')
    if (state.macStartup === 'mac_start_stopped') {
      state.macStartup = 'mac_starting'
      setTimeout(loadAll, 1200)
    }
  } catch (e) {
    macStart.error = String(e)
  } finally {
    macStart.busy = false
    renderMacStartup()
  }
}

function renderMacStartup() {
  const panel = $('#mac-startup')
  const code = state.macStartup
  document.body.classList.toggle('mac-starting', !!code)
  panel.hidden = !code
  if (!code) {
    if (panel.dataset.view) {
      panel.replaceChildren()
      delete panel.dataset.view
      macStart.error = ''
    }
    return false
  }
  // Keep the focused button and do not announce the same status on every poll.
  const view = JSON.stringify([code, macStart.error])
  if (panel.dataset.view !== view) {
    panel.dataset.view = view
    panel.innerHTML = macStartupContent(code)
    const retry = $('#retry-start')
    if (retry) retry.onclick = retryMacStartup
  }
  for (const button of panel.querySelectorAll('button')) button.disabled = macStart.busy
  return true
}
