//! Stands in for `dtls.rs` in a build without the `multitransport-lossy` feature: there is never a context, so a lossy
//! flow stays without an answer, and no second TLS library is needed.

use std::io;

#[derive(Clone)]
pub enum DtlsServerContext {}

pub enum DtlsConn {}

impl DtlsServerContext {
    pub fn new_conn(&self) -> io::Result<DtlsConn> {
        match *self {}
    }
}

impl DtlsConn {
    pub fn read_datagram(&mut self, _: &[u8]) -> io::Result<Vec<Vec<u8>>> {
        match *self {}
    }

    pub fn is_handshake_done(&self) -> bool {
        match *self {}
    }

    pub fn recv(&mut self, _: &[u8]) -> io::Result<Option<Vec<u8>>> {
        match *self {}
    }

    pub fn send(&mut self, _: &[u8]) -> io::Result<Vec<Vec<u8>>> {
        match *self {}
    }
}
