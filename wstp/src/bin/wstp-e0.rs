#![forbid(unsafe_code)]
//! WSTP E0 PoC binary: genkey / serve / connect.
//! Inner TLS 1.3 RPK over Engine.IO v4 (WebSocket or Polling).
use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::keys::{generate_identity, identity_from_der, IdentityKey};
use wstp_experimental::rpk::{client_config, server_config, server_name};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn load_identity(prefix: &str) -> IdentityKey {
    let pkcs8 = std::fs::read(format!("{prefix}.pkcs8.der")).expect("read pkcs8");
    let spki = std::fs::read(format!("{prefix}.spki.der")).expect("read spki");
    let identity = identity_from_der(pkcs8, spki);
    wstp_experimental::keys::verify_pair(&identity).expect("key pair correspondence");
    identity
}

fn write_new(path: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("create {path}: {e}"))?;
    f.write_all(bytes)
        .map_err(|e| format!("write {path}: {e}"))?;
    Ok(())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "genkey" => {
            let out = arg(&args, "--out").expect("--out PREFIX");
            let id = generate_identity().expect("genkey");
            wstp_experimental::keys::verify_pair(&id).expect("generated pair correspondence");
            // Never overwrite: create_new + restrictive modes from creation.
            if let Err(e) = write_new(&format!("{out}.pkcs8.der"), &id.pkcs8_der, 0o600) {
                eprintln!("genkey: {e}");
                std::process::exit(1);
            }
            if let Err(e) = write_new(&format!("{out}.spki.der"), &id.spki_der, 0o644) {
                eprintln!("genkey: {e} (private key file was created; remove both and retry)");
                std::process::exit(1);
            }
            println!(
                "wrote {out}.pkcs8.der {out}.spki.der spki_len={}",
                id.spki_der.len()
            );
        }
        "serve" => serve(&args).await,
        "connect" => connect(&args).await,
        "socks5" => socks5_cmd(&args).await,
        _ => {
            eprintln!("usage: wstp-e0 genkey --out PREFIX | serve --listen ADDR --transport ws|polling|both [--mode echo|relay] [--allow-cidr NET/PREFIX] --key PREFIX --peer-spki FILE | connect --url URL --transport ws|polling --key PREFIX --peer-spki FILE | socks5 --listen 127.0.0.1:1080 --url URL --transport ws|polling --key PREFIX --peer-spki FILE");
            std::process::exit(2);
        }
    }
}

async fn serve(args: &[String]) {
    let listen = arg(args, "--listen").expect("--listen");
    let transport = arg(args, "--transport").unwrap_or_else(|| "both".into());
    let key_prefix = arg(args, "--key").expect("--key");
    let peer_spki = std::fs::read(arg(args, "--peer-spki").expect("--peer-spki")).unwrap();
    let identity = load_identity(&key_prefix);
    let scfg = server_config(&identity, &peer_spki).expect("server config");
    let acceptor = TlsAcceptor::from(scfg);
    let mode = arg(args, "--mode").unwrap_or_else(|| "echo".into());
    if mode != "echo" && mode != "relay" && mode != "raw" {
        eprintln!("serve: unknown --mode {mode:?} (expected echo|relay|raw)");
        std::process::exit(2);
    }
    let mut policy = wstp_experimental::relay::EgressPolicy::default();
    if let Some(cidr) = arg(args, "--allow-cidr") {
        let (net_s, prefix_s) = cidr.split_once('/').expect("--allow-cidr NET/PREFIX");
        let net: std::net::Ipv4Addr = net_s.parse().expect("cidr network");
        let prefix: u8 = prefix_s.parse().expect("cidr prefix");
        if prefix > 32 {
            eprintln!("serve: --allow-cidr prefix must be <= 32");
            std::process::exit(2);
        }
        let mask: u32 = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        if u32::from(net) & !mask != 0 {
            eprintln!("serve: --allow-cidr {cidr} is not a network address (host bits set)");
            std::process::exit(2);
        }
        policy.allow_cidrs.push((net, prefix));
    }
    let on_stream = Arc::new(move |stream: wstp_experimental::adapter::PipeStream| {
        let acceptor = acceptor.clone();
        let policy = policy.clone();
        let mode = mode.clone();
        tokio::spawn(async move {
            if mode == "raw" {
                // No inner TLS: raw Engine.IO binary echo (interop tests).
                let mut stream = stream;
                let mut buf = [0u8; 8192];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                            let _ = stream.flush().await;
                        }
                    }
                }
                return;
            }
            match acceptor.accept(stream).await {
                Ok(mut tls) => {
                    eprintln!(
                        "wstp-e0 serve: inner TLS established {:?}",
                        tls.get_ref().1.protocol_version()
                    );
                    if mode == "relay" {
                        wstp_experimental::relay::handle_stream(
                            tls,
                            policy,
                            std::time::Duration::from_secs(10),
                        )
                        .await;
                        return;
                    }
                    let mut buf = [0u8; 8192];
                    loop {
                        match tls.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if tls.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                                let _ = tls.flush().await;
                            }
                        }
                    }
                }
                Err(e) => eprintln!("wstp-e0 serve: inner TLS rejected: {e}"),
            }
        });
    }) as wstp_experimental::engine_server::StreamHandler;
    let handler = Arc::new(wstp_experimental::engine_server::WstpHandler::new(
        on_stream,
    ));
    let transports = match transport.as_str() {
        "ws" | "websocket" => vec![engineioxide::TransportType::Websocket],
        "polling" => vec![engineioxide::TransportType::Polling],
        "both" => vec![
            engineioxide::TransportType::Polling,
            engineioxide::TransportType::Websocket,
        ],
        other => {
            eprintln!("serve: unknown --transport {other:?} (expected ws|polling|both)");
            std::process::exit(2);
        }
    };
    let app = wstp_experimental::engine_server::router(handler, transports, 128);
    let listener = tokio::net::TcpListener::bind(&listen).await.expect("bind");
    eprintln!("wstp-e0 serve: listening on {listen} transport={transport}");
    axum::serve(listener, app).await.expect("serve");
}

