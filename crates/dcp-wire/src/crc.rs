//! CRC-16/CCITT (poly `0x1021`, init `0xFFFF`, no reflection, no xor-out).
//!
//! DCP uses the same CRC twice: as the intent identifier (`crc16(name)`) and
//! as the line checksum in UART framing.

/// CRC-16/CCITT over `data`. Usable in `const` context.
pub const fn crc16_ccitt(data: &[u8]) -> u16 {
    crc16_update(0xFFFF, data)
}

/// Continue a CRC-16/CCITT computation from a previous value.
pub const fn crc16_update(mut crc: u16, data: &[u8]) -> u16 {
    let mut i = 0;
    while i < data.len() {
        crc ^= (data[i] as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            bit += 1;
        }
        i += 1;
    }
    crc
}

/// The on-wire identifier of an intent or event: `CRC-16/CCITT(name)`.
///
/// Evaluate it at compile time to keep names out of the firmware image:
///
/// ```
/// const SET_BRIGHTNESS: u16 = dcp_wire::intent_id("set_brightness");
/// ```
pub const fn intent_id(name: &str) -> u16 {
    crc16_ccitt(name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_value() {
        // Standard CRC-16/CCITT-FALSE check value.
        assert_eq!(crc16_ccitt(b"123456789"), 0x29B1);
    }

    #[test]
    fn incremental_matches_one_shot() {
        let a = crc16_update(crc16_update(0xFFFF, b"set_"), b"color");
        assert_eq!(a, intent_id("set_color"));
    }
}
