use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Networking::WinSock::{
    ADDRINFOEXW, AF_INET, AF_INET6, AF_UNSPEC, FreeAddrInfoExW, GetAddrInfoExOverlappedResult, GetAddrInfoExW,
    IPPROTO_UDP, SOCKADDR_IN, SOCKADDR_IN6, SOCK_DGRAM, TIMEVAL, WSAETIMEDOUT, WSAHOST_NOT_FOUND, WSAStartup,
    WSA_IO_PENDING, WSADATA,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

use crate::clock::now_unix_ns;

pub const NTP_PORT: u16 = 123;
const NTP_UNIX_DELTA: i64 = 2_208_988_800;
/// 2026-10-28 00:00:00 UTC. Confirmed with DateTimeOffset.ToUnixTimeSeconds.
pub const PIVOT_UNIX: i64 = 1_793_145_600;
const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const SOCKET_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_DELAY_NS: i128 = 15_000_000_000;

#[derive(Clone, Debug)]
pub struct NtpSample {
    /// Add this to the local clock to get the server's time.
    pub offset_ns: i128,
    pub delay_ns: i128,
    pub stratum: u8,
    pub leap: u8,
    pub version: u8,
    pub reference_id: [u8; 4],
    pub server_unix_ns: i128,
}

#[derive(Debug)]
pub enum NtpError {
    BadHost,
    Dns(String),
    NoAddress,
    Timeout,
    Io(String),
    Invalid(&'static str),
    Kiss([u8; 4]),
    Unsynchronized,
}

impl std::fmt::Display for NtpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NtpError::BadHost => formatter.write_str("Enter a hostname or an IP address."),
            NtpError::Dns(message) => formatter.write_str(message),
            NtpError::NoAddress => formatter.write_str("The name did not resolve to an address."),
            NtpError::Timeout => formatter.write_str("Timed out waiting for a reply."),
            NtpError::Io(message) => write!(formatter, "The network query failed: {message}"),
            NtpError::Invalid(message) => formatter.write_str(message),
            NtpError::Kiss(code) => write!(formatter, "The server refused the query ({}).", kiss_label(*code)),
            NtpError::Unsynchronized => formatter.write_str("The server says its clock is not synchronized."),
        }
    }
}

impl std::error::Error for NtpError {}

pub fn format_reference(stratum: u8, id: [u8; 4]) -> String {
    if stratum <= 1 {
        let text: String = id
            .into_iter()
            .filter(|byte| (0x20..0x7f).contains(byte))
            .map(char::from)
            .collect();
        if text.is_empty() {
            format!("{:02x}{:02x}{:02x}{:02x}", id[0], id[1], id[2], id[3])
        } else {
            text
        }
    } else {
        format!("{}.{}.{}.{}", id[0], id[1], id[2], id[3])
    }
}

fn kiss_label(code: [u8; 4]) -> String {
    if code.iter().all(|byte| (0x20..0x7f).contains(byte)) {
        code.into_iter().map(char::from).collect()
    } else {
        format!("{:02X}{:02X}{:02X}{:02X}", code[0], code[1], code[2], code[3])
    }
}

/// Expand a 32-bit NTP second count into the 136-year window centered on
/// [`PIVOT_UNIX`]. The system clock is not used, so a wrong local clock
/// cannot select the wrong NTP era.
pub fn ntp_sec_to_unix(sec32: u32) -> i64 {
    let pivot_ntp = PIVOT_UNIX as u64 + NTP_UNIX_DELTA as u64;
    let mut full = (pivot_ntp & !0xffff_ffff) | u64::from(sec32);
    let half = 1u64 << 31;
    if full.wrapping_add(half) < pivot_ntp {
        full = full.wrapping_add(1u64 << 32);
    } else if full > pivot_ntp.saturating_add(half) {
        full = full.wrapping_sub(1u64 << 32);
    }
    full as i64 - NTP_UNIX_DELTA
}

