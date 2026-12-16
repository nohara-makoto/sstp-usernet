// U0 PoC-1: passive TCP accept through netstack-smoltcp 0.2.5.
// A TUN device (10.10.10.1/24) feeds IP packets into the stack; the
// TcpListener accepts an inbound TCP connection and echoes data back.
// This is a passive (listener/accept) test; active outbound is separate.
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use netstack_smoltcp::StackBuilder;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tun_rs::{DeviceBuilder, IDEAL_BATCH_SIZE, VIRTIO_NET_HDR_LEN};

#[tokio::main]
async fn main() {
    let dev = Arc::new(
        DeviceBuilder::new()
            .name("tun0")
            .ipv4("10.10.10.2", 24, None)
            .mtu(1500)
            .offload(true)
            .build_async()
            .expect("tun build"),
    );
    let (stack, runner, _udp, tcp_listener) = StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .enable_icmp(true)
        .mtu(1500)
        .build()
        .expect("stack build");
    if let Some(r) = runner {
        tokio::spawn(r);
    }

    let (mut stack_sink, mut stack_stream) = stack.split();

    // TUN -> stack (offload recv_multiple; zero virtio header/GRO not used
    // on the receive side beyond the tun-rs batch API).
    let dev1 = dev.clone();
    tokio::spawn(async move {
        let mut orig = vec![0u8; VIRTIO_NET_HDR_LEN + 65535];
        let mut bufs = vec![vec![0u8; 1600]; IDEAL_BATCH_SIZE];
        let mut sizes = vec![0usize; IDEAL_BATCH_SIZE];
        loop {
            match dev1.recv_multiple(&mut orig, &mut bufs, &mut sizes, 0).await {
                Ok(0) => { eprintln!("POC1 tun->stack recv 0"); }
                Ok(n) => {
                    for i in 0..n {
                        let pkt = &bufs[i][..sizes[i]];
                        if stack_sink.send(pkt.to_vec()).await.is_err() {
                            eprintln!("POC1 stack sink error");
                            return;
                        }
                    }
                }
                Err(e) => { eprintln!("POC1 tun recv error: {e}"); break; }
            }
        }
    });

    // stack -> TUN (offload: prepend zero virtio_net_hdr, GSO_NONE).
    let dev2 = dev.clone();
    tokio::spawn(async move {
        while let Some(pkt) = stack_stream.next().await {
            if let Ok(pkt) = pkt {
                let mut buf = vec![0u8; VIRTIO_NET_HDR_LEN + pkt.len()];
                buf[VIRTIO_NET_HDR_LEN..].copy_from_slice(&pkt);
                if dev2.send(&buf).await.is_err() {
                    eprintln!("POC1 tun send error");
                    break;
                }
            }
        }
    });

    let mut tcp_listener = match tcp_listener {
        Some(l) => l,
        None => {
            eprintln!("no tcp listener");
            std::process::exit(1);
        }
    };

    // Passive TCP accept + echo (no active outbound connect).
    tokio::spawn(async move {
        while let Some((stream, local, remote)) = tcp_listener.next().await {
            println!("PASS1 local={local:?} remote={remote:?}");
            tokio::spawn(async move {
                let (mut rd, mut wr) = tokio::io::split(stream);
                loop {
                    let mut buf = vec![0u8; 2048];
                    match rd.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if wr.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            eprintln!("stream error: {e}");
                            break;
                        }
                    }
                }
                println!("ECHO_DONE");
            });
        }
    });

    println!("LISTENING");
    tokio::time::sleep(std::time::Duration::from_secs(300)).await;
}