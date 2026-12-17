#!/usr/bin/env node
// Regenerates third-party notices for the standalone Evani Link programs.
//
//   node link/scripts/make-notices.mjs [--target <triple>] [--offline] [--check]
//
// What it does (docs/NOTICES.md has the long version):
//   1. For each shipped program, runs `cargo about generate` (cargo-about 0.9) with
//      link/about.toml on the release feature set, as JSON.
//   2. Writes link/notices/<program>.txt: every licence text that program needs,
//      with the packages that use it, and the NOTICE files of Apache-2.0 packages.
//   3. Writes link/THIRD-PARTY-NOTICES.md: counts, the flagged packages, one table of
//      every package (which programs link it), and the hand-written
//      notices/non-crate-components.md.
//
// Needs `cargo install cargo-about --locked --features cli` once, and the crates
// downloaded (`cargo fetch --locked`; this script does it). Nothing is compiled.
// Start it low priority on a busy PC:
//   node link/scripts/make-notices.mjs
//
// --check: regenerates into a temp folder and fails if the committed files differ
// (use in the release checklist: the notices must match Cargo.lock).
import { spawnSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const link = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const args = process.argv.slice(2)
const flag = (n) => args.includes(n)
const targets = []
for (let i = 0; i < args.length; i++) if (args[i] === '--target') targets.push(args[++i])
if (!targets.length) targets.push('x86_64-pc-windows-msvc')
const defaultTarget = targets.length === 1 && targets[0] === 'x86_64-pc-windows-msvc'
const check = flag('--check')

// Use the standalone preview feature set from BUILD.md.
// The firewall helper is a second program of the link-cli package; it uses only
// link-core, so its list is link-core's (a safe superset of what it links).
const PROGRAMS = [
  {
    id: 'agent',
    exe: 'evani-link-agent.exe',
    manifest: 'crates/link-agent/Cargo.toml',
    features: 'preview',
    note: 'preview feature',
  },
  {
    id: 'cli',
    exe: 'evani-link.exe',
    manifest: 'crates/link-cli/Cargo.toml',
    features: '',
    note: 'default features',
  },
  {
    id: 'firewall',
    exe: 'evani-link-firewall.exe',
    manifest: 'crates/link-core/Cargo.toml',
    features: '',
    note: 'a second program of the `link-cli` package; it calls only `link-core`, so the list is `link-core`\'s',
  },
  {
    id: 'tray',
    exe: 'evani-link-tray.exe',
    manifest: 'crates/link-tray/Cargo.toml',
    features: '',
    note: 'the Tauri 2 window and tray, default features',
  },
  { id: 'codex', exe: 'evani-link-codex.exe', manifest: 'crates/link-codex/Cargo.toml', features: '', note: 'local Codex bridge' },
  { id: 'jobhost', exe: 'evani-link-jobhost.exe', manifest: 'crates/link-jobs/Cargo.toml', features: '', note: 'job host' },
  { id: 'updater', exe: 'evani-link-updater.exe', manifest: 'crates/link-updater/Cargo.toml', features: '', note: 'Windows updater' },
  {
    id: 'camera-setup',
    exe: 'evani-link-camera-setup.exe',
    manifest: 'crates/link-vcam/Cargo.toml',
    features: '',
    note: 'the one-time camera setup (0.6.4); it carries the camera component, adapted from VCamSample (MIT, its text is in the hand-written part)',
  },
]

if (!defaultTarget) {
  for (const p of PROGRAMS) p.exe = p.exe.replace(/\.exe$/, '')
  for (const id of ['firewall','camera-setup','updater']) PROGRAMS.splice(PROGRAMS.findIndex(p => p.id === id), 1)
}
const outRoot = check ? fs.mkdtempSync(path.join(os.tmpdir(), 'evani-notices-')) : link
const outDirName = defaultTarget ? 'notices' : path.join('notices', targets.join('+'))
const outDir = path.join(outRoot, outDirName)
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'evani-about-'))
fs.mkdirSync(outDir, { recursive: true })

function run(cmd, a, opts = {}) {
  const r = spawnSync(cmd, a, { cwd: link, encoding: 'utf8', maxBuffer: 1 << 28, windowsHide: true, ...opts })
  if (r.status !== 0) {
    console.error(`${cmd} ${a.join(' ')}\n${r.stdout || ''}\n${r.stderr || ''}`)
    process.exit(1)
  }
  return r
}

const about = run('cargo', ['about', '--version']).stdout.trim()
console.log(`${about}; targets ${targets.join(', ')}`)
console.log('cargo fetch --locked ...')
run('cargo', ['fetch', '--locked'])

