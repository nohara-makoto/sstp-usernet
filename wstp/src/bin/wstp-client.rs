#![forbid(unsafe_code)]
//! Client-only WSTP binary (SOCKS5 / HTTP CONNECT / key management).
//! Deliberately does not expose `serve`; the server path is compiled
//! into the standalone `wstp-e0` and the integrated product instead.

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    wstp_experimental::cli::client_cli::run_client(std::env::args().collect()).await;
}
