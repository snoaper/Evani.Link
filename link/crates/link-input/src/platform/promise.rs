//! Materialize one Finder promise in a private sibling, then publish it
//! without overwriting an existing file. Only a drop triggers a request.
use crate::drag::{self, DropStart};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(super) fn write_root(s: &DropStart, index: usize, dest: &Path) -> Result<(), String> {
    let list = &s.list;
    drag::check_list(list)?;
    let root = list
        .items
        .get(index)
        .filter(|i| i.path.len() == 1)
        .ok_or("Missing promised item.")?;
    let parent = dest.parent().ok_or("Missing destination.")?;
    if dest.try_exists().map_err(|e| e.to_string())? {
        return Err("An item with that name already exists.".into());
    }
    let tmp = parent.join(format!(".evani-{:032x}", {
        let mut b = [0; 16];
        getrandom::fill(&mut b).map_err(|e| e.to_string())?;
        u128::from_le_bytes(b)
    }));
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&tmp).map_err(|e| e.to_string())?;
    let stage = tmp.join("item");
    let result = (|| -> Result<(), String> {
        let mut buf = vec![0u8; 128 * 1024];
        for (i, item) in list.items.iter().enumerate() {
            if item.path[0] != root.path[0] {
                continue;
            }
            if s.token.cancelled() {
                return Err("Cancelled.".into());
            }
            let mut path = stage.clone();
            path.extend(&item.path[1..]);
            if item.folder {
                fs::create_dir(&path).map_err(|e| e.to_string())?;
                continue;
            }
            let mut output = fs::File::create_new(&path).map_err(|e| e.to_string())?;
            let pipe = (s.open)(i as u32, 0);
            let mut remaining = item.bytes;
            loop {
                let read = pipe
                    .read(&mut buf, drag::READ_IDLE)
                    .map_err(|e| e.to_string())?;
                if read == 0 {
                    break;
                }
                remaining = remaining
                    .checked_sub(read as u64)
                    .ok_or("The file grew during the drag.")?;
                output.write_all(&buf[..read]).map_err(|e| e.to_string())?;
            }
            if remaining != 0 {
                return Err("Incomplete transfer.".into());
            }
            output.flush().map_err(|e| e.to_string())?;
        }
        if s.token.cancelled() {
            return Err("Cancelled.".into());
        }
        publish(&stage, dest).map_err(|e| e.to_string())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result
}

#[cfg(target_os = "macos")]
fn publish(from: &Path, to: &Path) -> io::Result<()> {
    use std::{
        ffi::{CString, c_char},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> i32;
    }
    let a = CString::new(from.as_os_str().as_bytes())?;
    let b = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are live C strings. RENAME_EXCL fails on a collision.
    if unsafe { renamex_np(a.as_ptr(), b.as_ptr(), 4) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(test, not(target_os = "macos")))]
fn publish(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[test]
fn promised_tree_is_complete_or_absent_and_never_replaces() {
    use std::sync::Arc;
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("folder");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("item"), b"abc").unwrap();
    let (list, _) = drag::build_list(1, &[src]).unwrap();
    let target = temp.path().join("copy");
    let mut drop = DropStart {
        list,
        open: Arc::new(|_, _| {
            let p = drag::Pipe::new(3, 10);
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            rt.block_on(p.push(b"abc")).unwrap();
            p.finish(Ok(()));
            p
        }),
        events: Arc::new(|_| {}),
        token: drag::DragToken::new(),
        downloads: None,
    };
    write_root(&drop, 0, &target).unwrap();
    assert_eq!(fs::read(target.join("item")).unwrap(), b"abc");
    assert!(write_root(&drop, 0, &target).is_err());
    let partial = temp.path().join("partial");
    drop.open = Arc::new(|_, _| {
        let p = drag::Pipe::new(3, 10);
        p.finish(Err("offline".into()));
        p
    });
    assert!(write_root(&drop, 0, &partial).is_err());
    assert!(!partial.exists());
    assert_eq!(temp.path().read_dir().unwrap().count(), 2);
    drop.list.items[1].path[1] = "..".into();
    assert!(write_root(&drop, 0, &partial).is_err());
}
