//! Who listens on the local proof server's port.
//!
//! The sidecar sends the proof server the witnesses in the clear (the bono secret) over plain HTTP to
//! `127.0.0.1:6300`. The proof server is a third-party program (Midnight's Docker image) that cannot authenticate
//! itself, and any program on this computer may listen on a port above 1024: on a shared computer another user could
//! sit on that port before the real one starts, answer as a proof server and take the bono secret.
//!
//! So, before each request that makes the sidecar prove, the core asks the operating system who owns the listening
//! socket(s) on that address and port, and goes ahead only if every one of them belongs to this user or to the
//! system (root on Linux, where Docker's port forwarding runs; LocalSystem and the service accounts on Windows, and
//! the kernel's own listener, PID 4). Linux: `/proc/net/tcp` and `/proc/net/tcp6` (the socket's uid). Windows:
//! `GetExtendedTcpTable` (the owning process) and that process's token (its user SID). No listener at all is fine:
//! nothing would answer (or, with Docker's iptables forwarding, the container answers, and that has no listener here).
//!
//! What it does not cover, said plainly: a gap between the check and the sidecar's connection (a race measured in
//! milliseconds, needing the real proof server to stop at that very moment), a process of this same user (which
//! needs none of this: it can read the profile's memory), and a container other than ours run by this user. The
//! lasting fix is to prove inside the app, with no port at all.

use std::net::Ipv4Addr;

/// Why a request that proves does not go ahead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Another user's program listens on the proof server's address.
    Foreign,
    /// The owner of a listener could not be told (the system refused to say).
    Unknown,
}

/// The address and port of the local proof server in `url` (`http://127.0.0.1:6300`), if it is an IPv4 loopback one.
/// `localhost` counts as `127.0.0.1`.
fn loopback_of(url: &str) -> Option<(Ipv4Addr, u16)> {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let ip = if host.eq_ignore_ascii_case("localhost") { Ipv4Addr::LOCALHOST } else { host.parse().ok()? };
    ip.is_loopback().then_some((ip, port))
}

/// Checks the listener(s) of the proof server at `url`. `Ok` for a URL that is not a local IPv4 one (there is no local
/// socket to check: the sidecar only accepts a loopback proof server anyway).
pub fn check(url: &str) -> Result<(), Refusal> {
    let Some((ip, port)) = loopback_of(url) else { return Ok(()) };
    let verdict = imp::check(ip, port);
    match &verdict {
        Ok(()) => {}
        Err(Refusal::Foreign) => log::error!("[prover] another user's program listens on the proof server's port"),
        Err(Refusal::Unknown) => log::warn!("[prover] could not tell who listens on the proof server's port"),
    }
    verdict
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Refusal;
    use std::net::Ipv4Addr;

    /// TCP state "listen" in `/proc/net/tcp*`.
    const LISTEN: &str = "0A";

    pub fn check(ip: Ipv4Addr, port: u16) -> Result<(), Refusal> {
        // SAFETY: `getuid` has no preconditions and cannot fail.
        let me = unsafe { libc::getuid() };
        let v4 = std::fs::read_to_string("/proc/net/tcp").map_err(|_| Refusal::Unknown)?;
        // No IPv6 at all (a kernel without it) has no such file: nothing listens there.
        let v6 = std::fs::read_to_string("/proc/net/tcp6").unwrap_or_default();
        verdict(&owners(&v4, &v6, ip, port), me)
    }

    /// Every owner is this user or root.
    pub(super) fn verdict(owners: &[u32], me: u32) -> Result<(), Refusal> {
        if owners.iter().all(|&uid| uid == me || uid == 0) { Ok(()) } else { Err(Refusal::Foreign) }
    }

    /// The uids of the sockets listening on `ip:port`, or on any address (which takes `ip` too): in `tcp` (IPv4) and
    /// `tcp6` (unspecified `::` or `ip` mapped into IPv6, which a dual-stack socket also takes).
    pub(super) fn owners(tcp: &str, tcp6: &str, ip: Ipv4Addr, port: u16) -> Vec<u32> {
        // /proc writes an IPv4 address as the 32-bit word in the machine's order, in hex.
        let word = format!("{:08X}", u32::from_ne_bytes(ip.octets()));
        let v4 = [word.clone(), "00000000".to_owned()];
        let v6 = ["0".repeat(32), format!("0000000000000000FFFF0000{word}")];
        let port = format!("{port:04X}");
        let pick = |table: &str, addresses: &[String]| -> Vec<u32> {
            table
                .lines()
                .skip(1)
                .filter_map(|line| {
                    let fields: Vec<&str> = line.split_whitespace().collect();
                    let (local, state, uid) = (fields.get(1)?, fields.get(3)?, fields.get(7)?);
                    let (address, at) = local.split_once(':')?;
                    let listening = *state == LISTEN && at.eq_ignore_ascii_case(&port);
                    let ours = addresses.iter().any(|a| a.eq_ignore_ascii_case(address));
                    if listening && ours { uid.parse().ok() } else { None }
                })
                .collect()
        };
        let mut found = pick(tcp, &v4);
        found.extend(pick(tcp6, &v6));
        found
    }
}

