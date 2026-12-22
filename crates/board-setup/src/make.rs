//! The key, the certificate and the token.
#![allow(unsafe_code, reason = "calls Mbed TLS")]

use core::ffi::{c_char, c_int, c_void};
use core::fmt::{self, Write};

use mbedtls_rs::Tls;
use mbedtls_rs::sys::*;
use mcp_device::fnv1a64;
use mcp_device::json::{Escaper, SliceWriter};

use crate::{ANSWER, Name, Request, Settings, names};

/// An error code of Mbed TLS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Error(pub c_int);

/// What a board has made for itself.
pub struct Made {
    token: [u8; 32],
    key: [u8; 160],
    key_length: usize,
    certificate: [u8; 1024],
    certificate_length: usize,
}

type Random<'a> = &'a mut dyn FnMut(&mut [u8]);

/// Make a token, a key and a certificate that is valid for these names only.
///
/// `random` must be fit for keys.
pub fn make(_tls: &Tls<'_>, request: &Request, mut random: Random<'_>) -> Result<Made, Error> {
    let mut made = Made {
        token: [0; 32],
        key: [0; 160],
        key_length: 0,
        certificate: [0; 1024],
        certificate_length: 0,
    };
    let mut secret = [0; 16];
    random(&mut secret);
    hex(&secret, &mut made.token);

    let mut serial = [0; 16];
    random(&mut serial);
    // Positive, and without a zero in front.
    serial[0] = serial[0] & 0x7f | 0x40;

    let mut alternatives = [mbedtls_x509_san_list::default(); 4];
    let mut addresses = [[0; 4]; 4];
    let mut count = 0;
    let slots = alternatives.iter_mut().zip(&mut addresses);
    for (name, (slot, address)) in names(request.names()).flatten().zip(slots) {
        let (kind, bytes) = match name {
            Name::Dns(name) => (MBEDTLS_X509_SAN_DNS_NAME, name.as_bytes()),
            Name::Address(ip) => {
                *address = ip.octets();
                (MBEDTLS_X509_SAN_IP_ADDRESS, &address[..])
            }
        };
        slot.node.type_ = kind as c_int;
        slot.node.san.unstructured_name = mbedtls_x509_buf {
            tag: 0,
            len: bytes.len(),
            p: bytes.as_ptr().cast_mut(),
        };
        count += 1;
    }
    for i in 1..count {
        alternatives[i - 1].next = &raw mut alternatives[i];
    }

    let mut usage = mbedtls_asn1_sequence::default();
    // serverAuth
    let oid = [0x2b, 6, 1, 5, 5, 7, 3, 1];
    usage.buf = mbedtls_asn1_buf {
        tag: MBEDTLS_ASN1_OID as c_int,
        len: oid.len(),
        p: oid.as_ptr().cast_mut(),
    };
    // Its own name. If two certificates have the same one, OpenSSL and Node only
    // look at the first.
    let mut name = *b"CN=mcp-0123456789abcdef\0";
    hex(&serial[..8], &mut name[7..23]);
    let rng: *mut c_void = (&raw mut random).cast();

    let mut pair = Pair::new();
    let (key, writer) = (&raw mut pair.key, &raw mut pair.writer);
    // SAFETY: `Pair::new` has initialised both. Everything they point to outlives
    // the last call here, and Mbed TLS only reads from what was cast to `*mut`.
    // `rng` points to `random`, which nothing else uses meanwhile, as `fill`
    // expects. The two buffers are as long as stated.
    unsafe {
        let kind = mbedtls_pk_info_from_type(mbedtls_pk_type_t_MBEDTLS_PK_ECKEY);
        check(mbedtls_pk_setup(key, kind))?;
        check(mbedtls_ecp_gen_key(
            mbedtls_ecp_group_id_MBEDTLS_ECP_DP_SECP256R1,
            (*key).private_pk_ctx.cast(),
            Some(fill),
            rng,
        ))?;
        mbedtls_x509write_crt_set_version(writer, MBEDTLS_X509_CRT_VERSION_3 as c_int);
        mbedtls_x509write_crt_set_md_alg(writer, mbedtls_md_type_t_MBEDTLS_MD_SHA256);
        mbedtls_x509write_crt_set_subject_key(writer, key);
        mbedtls_x509write_crt_set_issuer_key(writer, key);
        check(mbedtls_x509write_crt_set_subject_name(
            writer,
            name.as_ptr().cast::<c_char>(),
        ))?;
        check(mbedtls_x509write_crt_set_issuer_name(
            writer,
            name.as_ptr().cast::<c_char>(),
        ))?;
        check(mbedtls_x509write_crt_set_serial_raw(
            writer,
            serial.as_mut_ptr(),
            serial.len(),
        ))?;
        // Only clients that were given it trust it, so it needs no end. This is the
        // latest that every client can read.
        check(mbedtls_x509write_crt_set_validity(
            writer,
            c"20260101000000".as_ptr(),
            c"20491231235959".as_ptr(),
        ))?;
        // It can't sign others, so a stolen key can't imitate other servers.
        check(mbedtls_x509write_crt_set_basic_constraints(writer, 0, -1))?;
        check(mbedtls_x509write_crt_set_key_usage(
            writer,
            MBEDTLS_X509_KU_DIGITAL_SIGNATURE,
        ))?;
        check(mbedtls_x509write_crt_set_ext_key_usage(
            writer,
            &raw const usage,
        ))?;
        check(mbedtls_x509write_crt_set_subject_alternative_name(
            writer,
            alternatives.as_ptr(),
        ))?;
        let length = mbedtls_pk_write_key_der(key, made.key.as_mut_ptr(), made.key.len());
        made.key_length = to_front(&mut made.key, length)?;
        let length = mbedtls_x509write_crt_der(
            writer,
            made.certificate.as_mut_ptr(),
            made.certificate.len(),
            Some(fill),
            rng,
        );
        made.certificate_length = to_front(&mut made.certificate, length)?;
    }
    Ok(made)
}

