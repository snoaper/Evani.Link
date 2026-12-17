//! Check 4: while the server runs (with a request served and an events stream
//! open), the system shows no TCP listening socket for this process.

use link_api::*;

use crate::common::start;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check4_no_tcp_listening_socket_for_this_process() {
    let r = start(FakeCore::demo()).await;
    r.client.status().await.unwrap();
    let mut ev = r.client.events().await.unwrap();
    assert!(matches!(ev.next().await, Some(Ok(Event::Connected { .. }))));
    let pid = std::process::id().to_string();

    #[cfg(windows)]
    {
        let mut all_listening = 0;
        let mut ours = Vec::new();
        for proto in ["TCP", "TCPv6"] {
            let out = tokio::process::Command::new("netstat")
                .args(["-ano", "-p", proto])
                .output()
                .await
                .expect("netstat runs");
            assert!(out.status.success(), "netstat -ano -p {proto} failed");
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                // Proto, Local Address, Foreign Address, State, PID
                if cols.len() == 5 && cols[0].starts_with("TCP") {
                    // "LISTENING", or (on a translated Windows) the state a
                    // listener has: no remote end, "0.0.0.0:0" or "[::]:0".
                    let listening =
                        cols[3] == "LISTENING" || (cols[2] == "0.0.0.0:0" || cols[2] == "[::]:0");
                    if listening {
                        all_listening += 1;
                        if cols[4] == pid {
                            ours.push(line.to_string());
                        }
                    }
                }
            }
        }
        eprintln!(
            "check 4: netstat -ano -p TCP/TCPv6: {all_listening} listening sockets on this PC, \
             {} for this process (PID {pid})",
            ours.len()
        );
        assert!(all_listening > 0, "netstat output wasn't understood");
        assert!(ours.is_empty(), "this process listens on TCP: {ours:?}");
    }

    #[cfg(target_os = "macos")]
    {
        // lsof exits 1 when nothing matches: no TCP listener for this PID.
        let out = tokio::process::Command::new("lsof")
            .args(["-nP", "-a", "-p", &pid, "-iTCP", "-sTCP:LISTEN"])
            .output()
            .await
            .expect("lsof runs");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.lines().any(|l| l.contains("LISTEN")),
            "this process listens on TCP: {text}"
        );
    }

    drop(ev);
    r.server.shutdown().await;
}
