// Runs Evani.Link's real-input tests inside Windows Sandbox, with no visible window.
//
// File drags and pastes need a real mouse, a real desktop, a real clipboard and the real File
// Explorer. A test must never use the owner's, so these run in Windows Sandbox: a throwaway Windows
// with its own. The tests are the `sandbox_…` ones (marked `#[ignore]`, and they do nothing unless
// they find themselves in the Sandbox with EVANI_LINK_SANDBOX_TEST=1).
//
//   node link/scripts/sandbox-input-test.mjs [--only <part of a test name>] [--minutes 8] [--verbose]
//
// It builds the test programs (cargo test --no-run), copies them into a work folder under the cargo
// target folder (sandbox-input/in, read-only inside the Sandbox), starts the Sandbox hidden
// (scripts/sandbox/start-hidden.ps1), waits for sandbox-input/out/DONE.txt and prints each test's
// result. The Sandbox has no network and no shared clipboard, and shuts itself down. Exit 0: all
// passed. Windows Sandbox must be turned on (Windows features); only one can run at a time.

import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const LINK = path.resolve(HERE, '..')
const args = process.argv.slice(2)
const flag = (name) => args.includes(name)
const value = (name, fallback) => (args.includes(name) ? args[args.indexOf(name) + 1] : fallback)
const only = value('--only', '')
const minutes = Number(value('--minutes', '8'))

// The test programs that hold sandbox tests: [cargo arguments, a name for the copy].
const PROGRAMS = [
  { cargo: ['test', '-p', 'link-input', '--lib', '--no-run'], name: 'link-input-lib.exe' },
  { cargo: ['test', '-p', 'link-input', '--test', 'real_windows', '--no-run'], name: 'link-input-real.exe', optional: true }
]

function cargo(extra) {
  const r = spawnSync('cargo', [...extra, '--message-format=json', '-j', '3'], { cwd: LINK, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024, windowsHide: true })
  let exe = null
  for (const line of (r.stdout || '').split('\n')) {
    if (!line.startsWith('{')) continue
    try {
      const m = JSON.parse(line)
      if (m.reason === 'compiler-artifact' && m.executable && m.profile?.test) exe = m.executable
    } catch {}
  }
  return { ok: r.status === 0 && exe, exe, err: r.stderr }
}

function targetDir() {
  if (process.env.CARGO_TARGET_DIR) return process.env.CARGO_TARGET_DIR
  const r = spawnSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: LINK, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024, windowsHide: true })
  return JSON.parse(r.stdout).target_directory
}

const work = path.join(targetDir(), 'sandbox-input')
const dirIn = path.join(work, 'in')
const dirOut = path.join(work, 'out')
fs.rmSync(dirOut, { recursive: true, force: true })
fs.mkdirSync(dirIn, { recursive: true })
fs.mkdirSync(dirOut, { recursive: true })

const runs = []
for (const p of PROGRAMS) {
  const built = cargo(flag('--release') ? [...p.cargo,'--locked','--release'] : p.cargo)
  if (!built.ok) {
    if (p.optional) continue
    console.error(`✗ ${p.name} didn't build:\n${built.err}`)
    process.exit(1)
  }
  fs.copyFileSync(built.exe, path.join(dirIn, p.name))
  // Its sandbox tests, by their full names.
  const listed = spawnSync(built.exe, ['--list', '--ignored', '--format', 'terse'], { encoding: 'utf8', windowsHide: true })
  const tests = (listed.stdout || '')
    .split('\n')
    .map((l) => l.trim().replace(/: test$/, ''))
    .filter((t) => /(^|::)sandbox_/.test(t) && (!only || t.includes(only)))
  if (tests.length) runs.push({ program: p.name, tests })
}
if (!runs.length) {
  console.error('✗ no sandbox tests found' + (only ? ` matching "${only}"` : ''))
  process.exit(1)
}
fs.writeFileSync(path.join(dirIn, 'tests.json'), JSON.stringify({ runs }, null, 2))
fs.copyFileSync(path.join(HERE, 'sandbox', 'run-input-test.ps1'), path.join(dirIn, 'run-input-test.ps1'))

const wsb = path.join(work, 'input-test.wsb')
fs.writeFileSync(
  wsb,
  `<Configuration>
  <Networking>Disable</Networking>
  <VGpu>Disable</VGpu>
  <AudioInput>Disable</AudioInput>
  <VideoInput>Disable</VideoInput>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <PrinterRedirection>Disable</PrinterRedirection>
  <MemoryInMB>4096</MemoryInMB>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>${dirIn}</HostFolder>
      <SandboxFolder>C:\\evani\\in</SandboxFolder>
      <ReadOnly>true</ReadOnly>
    </MappedFolder>
    <MappedFolder>
      <HostFolder>${dirOut}</HostFolder>
      <SandboxFolder>C:\\evani\\out</SandboxFolder>
      <ReadOnly>false</ReadOnly>
    </MappedFolder>
  </MappedFolders>
  <LogonCommand>
    <Command>powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File C:\\evani\\in\\run-input-test.ps1</Command>
  </LogonCommand>
</Configuration>
`
)

const count = runs.reduce((n, r) => n + r.tests.length, 0)
console.log(`Starting Windows Sandbox (hidden) for ${count} real-input test${count === 1 ? '' : 's'}; up to ${minutes} minutes.`)
const done = path.join(dirOut, 'DONE.txt')
const started = spawnSync('powershell.exe', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', path.join(HERE, 'sandbox', 'start-hidden.ps1'), '-Wsb', wsb, '-Done', done, '-Minutes', String(minutes)], { encoding: 'utf8', windowsHide: true })
if (flag('--verbose')) console.log(started.stdout)
if (started.stderr?.trim()) console.error(started.stderr)
if (started.status === 3) {
  console.error('✗ another Windows Sandbox is running; only one can run at a time. Try again when it has closed.')
  process.exit(3)
}
const resultsFile = path.join(dirOut, 'results.json')
if (!fs.existsSync(resultsFile)) {
  console.error(`✗ the Sandbox test didn't finish (no results). ${started.stdout}`)
  process.exit(2)
}
const summary = JSON.parse(fs.readFileSync(resultsFile, 'utf8').replace(/^\uFEFF/, ''))
console.log(`${summary.windows}; user ${summary.user}; ${summary.integrity}`)
const results = [].concat(summary.results || [])
let failed = 0
for (const r of results) {
  console.log(`${r.passed ? '✓' : '✗'} ${r.test}${r.timedOut ? ' (timed out)' : ''}`)
  if (!r.passed) {
    failed++
    const log = path.join(dirOut, `${String(r.test).replace(/[^A-Za-z0-9_]/g, '_')}.txt`)
    if (fs.existsSync(log)) console.log(fs.readFileSync(log, 'utf8').split('\n').slice(-40).join('\n'))
  }
}
console.log(failed ? `✗ ${failed} of ${results.length} failed. Logs: ${dirOut}` : `✓ all ${results.length} passed. Logs: ${dirOut}`)
process.exit(failed || results.length !== count ? 1 : 0)