#[cfg(windows)]
mod imp {
    use super::Refusal;
    use std::net::Ipv4Addr;
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, IsWellKnownSid, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalServiceSid,
        WinLocalSystemSid, WinNetworkServiceSid,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// The kernel's own listener (http.sys and the like).
    const SYSTEM_PID: u32 = 4;

    pub fn check(ip: Ipv4Addr, port: u16) -> Result<(), Refusal> {
        let mut pids = listeners_v4(ip, port)?;
        pids.extend(listeners_v6(ip, port)?);
        let me = user_of(None).ok_or(Refusal::Unknown)?;
        for pid in pids {
            if pid == SYSTEM_PID {
                continue;
            }
            let owner = user_of(Some(pid)).ok_or(Refusal::Unknown)?;
            // SAFETY: both buffers hold a TOKEN_USER whose SID points inside the same buffer, alive here.
            let (same, service) = unsafe {
                let (mine, theirs) = (sid(&me), sid(&owner));
                let service = [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid]
                    .iter()
                    .any(|&kind| IsWellKnownSid(theirs, kind) != FALSE);
                (EqualSid(mine, theirs) != FALSE, service)
            };
            if !same && !service {
                return Err(Refusal::Foreign);
            }
        }
        Ok(())
    }

    /// The table `GetExtendedTcpTable` fills for `family`, as raw bytes (u32-aligned).
    fn table(family: u16) -> Result<Vec<u32>, Refusal> {
        let mut size = 0u32;
        // SAFETY: a null buffer with size 0 only asks for the size needed.
        unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                FALSE,
                u32::from(family),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        // The table may grow between the two calls: a few tries with room to spare.
        for _ in 0..4 {
            let mut buffer = vec![0u32; (size as usize).div_ceil(4) + 64];
            let mut room = u32::try_from(buffer.len() * 4).map_err(|_| Refusal::Unknown)?;
            // SAFETY: `buffer` is writable for `room` bytes and aligned for the table's u32 fields.
            let status = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut room,
                    FALSE,
                    u32::from(family),
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            if status == NO_ERROR {
                return Ok(buffer);
            }
            size = room;
        }
        Err(Refusal::Unknown)
    }

    /// The rows of a table: `dwNumEntries` then the rows.
    fn rows<T: Copy>(buffer: &[u32]) -> Vec<T> {
        let count = buffer.first().copied().unwrap_or(0) as usize;
        let room = (buffer.len() * 4).saturating_sub(std::mem::size_of::<u32>()) / std::mem::size_of::<T>().max(1);
        let base = buffer.as_ptr().cast::<u8>();
        // The rows start after `dwNumEntries`, at the rows' alignment (4 for both tables).
        (0..count.min(room))
            // SAFETY: each row lies within `buffer` (bounded by `room`), read unaligned to be safe.
            .map(|i| unsafe { std::ptr::read_unaligned(base.add(4 + i * std::mem::size_of::<T>()).cast::<T>()) })
            .collect()
    }

    fn port_of(raw: u32) -> u16 {
        // The port is in network order in the low 16 bits.
        u16::from_be((raw & 0xFFFF) as u16)
    }

    fn listeners_v4(ip: Ipv4Addr, port: u16) -> Result<Vec<u32>, Refusal> {
        let wanted = [u32::from_ne_bytes(ip.octets()), 0];
        Ok(rows::<MIB_TCPROW_OWNER_PID>(&table(AF_INET)?)
            .into_iter()
            .filter(|row| port_of(row.dwLocalPort) == port && wanted.contains(&row.dwLocalAddr))
            .map(|row| row.dwOwningPid)
            .collect())
    }

