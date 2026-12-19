//! Fuzzing harness for the HTTP/1.x half of `examples/wasip2_serve`.
//!
//! The server is *not* copied: `examples/wasip2_serve/server.rs` is `include!`d below, with
//! stand-ins for the names the generated program gives it (`Instance`, `Glue`,
//! `Exports`, `report_typed_trap`; the guest is never reached from here, nor does its start function trap). The parser and
//! the response writer are then driven over a real loopback socket (they take a `TcpStream`).

pub mod model;
pub mod net;
pub mod respond;

/// An RFC 9110 `token` (a header name or a method).
pub fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A byte a field value or a reason phrase may hold: HTAB, SP, VCHAR or obs-text.
pub fn is_field_byte(b: u8) -> bool {
    b == b'\t' || (b >= 0x20 && b != 0x7f)
}

/// The offset of the first `needle` in `bytes`.
pub fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes.windows(needle.len()).position(|w| w == needle)
}

#[allow(
    dead_code,
    unused_imports,
    clippy::all,
    reason = "the server is included verbatim from an example; only part of it is driven"
)]
mod server {
    pub struct Glue<T>(pub T);

    pub struct Instance<T> {
        pub imports: Option<T>,
    }

    impl<T> Instance<T> {
        pub fn new(imports: T) -> Self {
            Self {
                imports: Some(imports),
            }
        }
    }

    /// Printed by the example's generated program; nothing to report here.
    fn report_typed_trap(_: Box<dyn std::any::Any + Send>) {}

    /// The example's generated program defines the real one (the profile dump on a signal).
    fn install_profile_dump() {}

    pub struct Exports;

    impl Exports {
        pub fn export_wasi_http_incoming_handler_0_2_0_handle<A, B>(
            _: &mut Instance<Glue<wasm2rs_wasi::WasiHost>>,
            _: A,
            _: B,
        ) {
            unreachable!("the guest is never called by the fuzz harness")
        }
    }

    include!("../../examples/wasip2_serve/server.rs");

    /// What the harness may reach (a child module sees the parent's private items).
    pub mod api {
        use super::*;
        use std::net::TcpStream;
        use std::time::{Duration, Instant};

        pub const MAX_HEAD: usize = super::MAX_HEAD;
        pub const MAX_BODY: usize = super::MAX_BODY;
        pub const DRAIN_TIME: Duration = super::DRAIN_TIME;

        /// A rejection as `(status, reason)`.
        pub type Rejection = (u16, &'static str);

        pub fn read_request(
            stream: &mut TcpStream,
            deadline: Instant,
        ) -> Result<(IncomingRequestParts, bool), Rejection> {
            super::read_request(stream, deadline).map_err(|Reject(status, why)| (status, why))
        }

        pub enum Frame {
            Length(usize),
            Chunked,
        }

        pub fn head(status: u16, headers: &[(String, Vec<u8>)], framing: Option<Frame>) -> Vec<u8> {
            super::head(
                status,
                headers,
                framing.map(|f| match f {
                    Frame::Length(n) => Framing::Length(n),
                    Frame::Chunked => Framing::Chunked,
                }),
            )
        }

        pub fn reason(status: u16) -> &'static str {
            super::reason(status)
        }

        pub fn respond(
            stream: &mut TcpStream,
            head_only: bool,
            http10: bool,
            response: ServedResponse,
            idle: Duration,
        ) {
            super::respond(stream, head_only, http10, response, idle)
        }

        pub fn respond_text(stream: &mut TcpStream, status: u16, text: &str) {
            super::respond_text(stream, status, text)
        }

        pub fn drain(stream: &mut TcpStream) {
            super::drain(stream)
        }
    }
}

pub use server::api;
pub use wasm2rs_wasi::IncomingRequestParts;
