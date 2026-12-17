// QR code maker for the pairing ticket (BUILD-PLAN M10 "QR code of the ticket").
// Byte mode, error correction M (L when the text is too long for M), versions 1
// to 40, the mask with the lowest penalty. Written for Evani.Link from the QR code
// standard (ISO/IEC 18004); no third-party code. Checked against a reference
// encoder by link/scripts/check-qr.mjs.
//
//   QR.matrix(text) -> { size, dark: (x, y) => bool, version, ecl, mask }
//   QR.svg(text)    -> '<svg ...>' (black on white, 4-module quiet zone)

;(function (root) {
  'use strict'

  // [L, M] per version (index 0 unused).
  const ECC_PER_BLOCK = {
    L: [-1, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28, 30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
    M: [-1, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28],
  }
  const BLOCKS = {
    L: [-1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25],
    M: [-1, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49],
  }
  const FORMAT_ECL = { L: 1, M: 0 }

  function rawModules(ver) {
    let r = (16 * ver + 128) * ver + 64
    if (ver >= 2) {
      const n = Math.floor(ver / 7) + 2
      r -= (25 * n - 10) * n - 55
      if (ver >= 7) r -= 36
    }
    return r
  }

  function dataCodewords(ver, ecl) {
    return Math.floor(rawModules(ver) / 8) - ECC_PER_BLOCK[ecl][ver] * BLOCKS[ecl][ver]
  }

  function alignmentPositions(ver) {
    if (ver === 1) return []
    const n = Math.floor(ver / 7) + 2
    const step = ver === 32 ? 26 : Math.ceil((ver * 4 + 4) / (n * 2 - 2)) * 2
    const out = [6]
    for (let pos = ver * 4 + 10; out.length < n; pos -= step) out.splice(1, 0, pos)
    return out
  }

  function gfMul(x, y) {
    let z = 0
    for (let i = 7; i >= 0; i--) {
      z = (z << 1) ^ ((z >>> 7) * 0x11d)
      z ^= ((y >>> i) & 1) * x
    }
    return z
  }

  function rsDivisor(degree) {
    const r = new Array(degree).fill(0)
    r[degree - 1] = 1
    let root = 1
    for (let i = 0; i < degree; i++) {
      for (let j = 0; j < r.length; j++) {
        r[j] = gfMul(r[j], root)
        if (j + 1 < r.length) r[j] ^= r[j + 1]
      }
      root = gfMul(root, 0x02)
    }
    return r
  }

  function rsRemainder(data, divisor) {
    const r = new Array(divisor.length).fill(0)
    for (const b of data) {
      const factor = b ^ r.shift()
      r.push(0)
      for (let i = 0; i < divisor.length; i++) r[i] ^= gfMul(divisor[i], factor)
    }
    return r
  }

  function utf8(text) {
    return Array.from(new TextEncoder().encode(text))
  }

  function chooseVersion(len) {
    for (const ecl of ['M', 'L']) {
      for (let ver = 1; ver <= 40; ver++) {
        const ccBits = ver <= 9 ? 8 : 16
        if (4 + ccBits + len * 8 <= dataCodewords(ver, ecl) * 8) return { ver, ecl }
      }
    }
    throw new Error('The text is too long for a QR code.')
  }

  function encodeData(bytes, ver, ecl) {
    const bits = []
    const put = (val, n) => {
      for (let i = n - 1; i >= 0; i--) bits.push((val >>> i) & 1)
    }
    put(0b0100, 4)
    put(bytes.length, ver <= 9 ? 8 : 16)
    for (const b of bytes) put(b, 8)
    const capacity = dataCodewords(ver, ecl) * 8
    put(0, Math.min(4, capacity - bits.length))
    put(0, (8 - (bits.length % 8)) % 8)
    for (let pad = 0xec; bits.length < capacity; pad ^= 0xec ^ 0x11) put(pad, 8)
    const out = []
    for (let i = 0; i < bits.length; i += 8) {
      let v = 0
      for (let j = 0; j < 8; j++) v = (v << 1) | bits[i + j]
      out.push(v)
    }
    return out
  }

  function interleave(data, ver, ecl) {
    const numBlocks = BLOCKS[ecl][ver]
    const eccLen = ECC_PER_BLOCK[ecl][ver]
    const raw = Math.floor(rawModules(ver) / 8)
    const numShort = numBlocks - (raw % numBlocks)
    const shortLen = Math.floor(raw / numBlocks)
    const div = rsDivisor(eccLen)
    const blocks = []
    for (let i = 0, k = 0; i < numBlocks; i++) {
      const dat = data.slice(k, k + shortLen - eccLen + (i < numShort ? 0 : 1))
      k += dat.length
      const ecc = rsRemainder(dat, div)
      if (i < numShort) dat.push(0)
      blocks.push(dat.concat(ecc))
    }
    const out = []
    for (let i = 0; i < blocks[0].length; i++) {
      for (let j = 0; j < blocks.length; j++) {
        if (i !== shortLen - eccLen || j >= numShort) out.push(blocks[j][i])
      }
    }
    return out
  }

  const MASKS = [
    (x, y) => (x + y) % 2 === 0,
    (x, y) => y % 2 === 0,
    (x, y) => x % 3 === 0,
    (x, y) => (x + y) % 3 === 0,
    (x, y) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0,
    (x, y) => ((x * y) % 2) + ((x * y) % 3) === 0,
    (x, y) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
    (x, y) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
  ]

  function build(bytes, ver, ecl, mask) {
    const size = ver * 4 + 17
    const mod = Array.from({ length: size }, () => new Array(size).fill(false))
    const fn = Array.from({ length: size }, () => new Array(size).fill(false))
    const setFn = (x, y, dark) => {
      mod[y][x] = dark
      fn[y][x] = true
    }
    // Timing patterns, then finders, alignment, format and version areas.
    for (let i = 0; i < size; i++) {
      setFn(6, i, i % 2 === 0)
      setFn(i, 6, i % 2 === 0)
    }
    const finder = (cx, cy) => {
      for (let dy = -4; dy <= 4; dy++) {
        for (let dx = -4; dx <= 4; dx++) {
          const d = Math.max(Math.abs(dx), Math.abs(dy))
          const x = cx + dx
          const y = cy + dy
          if (x >= 0 && x < size && y >= 0 && y < size) setFn(x, y, d !== 2 && d !== 4)
        }
      }
    }
    finder(3, 3)
    finder(size - 4, 3)
    finder(3, size - 4)
    const al = alignmentPositions(ver)
    const n = al.length
    for (let i = 0; i < n; i++) {
      for (let j = 0; j < n; j++) {
        if ((i === 0 && j === 0) || (i === 0 && j === n - 1) || (i === n - 1 && j === 0)) continue
        for (let dy = -2; dy <= 2; dy++) {
          for (let dx = -2; dx <= 2; dx++) {
            setFn(al[i] + dx, al[j] + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1)
          }
        }
      }
    }
    const drawFormat = (m) => {
      const data = (FORMAT_ECL[ecl] << 3) | m
      let rem = data
      for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537)
      const bits = ((data << 10) | rem) ^ 0x5412
      const bit = (i) => ((bits >>> i) & 1) !== 0
      for (let i = 0; i <= 5; i++) setFn(8, i, bit(i))
      setFn(8, 7, bit(6))
      setFn(8, 8, bit(7))
      setFn(7, 8, bit(8))
      for (let i = 9; i < 15; i++) setFn(14 - i, 8, bit(i))
      for (let i = 0; i < 8; i++) setFn(size - 1 - i, 8, bit(i))
      for (let i = 8; i < 15; i++) setFn(8, size - 15 + i, bit(i))
      setFn(8, size - 8, true)
    }
    drawFormat(0)
    if (ver >= 7) {
      let rem = ver
      for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25)
      const bits = (ver << 12) | rem
      for (let i = 0; i < 18; i++) {
        const dark = ((bits >>> i) & 1) !== 0
        const a = size - 11 + (i % 3)
        const b = Math.floor(i / 3)
        setFn(a, b, dark)
        setFn(b, a, dark)
      }
    }
    // Data in the zigzag order.
    const cw = interleave(encodeData(bytes, ver, ecl), ver, ecl)
    let k = 0
    for (let right = size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5
      for (let vert = 0; vert < size; vert++) {
        for (let j = 0; j < 2; j++) {
          const x = right - j
          const upward = ((right + 1) & 2) === 0
          const y = upward ? size - 1 - vert : vert
          if (!fn[y][x] && k < cw.length * 8) {
            mod[y][x] = ((cw[k >>> 3] >>> (7 - (k & 7))) & 1) !== 0
            k++
          }
        }
      }
    }
    const m = MASKS[mask]
    for (let y = 0; y < size; y++) {
      for (let x = 0; x < size; x++) if (!fn[y][x] && m(x, y)) mod[y][x] = !mod[y][x]
    }
    drawFormat(mask)
    return { size, mod }
  }

  function penalty(size, mod) {
    let p = 0
    // 1: runs of five or more of one colour in a row or column.
    for (let pass = 0; pass < 2; pass++) {
      for (let a = 0; a < size; a++) {
        let run = 1
        for (let b = 1; b < size; b++) {
          const cur = pass ? mod[b][a] : mod[a][b]
          const prev = pass ? mod[b - 1][a] : mod[a][b - 1]
          if (cur === prev) {
            run++
            if (run === 5) p += 3
            else if (run > 5) p += 1
          } else run = 1
        }
      }
    }
    // 2: 2x2 blocks of one colour.
    for (let y = 0; y < size - 1; y++) {
      for (let x = 0; x < size - 1; x++) {
        const c = mod[y][x]
        if (c === mod[y][x + 1] && c === mod[y + 1][x] && c === mod[y + 1][x + 1]) p += 3
      }
    }
    // 3: finder-like 1:1:3:1:1 patterns with four light modules on one side.
    const pat = [true, false, true, true, true, false, true]
    const at = (pass, a, b) => (b < 0 || b >= size ? false : pass ? mod[b][a] : mod[a][b])
    for (let pass = 0; pass < 2; pass++) {
      for (let a = 0; a < size; a++) {
        for (let b = 0; b + 7 <= size; b++) {
          let match = true
          for (let i = 0; i < 7 && match; i++) match = at(pass, a, b + i) === pat[i]
          if (!match) continue
          let before = true
          let after = true
          for (let i = 1; i <= 4; i++) {
            if (at(pass, a, b - i)) before = false
            if (at(pass, a, b + 6 + i)) after = false
          }
          if (before || after) p += 40
        }
      }
    }
    // 4: balance of dark and light.
    let dark = 0
    for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (mod[y][x]) dark++
    const total = size * size
    const k = Math.ceil(Math.abs(dark * 20 - total * 10) / total) - 1
    p += Math.max(0, k) * 10
    return p
  }

  function matrix(text, opts) {
    const bytes = utf8(String(text))
    const { ver, ecl } = chooseVersion(bytes.length)
    let best = null
    const masks = opts && Number.isInteger(opts.mask) ? [opts.mask] : [0, 1, 2, 3, 4, 5, 6, 7]
    for (const mask of masks) {
      const b = build(bytes, ver, ecl, mask)
      const score = penalty(b.size, b.mod)
      if (!best || score < best.score) best = { ...b, mask, score }
    }
    return {
      size: best.size,
      version: ver,
      ecl,
      mask: best.mask,
      rows: best.mod,
      dark: (x, y) => best.mod[y][x],
    }
  }

  function svg(text) {
    const m = matrix(text)
    const q = 4
    const n = m.size + q * 2
    let path = ''
    for (let y = 0; y < m.size; y++) {
      for (let x = 0; x < m.size; x++) if (m.dark(x, y)) path += `M${x + q} ${y + q}h1v1h-1z`
    }
    return (
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${n} ${n}" shape-rendering="crispEdges" role="img" aria-label="QR code of the ticket">` +
      `<rect width="${n}" height="${n}" fill="#fff"/><path d="${path}" fill="#000"/></svg>`
    )
  }

  const api = { matrix, svg }
  if (typeof module !== 'undefined' && module.exports) module.exports = api
  root.QR = api
})(typeof window !== 'undefined' ? window : globalThis)
