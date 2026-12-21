//! Optional per-frame integrity (SPEC §7): a 16-byte truncated
//! HMAC-SHA256 over `header || cbor`, appended to the frame.
//!
//! Signing is a deployment-wide setting; there is no in-band marker.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::{Error, HMAC_LEN};

type HmacSha256 = Hmac<Sha256>;

fn mac(secret: &[u8]) -> HmacSha256 {
    // HMAC accepts keys of any length; this cannot fail.
    HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length")
}

/// Compute the truncated tag for `frame`.
pub fn tag(secret: &[u8], frame: &[u8]) -> [u8; HMAC_LEN] {
    let mut m = mac(secret);
    m.update(frame);
    let full = m.finalize().into_bytes();
    let mut out = [0u8; HMAC_LEN];
    out.copy_from_slice(&full[..HMAC_LEN]);
    out
}

/// Append the tag to a frame of `len` bytes held in `buf`. Returns the new length.
pub fn sign_in_place(secret: &[u8], buf: &mut [u8], len: usize) -> Result<usize, Error> {
    let t = tag(secret, &buf[..len]);
    buf.get_mut(len..len + HMAC_LEN)
        .ok_or(Error::BufferFull)?
        .copy_from_slice(&t);
    Ok(len + HMAC_LEN)
}

/// Verify and strip the tag in constant time. Returns the unsigned frame.
pub fn verify<'a>(secret: &[u8], signed: &'a [u8]) -> Result<&'a [u8], Error> {
    if signed.len() < crate::HEADER_LEN + HMAC_LEN {
        return Err(Error::Hmac);
    }
    let (frame, sig) = signed.split_at(signed.len() - HMAC_LEN);
    let mut m = mac(secret);
    m.update(frame);
    m.verify_truncated_left(sig).map_err(|_| Error::Hmac)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_and_tamper() {
        let secret = b"0123456789abcdef0123456789abcdef";
        let mut buf = [0u8; 64];
        buf[..7].copy_from_slice(&[1, 1, 0, 1, 0x7a, 0x22, 0xa0]);
        let n = sign_in_place(secret, &mut buf, 7).unwrap();
        assert_eq!(verify(secret, &buf[..n]).unwrap(), &buf[..7]);
        buf[6] = 0xa1;
        assert_eq!(verify(secret, &buf[..n]), Err(Error::Hmac));
    }
}
