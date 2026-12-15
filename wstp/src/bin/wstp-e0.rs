#![forbid(unsafe_code)]
//! Standalone WSTP PoC binary (thin wrapper over the library CLI).
#[tokio::main(flavor = "multi_thread")]
async fn main() {
    wstp_experimental::cli::run(std::env::args().collect()).await;
}
