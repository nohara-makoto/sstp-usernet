// Shared active TCP buffer implementation lives in the root crate.
// Kept as a module so the existing public path `sstp_client::tcp_buffer::*`
// and the datapath imports remain stable.
pub use sstp_usernet::tcp_buffer::*;