pub fn unix_ns_to_ntp64(ns: i128) -> (u32, u32) {
    let sec = ns.div_euclid(1_000_000_000);
    let nsec = ns.rem_euclid(1_000_000_000) as u128;
    let ntp_sec = (sec + i128::from(NTP_UNIX_DELTA)) as u64;
    let frac = ((nsec << 32) / 1_000_000_000) as u32;
    (ntp_sec as u32, frac)
}

pub fn ntp64_to_unix_ns(sec: u32, frac: u32) -> i128 {
    let unix_sec = i128::from(ntp_sec_to_unix(sec));
    let nanos = (u128::from(frac) * 1_000_000_000) >> 32;
    unix_sec * 1_000_000_000 + nanos as i128
}

pub fn compute_offset(t1: i128, t2: i128, t3: i128, t4: i128) -> (i128, i128) {
    let offset = ((t2 - t1) + (t3 - t4)) / 2;
    let delay = (t4 - t1) - (t3 - t2);
    (offset, delay)
}

pub fn measure(host: &str) -> Result<NtpSample, NtpError> {
    let Some(host) = crate::config::normalize_server(host) else {
        return Err(NtpError::BadHost);
    };
    let addrs = resolve(&host, DNS_TIMEOUT)?;
    if addrs.is_empty() {
        return Err(NtpError::NoAddress);
    }

    let mut best: Option<NtpSample> = None;
    let mut last = NtpError::NoAddress;
    let mut successes = 0u32;
    let mut only_timeouts = true;

    for (index, addr) in addrs.iter().take(3).copied().enumerate() {
        let attempts = if index == 0 { 2 } else { 1 };
        for _ in 0..attempts {
            match query_once(addr, 4, true) {
                Ok(sample) => {
                    only_timeouts = false;
                    successes += 1;
                    keep_better(&mut best, sample);
                    if successes >= 2 {
                        return Ok(best.unwrap());
                    }
                }
                Err(error) => {
                    if !matches!(error, NtpError::Timeout | NtpError::Io(_)) {
                        only_timeouts = false;
                    }
                    last = error;
                }
            }
        }
        if successes >= 1 {
            break;
        }
    }
    if let Some(sample) = best {
        return Ok(sample);
    }
    if only_timeouts {
        if let Some(addr) = addrs.first().copied() {
            if let Ok(sample) = query_once(addr, 3, true) {
                return Ok(sample);
            }
            // Servers answered a zero transmit timestamp in a live check, which
            // still lets a badly wrong local clock be corrected.
            if let Ok(sample) = query_once(addr, 4, false) {
                return Ok(sample);
            }
        }
    }
    Err(last)
}

fn keep_better(best: &mut Option<NtpSample>, sample: NtpSample) {
    let replace = best.as_ref().map(|current| sample.delay_ns < current.delay_ns).unwrap_or(true);
    if replace {
        *best = Some(sample);
    }
}

pub fn resolve_with_timeout(host: &str, timeout: Duration) -> Result<Vec<SocketAddr>, NtpError> {
    resolve(host, timeout)
}

fn query_once(addr: SocketAddr, version: u8, send_timestamp: bool) -> Result<NtpSample, NtpError> {
    ensure_winsock()?;
    let bind = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let socket = UdpSocket::bind(bind).map_err(|error| NtpError::Io(error.to_string()))?;
    socket.set_read_timeout(Some(SOCKET_TIMEOUT)).map_err(|error| NtpError::Io(error.to_string()))?;
    socket.set_write_timeout(Some(SOCKET_TIMEOUT)).map_err(|error| NtpError::Io(error.to_string()))?;
    socket.connect(addr).map_err(|error| NtpError::Io(error.to_string()))?;

    let mut packet = [0u8; 48];
    packet[0] = (version << 3) | 3;
    let t1 = now_unix_ns();
    if send_timestamp {
        let (sec, frac) = unix_ns_to_ntp64(t1);
        write_be32(&mut packet[40..44], sec);
        write_be32(&mut packet[44..48], frac);
    }
    socket.send(&packet).map_err(|error| NtpError::Io(error.to_string()))?;
    let mut buffer = [0u8; 128];
    let size = match socket.recv(&mut buffer) {
        Ok(size) => size,
        Err(error) if error.kind() == ErrorKind::TimedOut || error.kind() == ErrorKind::WouldBlock => {
            return Err(NtpError::Timeout);
        }
        Err(error) => return Err(NtpError::Io(error.to_string())),
    };
    let t4 = now_unix_ns();
    parse_response(&buffer[..size], &packet, t1, t4, send_timestamp)
}

