// Run with node --test link/scripts/mac-setup.test.mjs. No actual permissions,
// Keychain items, peers or browser processes are needed.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import vm from 'node:vm'

const source = readFileSync(new URL('../crates/link-tray/ui/input.js', import.meta.url), 'utf8')

function setup(overrides = {}, os = 'macos') {
  const calls = []
  const input = {
    enabled: true, premium: true, mode: 'waiting_permission',
    accessibility_trusted: false, capture_ready: false, ...overrides,
  }
  const state = { screen: 'computers' }
  const ui = vm.createContext({
    state, window: { addEventListener() {} }, render() {}, dismissed: new Set(),
    show(screen) { state.screen = screen },
    api: async (method, path) => {
      assert.equal(method, 'GET')
      return path === '/v1/input' ? input : { peers: [] }
    },
    TAURI: { core: { invoke: async (cmd, opts) => calls.push([cmd, opts.repair]) } },
    confirm: () => false, esc: String,
  })
  vm.runInContext(source, ui)
  state.status = { device: { os } }
  ui.renderInput = () => {}
  return { ui, input, calls, state }
}

test('launch notices missing access once without automatically resetting it', async () => {
  const { ui, state, calls, input } = setup()
  await ui.checkMacSetup()
  assert.equal(state.screen, 'input')
  assert.match(ui.macInputStatus(input), /mac-repair/)
  state.screen = 'computers'
  await ui.checkMacSetup()
  assert.equal(state.screen, 'computers')
  await ui.setupAccessibility(true)
  assert.deepEqual(calls, [])
  await ui.setupAccessibility(false)
  assert.deepEqual(calls, [['open_accessibility', false]])
})

test('repair needs consent and success needs the real listener', async () => {
  const { ui, input, calls } = setup()
  ui.confirm = () => true
  await Promise.all([ui.setupAccessibility(true), ui.setupAccessibility(true)])
  assert.deepEqual(calls, [['open_accessibility', true]])
  assert.doesNotMatch(ui.macInputStatus(input), /mac-repair|Listener active/)
  input.accessibility_trusted = true
  assert.match(ui.macInputStatus(input), /Listener starting/)
  input.capture_ready = true
  assert.match(ui.macInputStatus(input), /Listener active/)
})

test('first run offers setup without enabling sharing or choosing a peer', async () => {
  const { ui, input, state, calls } = setup({ enabled: false })
  await ui.checkMacSetup()
  assert.equal(state.screen, 'computers')
  assert.match(ui.macSetupCard(), /Set up keyboard/)
  assert.equal(ui.macInputStatus(input), '')
  assert.deepEqual(calls, [])
})

test('Windows, healthy listeners and older agents do not trigger recovery', async () => {
  for (const { ui, calls, state } of [
    setup({}, 'windows'), setup({ accessibility_trusted: true, capture_ready: true }),
    setup({ accessibility_trusted: undefined }),
  ]) {
    await ui.checkMacSetup()
    assert.equal(state.screen, 'computers')
    assert.equal(ui.macSetupCard(), '')
    assert.deepEqual(calls, [])
  }
})

const startup = readFileSync(new URL('../crates/link-tray/ui/mac-startup.js', import.meta.url), 'utf8')

function startScreen(code) {
  const calls = []
  const state = { macStartup: code }
  const ui = vm.createContext({
    state, window: { addEventListener() {} }, renderMacStartup() {}, esc: String,
    confirm: () => false, loadAll() {}, setTimeout() {},
    TAURI: { core: { invoke: async (cmd, opts) => { calls.push([cmd, opts?.skip ?? opts?.repair]); return !!opts?.skip } } },
  })
  vm.runInContext(startup, ui)
  ui.renderMacStartup = () => {}
  return { ui, state, calls }
}

test('the two Keychain reads have distinct labels, never an app password field', () => {
  const { ui } = startScreen('mac_identity')
  for (const [step, item] of [['mac_identity', 1], ['mac_pairings', 2]]) {
    const view = ui.macStartupContent(step)
    assert.match(view, new RegExp(`Item ${item} of 2`))
    assert.match(view, /evani-link-agent/)
    assert.equal(view.match(/aria-current="step"/g).length, 1)
    assert.doesNotMatch(view, /<input|retry-start/)
  }
  assert.doesNotMatch(ui.macStartupContent('mac_connecting'), /Always Allow/)
})

test('setup waits for consent and skip never performs a repair', async () => {
  const { ui, calls, state } = startScreen('mac_setup_access')
  await ui.macStartupAction('repair')
  assert.deepEqual(calls, [])
  await ui.macStartupAction('settings')
  await ui.macStartupAction('check')
  assert.equal(state.macStartup, 'mac_setup_access')
  await ui.macStartupAction('skip')
  assert.equal(state.macStartup, 'mac_starting')
  assert.deepEqual(calls, [['open_accessibility', false], ['check_mac_accessibility', false], ['check_mac_accessibility', true]])
})

test('no startup action can launch an extra child while the agent is busy', async () => {
  const { ui, calls, state } = startScreen('mac_pairings')
  for (const action of ['repair', 'settings', 'skip', 'check', 'retry']) await ui.macStartupAction(action)
  assert.deepEqual(calls, [])
  state.macStartup = 'mac_start_stopped'
  await Promise.all([ui.macStartupAction('retry'), ui.macStartupAction('retry')])
  assert.deepEqual(calls, [['retry_mac_startup', undefined]])
})

test('combined Keychain startup asks for no second item or app password',()=>{
  const {ui}=startScreen('mac_single')
  assert.match(ui.macStartupContent('mac_single'),/Mac Keychain/)
  assert.doesNotMatch(ui.macStartupContent('mac_single'),/Item [12] of 2|two items|<input|retry-start/)
})
