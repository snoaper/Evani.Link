// The tray reports which operation its own child is running. It cannot see
// Apple's prompt, the password or which button the owner chose.
'use strict'

const macStartCodes = new Set([
  'mac_setup_access', 'mac_starting', 'mac_single', 'mac_identity', 'mac_pairings',
  'mac_connecting', 'mac_start_stopped',
])
const macStart = { busy: false, requested: false, repaired: false, error: '' }

function macStartupContent(code) {
  const access = code === 'mac_setup_access'
  const stopped = code === 'mac_start_stopped'
  const connecting = code === 'mac_connecting'
  const single = code === 'mac_single'
  const second = code === 'mac_pairings'
  const step = code === 'mac_identity' ? 1 : second ? 2 : 0
  const label = access ? 'Keyboard &amp; mouse' : stopped ? 'Setup paused' :
    connecting ? 'Finishing setup' : single ? 'Mac Keychain' : step ? `Keychain · Item ${step} of 2` : 'Mac setup'
  const title = access ? 'Allow keyboard and mouse control' : stopped ? 'Evani.Link stopped during startup' :
    connecting ? 'Connecting to your computers' : second ? 'Checking your paired computers' :
    step ? 'Reading this Mac’s identity' : 'Opening your saved connections'
  const guide = `
    <div class="key-guide">
      <strong>${access ? 'Next, macOS may ask for your password' : second ? 'This is a different Keychain item' : 'Look for the macOS Keychain dialog'}</strong>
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
    ${access ? `
      <p>Turn on <b>Evani.Link</b> in Accessibility. Link checks again when you return.</p>
      <div class="row">
        <button id="mac-before-settings" class="btn primary">Open Accessibility settings</button>
        <button id="mac-before-check" class="btn">Check again</button>
      </div>
      ${macStart.repaired ? '<p>Approve the current copy in System Settings, then return here.</p>' : `
        <p>Already on after an update? <button class="link" id="mac-before-repair">Repair Accessibility…</button></p>`}
      <button id="mac-before-skip" class="link">Start Link without waiting for Accessibility</button>
    ` : stopped ? `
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

async function macStartupAction(action) {
  if (macStart.busy) return
  const retry = action === 'retry'
  if (state.macStartup !== (retry ? 'mac_start_stopped' : 'mac_setup_access')) return
  const repair = action === 'repair'
  if (repair && (macStart.repaired || !confirm('Clear only Evani.Link’s old Accessibility decision and request access for the installed copy? Your pairing and Keychain stay unchanged. You choose whether to enable access in macOS.'))) return
  macStart.busy = true
  macStart.error = ''
  renderMacStartup()
  try {
    if (retry) {
      await TAURI.core.invoke('retry_mac_startup')
    } else if (repair || action === 'settings') {
      macStart.requested = true
      await TAURI.core.invoke('open_accessibility', { repair })
      if (repair) macStart.repaired = true
      return
    } else {
      const ready = await TAURI.core.invoke('check_mac_accessibility', { skip: action === 'skip' })
      if (!ready) {
        macStart.error = 'Access is still off for this copy. Check Evani.Link in Accessibility.'
        return
      }
    }
    if (state.macStartup === 'mac_setup_access' || state.macStartup === 'mac_start_stopped') {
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
      Object.assign(macStart, { requested: false, repaired: false, error: '' })
    }
    return false
  }
  // Keep the focused button and do not announce the same status on every poll.
  const view = JSON.stringify([code, macStart.error, macStart.repaired])
  if (panel.dataset.view !== view) {
    panel.dataset.view = view
    panel.innerHTML = macStartupContent(code)
    for (const action of ['settings', 'check', 'skip', 'repair', 'retry']) {
      const button = panel.querySelector(action === 'retry' ? '#retry-start' : '#mac-before-' + action)
      if (button) button.onclick = () => macStartupAction(action)
    }
  }
  for (const button of panel.querySelectorAll('button')) button.disabled = macStart.busy
  return true
}

window.addEventListener('focus', () => {
  if (macStart.requested && state.macStartup === 'mac_setup_access') macStartupAction('check')
})