// ---- licence classes -------------------------------------------------------
const COPYLEFT = /(^|[^A-Za-z])(A?L?GPL|MPL|EPL|CDDL|EUPL|OSL|SSPL|CPL|CC-BY-SA|Sleepycat|RPL)/i
// Permissive, but with a step beyond "keep the licence text with the program".
const EXTRA = {
  'Apache-2.0': 'Keep the NOTICE file text, if the package has one (done: see the programme file).',
  IJG: 'Credit line required: "This software is based in part on the work of the Independent JPEG Group."',
  'CDLA-Permissive-2.0': 'A data licence: keep the licence text with the program.',
  'Unicode-3.0': 'Keep the Unicode permission notice with the data (done).',
  'Unicode-DFS-2016': 'Keep the Unicode permission notice with the data (done).',
  OpenSSL: 'Old OpenSSL licence: advertising clause; keep the notice (done).',
  'BSD-3-Clause': 'Reproduce the notice in the documentation that comes with the program (done).',
  'BSD-2-Clause': 'Reproduce the notice in the documentation that comes with the program (done).',
}

const results = {}
for (const p of PROGRAMS) {
  const json = path.join(tmp, `${p.id}.json`)
  const a = ['about', 'generate', '-c', 'about.toml', '--manifest-path', p.manifest, '--format', 'json', '--locked']
  if (p.features) a.push('--features', p.features)
  for (const t of targets) a.push('--target', t)
  a.push('-o', json)
  console.log(`${p.id}: cargo ${a.join(' ')}`)
  run('cargo', a)
  results[p.id] = JSON.parse(fs.readFileSync(json, 'utf8'))
}

// ---- per-program files -----------------------------------------------------
const key = (c) => `${c.name} ${c.version}`
const allPkgs = new Map() // key -> { pkg, expr, repo, programs:Set, elected:Set }
const noticeText = new Map() // key -> text

for (const p of PROGRAMS) {
  const j = results[p.id]
  const chosen = new Map() // key -> Set(licence ids)
  for (const lic of j.licenses) {
    for (const u of lic.used_by) {
      const k = key(u.crate)
      if (!chosen.has(k)) chosen.set(k, new Set())
      chosen.get(k).add(lic.id)
    }
  }
  p.pkgs = new Set()
  for (const c of j.crates) {
    const k = key(c.package)
    p.pkgs.add(k)
    let e = allPkgs.get(k)
    if (!e) {
      e = {
        name: c.package.name,
        version: c.package.version,
        expr: (c.package.license || c.license || '').replace(/\s+/g, ' ').trim(),
        repo: c.package.repository || c.package.homepage || '',
        vendored: !c.package.source,
        programs: new Set(),
        elected: new Set(),
        dir: c.package.manifest_path ? path.dirname(c.package.manifest_path) : '',
      }
      allPkgs.set(k, e)
    }
    e.programs.add(p.id)
    for (const id of chosen.get(k) || []) e.elected.add(id)
    if (!(chosen.get(k) || new Set()).size) e.elected.add('?')
  }
  p.licences = j.licenses
  p.chosen = chosen
}

// NOTICE files of packages we use under Apache-2.0.
for (const [k, e] of allPkgs) {
  if (!e.elected.has('Apache-2.0') || !e.dir || !fs.existsSync(e.dir)) continue
  for (const f of fs.readdirSync(e.dir)) {
    if (/^NOTICE(\.(txt|md))?$/i.test(f) && fs.statSync(path.join(e.dir, f)).isFile()) {
      noticeText.set(k, fs.readFileSync(path.join(e.dir, f), 'utf8').trim())
    }
  }
}

const bar = '='.repeat(78)
for (const p of PROGRAMS) {
  const parts = []
  parts.push(
    `Third-party software notices for ${p.exe} (Evani.Link)\n` +
      `${p.note}.\n` +
      `${p.pkgs.size} third-party packages, ${p.licences.length} licence texts below. Target: ${targets.join(', ')}.\n` +
      `Evani.Link is licensed under the MIT License. Parts not from Cargo (WebView2, NVIDIA's encoder interface, ...) are in THIRD-PARTY-NOTICES.md.\n` +
      `Generated by link/scripts/make-notices.mjs (${about}); do not edit by hand.`,
  )
  const lics = [...p.licences].sort((a, b) => a.id.localeCompare(b.id) || b.used_by.length - a.used_by.length)
  for (const l of lics) {
    const users = [...new Set(l.used_by.map((u) => key(u.crate)))].sort()
    parts.push(
      `${bar}\n${l.name} (${l.id})\nUsed by: ${users.join(', ')}\n${bar}\n\n${l.text.trim()}`,
    )
  }
  const notices = [...p.pkgs].filter((k) => noticeText.has(k)).sort()
  if (notices.length) {
    parts.push(`${bar}\nNOTICE files of Apache-2.0 packages\n${bar}`)
    for (const k of notices) parts.push(`--- ${k} ---\n${noticeText.get(k)}`)
  }
  fs.writeFileSync(path.join(outDir, `${p.id}.txt`), parts.join('\n\n\n') + '\n')
}