pub fn parse_response(buf: &[u8], request: &[u8; 48], t1: i128, t4: i128, sent_timestamp: bool) -> Result<NtpSample, NtpError> {
    if buf.len() < 48 {
        return Err(NtpError::Invalid("The server sent a short packet."));
    }
    let leap = buf[0] >> 6;
    let version = (buf[0] >> 3) & 7;
    let mode = buf[0] & 7;
    if version != 3 && version != 4 {
        return Err(NtpError::Invalid("The server spoke an unsupported NTP version."));
    }
    if mode != 4 {
        return Err(NtpError::Invalid("The server did not send an NTP server reply."));
    }
    let stratum = buf[1];
    if stratum == 0 {
        let mut code = [0u8; 4];
        code.copy_from_slice(&buf[12..16]);
        return Err(NtpError::Kiss(code));
    }
    if stratum > 15 || leap == 3 {
        return Err(NtpError::Unsynchronized);
    }
    let expected_origin: &[u8] = if sent_timestamp { &request[40..48] } else { &[0u8; 8] };
    if &buf[24..32] != expected_origin {
        return Err(NtpError::Invalid("The reply did not match this request."));
    }
    if buf[16..24].iter().all(|byte| *byte == 0) {
        return Err(NtpError::Invalid("The server is not synchronized."));
    }
    let t3_sec = read_be32(&buf[40..44]);
    let t3_frac = read_be32(&buf[44..48]);
    if t3_sec == 0 && t3_frac == 0 {
        return Err(NtpError::Invalid("The server did not provide a transmit time."));
    }
    let t2_sec = read_be32(&buf[32..36]);
    let t2_frac = read_be32(&buf[36..40]);
    let t3 = ntp64_to_unix_ns(t3_sec, t3_frac);
    let t2 = if t2_sec == 0 && t2_frac == 0 {
        t3
    } else {
        ntp64_to_unix_ns(t2_sec, t2_frac)
    };
    let (offset, delay) = compute_offset(t1, t2, t3, t4);
    if delay < 0 {
        return Err(NtpError::Invalid("The server timestamps were not usable."));
    }
    if delay > MAX_DELAY_NS {
        return Err(NtpError::Invalid("The round trip was longer than 15 seconds."));
    }
    let mut reference_id = [0u8; 4];
    reference_id.copy_from_slice(&buf[12..16]);
    Ok(NtpSample {
        offset_ns: offset,
        delay_ns: delay,
        stratum,
        leap,
        version,
        reference_id,
        server_unix_ns: t3,
    })
}

fn read_be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn write_be32(bytes: &mut [u8], value: u32) {
    bytes.copy_from_slice(&value.to_be_bytes());
}

fn ensure_winsock() -> Result<(), NtpError> {
    static START: OnceLock<i32> = OnceLock::new();
    let code = *START.get_or_init(|| unsafe {
        let mut data = std::mem::zeroed::<WSADATA>();
        WSAStartup(0x0202, &mut data)
    });
    if code == 0 {
        Ok(())
    } else {
        Err(NtpError::Io(format!("Winsock did not start (error {code}).")))
    }
}

