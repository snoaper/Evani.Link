//! The Mac's clipboard through arboard: text, pictures (as PNG) and file lists.
//! (Windows has its own, [`super::windows_clip`], since 0.6.5.) The change number
//! comes from the system (`NSPasteboard.changeCount`), so polling it costs nothing
//! and the content is read only after a real copy.

use std::sync::Mutex;

use super::*;

/// The real clipboard.
pub struct SystemClipboard {
    board: Mutex<Option<arboard::Clipboard>>,
}

impl Default for SystemClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemClipboard {
    pub fn new() -> SystemClipboard {
        SystemClipboard {
            board: Mutex::new(None),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut arboard::Clipboard) -> T) -> Option<T> {
        let mut b = self.board.lock().unwrap_or_else(|p| p.into_inner());
        if b.is_none() {
            *b = arboard::Clipboard::new().ok();
        }
        b.as_mut().map(f)
    }
}

fn change_count() -> u64 {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}
    // SAFETY: NSPasteboard.generalPasteboard and changeCount are plain getters.
    unsafe {
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if pb.is_null() {
            return 0;
        }
        let n: isize = msg_send![pb, changeCount];
        n as u64
    }
}

impl ClipboardStore for SystemClipboard {
    fn change_count(&self) -> u64 {
        change_count()
    }

    fn read(&self) -> ClipRead {
        let found = self
            .with(|b| {
                if let Ok(files) = b.get().file_list()
                    && !files.is_empty()
                {
                    return Some(ClipContent::Files(files));
                }
                if let Ok(img) = b.get_image() {
                    let (w, h) = (img.width as u32, img.height as u32);
                    if let Ok(png) = encode_png(w, h, &img.bytes) {
                        return Some(ClipContent::Png {
                            width: w,
                            height: h,
                            png,
                        });
                    }
                }
                match b.get_text() {
                    Ok(t) if !t.is_empty() => Some(ClipContent::Text(t)),
                    _ => None,
                }
            })
            .flatten();
        match found {
            Some(c) => ClipRead::Content(c),
            None => ClipRead::Nothing(None),
        }
    }

    fn write(&self, content: &ClipContent) -> Result<(), String> {
        self.with(|b| match content {
            ClipContent::Text(t) => b.set_text(t.clone()).map_err(|e| e.to_string()),
            ClipContent::Png { png, .. } => {
                let (w, h, rgba) = decode_png(png)?;
                b.set_image(arboard::ImageData {
                    width: w as usize,
                    height: h as usize,
                    bytes: rgba.into(),
                })
                .map_err(|e| e.to_string())
            }
            ClipContent::Files(paths) => b.set().file_list(paths).map_err(|e| e.to_string()),
            // Formatted text: its HTML with the plain text beside it (RTF is not
            // written through arboard).
            ClipContent::Rich { text, html, .. } => match html {
                Some(h) => b
                    .set_html(h.clone(), Some(text.clone()))
                    .map_err(|e| e.to_string()),
                None => b.set_text(text.clone()).map_err(|e| e.to_string()),
            },
        })
        .unwrap_or_else(|| Err("the clipboard can't be opened".into()))
    }
}
