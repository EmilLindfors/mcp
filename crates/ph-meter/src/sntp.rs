//! The time from a server on the network, for the date of a calibration.
//!
//! Anyone on the way to the server can change the answer. That's good enough for
//! a date, but not for checking certificates.

/// Size of a request and of the part of a reply that counts.
pub const PACKET: usize = 48;
/// From 1900 to 1970.
const TO_UNIX: u64 = 2_208_988_800;

/// Ask for the time. `nonce` must be random, to recognise the reply.
pub fn request(nonce: u64) -> [u8; PACKET] {
    let mut packet = [0; PACKET];
    // Version 4, from a client.
    packet[0] = 0x23;
    packet[40..].copy_from_slice(&nonce.to_be_bytes());
    packet
}

/// Seconds since 1970, if this is a usable reply to that request.
pub fn unix_time(reply: &[u8], nonce: u64) -> Option<u64> {
    let reply = reply.get(..PACKET)?;
    let (leap, mode, stratum) = (reply[0] >> 6, reply[0] & 7, reply[1]);
    // The server has no time itself, or refuses.
    if leap == 3 || mode != 4 || !(1..16).contains(&stratum) || reply[24..32] != nonce.to_be_bytes()
    {
        return None;
    }
    let mut seconds = [0; 4];
    seconds.copy_from_slice(&reply[40..44]);
    let seconds = u64::from(u32::from_be_bytes(seconds));
    // The count starts over in 2036.
    let era = if seconds < 1 << 31 { 1 << 32 } else { 0 };
    (seconds != 0).then(|| seconds + era - TO_UNIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(first: u8, stratum: u8, nonce: u64, seconds: u32) -> [u8; PACKET] {
        let mut packet = [0; PACKET];
        (packet[0], packet[1]) = (first, stratum);
        packet[24..32].copy_from_slice(&nonce.to_be_bytes());
        packet[40..44].copy_from_slice(&seconds.to_be_bytes());
        packet
    }

    #[test]
    fn only_a_reply_to_the_request_counts() {
        let nonce = 0x0123_4567_89ab_cdef;
        assert_eq!(request(nonce)[40..], nonce.to_be_bytes());
        // 2026-12-22.
        let now = (1_797_897_600 + TO_UNIX) as u32;
        let good = reply(0x24, 2, nonce, now);
        assert_eq!(unix_time(&good, nonce), Some(1_797_897_600));
        assert_eq!(unix_time(&good, nonce + 1), None);
        assert_eq!(unix_time(&good[..47], nonce), None);
        assert_eq!(unix_time(&reply(0xe4, 2, nonce, now), nonce), None);
        assert_eq!(unix_time(&reply(0x24, 0, nonce, now), nonce), None);
        assert_eq!(unix_time(&reply(0x23, 2, nonce, now), nonce), None);
        assert_eq!(unix_time(&reply(0x24, 2, nonce, 0), nonce), None);
        // 2036-02-07, after the count has started over.
        let later = unix_time(&reply(0x24, 2, nonce, 100), nonce);
        assert_eq!(later, Some(2_085_978_596));
    }
}
