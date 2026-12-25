use hajimi_ipc::*;

fn win(s: &str) -> WirePath {
    WirePath::Windows(s.encode_utf16().collect())
}

fn apply(paths: Vec<WirePath>) -> Request {
    Request::RunPaths {
        config: win(r"C:\设置\profile.json"),
        profile_id: "inbox".into(),
        paths,
    }
}

fn frame(body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32).to_le_bytes()[..], body].concat()
}

#[test]
fn vault_delegation_keeps_run_validation_and_cannot_decode_as_legacy_apply() -> Result<(), Error> {
    let request = |paths| Request::RunVaultPaths {
        config: win(r"C:\data\profile.json"),
        profile_id: "docs".into(),
        paths,
    };
    let req = request(vec![win(r"C:\in.txt")]);
    let bytes = req.encode()?;
    assert_eq!(Request::read_from(&bytes[..])?, req);
    assert!(String::from_utf8_lossy(&bytes[4..]).contains("RunVaultPaths"));
    assert!(Response::RunPaths {
        outcomes: vec![Outcome::Failed]
    }
    .matches_request(&req));
    assert!(!Response::RunPaths {
        outcomes: vec![Outcome::Failed; 2]
    }
    .matches_request(&req));
    assert_eq!(request(vec![]).encode(), Err(Error::Malformed));
    assert_eq!(
        request(vec![win("relative")]).encode(),
        Err(Error::Malformed)
    );
    Ok(())
}

