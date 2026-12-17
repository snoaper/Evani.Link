//! Check 3: the pipe's security descriptor, read back with `GetSecurityInfo`,
//! grants access to the current user only; a pipe name taken first makes the
//! client refuse to talk to it and the server refuse to start. On macOS: the
//! folder is 0700, the socket and token 0600, and a socket squatter is refused.

use std::sync::Arc;

use link_api::*;

use crate::common::{settings_folder, start};

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check3_pipe_and_token_file_grant_only_the_current_user() {
    use link_api::sys::{current_user_sid, file_security, pipe_security};
    use tokio::net::windows::named_pipe::ClientOptions;

    let r = start(FakeCore::new()).await;
    let me = current_user_sid().unwrap();

    let raw = ClientOptions::new()
        .open(r.server.endpoint().address())
        .unwrap();
    let pipe = pipe_security(&raw).unwrap();
    drop(raw);
    eprintln!("check 3: pipe security read back: {pipe:?}");
    assert!(pipe.only_allows(&me), "pipe access list: {pipe:?}");
    assert!(pipe.protected, "the pipe's access list inherits nothing");
    assert_eq!(pipe.owner, me);

    for file in [
        r.server.endpoint().token_path(),
        r.server.endpoint().info_path(),
    ] {
        let sec = file_security(&file).unwrap();
        eprintln!("check 3: {} read back: {sec:?}", file.display());
        assert!(sec.only_allows(&me), "{}: {sec:?}", file.display());
        assert!(sec.protected, "{}", file.display());
    }
    r.client.status().await.unwrap();
    r.server.shutdown().await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check3_a_pipe_name_taken_first_is_refused_by_client_and_server() {
    use tokio::net::windows::named_pipe::ServerOptions;

    let dir = settings_folder();
    let endpoint = Endpoint::for_settings_dir(dir.path()).unwrap();
    // The squatter takes the name first, with Windows' default security.
    let _squatter = ServerOptions::new()
        .first_pipe_instance(true)
        .create(endpoint.address())
        .unwrap();
    // It even plants a token file, so only the server check can save us.
    link_api::token::load_or_create(dir.path()).unwrap();

    // The client expects the agent program; this test program isn't it.
    let client = Client::new(dir.path()).unwrap();
    let e = client.status().await.unwrap_err();
    assert_eq!(e.code(), "not_our_agent", "{e}");
    eprintln!("check 3: client refused the squatter: {e}");
    assert!(e.to_string().contains("nothing was sent"), "{e}");

    // The server refuses to start, with a plain message.
    let err = ApiServer::start(ServerConfig::new(dir.path()), Arc::new(FakeCore::new()))
        .await
        .err()
        .expect("the server must not start on a name someone else holds");
    eprintln!("check 3: server refused to start: {err}");
    assert!(matches!(err, ServerError::AlreadyInUse { .. }), "{err:?}");
    assert!(err.to_string().contains("another program already holds it"));
}

/// A squatter in another process (PowerShell) holds the pipe; a client that
/// expects this process as the server refuses it (the PID rule).
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check3_a_squatter_in_another_process_is_refused() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let dir = settings_folder();
    let endpoint = Endpoint::for_settings_dir(dir.path()).unwrap();
    link_api::token::load_or_create(dir.path()).unwrap();
    let short = endpoint
        .address()
        .strip_prefix(r"\\.\pipe\")
        .unwrap()
        .to_string();
    let script = format!(
        "$p = New-Object System.IO.Pipes.NamedPipeServerStream('{short}', \
         [System.IO.Pipes.PipeDirection]::InOut, 4); \
         [Console]::Out.WriteLine('READY'); [Console]::Out.Flush(); \
         $p.WaitForConnection(); Start-Sleep -Seconds 30"
    );
    let mut child = tokio::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("powershell starts");
    let squatter_pid = child.id().unwrap_or(0);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(std::time::Duration::from_secs(30), lines.next_line())
        .await
        .expect("PowerShell made the pipe in time")
        .unwrap();
    assert_eq!(ready.as_deref(), Some("READY"));

    let client = Client::new(dir.path())
        .unwrap()
        .expect(ExpectedServer::Process(std::process::id()));
    let e = client.status().await.unwrap_err();
    eprintln!("check 3: client refused squatter process {squatter_pid}: {e}");
    assert_eq!(e.code(), "not_our_agent");
    assert!(
        e.to_string().contains(&format!("process {squatter_pid}")),
        "{e}"
    );

    // Stop only the process this test started.
    let _ = child.kill().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check3_socket_folder_socket_and_token_are_user_only() {
    use link_api::sys::{RUN_DIR, mode_of};

    let r = start(FakeCore::new()).await;
    let run = r.dir.path().join(RUN_DIR);
    assert_eq!(mode_of(&run).unwrap(), 0o700);
    assert_eq!(
        mode_of(std::path::Path::new(r.server.endpoint().address())).unwrap(),
        0o600
    );
    assert_eq!(mode_of(&r.server.endpoint().token_path()).unwrap(), 0o600);
    r.client.status().await.unwrap();
    r.server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check3_a_socket_taken_first_is_refused_by_client_and_server() {
    let dir = settings_folder();
    let endpoint = Endpoint::for_settings_dir(dir.path()).unwrap();
    std::fs::create_dir_all(dir.path().join(link_api::sys::RUN_DIR)).unwrap();
    let _squatter = std::os::unix::net::UnixListener::bind(endpoint.address()).unwrap();
    link_api::token::load_or_create(dir.path()).unwrap();

    let e = Client::new(dir.path()).unwrap().status().await.unwrap_err();
    assert_eq!(e.code(), "not_our_agent", "{e}");
    let err = ApiServer::start(ServerConfig::new(dir.path()), Arc::new(FakeCore::new()))
        .await
        .err()
        .expect("the server must not start on a live socket");
    assert!(matches!(err, ServerError::AlreadyInUse { .. }), "{err:?}");
}