fn resolve(host: &str, timeout: Duration) -> Result<Vec<SocketAddr>, NtpError> {
    ensure_winsock()?;
    let wide: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hints = unsafe { std::mem::zeroed::<ADDRINFOEXW>() };
    hints.ai_family = AF_UNSPEC as i32;
    hints.ai_socktype = SOCK_DGRAM;
    hints.ai_protocol = IPPROTO_UDP;
    let timeval = TIMEVAL {
        tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
        tv_usec: timeout.subsec_micros() as i32,
    };
    // A timeout with a null OVERLAPPED is rejected (WSAEINVAL). The query has
    // to be overlapped, with a manual-reset event, for the timeout to apply.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(NtpError::Dns("Could not wait for the server name.".to_string()));
    }
    let mut overlapped = unsafe { std::mem::zeroed::<OVERLAPPED>() };
    overlapped.hEvent = event;
    let mut result = std::ptr::null_mut();
    let mut query = std::ptr::null_mut();
    let mut code = unsafe {
        GetAddrInfoExW(
            wide.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            &hints,
            &mut result,
            &timeval,
            &overlapped,
            None,
            &mut query,
        )
    };
    if code == WSA_IO_PENDING {
        unsafe { WaitForSingleObject(event, INFINITE) };
        code = unsafe { GetAddrInfoExOverlappedResult(&overlapped) };
    }
    unsafe { CloseHandle(event) };
    let _ = query;
    if code != 0 {
        if !result.is_null() {
            unsafe { FreeAddrInfoExW(result) };
        }
        return Err(dns_error(code));
    }
    let mut addrs = Vec::new();
    unsafe {
        let mut cursor = result;
        while !cursor.is_null() {
            if let Some(addr) = addrinfo_to_socket(cursor) {
                addrs.push(addr);
            }
            cursor = (*cursor).ai_next;
        }
        FreeAddrInfoExW(result);
    }
    if addrs.is_empty() {
        Err(NtpError::NoAddress)
    } else {
        Ok(addrs)
    }
}

fn dns_error(code: i32) -> NtpError {
    if code == WSAETIMEDOUT {
        NtpError::Dns("Timed out looking up the server name.".to_string())
    } else if code == WSAHOST_NOT_FOUND {
        NtpError::Dns("The server name does not exist.".to_string())
    } else {
        NtpError::Dns(format!("Could not look up the server name (Windows error {code})."))
    }
}