#[cfg(feature = "engineio-client")]
async fn connect(args: &[String]) {
    use wstp_experimental::engine_client::{connect_default, ClientTransport};
    let url = arg(args, "--url").expect("--url");
    let transport_s = arg(args, "--transport").unwrap_or_else(|| "ws".into());
    let transport = match transport_s.as_str() {
        "polling" => ClientTransport::Polling,
        "ws" | "websocket" => ClientTransport::WebSocket,
        other => {
            eprintln!("connect/socks5: unknown --transport {other:?} (expected ws|polling)");
            std::process::exit(2);
        }
    };
    let key_prefix = arg(args, "--key").expect("--key");
    let peer_spki = std::fs::read(arg(args, "--peer-spki").expect("--peer-spki")).unwrap();
    let identity = load_identity(&key_prefix);
    let ccfg = client_config(&identity, &peer_spki).expect("client config");
    let out_file: Option<PathBuf> = arg(args, "--out-file").map(PathBuf::from);
    let (_client, stream) = connect_default(&url, transport)
        .await
        .expect("engine.io connect");
    let connector = TlsConnector::from(ccfg);
    let mut tls = connector
        .connect(server_name(), stream)
        .await
        .expect("inner TLS connect");
    eprintln!(
        "wstp-e0 connect: inner TLS established {:?}",
        tls.get_ref().1.protocol_version()
    );
    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    tls.write_all(&payload).await.expect("write");
    tls.flush().await.expect("flush");
    let mut got = vec![0u8; payload.len()];
    if let Err(e) = tls.read_exact(&mut got).await {
        eprintln!("wstp-e0 connect: echo read failed (peer rejected?): {e}");
        std::process::exit(1);
    }
    assert_eq!(got, payload, "echo mismatch");
    if let Some(p) = out_file {
        std::fs::write(p, &got).unwrap();
    }
    println!(
        "WSTP_E0_CONNECT_OK transport={transport_s} bytes={}",
        got.len()
    );
}

#[cfg(not(feature = "engineio-client"))]
async fn connect(_args: &[String]) {
    eprintln!("connect requires --features engineio-client");
    std::process::exit(2);
}

#[cfg(feature = "engineio-client")]
async fn socks5_cmd(args: &[String]) {
    use wstp_experimental::engine_client::{connect_default, ClientTransport};
    let listen: std::net::SocketAddr = arg(args, "--listen")
        .expect("--listen")
        .parse()
        .expect("listen addr");
    assert!(
        listen.ip().is_loopback(),
        "socks5 listener must be loopback-only"
    );
    let url = arg(args, "--url").expect("--url");
    let transport_s = arg(args, "--transport").unwrap_or_else(|| "ws".into());
    let transport = match transport_s.as_str() {
        "polling" => ClientTransport::Polling,
        "ws" | "websocket" => ClientTransport::WebSocket,
        other => {
            eprintln!("connect/socks5: unknown --transport {other:?} (expected ws|polling)");
            std::process::exit(2);
        }
    };
    let key_prefix = arg(args, "--key").expect("--key");
    let peer_spki = std::fs::read(arg(args, "--peer-spki").expect("--peer-spki")).unwrap();
    let identity = load_identity(&key_prefix);
    let ccfg = client_config(&identity, &peer_spki).expect("client config");
    let connector = TlsConnector::from(ccfg);
    let factory = move || {
        let url = url.clone();
        let connector = connector.clone();
        async move {
            let (_c, stream) = connect_default(&url, transport)
                .await
                .map_err(std::io::Error::other)?;
            connector
                .connect(server_name(), stream)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))
        }
    };
    eprintln!("wstp-e0 socks5: listening on {listen} (loopback only)");
    let _ = wstp_experimental::socks5::run_socks5(
        listen,
        Arc::new(factory),
        std::time::Duration::from_secs(15),
    )
    .await;
    std::process::exit(1);
}

#[cfg(not(feature = "engineio-client"))]
async fn socks5_cmd(_args: &[String]) {
    eprintln!("socks5 requires --features engineio-client");
    std::process::exit(2);
}
