//! Philips Wi-Fi purifiers, over their local encrypted CoAP protocol (as in
//! `aioairctrl` and `philips-airctrl`):
//! - [`crypto`] — the payloads' encryption;
//! - [`coap`] — the CoAP messages;
//! - [`connection`] — the per-device task: sync, observation, writes.

pub mod coap;
pub mod connection;
pub mod crypto;

use std::{
    hash::{BuildHasher, Hasher, RandomState},
    io,
    net::SocketAddr,
};

use tokio::net::{UdpSocket, lookup_host};

pub use self::connection::{Connection, ConnectionError, Link, Reported, Timings};

pub const PORT: u16 = 5683;

const SYNC_PATH: &str = "/sys/dev/sync";
const STATUS_PATH: &str = "/sys/dev/status";
const CONTROL_PATH: &str = "/sys/dev/control";

/// The largest datagram expected; status payloads are a few kilobytes.
const MAX_DATAGRAM: usize = 16 * 1024;

/// Connects to the purifier at `address` (an IP or a host name).
pub fn connect(address: &str) -> Connection {
    Connection::open(
        UdpDialer {
            address: address.to_string(),
        },
        Timings::default(),
    )
}

/// Reaches the device over UDP, from a new local port for each attempt (the
/// device ties its observation to the port).
pub struct UdpDialer {
    pub address: String,
}

impl connection::Dialer for UdpDialer {
    type Socket = UdpSocket;

    async fn dial(&self) -> io::Result<UdpSocket> {
        let target = lookup_host((self.address.as_str(), PORT))
            .await?
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address found"))?;
        let local: SocketAddr = if target.is_ipv4() {
            ([0, 0, 0, 0], 0).into()
        } else {
            ([0u16; 8], 0).into()
        };
        let socket = UdpSocket::bind(local).await?;
        socket.connect(target).await?;
        Ok(socket)
    }
}

impl connection::Socket for UdpSocket {
    async fn send(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        UdpSocket::send(self, &bytes).await.map(|_| ())
    }

    async fn recv(&mut self) -> io::Result<Vec<u8>> {
        let mut buffer = vec![0; MAX_DATAGRAM];
        let len = UdpSocket::recv(self, &mut buffer).await?;
        buffer.truncate(len);
        Ok(buffer)
    }
}

/// Not cryptographic: for tokens and message ids. `RandomState` is seeded
/// from the OS and differs on each call.
fn random_u32() -> u32 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u8(0);
    hasher.finish() as u32
}

/// A fresh CoAP token.
fn random_token() -> Vec<u8> {
    random_u32().to_be_bytes().to_vec()
}