unsafe fn addrinfo_to_socket(info: *mut ADDRINFOEXW) -> Option<SocketAddr> {
    if info.is_null() || (*info).ai_addr.is_null() {
        return None;
    }
    let family = (*(*info).ai_addr).sa_family;
    if family == AF_INET as u16 {
        let sin = &*((*info).ai_addr as *const SOCKADDR_IN);
        let raw = unsafe { sin.sin_addr.S_un.S_addr };
        let ip = Ipv4Addr::from(u32::from_be(raw));
        Some(SocketAddr::V4(SocketAddrV4::new(ip, NTP_PORT)))
    } else if family == AF_INET6 as u16 {
        let sin = &*((*info).ai_addr as *const SOCKADDR_IN6);
        let bytes = unsafe { sin.sin6_addr.u.Byte };
        let scope = unsafe { sin.Anonymous.sin6_scope_id };
        let ip = Ipv6Addr::from(bytes);
        Some(SocketAddr::V6(SocketAddrV6::new(ip, NTP_PORT, sin.sin6_flowinfo, scope)))
    } else {
        let _ = family;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pivot_constant_is_the_checked_unix_time() {
        assert_eq!(PIVOT_UNIX, 1_793_145_600);
    }

    #[test]
    fn ntp_era_window_around_the_pivot() {
        let pivot_ntp = (PIVOT_UNIX as u64 + NTP_UNIX_DELTA as u64) as u32;
        assert_eq!(ntp_sec_to_unix(pivot_ntp), PIVOT_UNIX);
        assert_eq!(ntp_sec_to_unix(2_208_988_800), 0);
        // 32-bit wrap is 2036-02-07 06:28:16 UTC, which is inside the pivot window.
        assert_eq!(ntp_sec_to_unix(0), 2_085_978_496);
        assert_eq!(ntp_sec_to_unix(u32::MAX), 2_085_978_495);
    }

    #[test]
    fn timestamp_roundtrip_is_within_one_nanosecond() {
        let original = i128::from(PIVOT_UNIX) * 1_000_000_000 + 123_456_789;
        let (sec, frac) = unix_ns_to_ntp64(original);
        let back = ntp64_to_unix_ns(sec, frac);
        assert!((back - original).abs() <= 1, "{back} vs {original}");
    }

    #[test]
    fn offset_formula_matches_a_hand_calculation() {
        let (offset, delay) = compute_offset(1_000, 1_200, 1_250, 1_400);
        assert_eq!(offset, ((200) + (1_250 - 1_400)) / 2);
        assert_eq!(delay, 400 - 50);
        assert_eq!(offset, 25);
        assert_eq!(delay, 350);
    }

    fn request_with_stamp() -> [u8; 48] {
        let mut request = [0u8; 48];
        request[0] = 0x23;
        request[40..48].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        request
    }

    fn valid_reply(request: &[u8; 48]) -> [u8; 48] {
        let mut reply = [0u8; 48];
        reply[0] = 0x24;
        reply[1] = 2;
        reply[12..16].copy_from_slice(&[1, 2, 3, 4]);
        reply[16..24].copy_from_slice(&[9, 9, 9, 9, 1, 0, 0, 0]);
        reply[24..32].copy_from_slice(&request[40..48]);
        let (sec, frac) = unix_ns_to_ntp64(i128::from(PIVOT_UNIX) * 1_000_000_000);
        write_be32(&mut reply[32..36], sec);
        write_be32(&mut reply[36..40], frac);
        write_be32(&mut reply[40..44], sec);
        write_be32(&mut reply[44..48], frac);
        reply
    }

    #[test]
    fn parser_accepts_a_matching_reply_and_rejects_bad_packets() {
        let request = request_with_stamp();
        let reply = valid_reply(&request);
        let t1 = i128::from(PIVOT_UNIX) * 1_000_000_000 - 20_000_000;
        let t4 = t1 + 10_000_000;
        let sample = parse_response(&reply, &request, t1, t4, true).unwrap();
        assert_eq!(sample.stratum, 2);
        assert!(sample.delay_ns >= 0);

        assert!(parse_response(&reply[..40], &request, t1, t4, true).is_err());
        let mut mode = reply;
        mode[0] = 0x23;
        assert!(parse_response(&mode, &request, t1, t4, true).is_err());
        let mut kiss = reply;
        kiss[1] = 0;
        kiss[12..16].copy_from_slice(b"RATE");
        assert!(matches!(parse_response(&kiss, &request, t1, t4, true), Err(NtpError::Kiss(_))));
        let mut unsync = reply;
        unsync[0] = 0xE4;
        assert!(matches!(parse_response(&unsync, &request, t1, t4, true), Err(NtpError::Unsynchronized)));
        let mut mismatch = reply;
        mismatch[24] ^= 0xff;
        assert!(parse_response(&mismatch, &request, t1, t4, true).is_err());
        let mut slow = reply;
        let sample = parse_response(&slow, &request, t1, t1 + 16_000_000_000, true);
        let _ = &mut slow;
        assert!(sample.is_err());
    }

    #[test]
    fn reference_id_uses_text_for_stratum_one_and_ip_otherwise() {
        assert_eq!(format_reference(1, *b"GOOG"), "GOOG");
        assert_eq!(format_reference(2, [1, 2, 3, 4]), "1.2.3.4");
    }

}
