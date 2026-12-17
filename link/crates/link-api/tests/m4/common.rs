use std::path::PathBuf;
use std::sync::Arc;

use link_api::{ApiServer, Client, ExpectedServer, FakeCore, ServerConfig, ServerHandle};

/// `.evani/tmp/link-api` in the project, or `$EVANI_LINK_TEST_DIR`.
pub fn test_root() -> PathBuf {
    let root = std::env::var_os("EVANI_LINK_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-api")
        });
    std::fs::create_dir_all(&root).expect("test folder");
    root
}

/// A fresh settings folder, deleted on drop.
pub fn settings_folder() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("m4-")
        .tempdir_in(test_root())
        .expect("temp settings folder")
}

pub struct Running {
    pub dir: tempfile::TempDir,
    pub core: Arc<FakeCore>,
    pub server: ServerHandle,
    /// A client that accepts this test process as the server.
    pub client: Client,
}

pub async fn start_with(core: FakeCore, config: impl FnOnce(&mut ServerConfig)) -> Running {
    let dir = settings_folder();
    let core = Arc::new(core);
    let mut cfg = ServerConfig::new(dir.path());
    config(&mut cfg);
    let server = ApiServer::start(cfg, core.clone())
        .await
        .expect("API server starts");
    let client = Client::new(dir.path())
        .expect("client")
        .expect(ExpectedServer::Process(std::process::id()));
    Running {
        dir,
        core,
        server,
        client,
    }
}

pub async fn start(core: FakeCore) -> Running {
    start_with(core, |_| {}).await
}
