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
