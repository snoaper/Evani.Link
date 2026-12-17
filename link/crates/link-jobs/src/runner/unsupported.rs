//! Systems with neither Windows nor Unix process control: jobs cannot run here.

use std::io;
use std::path::Path;
use std::time::Duration;

use super::{SpawnError, SpawnRequest, Spawned, TreeSignals};

pub fn prepare_writable_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub struct Tree;

pub fn spawn(_req: &SpawnRequest<'_>) -> Result<Spawned, SpawnError> {
    Err(SpawnError::new(
        "start a job",
        io::Error::new(io::ErrorKind::Unsupported, "this system can't run jobs"),
    ))
}

impl Tree {
    pub fn root_pid(&self) -> u32 {
        0
    }
    pub fn poll(&mut self, wait: Duration) -> TreeSignals {
        std::thread::sleep(wait);
        TreeSignals::default()
    }
    pub fn root_exit(&mut self) -> Option<i32> {
        Some(-1)
    }
    pub fn process_ids(&mut self) -> Vec<u32> {
        Vec::new()
    }
    pub fn alive_count(&mut self) -> usize {
        0
    }
    pub fn settled(&mut self) -> bool {
        true
    }
    pub fn memory_bytes(&mut self) -> Option<u64> {
        None
    }
    pub fn suspend(&mut self) -> io::Result<()> {
        Ok(())
    }
    pub fn resume(&mut self) -> io::Result<()> {
        Ok(())
    }
    pub fn kill(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn process_alive(_pid: u32) -> bool {
    false
}