/// A key and a certificate writer, which free what they have allocated.
struct Pair {
    key: mbedtls_pk_context,
    writer: mbedtls_x509write_cert,
}

impl Pair {
    fn new() -> Self {
        let mut pair = Pair {
            key: Default::default(),
            writer: Default::default(),
        };
        // SAFETY: both only set the fields of what they're given, to values that
        // don't depend on its address, so it can be moved afterwards.
        unsafe {
            mbedtls_pk_init(&raw mut pair.key);
            mbedtls_x509write_crt_init(&raw mut pair.writer);
        }
        pair
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        // SAFETY: `new` has initialised both, and this is the last use.
        unsafe {
            mbedtls_x509write_crt_free(&raw mut self.writer);
            mbedtls_pk_free(&raw mut self.key);
        }
    }
}

fn hex(bytes: &[u8], to: &mut [u8]) {
    for (byte, digits) in bytes.iter().zip(to.chunks_exact_mut(2)) {
        for (digit, half) in digits.iter_mut().zip([byte >> 4, byte & 15]) {
            *digit = b"0123456789abcdef"[usize::from(half)];
        }
    }
}

fn check(code: c_int) -> Result<(), Error> {
    if code == 0 { Ok(()) } else { Err(Error(code)) }
}

/// Mbed TLS writes at the end of a buffer, and returns the length or an error.
fn to_front(buffer: &mut [u8], length: c_int) -> Result<usize, Error> {
    let length = usize::try_from(length).map_err(|_| Error(length))?;
    buffer.copy_within(buffer.len() - length.., 0);
    Ok(length)
}

/// Fill a buffer of Mbed TLS.
///
/// # Safety
///
/// `random` must point to a [`Random`], and `to` to `length` writable bytes.
unsafe extern "C" fn fill(random: *mut c_void, to: *mut u8, length: usize) -> c_int {
    // SAFETY: as the caller promises. The bytes may be uninitialised for Rust, so
    // they are set first.
    let (random, to) = unsafe {
        to.write_bytes(0, length);
        let random = &mut *random.cast::<Random<'_>>();
        (random, core::slice::from_raw_parts_mut(to, length))
    };
    random(to);
    0
}

impl Made {
    /// Everything that has to be stored.
    pub fn settings<'a>(&'a self, request: &'a Request) -> Settings<'a> {
        Settings {
            ssid: request.ssid(),
            password: request.password(),
            token: core::str::from_utf8(&self.token).unwrap_or(""),
            key: &self.key[..self.key_length],
            certificate: &self.certificate[..self.certificate_length],
        }
    }

    /// The answer to the computer, without the key. See [`checked`](crate::checked).
    pub fn answer<'a>(&self, buffer: &'a mut [u8; ANSWER]) -> Option<&'a str> {
        let mut to = SliceWriter::new(buffer);
        let token = core::str::from_utf8(&self.token).ok()?;
        let certificate = Pem(&self.certificate[..self.certificate_length]);
        write!(to, "{{\"made\":{{\"token\":\"{token}\",\"certificate\":\"").ok()?;
        write!(Escaper(&mut to), "{certificate}").ok()?;
        to.write_str("\"}}").ok()?;
        let sum = fnv1a64(to.as_bytes());
        write!(to, " {sum:016x}").ok()?;
        let length = to.as_bytes().len();
        core::str::from_utf8(&buffer[..length]).ok()
    }
}

/// A certificate as text.
struct Pem<'a>(&'a [u8]);

impl fmt::Display for Pem<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        f.write_str("-----BEGIN CERTIFICATE-----\n")?;
        for line in self.0.chunks(48) {
            for group in line.chunks(3) {
                let byte = |i| u32::from(group.get(i).copied().unwrap_or(0));
                let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
                for i in 0..4 {
                    let digit = DIGITS[(bits >> (18 - 6 * i) & 63) as usize];
                    f.write_char(if i <= group.len() { digit.into() } else { '=' })?;
                }
            }
            f.write_char('\n')?;
        }
        f.write_str("-----END CERTIFICATE-----\n")
    }
}