    fn listeners_v6(ip: Ipv4Addr, port: u16) -> Result<Vec<u32>, Refusal> {
        let mut mapped = [0u8; 16];
        mapped[10] = 0xFF;
        mapped[11] = 0xFF;
        mapped[12..].copy_from_slice(&ip.octets());
        Ok(rows::<MIB_TCP6ROW_OWNER_PID>(&table(AF_INET6)?)
            .into_iter()
            .filter(|row| port_of(row.dwLocalPort) == port && (row.ucLocalAddr == [0; 16] || row.ucLocalAddr == mapped))
            .map(|row| row.dwOwningPid)
            .collect())
    }

    /// The TOKEN_USER of process `pid` (`None`: this one), in a u64-aligned buffer.
    fn user_of(pid: Option<u32>) -> Option<Vec<u64>> {
        // SAFETY: plain Win32 calls on handles opened here and closed before returning.
        unsafe {
            let process: HANDLE = match pid {
                None => GetCurrentProcess(),
                Some(pid) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid),
            };
            if process.is_null() {
                return None;
            }
            let mut token: HANDLE = std::ptr::null_mut();
            let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != FALSE;
            if pid.is_some() {
                CloseHandle(process);
            }
            if !opened {
                return None;
            }
            let mut size = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(8)];
            let room = u32::try_from(buffer.len() * 8).ok();
            let got = room.is_some_and(|room| {
                GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), room, &mut size) != FALSE
            });
            CloseHandle(token);
            got.then_some(buffer)
        }
    }

    /// The SID inside a TOKEN_USER buffer from [`user_of`].
    unsafe fn sid(buffer: &[u64]) -> windows_sys::Win32::Security::PSID {
        // SAFETY (caller): `buffer` holds a TOKEN_USER filled by GetTokenInformation.
        unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::Refusal;
    use std::net::Ipv4Addr;

    /// No check on other systems (the app ships for Windows and Linux).
    pub fn check(_ip: Ipv4Addr, _port: u16) -> Result<(), Refusal> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_local_ipv4_proof_server_is_checked() {
        assert_eq!(loopback_of("http://127.0.0.1:6300"), Some((Ipv4Addr::LOCALHOST, 6300)));
        assert_eq!(loopback_of("http://localhost:6300/"), Some((Ipv4Addr::LOCALHOST, 6300)));
        assert_eq!(loopback_of("http://127.0.0.2:9"), Some((Ipv4Addr::new(127, 0, 0, 2), 9)));
        assert_eq!(loopback_of("http://10.0.0.1:6300"), None);
        assert_eq!(loopback_of("http://[::1]:6300"), None);
        assert_eq!(loopback_of("http://127.0.0.1"), None, "no port");
        assert_eq!(check("http://10.0.0.1:6300"), Ok(()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_owners_of_the_listening_sockets_are_read_from_proc() {
        let ip = Ipv4Addr::LOCALHOST;
        let word = format!("{:08X}", u32::from_ne_bytes(ip.octets()));
        let tcp = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: {word}:189C 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 1 1\n\
             1: 00000000:189C 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 2 1\n\
             2: {word}:189C {word}:D431 01 00000000:00000000 00:00000000 00000000  2002        0 3 1\n\
             3: {word}:189D 00000000:0000 0A 00000000:00000000 00:00000000 00000000  3003        0 4 1\n"
        );
        let tcp6 = "  sl  local_address remote_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n\
                    0: 00000000000000000000000000000000:189C 00000000000000000000000000000000:0000 0A \
                    00000000:00000000 00:00000000 00000000  4004        0 5 1\n";
        // Port 0x189C is 6300: the listener of 1001, root's on any address, 4004's dual stack; not the connection
        // (state 01) nor another port.
        assert_eq!(imp::owners(&tcp, tcp6, ip, 6300), [1001, 0, 4004]);
        assert_eq!(imp::verdict(&[1001, 0], 1001), Ok(()));
        assert_eq!(imp::verdict(&[], 1001), Ok(()), "nothing listening");
        assert_eq!(imp::verdict(&[1001, 4004], 1001), Err(Refusal::Foreign));
    }

    /// A socket of this process on a free port: its owner is this user, so it passes.
    #[cfg(target_os = "linux")]
    #[test]
    fn our_own_listener_passes() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(check(&format!("http://127.0.0.1:{port}")), Ok(()));
    }
}
