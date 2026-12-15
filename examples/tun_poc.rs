//! Linux client TUN PoC (research only): creates a TUN device via the
//! upstream `tun` crate and pumps IP packets into HevSocks5Tunnel
//! (via the `tun2socks` Rust bindings) pointing at a SOCKS5 server
//! (in the integrated product: our wstp socks5 front). TCP+UDP flows
//! only; no routing changes are made by this binary (the operator
//! adds routes before/after start). Requires CAP_NET_ADMIN for device
//! creation (client-side only; the server never needs it).
use std::os::unix::io::AsRawFd;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = arg(&args, "--tun").unwrap_or_else(|| "wstp0".into());
    let addr = arg(&args, "--addr").unwrap_or_else(|| "10.99.0.2".into());
    let socks = arg(&args, "--socks").unwrap_or_else(|| "127.0.0.1:1080".into());
    let (socks_host, socks_port) = socks
        .rsplit_once(':')
        .expect("--socks HOST:PORT");
    let mut cfg = tun::Configuration::default();
    cfg.name(&name)
        .address(addr.as_str())
        .netmask("255.255.255.0")
        .mtu(1400)
        .up();
    let dev = tun::create(&cfg).expect("create TUN device (needs CAP_NET_ADMIN)");
    let fd = dev.as_raw_fd();
    // Keep the device handle alive for the process lifetime.
    let _dev = dev;
    let config = format!(
        "tunnel:\n  name: {name}\n  mtu: 1400\n  ipv4: {addr}\n  icmp: 'off'\nsocks5:\n  port: {socks_port}\n  address: '{socks_host}'\n  udp: 'udp'\n"
    );
    eprintln!("tun_poc: device {name} up, socks5 {socks_host}:{socks_port}, entering tunnel");
    let rc = tun2socks::main_from_str(&config, fd);
    let code = match rc {
        Ok(()) => 0,
        Err(c) => c,
    };
    eprintln!("tun_poc: tunnel exited rc={code}");
    std::process::exit(code);
}
