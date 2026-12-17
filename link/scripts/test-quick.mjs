#!/usr/bin/env node
// npm run test:quick (BUILD-PLAN section 1): format check, clippy with warnings as
// errors, and every test not marked `#[ignore]` (the slow ones run in test:full).
// Runs cargo at below-normal priority on this shared PC. No npm dependencies.
//
//   node link/scripts/test-quick.mjs            all steps
//   node link/scripts/test-quick.mjs --no-tray  skip the Tauri app (faster while iterating)

import { spawnSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import fs from 'node:fs'

const here = path.dirname(fileURLToPath(import.meta.url))
const linkDir = path.resolve(here, '..')
const RUN_LOW = process.env.EVANI_RUN_LOW || ''
const BUDGET_S = 6 * 60

export function cargo(args, opts = {}) {
  const useLow = process.platform === 'win32' && fs.existsSync(RUN_LOW)
  const cmd = useLow ? process.execPath : 'cargo'
  const full = useLow ? [RUN_LOW, 'cargo', ...args] : args
  const t0 = Date.now()
  const r = spawnSync(cmd, full, { cwd: linkDir, stdio: 'inherit', env: { ...process.env, ...opts.env } })
  return { ok: r.status === 0, secs: (Date.now() - t0) / 1000 }
}

export function runSteps(steps) {
  const results = []
  const t0 = Date.now()
  for (const [name, args, env] of steps) {
    console.log(`\n=== ${name}: cargo ${args.join(' ')}`)
    const r = cargo(args, { env })
    results.push({ name, ...r })
    if (!r.ok) break
  }
  const total = (Date.now() - t0) / 1000
  console.log('\n=== Summary')
  for (const r of results) console.log(`${r.ok ? 'PASS' : 'FAIL'}  ${r.name}  (${r.secs.toFixed(0)} s)`)
  const ok = results.length === steps.length && results.every((r) => r.ok)
  return { ok, total, results }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const noTray = process.argv.includes('--no-tray')
  const ws = noTray ? ['--workspace', '--exclude', 'link-tray'] : ['--workspace']
  const steps = [
    ['format', ['fmt', '--all', '--check']],
    ['clippy', ['clippy', ...ws, '--all-targets', '-j', '6', '--', '-D', 'warnings']],
    ['tests', ['test', ...ws, '-j', '6']],
  ]
  const { ok, total } = runSteps(steps)
  console.log(`Total ${total.toFixed(0)} s (budget ${BUDGET_S} s${total > BUDGET_S ? ', OVER BUDGET' : ''})`)
  process.exit(ok ? 0 : 1)
}