// ---- flags ---------------------------------------------------------------
const rows = [...allPkgs.values()].sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version, undefined, { numeric: true }))
const flags = []
for (const e of rows) {
  const why = []
  const kind = []
  if (!e.expr || e.elected.has('?')) {
    kind.push('UNKNOWN')
    why.push('no clear licence expression or no licence text found: read the package and decide')
  }
  const copyleftElected = [...e.elected].filter((i) => COPYLEFT.test(i))
  if (copyleftElected.length) {
    kind.push('COPYLEFT')
    why.push(copyleftElected.includes('MPL-2.0') ? 'MPL-2.0, file-level copyleft: used unchanged as a library, so only the licence text and a source link are owed (both below); never edit its files here; must be named in deny.toml' : `${copyleftElected.join(', ')}: STOP and check the terms before shipping`)
  } else if (COPYLEFT.test(e.expr)) {
    kind.push('COPYLEFT-OPTION')
    why.push(`the expression "${e.expr}" offers a copyleft option; we elect ${[...e.elected].join(', ')}`)
  }
  for (const id of e.elected) {
    if (['IJG', 'CDLA-Permissive-2.0', 'OpenSSL'].includes(id)) {
      kind.push('EXTRA-STEPS')
      why.push(`${id}: ${EXTRA[id]}`)
    }
  }
  if (e.elected.has('Apache-2.0') && noticeText.has(key(e))) {
    kind.push('EXTRA-STEPS')
    why.push('Apache-2.0 NOTICE file included in the programme notice files')
  }
  if (e.vendored) {
    kind.push('VENDORED')
    why.push('a patched copy kept in this repository (vendor/); keep its licence files; see vendor/iroh/EVANI-PATCH.md')
  }
  if (kind.length) flags.push({ e, kind: [...new Set(kind)], why })
}

// ---- THIRD-PARTY-NOTICES.md ------------------------------------------------
const lock = fs.readFileSync(path.join(link, 'Cargo.lock'), 'utf8')
const lockPackages = (lock.match(/^\[\[package\]\]/gm) || []).length
const lockHash = crypto.createHash('sha256').update(lock.replace(/\r\n/g, '\n')).digest('hex').slice(0, 12)
const licenceCounts = new Map()
for (const e of rows) for (const id of e.elected) licenceCounts.set(id, (licenceCounts.get(id) || 0) + 1)
const allLicenceIds = new Set()
for (const p of PROGRAMS) for (const l of p.licences) allLicenceIds.add(l.id)

