//! Which process is at the other end of a loopback TCP connection.
//!
//! The rendezvous port is only a number: any local process can try to listen on
//! it (once the GUI has given it up) or to connect to it, and the token that
//! travels over the connection is readable from the command line of the elevated
//! child by any process of the same user. So the two ends do not trust the
//! connection alone: each checks that the peer is the process it expects -- the
//! GUI for the elevated child, the elevated child for the GUI -- by asking the
//! system which process owns the other endpoint. That is a fact about the peer
//! that a process cannot choose.

use anyhow::{bail, Context};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::time::Duration;

/// One IPv4 connection of the system TCP table, as the system reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TcpRow {
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
    pub pid: u32,
}

/// The process that owns `endpoint` of the connection between `endpoint` and
/// `other_end`: the row that has the first as its local and the second as its
/// remote address.
pub(crate) fn owner_of_endpoint(
    rows: &[TcpRow],
    endpoint: SocketAddrV4,
    other_end: SocketAddrV4,
) -> Option<u32> {
    rows.iter()
        .find(|row| row.local == endpoint && row.remote == other_end)
        .map(|row| row.pid)
}

fn v4(addr: SocketAddr) -> anyhow::Result<SocketAddrV4> {
    match addr {
        SocketAddr::V4(addr) => Ok(addr),
        SocketAddr::V6(addr) => bail!("{addr} is not an IPv4 address"),
    }
}

/// The process id that owns the far end of `stream`, or `None` while the system
/// table does not list the connection (yet).
fn peer_process_id(stream: &TcpStream) -> anyhow::Result<Option<u32>> {
    let local = v4(stream.local_addr().context("reading the local address")?)?;
    let peer = v4(stream.peer_addr().context("reading the peer address")?)?;
    let rows = system_tcp_table().context("reading the system TCP table")?;
    // The peer's own endpoint has our peer address as its local address.
    Ok(owner_of_endpoint(&rows, peer, local))
}

/// Checks that the process at the other end of `stream` is `expected`. The
/// connection may not be in the table the very moment it is accepted, so a
/// missing row is looked for again for a short while before it counts as a
/// failure.
pub(crate) fn verify_peer_process(stream: &TcpStream, expected: u32) -> anyhow::Result<()> {
    const ATTEMPTS: u32 = 20;
    const PAUSE: Duration = Duration::from_millis(10);
    for attempt in 0..ATTEMPTS {
        match peer_process_id(stream)? {
            Some(pid) if pid == expected => return Ok(()),
            Some(pid) => bail!("the peer is process {pid}, not the expected process {expected}"),
            None if attempt + 1 < ATTEMPTS => std::thread::sleep(PAUSE),
            None => {}
        }
    }
    bail!("the system does not say which process is at the other end of the connection")
}

#[cfg(windows)]
fn system_tcp_table() -> anyhow::Result<Vec<TcpRow>> {
    use winapi::shared::iprtrmib::TCP_TABLE_OWNER_PID_ALL;
    use winapi::shared::tcpmib::MIB_TCPROW_OWNER_PID;
    use winapi::shared::winerror::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use winapi::shared::ws2def::AF_INET;
    use winapi::um::iphlpapi::GetExtendedTcpTable;

    // u32 words: the table is a C struct of u32 fields and needs that alignment.
    let mut words: Vec<u32> = vec![0; 1024];
    // The table can grow between the calls: ask again, a bounded number of times.
    for _ in 0..8 {
        let mut size = (words.len() * 4) as u32;
        // SAFETY: `words` is writable for `size` bytes and u32-aligned, `size` is
        // a valid out parameter, and the remaining arguments are plain values.
        let status = unsafe {
            GetExtendedTcpTable(
                words.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            words.resize((size as usize).div_ceil(4) + 64, 0);
            continue;
        }
        if status != NO_ERROR {
            bail!("GetExtendedTcpTable failed with error {status}");
        }
        let count = words[0] as usize;
        let row_words = std::mem::size_of::<MIB_TCPROW_OWNER_PID>() / 4;
        if 1 + count * row_words > words.len() {
            bail!("the TCP table reports {count} rows but is smaller than that");
        }
        // SAFETY: the check above keeps `count` rows inside `words`, the rows start
        // after the u32 row count and are u32-aligned, and every bit pattern is a
        // valid `MIB_TCPROW_OWNER_PID` (six u32 fields).
        let rows = unsafe {
            std::slice::from_raw_parts(words.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), count)
        };
        return Ok(rows.iter().map(row_from_system).collect());
    }
    bail!("the system TCP table kept growing")
}

#[cfg(windows)]
fn row_from_system(row: &winapi::shared::tcpmib::MIB_TCPROW_OWNER_PID) -> TcpRow {
    // Addresses are in network byte order, in memory order a.b.c.d. A port is in
    // network byte order in the low two bytes.
    let addr = |raw: u32| Ipv4Addr::from(raw.to_ne_bytes());
    let port = |raw: u32| u16::from_be((raw & 0xffff) as u16);
    TcpRow {
        local: SocketAddrV4::new(addr(row.dwLocalAddr), port(row.dwLocalPort)),
        remote: SocketAddrV4::new(addr(row.dwRemoteAddr), port(row.dwRemotePort)),
        pid: row.dwOwningPid,
    }
}

#[cfg(not(windows))]
fn system_tcp_table() -> anyhow::Result<Vec<TcpRow>> {
    bail!("reading the owner of a connection is only implemented on Windows")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn addr(last: u8, port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, last), port)
    }

    fn row(local: SocketAddrV4, remote: SocketAddrV4, pid: u32) -> TcpRow {
        TcpRow { local, remote, pid }
    }

    #[test]
    fn the_owner_is_found_by_both_addresses_of_the_connection() {
        let server = addr(1, 5000);
        let client = addr(1, 61000);
        let rows = [
            row(server, client, 10),
            row(client, server, 20),
            row(addr(1, 5000), addr(1, 62000), 30),
        ];
        assert_eq!(owner_of_endpoint(&rows, server, client), Some(10));
        assert_eq!(owner_of_endpoint(&rows, client, server), Some(20));
    }

    #[test]
    fn an_endpoint_of_another_connection_is_not_taken_for_this_one() {
        let rows = [row(addr(1, 5000), addr(1, 62000), 30)];
        assert_eq!(
            owner_of_endpoint(&rows, addr(1, 5000), addr(1, 61000)),
            None
        );
        assert_eq!(owner_of_endpoint(&[], addr(1, 5000), addr(1, 61000)), None);
    }

    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    /// Both ends here belong to this test process, so each end sees this process
    /// as its peer, and no other.
    #[cfg(windows)]
    #[test]
    fn the_peer_of_a_real_loopback_connection_is_this_process() {
        let (client, server) = loopback_pair();
        let me = std::process::id();
        verify_peer_process(&client, me).expect("the client's peer is the server, in this process");
        verify_peer_process(&server, me).expect("the server's peer is the client, in this process");
    }

    #[cfg(windows)]
    #[test]
    fn another_process_is_not_accepted_as_the_peer() {
        let (client, _server) = loopback_pair();
        let other = std::process::id().wrapping_add(4);
        let err = verify_peer_process(&client, other).unwrap_err();
        assert!(
            format!("{err:#}").contains("not the expected process"),
            "{err:#}"
        );
    }

    #[test]
    fn a_connection_that_is_not_ipv4_is_refused() {
        let v6 = "[::1]:80".parse::<SocketAddr>().unwrap();
        assert!(v4(v6).is_err());
        assert!(v4("127.0.0.1:80".parse().unwrap()).is_ok());
    }
}
