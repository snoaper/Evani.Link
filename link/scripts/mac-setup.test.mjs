// Offline recovery tests. No real Keychain, Accessibility or network access.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import vm from 'node:vm'

const source = name => readFileSync(new URL('../crates/link-tray/ui/' + name, import.meta.url), 'utf8')
function setup(overrides = {}, os = 'macos', previous = '') {
  const calls = [], timers = [], events = {}, messages = []
  const input = {
    enabled: true, premium: true, mode: 'waiting_permission', peers: [],
    accessibility_trusted: false, capture_ready: false, ...overrides,
  }
  const state = {
    screen: 'home', status: { device: { os }, build: 'current' },
    peers: [{ id: 'peer-id', name: 'Desktop', os: 'windows', link: 'ready' }],
  }
  const persisted = new Map([['evani.mac.lastWorkingBuild',previous]])
  const native = { open_accessibility: true, check_mac_accessibility: false }
  const ui = vm.createContext({
    state, window: { addEventListener(name,fn) { (events[name] ??= []).push(fn) } },
    render() {}, dismissed: new Set(), esc: String, toast: message => messages.push(message),
    localStorage: {getItem: k => persisted.get(k), setItem: (k,v) => persisted.set(k,v)},
    document: { activeElement: null }, $: () => ({contains: () => false, querySelectorAll: () => []}),
    show(screen) { state.screen = screen },
    setTimeout(cb) { timers.push(cb); return cb },
    clearTimeout(cb) { const i = timers.indexOf(cb); if (i >= 0) timers.splice(i,1) },
    api: async (method, path) => {
      assert.equal(method, 'GET')
      assert.equal(path, '/v1/input')
      return { ...input }
    },
    TAURI: { core: { invoke: async (cmd, opts) => {
      calls.push([cmd, opts?.repair])
      const r = native[cmd]
      if (r instanceof Error) throw r
      return r
    } } },
    // This webview has no browser confirm dialog. Setup must still work.
  })
  for (const file of ['mac-startup.js','home.js','home-quick.js','screen-audio.js','screens.js','input.js']) vm.runInContext(source(file),ui)
  vm.runInContext('home.loaded = true; globalThis.setup = macSetup;', ui)
  ui.renderMacStartup = () => {}
  ui.renderInput = () => {}
  const click = action => ui.macAccessAction(action)
  return { ui, input, calls, state, native, click, view: () => ui.drawHome(),
    timers, messages, persisted, focus: () => events.focus.forEach(f => f()) }
}

test('Mac Home stays usable when a switch looks on but permission is missing', async () => {
  const {ui,state,calls,view} = setup()
  await ui.checkMacSetup()
  assert.equal(state.screen,'home')
  assert.match(view(),/Replace old approval/)
  assert.match(view(),/data-toggle="camera"/)
  assert.match(view(),/data-toggle="mic"/)
  assert.match(view(),/Arrange displays/)
  assert.doesNotMatch(view(),/mac-before-skip/)
  await ui.checkMacSetup()
  assert.deepEqual(calls,[])
})

test('repair confirmation works without window.confirm and cancellation does nothing', async () => {
  const {ui,calls,view,click,focus} = setup()
  await ui.checkMacSetup()
  await click('replace')
  await click('repair')
  assert.match(view(),/Reset Evani.Link and open Settings/)
  assert.match(view(),/Cancel/)
  assert.doesNotMatch(view(),/data-mac-access="settings"/)
  focus()
  await click('cancel')
  await click('replace')
  assert.deepEqual(calls,[])
  assert.match(view(),/Replace old approval/)
})

test('confirmed repair invokes one reset and waits for the real listener', async () => {
  const {ui,calls,click,input,view,timers,messages} = setup()
  await ui.checkMacSetup()
  await click('repair')
  await Promise.all([click('replace'),click('replace')])
  assert.deepEqual(calls,[['open_accessibility',true]])
  assert.match(view(),/click \+/)
  assert.doesNotMatch(view(),/Replace old approval/)
  await click('repair')
  await click('replace')
  assert.equal(calls.length,1)
  input.accessibility_trusted = true
  await timers.shift()()
  assert.match(view(),/Listener starting/)
  assert.equal(messages.length,0)
  input.capture_ready = true
  await timers.shift()()
  assert.match(ui.macInputStatus(input),/Listener active/)
  assert.doesNotMatch(view(),/data-mac-access=/)
  assert.equal(messages.length,1)
  assert.equal(timers.length,0)
  assert.equal(calls.length,1)
})

