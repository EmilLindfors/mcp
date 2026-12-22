//! What the board stores.

use core::str::from_utf8;

use mcp_device::fnv1a64;

/// Size when stored.
pub const SIZE: usize = 2048;
const MAGIC: [u8; 4] = *b"set1";
const CHECK: usize = SIZE - 8;

/// Everything that a board needs to serve clients.
#[derive(Clone, Copy, PartialEq)]
pub struct Settings<'a> {
    /// Name of the WiFi network.
    pub ssid: &'a str,
    /// Its password.
    pub password: &'a str,
    /// What clients have to send.
    pub token: &'a str,
    /// Private key, as DER.
    pub key: &'a [u8],
    /// Its certificate, as DER.
    pub certificate: &'a [u8],
}

impl<'a> Settings<'a> {
    /// As it's stored, or nothing if it's too long.
    pub fn to_bytes(&self) -> Option<[u8; SIZE]> {
        let mut bytes = [0; SIZE];
        bytes[..4].copy_from_slice(&MAGIC);
        let mut at = 4;
        for field in [
            self.ssid.as_bytes(),
            self.password.as_bytes(),
            self.token.as_bytes(),
            self.key,
            self.certificate,
        ] {
            let length = u16::try_from(field.len()).ok()?.to_le_bytes();
            let start = at + length.len();
            let end = start + field.len();
            if end > CHECK {
                return None;
            }
            bytes[at..start].copy_from_slice(&length);
            bytes[start..end].copy_from_slice(field);
            at = end;
        }
        let check = fnv1a64(&bytes[..CHECK]);
        bytes[CHECK..].copy_from_slice(&check.to_le_bytes());
        Some(bytes)
    }

    /// Nothing if it was never stored, or is damaged.
    pub fn from_bytes(bytes: &'a [u8; SIZE]) -> Option<Self> {
        let check = fnv1a64(&bytes[..CHECK]).to_le_bytes();
        let mut rest = bytes[..CHECK].strip_prefix(&MAGIC)?;
        if bytes[CHECK..] != check {
            return None;
        }
        let mut field = || {
            let (length, after) = rest.split_first_chunk()?;
            let (field, after) = after.split_at_checked(u16::from_le_bytes(*length).into())?;
            rest = after;
            Some(field)
        };
        Some(Self {
            ssid: from_utf8(field()?).ok()?,
            password: from_utf8(field()?).ok()?,
            token: from_utf8(field()?).ok()?,
            key: field()?,
            certificate: field()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_undamaged_settings_are_used() {
        let settings = Settings {
            ssid: "Bjørk",
            password: "a password",
            token: "0123",
            key: &[1; 121],
            certificate: &[2; 600],
        };
        let mut bytes = settings.to_bytes().unwrap();
        assert!(Settings::from_bytes(&bytes) == Some(settings));
        for at in 0..SIZE {
            bytes[at] ^= 1;
            assert!(Settings::from_bytes(&bytes).is_none(), "{at}");
            bytes[at] ^= 1;
        }
        assert!(Settings::from_bytes(&[0xff; SIZE]).is_none());
        assert!(Settings::from_bytes(&[0; SIZE]).is_none());
        let long = Settings {
            certificate: &[2; SIZE],
            ..settings
        };
        assert!(long.to_bytes().is_none());
    }
}
