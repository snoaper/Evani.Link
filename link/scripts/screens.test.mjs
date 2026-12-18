// No webview, network, screen, user data or camera needed.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

const ui = name => readFileSync(new URL('../crates/link-tray/ui/' + name, import.meta.url), 'utf8')
const settle = () => new Promise(resolve => setImmediate(resolve))
const frame = name => ({ name, closed: false, close() { this.closed = true } })

// Exercise both scripts with asynchronous Tauri replies and decoder completions.
async function fixture(remote = false) {
  const events = [], decoders = [], opens = [], released = [], pending = [], listeners = {}
  let width = 1280, height = 720
  const ctx = {
    clearRect() { events.push('clear') },
    drawImage(image) { events.push(image.name) },
  }
  const canvas = {
    getContext: () => ctx,
    get width() { return width }, set width(v) { width = v; events.push('width') },
    get height() { return height }, set height(v) { height = v; events.push('height') },
  }
  const el = { setAttribute() {}, querySelector: q => q === 'canvas' ? canvas : {setAttribute() {}}, classList: { add() {}, remove() {} } }
  const tauri = {
    event: {listen: async (name, fn) => { listeners[name] = fn }},
    core: {
      Channel: class {},
      invoke: async (name, args) => {
        if (name === 'screen_unwatch') released.push(args.watch)
        if (name === 'remote_target') return null
        if (name === 'screen_watch') return new Promise(resolve => opens.push({ ...args, resolve }))
      },
    },
  }
  class VideoDecoder {
    static async isConfigSupported() { return {supported: true} }
    constructor(callbacks) { Object.assign(this, callbacks); decoders.push(this) }
    configure() {}
    close() { this.closed = true }
    decode(chunk) { this.last = chunk }
  }
  const context = vm.createContext({
    window: {__TAURI__: tauri}, state: {screen: 'home'}, $: () => null,
    document: {createElement: () => el, getElementById: id => id === 'screen' ? canvas : el},
    setInterval: () => 1, setTimeout: () => 1, clearInterval() {}, clearTimeout() {},
    VideoDecoder, EncodedVideoChunk: class { constructor(c) { Object.assign(this, c) } },
    createImageBitmap: blob => new Promise(resolve => pending.push({blob, resolve})),
    TextDecoder, Blob, Uint8Array, DataView,
  })
  const run = script => vm.runInContext(script, context)
  const page = ui(remote ? 'remote.html' : 'index.html')
  const name = remote ? 'remote.js' : 'screens.js'
  assert.ok(page.includes('screen-paint.js') && page.indexOf('screen-paint.js') < page.indexOf(name))
  run(ui('screen-paint.js'))
  run(ui('screen-audio.js'))
  if (!remote) run('const TAURI = window.__TAURI__')
  run(ui(name))
  await settle()
  events.length = 0
  return {
    run, events, decoders, opens, pending, listeners, released,
    start: () => run(remote ? 'start({id:"pc",name:"PC"})' : 'watch("pc","PC")'),
    stop: () => run(remote ? 'start(null)' : 'stopWatching()'),
    format: (codec, w, h) => context.onJson({type:'started',codec,width:w,height:h}),
    picture: n => {
      const buf = new Uint8Array(31)
      buf[0] = 2
      buf[1] = 1
      buf[30] = n
      context.onPicture(buf)
    },
  }
}

for (const remote of [false, true]) {
  const name = remote ? 'Full-screen' : 'Screens'
  test(name + ' holds a picture through a resize and ignores the retired decoder', async () => {
    const f = await fixture(remote)
    const ready = f.start()
    await settle()
    f.opens[0].resolve(1)
    await ready
    f.events.length = 0
    f.format('h264', 1280, 720)
    f.picture(1)
    assert.equal(f.decoders[0].last.type, 'key')
    f.decoders[0].output(frame('first'))
    f.format('h264', 640, 360)
    assert.ok(f.decoders[0].closed)
    const stale = frame('stale')
    f.decoders[0].output(stale)
    f.decoders[0].error(new Error('stale error'))
    assert.ok(stale.closed)
    assert.deepEqual(f.events, ['first'])
    f.decoders[1].output(frame('new'))
    assert.deepEqual(f.events, ['first', 'width', 'height', 'new'])
    f.run('onJson({type:"ended",reason:"sharing_stopped"})')
    assert.ok(f.decoders[1].closed)
    f.decoders[1].output(frame('after revocation'))
    assert.equal(f.events.at(-1), 'clear')
    assert.deepEqual(f.released, [1])
  })

  test(name + ' has one JPEG decode and only the newest waiting image', async () => {
    const f = await fixture(remote)
    if (!remote) f.run('viewerElement()')
    f.format('jpeg', 1280, 720)
    for (let n = 1; n <= 40; n++) f.picture(n)
    assert.equal(f.pending.length, 1)
    f.pending[0].resolve(frame('first'))
    await settle()
    assert.equal(f.pending.length, 2)
    assert.equal(new Uint8Array(await f.pending[1].blob.arrayBuffer())[0], 40)
    f.format('h264', 1280, 720)
    const late = frame('old JPEG')
    f.pending[1].resolve(late)
    await settle()
    assert.ok(late.closed)
    assert.deepEqual(f.events, ['first'])
  })

  test(name + ' releases a late reply even when reopening the same PC', async () => {
    const f = await fixture(remote)
    const first = f.start()
    await settle()
    await f.stop()
    const second = f.start()
    await settle()
    f.opens[1].resolve(2)
    await second
    f.opens[0].resolve(1)
    await first
    assert.deepEqual(f.released, [1])
    // Even a well-formed old channel record may not restart the old decoder.
    const msg = Buffer.from(JSON.stringify({type:'started',codec:'h264',width:320,height:180}))
    const bytes = Buffer.alloc(5 + msg.length)
    bytes.writeUInt32BE(msg.length + 1)
    bytes[4] = 1
    msg.copy(bytes,5)
    f.opens[0].onRecord.onmessage(bytes)
    assert.equal(f.decoders.length, 0)
    f.opens[1].onRecord.onmessage(bytes)
    assert.equal(f.decoders.length, 1)
    if (remote) await f.stop()
    else f.listeners['close-screen-view']()
    assert.deepEqual(f.released, [1,2])
    assert.ok(f.decoders[0].closed)
  })
}