test('repair is cancelled if permission arrives while the confirmation is open', async () => {
  const {ui,calls,click,input} = setup()
  await ui.checkMacSetup()
  await click('repair')
  input.accessibility_trusted = true
  input.capture_ready = true
  ui.onInputEvent({type:'input',input})
  await click('replace')
  assert.deepEqual(calls,[])
})

test('a late native grant is protected even when the agent has an old result', async () => {
  const {ui,native,click,calls,view} = setup()
  await ui.checkMacSetup()
  await click('settings')
  native.check_mac_accessibility = true
  await click('check')
  assert.match(view(),/Listener starting/)
  assert.doesNotMatch(view(),/Replace old approval/)
  await click('repair')
  await click('replace')
  assert.deepEqual(calls,[['open_accessibility',false],['check_mac_accessibility',undefined]])
})

test('an update can suggest the repair but never performs it based on a saved build', async () => {
  const {ui,view,calls,persisted,input} = setup({},'macos','old-build')
  await ui.checkMacSetup()
  assert.match(view(),/after the update/)
  assert.deepEqual(calls,[])
  assert.equal(persisted.get('evani.mac.lastWorkingBuild'),'old-build')
  input.accessibility_trusted = true
  input.capture_ready = true
  await ui.checkMacSetup()
  assert.equal(persisted.get('evani.mac.lastWorkingBuild'),'current')
})

test('manual instructions survive a Settings failure without another reset', async () => {
  const {ui,native,view,click,calls} = setup()
  await ui.checkMacSetup()
  native.open_accessibility = false
  await click('repair')
  await click('replace')
  assert.match(view(),/Privacy & Security/)
  assert.doesNotMatch(view(),/Replace old approval/)
  await click('settings')
  assert.deepEqual(calls,[['open_accessibility',true],['open_accessibility',false]])
})

test('failed resets explain what to do and do not retry on their own', async () => {
  const {ui,native,view,click,calls,focus} = setup()
  await ui.checkMacSetup()
  native.open_accessibility = new Error('Use the installed copy')
  await click('repair')
  await click('replace')
  assert.match(view(),/Use the installed copy/)
  focus()
  await ui.checkMacSetup()
  assert.equal(calls.length,1)
  assert.match(view(),/Replace old approval/)
})

test('the same recovery controls remain available in Keyboard & mouse', async () => {
  const {ui,input,state,calls,click} = setup()
  state.screen = 'input'
  await ui.checkMacSetup()
  await click('repair')
  assert.match(ui.macInputStatus(input),/Reset Evani.Link/)
  await click('replace')
  assert.deepEqual(calls,[['open_accessibility',true]])
})

test('new installs, Windows, healthy listeners and older agents never repair',async () => {
  for (const {ui,state,calls,click} of [
    setup({enabled:false}), setup({},'windows'),setup({premium:false}),
    setup({accessibility_trusted:true,capture_ready:true}),
    setup({accessibility_trusted:undefined}),setup({mode:'off'}),
  ]) {
    await ui.checkMacSetup()
    await click('repair')
    await click('replace')
    assert.equal(state.screen,'home')
    assert.deepEqual(calls,[])
  }
})

test('Keychain is independent of Accessibility and never takes a password in the app', () => {
  const {ui} = setup()
  assert.equal(vm.runInContext("macStartCodes.has('mac_setup_access')",ui),false)
  for (const [step,item] of [['mac_identity',1],['mac_pairings',2]]) {
    const view = ui.macStartupContent(step)
    assert.match(view,new RegExp('Item '+item+' of 2'))
    assert.match(view,/evani-link-agent/)
    assert.equal(view.match(/aria-current="step"/g).length,1)
    assert.doesNotMatch(view,/<input|retry-start|Accessibility/)
  }
  assert.doesNotMatch(ui.macStartupContent('mac_connecting'),/Always Allow/)
  assert.match(ui.macStartupContent('mac_single'),/Mac Keychain/)
  assert.doesNotMatch(ui.macStartupContent('mac_single'),/Item [12] of 2|two items|<input|retry-start/)
})

test('focus and setup cannot start another agent during Keychain authorization',async () => {
  const {ui,state,calls,click,focus} = setup()
  await ui.checkMacSetup()
  state.macStartup = 'mac_pairings'
  for (const action of ['repair','replace','settings','check']) await click(action)
  focus()
  await ui.retryMacStartup()
  assert.deepEqual(calls,[])
  state.macStartup = 'mac_start_stopped'
  await Promise.all([ui.retryMacStartup(),ui.retryMacStartup()])
  assert.deepEqual(calls,[['retry_mac_startup',undefined]])
})
