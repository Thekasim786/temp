//! JSON-RPC 2.0 with another program, without any UI.
//!
//! - [`transport`]: message framing with size limits, `Content-Length` headers (LSP,
//!   DAP) or one message per line (ACP).
//! - [`client`]: requests (cancelled when dropped, where the protocol can), notifications,
//!   and the other side's own requests, over two threads per connection.
//! - [`process`]: starting a server safely and killing its whole process tree.

pub mod client;
pub mod process;
pub mod transport;

pub use client::{Client, Error, Incoming, Options, Reply, Request, ResponseError};
pub use transport::Framing;
