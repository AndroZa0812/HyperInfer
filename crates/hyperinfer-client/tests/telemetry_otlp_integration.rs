//! Integration test: verify OTLP span export works from a plain OS thread
//! (no caller Tokio runtime) by running a mock HTTP collector and asserting
//! the captured request contains the expected attributes and auth header.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug)]
struct CapturedRequest {
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn run_mock_collector(
    listener: TcpListener,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(_) => break,
            };
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let mut stream = stream;

            // Read until we find the header/body boundary (\r\n\r\n)
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }

            // Find the header/body boundary directly on raw bytes
            let boundary = raw.windows(4).position(|w| w == b"\r\n\r\n");
            let (header_bytes, body_so_far) = match boundary {
                Some(idx) => (&raw[..idx], raw[idx + 4..].to_vec()),
                None => (raw.as_slice(), Vec::new()),
            };

            let header_str = String::from_utf8_lossy(header_bytes);
            let lines: Vec<&str> = header_str.lines().collect();
            let path = lines
                .first()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .to_string();
            let mut headers = Vec::new();
            for line in lines.iter().skip(1) {
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }

            let content_length = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.parse::<usize>().ok())
                .unwrap_or(0);

            // body_so_far may already contain some or all of the body
            let mut body = body_so_far;
            let remaining = content_length.saturating_sub(body.len());
            if remaining > 0 {
                let mut rest = vec![0u8; remaining];
                let mut read = 0;
                while read < remaining {
                    match stream.read(&mut rest[read..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => read += n,
                    }
                }
                body.extend_from_slice(&rest[..read]);
            }

            captured.lock().unwrap().push(CapturedRequest {
                path,
                headers,
                body,
            });

            let response = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    })
}

#[test]
fn otlp_export_from_plain_thread() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let handle = run_mock_collector(listener, captured.clone(), stop.clone());

    let endpoint = format!("http://127.0.0.1:{port}");
    hyperinfer_client::init_langfuse_telemetry("pk-lf-int-test", "sk-lf-int-test", Some(&endpoint))
        .expect("init_langfuse_telemetry");

    let span = tracing::info_span!("gen_ai.chat");
    let _enter = span.enter();
    hyperinfer_client::set_gen_ai_attributes(
        &tracing::Span::current(),
        "openai",
        "gpt-4o-mini",
        "chat",
    );
    hyperinfer_client::set_gen_ai_usage(&tracing::Span::current(), 42, 17);
    hyperinfer_client::set_gen_ai_response(&tracing::Span::current(), "resp-int-1", "stop");
    drop(_enter);
    drop(span);

    hyperinfer_client::shutdown_telemetry();

    let requests = captured.lock().unwrap();
    assert!(
        !requests.is_empty(),
        "expected at least one OTLP export request"
    );

    let req = &requests[0];
    assert_eq!(req.path, "/api/public/otel/v1/traces");

    let auth = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .map(|(_, v)| v.as_str());
    assert!(auth.is_some(), "missing Authorization header");
    let expected_auth = {
        use base64::Engine as _;
        let creds =
            base64::engine::general_purpose::STANDARD.encode("pk-lf-int-test:sk-lf-int-test");
        format!("Basic {creds}")
    };
    assert_eq!(auth.unwrap(), expected_auth);

    let body = &req.body;
    let expected_strings = [
        "gen_ai.provider.name",
        "openai",
        "gen_ai.request.model",
        "gpt-4o-mini",
        "gen_ai.operation.name",
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.output_tokens",
        "gen_ai.response.id",
        "resp-int-1",
    ];
    for s in &expected_strings {
        assert!(
            body.windows(s.len()).any(|w| w == s.as_bytes()),
            "body missing expected string: {s}"
        );
    }

    drop(requests);
    stop.store(true, Ordering::SeqCst);
    // Wake up listener.accept() with a dummy connection
    let _ = TcpStream::connect(("127.0.0.1", port));
    handle.join().unwrap();
}
