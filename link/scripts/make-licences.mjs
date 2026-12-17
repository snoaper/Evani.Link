#!/usr/bin/env node
// Writes link/crates/link-tray/ui/licences.txt (the About screen's text) from
// CREDITS.md and the licence files in third-party/. M14 replaces these with the
// notices `cargo about` generates. Run after changing CREDITS.md or third-party/.
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const link = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const parts = [fs.readFileSync(path.join(link, '..', 'LICENSE'), 'utf8').trim(), fs.readFileSync(path.join(link, 'CREDITS.md'), 'utf8').trim()]
const tp = path.join(link, 'third-party')
for (const dir of fs.readdirSync(tp).sort()) {
  for (const f of fs.readdirSync(path.join(tp, dir)).sort()) {
    const text = fs.readFileSync(path.join(tp, dir, f), 'utf8').trim()
    parts.push(`${'='.repeat(72)}\n${dir}/${f}\n${'='.repeat(72)}\n\n${text}`)
  }
}
const out = path.join(link, 'crates', 'link-tray', 'ui', 'licences.txt')
fs.writeFileSync(out, parts.join('\n\n\n') + '\n')
console.log(`wrote ${path.relative(link, out)} (${parts.length} parts)`)

// The generated third-party notices (scripts/make-notices.mjs) for the About screen's
// "Third-party software notices": ui/notices/<id>.txt, a copy of each, fetched on demand.
const noticeDir = path.join(link, 'crates', 'link-tray', 'ui', 'notices')
fs.mkdirSync(noticeDir, { recursive: true })
const NOTICE_COPIES = [
  ['overview', 'THIRD-PARTY-NOTICES.md'],
  ['tray', 'notices/tray.txt'],
  ['agent', 'notices/agent.txt'],
  ['cli', 'notices/cli.txt'],
  ['firewall', 'notices/firewall.txt'],
  ['codex', 'notices/codex.txt'],
  ['jobhost', 'notices/jobhost.txt'],
]
for (const [id, src] of NOTICE_COPIES) {
  fs.copyFileSync(path.join(link, src), path.join(noticeDir, id + '.txt'))
}
console.log(`wrote crates/link-tray/ui/notices/ (${NOTICE_COPIES.length} files)`)