const md = []
md.push('# Third-party notices for the Evani.Link programs')
md.push('')
md.push(
  `Evani.Link is licensed under the MIT License. This file lists the third-party software that Evani Link programs contain, and what we owe for each piece. It is generated by \`link/scripts/make-notices.mjs\` (${about}, config \`link/about.toml\`) from \`link/Cargo.lock\` (sha256 \`${lockHash}…\`) for the target \`${targets.join(', ')}\`. Do not edit by hand: edit \`link/notices/non-crate-components.md\` or the script. How to regenerate: \`link/docs/NOTICES.md\`.`,
)
md.push('')
md.push('## The numbers')
md.push('')
md.push(`- \`Cargo.lock\` holds **${lockPackages}** packages. That includes our workspace crates, test-only and build-only packages, packages for other operating systems, and packages of features no shipped build turns on. Those are not in the shipped programs.`)
md.push(`- The programs together contain **${rows.length}** third-party packages (name and version) under **${allLicenceIds.size}** different licences. Per program:`)
md.push('')
md.push('| Program | Built with | Packages | Licence texts | Full notice text (ship with the program) |')
md.push('|---|---|---:|---:|---|')
for (const p of PROGRAMS) {
  md.push(`| \`${p.exe}\` | ${p.note} | ${p.pkgs.size} | ${p.licences.length} | \`link/${path.join(outDirName, p.id + '.txt').replace(/\\/g, '/')}\` |`)
}
md.push('')
md.push(`- Flagged packages (copyleft, unknown, extra steps, vendored): **${flags.length}**; of them copyleft **${flags.filter((f) => f.kind.includes('COPYLEFT')).length}**, unknown **${flags.filter((f) => f.kind.includes('UNKNOWN')).length}**.`)
md.push('')
md.push('Licence of each package as we use it (a package under "MIT OR Apache-2.0" is counted under the one we elect, MIT first):')
md.push('')
md.push('| Licence | Packages |')
md.push('|---|---:|')
for (const [id, n] of [...licenceCounts].sort((a, b) => b[1] - a[1])) md.push(`| ${id} | ${n} |`)
md.push('')
md.push('## Flagged: read these before every public release')
md.push('')
md.push('Anything copyleft (GPL, LGPL, AGPL, MPL, EPL, CDDL and the like), anything with no clear licence, anything that needs more than "keep the licence text", and the patched copy of Iroh we keep in `vendor/`. A copyleft package that appears here must be named in `deny.toml` on purpose.')
md.push('')
if (flags.length) {
  md.push('| Package | Flag | Licence | Programs | What to do |')
  md.push('|---|---|---|---|---|')
  const order = ['UNKNOWN', 'COPYLEFT', 'COPYLEFT-OPTION', 'EXTRA-STEPS', 'VENDORED']
  flags.sort((a, b) => Math.min(...a.kind.map((k) => order.indexOf(k))) - Math.min(...b.kind.map((k) => order.indexOf(k))) || a.e.name.localeCompare(b.e.name))
  for (const f of flags) {
    md.push(`| \`${f.e.name}\` ${f.e.version} | ${f.kind.join(', ')} | ${f.e.expr || '(none)'} | ${[...f.e.programs].sort().join(', ')} | ${f.why.join('; ')} |`)
  }
} else {
  md.push('Nothing flagged.')
}
md.push('')
md.push('Not flagged because it is not in any shipped program: GPL and LGPL code from other projects (Sunshine, Moonlight, Deskflow, Input Leap and the like) was only read as ideas, never copied (`CREDITS.md` "Ideas only").')
md.push('')
const extra = fs.readFileSync(path.join(link, 'notices', 'non-crate-components.md'), 'utf8').trim()
md.push(extra)
md.push('')
md.push('## Every package, and which programs contain it')
md.push('')
md.push('A = `evani-link-agent`, C = `evani-link` (the command line), F = `evani-link-firewall`, T = `evani-link-tray`. The licence texts are in the notice file of each program.')
md.push('')
md.push('| Package | Version | Licence (as published) | Elected | A | C | F | T | Source |')
md.push('|---|---|---|---|:-:|:-:|:-:|:-:|---|')
const mark = (e, id) => (e.programs.has(id) ? 'x' : '')
for (const e of rows) {
  md.push(`| ${e.name} | ${e.version} | ${e.expr || '(none)'} | ${[...e.elected].sort().join(', ')} | ${mark(e, 'agent')} | ${mark(e, 'cli')} | ${mark(e, 'firewall')} | ${mark(e, 'tray')} | ${e.vendored ? 'vendor/' + e.name : e.repo} |`)
}
md.push('')
const mdPath = path.join(outRoot, defaultTarget ? 'THIRD-PARTY-NOTICES.md' : path.join('notices', targets.join('+'), 'THIRD-PARTY-NOTICES.md'))
fs.writeFileSync(mdPath, md.join('\n') + '\n')

// ---- --check ---------------------------------------------------------------
if (check) {
  const cmp = []
  const same = (a, b) => {
    if (!fs.existsSync(b)) return false
    const n = (f) => fs.readFileSync(f, 'utf8').replace(/\r\n/g, '\n')
    return n(a) === n(b)
  }
  if (!same(mdPath, path.join(link, path.relative(outRoot, mdPath)))) cmp.push('THIRD-PARTY-NOTICES.md')
  for (const p of PROGRAMS) {
    if (!same(path.join(outDir, `${p.id}.txt`), path.join(link, outDirName, `${p.id}.txt`))) cmp.push(`notices/${p.id}.txt`)
  }
  fs.rmSync(outRoot, { recursive: true, force: true })
  fs.rmSync(tmp, { recursive: true, force: true })
  if (cmp.length) {
    console.error(`OUT OF DATE: ${cmp.join(', ')}. Run: node link/scripts/make-notices.mjs`)
    process.exit(1)
  }
  console.log('notices are up to date')
  process.exit(0)
}

fs.rmSync(tmp, { recursive: true, force: true })
console.log(`Cargo.lock packages ${lockPackages}; shipped third-party packages ${rows.length}; licences ${allLicenceIds.size}; flagged ${flags.length}`)
for (const p of PROGRAMS) console.log(`  ${p.id}: ${p.pkgs.size} packages, ${p.licences.length} licence texts`)
console.log(`wrote ${path.relative(link, mdPath)} and ${PROGRAMS.map((p) => path.join(outDirName, p.id + '.txt')).join(', ')}`)