#[test]
fn uncertain_item_is_distinct_from_failure() -> Result<(), Error> {
    let bytes = frame(br#"{"type":"RunPaths","outcomes":["Failed","Uncertain"]}"#);
    assert_eq!(Response::read_from(&bytes[..])?.encode()?, bytes);
    Ok(())
}

#[test]
fn little_endian_length_counts_utf8_bytes_and_consumes_one_frame() -> Result<(), Error> {
    let mut stream = Vec::new();
    let requests = [
        Request::Ping {},
        Request::RunPaths {
            config: WirePath::Unix(b"/config".to_vec()),
            profile_id: "配置".into(),
            paths: vec![WirePath::Unix(vec![47, 255])],
        },
        Request::GetStatus {},
        Request::ReloadConfig {},
        apply(vec![
            win(r"C:\目录 a"),
            win(r"\\host\share\目录\b.txt"),
            win(r"\\?\C:\长目录\输入"),
            win(r"\\?\UNC\host\share\目录"),
            WirePath::Windows(vec![67, 58, 92, 0xd800]),
        ]),
    ];
    for req in &requests {
        let encoded = req.encode()?;
        assert_eq!(encoded[..4], ((encoded.len() - 4) as u32).to_le_bytes());
        stream.extend(encoded);
    }
    let mut input = stream.as_slice();
    for req in requests {
        assert_eq!(Request::read_from(&mut input)?, req);
    }
    assert!(input.is_empty());
    for reply in [
        Response::Pong {},
        Response::Status { pending_review: 42 },
        Response::Reloaded {},
        Response::RunPaths {
            outcomes: vec![
                Outcome::Applied { run_id: 3 },
                Outcome::NeedsReview,
                Outcome::Failed,
            ],
        },
        Response::Rejected {
            reason: Rejection::ProfileMismatch,
        },
    ] {
        let encoded = reply.encode()?;
        assert_eq!(encoded[..4], ((encoded.len() - 4) as u32).to_le_bytes());
        assert_eq!(Response::read_from(encoded.as_slice())?, reply);
    }
    Ok(())
}

#[test]
fn both_directions_check_size_before_body_and_reject_truncation_and_garbage() {
    for len in [0u32, 1_048_577, u32::MAX] {
        let header = len.to_le_bytes();
        assert_eq!(Request::read_from(&header[..]), Err(Error::InvalidLength));
        assert_eq!(Response::read_from(&header[..]), Err(Error::InvalidLength));
    }
    for bytes in [vec![], vec![1, 0, 0], vec![2, 0, 0, 0, b'{']] {
        assert_eq!(Request::read_from(bytes.as_slice()), Err(Error::Truncated));
        assert_eq!(Response::read_from(bytes.as_slice()), Err(Error::Truncated));
    }
    for body in [
        &b"{"[..],
        &[0xff],
        br#"{"type":"Unknown"}"#,
        br#"{"type":0}"#,
        br#"{"type":"Ping","plan":{}}"#,
        br#"{"type":"Ping"}{}"#,
        br#"{"type":"Pong","approved":true}"#,
        br#"{"type":"Ping","type":"Ping"}"#,
    ] {
        assert_eq!(
            Request::read_from(frame(body).as_slice()),
            Err(Error::Malformed)
        );
        assert_eq!(
            Response::read_from(frame(body).as_slice()),
            Err(Error::Malformed)
        );
    }
}

#[test]
fn every_ipc_error_and_rejection_is_translated() -> Result<(), serde_json::Error> {
    for catalog in [
        include_str!("../../../locales/en-US.json"),
        include_str!("../../../locales/zh-CN.json"),
    ] {
        let map: serde_json::Value = serde_json::from_str(catalog)?;
        let errors = [
            Error::InvalidLength,
            Error::Truncated,
            Error::Malformed,
            Error::Busy,
            Error::ServerUnavailable,
            Error::OutcomeUnknown,
            Error::Transport,
            Error::Denied,
        ];
        let rejections = [
            Rejection::ProfileMismatch,
            Rejection::Busy,
            Rejection::Denied,
        ];
        for key in errors
            .into_iter()
            .map(Error::key)
            .chain(rejections.into_iter().map(Rejection::key))
        {
            let value = key.split('.').fold(&map, |node, key| &node[key]);
            assert!(
                value.as_str().is_some_and(|s| !s.trim().is_empty()),
                "{key}"
            );
        }
    }
    Ok(())
}

#[test]
fn exact_cap_is_accepted_and_oversize_is_never_sent() -> Result<(), Error> {
    let mut req = apply(vec![win(r"C:\a")]);
    let extra = 1_048_576 + 4 - req.encode()?.len();
    if let Request::RunPaths { profile_id, .. } = &mut req {
        profile_id.push_str(&"x".repeat(extra));
    }
    let encoded = req.encode()?;
    assert_eq!(encoded.len(), 1_048_580);
    assert_eq!(Request::read_from(encoded.as_slice())?, req);
    if let Request::RunPaths { profile_id, .. } = &mut req {
        profile_id.push('x');
    }
    assert_eq!(req.encode(), Err(Error::InvalidLength));
    let huge = Response::RunPaths {
        outcomes: vec![Outcome::Failed; MAX_RUN_PATHS + 1],
    };
    assert_eq!(huge.encode(), Err(Error::Malformed));
    Ok(())
}

// P1-03: RunPaths and DropPaths both enforce MAX_RUN_PATHS / MAX_DROP_PATHS (2048) on encode AND decode.
#[test]
fn run_paths_and_drop_paths_enforce_2048_path_cap_before_handler() -> Result<(), Error> {
    assert_eq!(MAX_RUN_PATHS, 2048);
    assert_eq!(MAX_DROP_PATHS, 2048);

    // Exactly 2048 paths encodes & decodes cleanly.
    let at_limit = apply(vec![win(r"C:\a"); MAX_RUN_PATHS]);
    let encoded = at_limit.encode()?;
    assert_eq!(Request::read_from(encoded.as_slice())?, at_limit);

    // 2049 paths rejected by client encode().
    let over_limit = apply(vec![win(r"C:\a"); MAX_RUN_PATHS + 1]);
    assert_eq!(over_limit.encode(), Err(Error::Malformed));

    // Hand-crafted raw wire frame with 2049 paths rejected by server read_from().
    let raw_json = serde_json::to_vec(&over_limit).unwrap_or_else(|e| panic!("{e}"));
    assert!(raw_json.len() <= MAX_BODY_BYTES);
    let raw_frame = frame(&raw_json);
    assert_eq!(
        Request::read_from(raw_frame.as_slice()),
        Err(Error::Malformed)
    );
    Ok(())
}

#[test]
fn apply_requires_selection_and_absolute_inputs_and_never_accepts_client_authority() {
    let valid = serde_json::json!({"type":"RunPaths","config":{"Windows":[67,58,92,97]},"profile_id":"inbox","paths":[{"Windows":[67,58,92,98]}]});
    let decode = |value: &serde_json::Value| {
        Request::read_from(frame(value.to_string().as_bytes()).as_slice())
    };
    assert!(decode(&valid).is_ok());
    for (name, value) in [
        ("plan", serde_json::json!({})),
        ("approve_high_risk", true.into()),
        ("apply", false.into()),
        ("profile_id", " ".into()),
        ("config", serde_json::json!({"Windows":[97]})),
        ("paths", serde_json::json!([])),
        ("paths", serde_json::json!([{"Windows":[97]}])),
    ] {
        let mut request = valid.clone();
        request[name] = value;
        assert_eq!(decode(&request), Err(Error::Malformed), "{name}");
    }
    for input in [
        "",
        "relative",
        r"\root",
        r"C:relative",
        r"\\server",
        "C:\\a\0b",
    ] {
        assert_eq!(apply(vec![win(input)]).encode(), Err(Error::Malformed));
    }
}

#[test]
fn drop_paths_validates_non_empty_bounded_absolute_paths_and_roundtrips() -> Result<(), Error> {
    let req = Request::DropPaths {
        paths: vec![win(r"C:\Inbox\a.txt"), win(r"D:\Photos\b.jpg")],
    };
    let encoded = req.encode()?;
    assert_eq!(Request::read_from(encoded.as_slice())?, req);

    let reply = Response::DropAccepted { preview: true };
    assert!(reply.matches_request(&req));
    assert!(!reply.matches_request(&Request::Ping {}));
    assert_eq!(Response::read_from(reply.encode()?.as_slice())?, reply);

    // Reject empty, relative, mixed-OS, and oversized batches.
    assert_eq!(
        Request::DropPaths { paths: vec![] }.encode(),
        Err(Error::Malformed)
    );
    assert_eq!(
        Request::DropPaths {
            paths: vec![win("relative\\file.txt")]
        }
        .encode(),
        Err(Error::Malformed)
    );
    assert_eq!(
        Request::DropPaths {
            paths: vec![win(r"C:\a.txt"), WirePath::Unix(b"/tmp/a.txt".to_vec())]
        }
        .encode(),
        Err(Error::Malformed)
    );
    assert_eq!(
        Request::DropPaths {
            paths: vec![win(r"C:\a"); hajimi_ipc::MAX_DROP_PATHS + 1]
        }
        .encode(),
        Err(Error::Malformed)
    );
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use hajimi_ipc::windows_pipe::Pipe;
    use std::{
        fs::OpenOptions,
        io::Write,
        os::windows::ffi::OsStringExt,
        path::PathBuf,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        },
        thread,
        time::{Duration, Instant},
    };

    const LIMIT: Duration = Duration::from_secs(3);
    const SHORT: Duration = Duration::from_millis(150);

    fn endpoint(label: &str) -> Pipe {
        Pipe::named(&format!("hajimi-ipc-test-{}-{label}", std::process::id()))
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn raw(pipe: &Pipe) -> std::io::Result<std::fs::File> {
        OpenOptions::new().read(true).write(true).open(pipe.name())
    }

    #[test]
    fn missing_is_fast_and_only_local_names_are_valid() {
        for name in [r"\\remote\pipe\x", "", "a\0b", "a/b"] {
            assert!(Pipe::named(name).is_err());
        }
        let pipe = endpoint("missing");
        assert_eq!(
            pipe.call(&apply(vec![win("relative")]), LIMIT),
            Err(Error::Malformed)
        );
        let start = Instant::now();
        assert_eq!(
            pipe.call(&apply(vec![win(r"C:\file")]), LIMIT),
            Err(Error::ServerUnavailable)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn larger_than_pipe_buffers_round_trips_and_drop_releases_endpoint() -> Result<(), Error> {
        let pipe = endpoint("large");
        let server = pipe.serve(LIMIT, |req| match req {
            Request::RunPaths { paths, .. } => Response::RunPaths {
                outcomes: vec![Outcome::NeedsReview; paths.len()],
            },
            _ => Response::Pong {},
        })?;
        // 1000 longer paths exceeds the 16 KiB pipe buffer (~140 KiB) while staying <= MAX_RUN_PATHS.
        let request = apply(vec![
            win(r"C:\目录\subdirectory\payload_entry_name.txt");
            1000
        ]);
        assert!(request.encode()?.len() > 32_768);
        assert_eq!(
            pipe.call(&request, LIMIT)?,
            Response::RunPaths {
                outcomes: vec![Outcome::NeedsReview; 1000]
            }
        );
        drop(server);
        let _restarted = pipe.serve(LIMIT, |_| Response::Status { pending_review: 7 })?;
        assert_eq!(
            pipe.call(&Request::GetStatus {}, LIMIT)?,
            Response::Status { pending_review: 7 }
        );
        Ok(())
    }

    #[test]
    fn simultaneous_clients_and_non_unicode_apply_reach_the_handler_intact() -> Result<(), Error> {
        let pipe = endpoint("concurrent");
        let path = PathBuf::from(std::ffi::OsString::from_wide(&[
            67, 58, 92, 0xdfff, 32, 0x6587,
        ]));
        let request = apply(vec![WirePath::from_path(&path), win(r"C:\目录 with space")]);
        let (tx, rx) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = std::sync::Mutex::new(wait);
        let server = pipe.serve(LIMIT, move |req| match req {
            Request::RunPaths {
                paths,
                config,
                profile_id,
            } => {
                let _ = tx.send((paths, config, profile_id));
                if let Ok(lock) = wait.lock() {
                    let _ = lock.recv_timeout(LIMIT);
                }
                Response::RunPaths {
                    outcomes: vec![Outcome::Applied { run_id: 7 }, Outcome::NeedsReview],
                }
            }
            Request::Ping {} => Response::Pong {},
            _ => Response::Rejected {
                reason: Rejection::Busy,
            },
        })?;
        assert!(pipe.serve(LIMIT, |_| Response::Pong {}).is_err());
        thread::scope(|scope| {
            let pending = scope.spawn(|| pipe.call(&request, LIMIT));
            let (paths, config, id) = rx.recv_timeout(LIMIT).unwrap_or_else(|e| panic!("{e:?}"));
            assert_eq!(paths[0].to_path()?, path);
            assert_eq!(paths[1], win(r"C:\目录 with space"));
            assert_eq!(config, win(r"C:\设置\profile.json"));
            assert_eq!(id, "inbox");
            let clients: Vec<_> = (0..12)
                .map(|_| scope.spawn(|| pipe.call(&Request::Ping {}, LIMIT)))
                .collect();
            for client in clients {
                assert_eq!(client.join().ok(), Some(Ok(Response::Pong {})));
            }
            assert_eq!(
                pipe.call(&Request::ReloadConfig {}, LIMIT)?,
                Response::Rejected {
                    reason: Rejection::Busy
                }
            );
            assert!(release.send(()).is_ok());
            assert_eq!(
                pending.join().ok(),
                Some(Ok(Response::RunPaths {
                    outcomes: vec![Outcome::Applied { run_id: 7 }, Outcome::NeedsReview]
                }))
            );
            Ok(())
        })?;
        server.shutdown()?;
        assert_eq!(
            pipe.call(&Request::Ping {}, LIMIT),
            Err(Error::ServerUnavailable)
        );
        Ok(())
    }

    #[test]
    fn busy_and_stalled_connections_cannot_trigger_fallback_or_block_shutdown(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pipe = endpoint("busy");
        let server = pipe.serve(Duration::from_secs(30), |_| Response::Pong {})?;
        let _stalled = (0..4)
            .map(|_| raw(&pipe))
            .collect::<std::io::Result<Vec<_>>>()?;
        let start = Instant::now();
        assert_eq!(pipe.call(&Request::Ping {}, SHORT), Err(Error::Busy));
        server.shutdown()?;
        assert!(start.elapsed() < LIMIT);
        Ok(())
    }

    #[test]
    fn malformed_and_idle_clients_do_not_dispatch_or_exhaust_instances(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pipe = endpoint("invalid");
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let _server = pipe.serve(SHORT, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Response::Pong {}
        })?;
        let mut peers = (0..4)
            .map(|_| raw(&pipe))
            .collect::<std::io::Result<Vec<_>>>()?;
        peers[0].write_all(&u32::MAX.to_le_bytes())?;
        peers[1].write_all(&frame(b"invalid"))?;
        peers[2].write_all(&[1, 0])?;
        thread::sleep(SHORT * 3);
        for peer in peers.iter_mut() {
            assert!(peer.write_all(&[1]).is_err());
        }
        assert_eq!(pipe.call(&Request::Ping {}, LIMIT)?, Response::Pong {});
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn timed_out_or_mismatched_apply_is_uncertain_and_sent_once() -> Result<(), Error> {
        let pipe = endpoint("unknown");
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let server = pipe.serve(LIMIT, move |_| match count.fetch_add(1, Ordering::SeqCst) {
            0 => {
                thread::sleep(SHORT * 3);
                Response::Rejected {
                    reason: Rejection::Busy,
                }
            }
            1 => Response::Pong {},
            // The server cannot encode this reply and closes without a frame.
            2 => Response::RunPaths { outcomes: vec![] },
            _ => Response::RunPaths {
                outcomes: vec![Outcome::Failed, Outcome::NeedsReview],
            },
        })?;
        for timeout in [SHORT, LIMIT, LIMIT, LIMIT] {
            assert_eq!(
                pipe.call(&apply(vec![win(r"C:\a")]), timeout),
                Err(Error::OutcomeUnknown)
            );
        }
        server.shutdown()?;
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        Ok(())
    }

    // P1-03: Raw wire RunPaths with 2049 paths is rejected before the server handler runs.
    #[test]
    fn oversized_run_paths_frame_is_rejected_before_server_handler(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pipe = endpoint("oversize-run");
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let server = pipe.serve(LIMIT, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Response::Pong {}
        })?;
        let bad = apply(vec![win(r"C:\a"); MAX_RUN_PATHS + 1]);
        let wire = frame(&serde_json::to_vec(&bad)?);
        let mut peer = raw(&pipe)?;
        peer.write_all(&wire)?;
        drop(peer);
        // Subsequent valid request succeeds and proves the bad request never invoked handler.
        assert_eq!(pipe.call(&Request::Ping {}, LIMIT)?, Response::Pong {});
        server.shutdown()?;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    // P1-03: Split connect/execution timeouts allow long handler execution even with short connect timeout.
    #[test]
    fn call_with_timeouts_splits_connect_and_execution_deadlines() -> Result<(), Error> {
        let pipe = endpoint("split-timeout");
        let server = pipe.serve(LIMIT, |_| {
            thread::sleep(Duration::from_millis(300));
            Response::Pong {}
        })?;
        let reply = pipe.call_with_timeouts(
            &Request::Ping {},
            Duration::from_millis(150),
            Duration::from_secs(2),
        )?;
        assert_eq!(reply, Response::Pong {});
        server.shutdown()?;
        Ok(())
    }

    // P1-03: Four slow clients that hold their pipe handle open after receiving a reply cannot
    // starve the 4-worker pool for the full server timeout (30s).
    #[test]
    fn post_reply_slow_clients_cannot_starve_worker_pool() -> Result<(), Box<dyn std::error::Error>>
    {
        let pipe = endpoint("post-reply-grace");
        let server = pipe.serve(Duration::from_secs(30), |_| Response::Pong {})?;
        let ping_frame = Request::Ping {}.encode()?;
        // Hold 4 clients open WITHOUT reading the reply or closing handles.
        let mut stuck = Vec::new();
        for _ in 0..4 {
            let mut peer = raw(&pipe)?;
            peer.write_all(&ping_frame)?;
            stuck.push(peer);
        }
        // A 5th honest client must be served well under 1s (NOT blocked for 30s).
        let start = Instant::now();
        assert_eq!(pipe.call(&Request::Ping {}, LIMIT)?, Response::Pong {});
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "5th client waited {:?}, worker pool was starved by post-reply slow clients",
            start.elapsed()
        );
        drop(stuck);
        server.shutdown()?;
        Ok(())
    }
}
