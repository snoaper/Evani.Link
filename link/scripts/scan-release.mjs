#!/usr/bin/env node
// BUILD-PLAN M11a check 1, the binary half: a release build with `release-hints`
// (no n0 servers) is searched for `iroh.link`.
//
//   node link/scripts/scan-release.mjs [--no-build]
//
// Builds link-agent and link-cli in release mode with release-hints into its own
// target folder (so the T1 installer's build is untouched), then lists every
// `*.iroh.link` and `n0.computer` host name found in the two programs.
//
// Fails if any is in them: n0's address-lookup service (`dns.iroh.link`), its
// relays (`*.relay.n0.iroh.link`, `*.staging-relay.n0.iroh.link`) or anything else
// of n0's. Since the vendored Iroh patch (link/vendor/iroh/EVANI-PATCH.md,
// feature `no-n0-relays`, switched on by `release-hints`) n0's default relay maps
// are not linked at all, so the release programs hold none of them.
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { cargo } from './test-quick.mjs'

const link = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const targetDir = path.join(link, 'target', 'release-hints')
if (!process.argv.includes('--no-build')) {
  const r = cargo([
    'build', '--release', '-j', '6', '--target-dir', targetDir,
    '-p', 'link-agent', '-p', 'link-cli',
    '--features', 'link-agent/release-hints,link-cli/release-hints,link-agent/preview',
  ])
  if (!r.ok) {
    console.log('FAIL  release build with release-hints')
    process.exit(1)
  }
}
const exe = process.platform === 'win32' ? '.exe' : ''
const programs = ['evani-link-agent', 'evani-link'].map((n) => path.join(targetDir, 'release', n + exe))
let bad = 0
for (const p of programs) {
  const buf = fs.readFileSync(p)
  const text = buf.toString('latin1')
  const hosts = new Map()
  const re = /[A-Za-z0-9.-]*(?:iroh\.link|n0\.computer)/g
  let m
  while ((m = re.exec(text))) hosts.set(m[0], (hosts.get(m[0]) || 0) + 1)
  const list = [...hosts.keys()].sort()
  console.log(`${path.basename(p)}: ${list.length ? list.join(', ') : 'no iroh.link or n0 host names'}`)
  if (list.length) {
    console.log(`FAIL  ${path.basename(p)} holds n0 host names: ${list.join(', ')}`)
    bad++
  } else {
    console.log(`PASS  ${path.basename(p)}: no n0 relay or address-lookup host names`)
  }
}
process.exit(bad ? 1 : 0)
