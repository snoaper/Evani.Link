#!/usr/bin/env node
// npm run test:full (BUILD-PLAN section 1): everything in test:quick, then the slow
// tests (`#[ignore]`d in quick runs), the relay-test feature, the release-hints
// checks (unit tests and a search of a release build), the Mac type-check and the
// licence check. Used at T1, T2 and M13.

import { spawnSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { runSteps } from './test-quick.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))

const steps = [
  ['format', ['fmt', '--all', '--check']],
  ['clippy', ['clippy', '--workspace', '--all-targets', '-j', '6', '--', '-D', 'warnings']],
  ['clippy relay-test', ['clippy', '-p', 'link-cli', '-p', 'link-core', '--all-targets', '--features', 'relay-test', '-j', '6', '--', '-D', 'warnings']],
  ['all tests incl. slow', ['test', '--workspace', '-j', '6', '--', '--include-ignored']],
  ['relay-test feature', ['test', '-p', 'link-cli', '-p', 'link-core', '--features', 'relay-test', '-j', '6', '--', '--include-ignored']],
  ['release-hints unit tests (M11a check 1)', ['test', '-p', 'link-core', '--features', 'release-hints', '--lib', '-j', '6']],
  ['link-access with the real relay (M11a checks 2-4)', ['test', '-p', 'link-access', '--features', 'relay-test', '-j', '6']],
  ['Premium checks in a release build (M5 check 4)', ['test', '-p', 'link-entitlement', '--release', '-j', '6']],
  ['Premium checks in a preview release build (M5 check 4)', ['test', '-p', 'link-entitlement', '--release', '--features', 'preview', '-j', '6']],
  ['licences', ['deny', 'check', 'licenses']],
]
const { ok, total } = runSteps(steps)

// M11a check 1, the binary half: search a release-hints build for iroh.link.
let scanOk = true
if (ok) {
  console.log('\n=== Release build search for iroh.link (M11a check 1)')
  const r = spawnSync(process.execPath, [path.join(here, 'scan-release.mjs')], { stdio: 'inherit' })
  scanOk = r.status === 0
  console.log(`${scanOk ? 'PASS' : 'FAIL'}  release build search`)
}

let macOk = true
if (ok && process.platform === 'win32') {
  console.log('\n=== Mac type-check')
  const r = spawnSync('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', path.join(here, 'mac-typecheck.ps1')], {
    stdio: 'inherit',
  })
  macOk = r.status === 0
  console.log(`${macOk ? 'PASS' : 'FAIL'}  Mac type-check`)
}
console.log(`Total ${total.toFixed(0)} s`)
process.exit(ok && macOk && scanOk ? 0 : 1)
