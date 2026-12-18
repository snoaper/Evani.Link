// Both the Screens tab and the full-screen window draw one format at a time.
// A new format retires the old painter. Delayed decoder callbacks can then only
// release their frames. Keep the last good picture until its successor is ready.
'use strict'

class ScreenPainter {
  constructor(canvas, format, painted) {
    this.canvas = canvas
    this.ctx = canvas.getContext('2d')
    this.width = format.width
    this.height = format.height
    this.painted = painted
    this.closed = false
    this.busy = false
    this.next = null
  }

  close() {
    this.closed = true
    this.next = null
  }

  draw(frame) {
    try {
      if (this.closed) return
      // Even assigning the same width clears a canvas. Resize and paint in
      // the same JS task so the compositor never sees an empty picture.
      const canvas = this.canvas
      if (canvas.width !== this.width) canvas.width = this.width
      if (canvas.height !== this.height) canvas.height = this.height
      this.ctx.drawImage(frame, 0, 0, this.width, this.height)
      this.painted()
    } finally {
      frame.close()
    }
  }

  async jpeg(data) {
    if (this.closed) return
    // At most one decode and the newest waiting JPEG. Parallel decodes can
    // finish out of order, making the picture jump backwards.
    this.next = new Blob([data], { type: 'image/jpeg' })
    if (this.busy) return
    this.busy = true
    try {
      while (this.next && !this.closed) {
        const image = this.next
        this.next = null
        try {
          this.draw(await createImageBitmap(image))
        } catch (_) {
          // A single bad JPEG does not affect the following pictures.
        }
      }
    } finally {
      this.busy = false
    }
  }
}

function releaseScreenWatch(token) {
  if (token == null) return
  if (TAURI) TAURI.core.invoke('screen_unwatch', { watch: token }).catch(() => {})
  else if (token.abort) token.abort()
}
