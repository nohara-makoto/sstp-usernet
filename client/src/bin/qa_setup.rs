//! QA helper (not a product runtime path): generate a test server config with
//! a virtual-gateway TCP port and print the paths. Uses the server library's
//! init/generation; the actual server is a separate process.

use std::env;
use std::fs;
use std::path::Path;

use sstp_usernet::init::{generate, CertMode, InitOptions};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let get = |name: &str| -> String {
        args.windows(2)
            .find(|w| w[0] == name)
            .map(|w| w[1].clone())
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    let output_dir = get("--output-dir");
    let listen = get("--listen");
    let gateway_port: u16 = get("--gateway-port").parse().expect("gateway port");
    let username = get("--username");
    let password = get("--password");

    let info = generate(&InitOptions {
        output_dir: output_dir.clone().into(),
        listen: listen.clone(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: username.clone(),
        password: password.clone(),
    })
    .expect("generate test config");

    let cfg_path = info.config_path.clone();
    let mut text = fs::read_to_string(&cfg_path).expect("read config");
    text = text.replace(
        "[network.gateway]\ntcp_ports = []\nudp_ports = []",
        &format!(
            "[network.gateway]\ntcp_ports = [{}]\nudp_ports = []",
            gateway_port
        ),
    );
    fs::write(&cfg_path, text).expect("write config");

    let out = Path::new(&output_dir);
    println!("CONFIG={}", cfg_path.display());
    println!("USERS={}", out.join("users.toml").display());
    println!("CA={}", out.join("test-ca.crt").display());
    println!("LISTEN={listen}");
    let _ = username;
}
