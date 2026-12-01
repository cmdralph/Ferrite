//! A minimal, bounds-checked DER reader that extracts display fields from
//! an X.509 certificate (RFC 5280 §4.1): serial number, issuer, validity,
//! subject and subjectAltName. Certificate *verification* is done by
//! rustls/webpki; this is only for the security UI and devtools.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::response::CertificateInfo;

const TAG_INTEGER: u8 = 0x02;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_OID: u8 = 0x06;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_SET: u8 = 0x31;
const TAG_UTC_TIME: u8 = 0x17;
const TAG_GENERALIZED_TIME: u8 = 0x18;
const TAG_BOOLEAN: u8 = 0x01;

/// One DER TLV.
#[derive(Clone, Copy, Debug)]
struct Tlv<'a> {
    tag: u8,
    value: &'a [u8],
}

/// A cursor over consecutive TLVs.
struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Reads the next TLV (single-byte tags, definite lengths up to 4
    /// length octets, as DER requires).
    fn next(&mut self) -> Option<Tlv<'a>> {
        let tag = *self.data.first()?;
        if tag & 0x1f == 0x1f {
            return None;
        }
        let first_len = *self.data.get(1)?;
        let (len, header) = if first_len & 0x80 == 0 {
            (usize::from(first_len), 2usize)
        } else {
            let count = usize::from(first_len & 0x7f);
            if count == 0 || count > 4 {
                return None;
            }
            let mut len = 0usize;
            for i in 0..count {
                len = (len << 8) | usize::from(*self.data.get(2 + i)?);
            }
            (len, 2 + count)
        };
        let end = header.checked_add(len)?;
        let value = self.data.get(header..end)?;
        self.data = self.data.get(end..)?;
        Some(Tlv { tag, value })
    }

    /// Reads the next TLV and requires `tag`.
    fn expect(&mut self, tag: u8) -> Option<Tlv<'a>> {
        let tlv = self.next()?;
        (tlv.tag == tag).then_some(tlv)
    }
}

/// Decodes a DER OID into dotted form.
fn oid_to_string(bytes: &[u8]) -> Option<String> {
    let first = *bytes.first()?;
    let arc0 = u64::from(first / 40).min(2);
    let mut parts = vec![arc0, u64::from(first) - arc0 * 40];
    let mut value: u64 = 0;
    let mut in_progress = false;
    for &b in bytes.get(1..)? {
        if value > (u64::MAX >> 7) {
            return None;
        }
        value = (value << 7) | u64::from(b & 0x7f);
        in_progress = true;
        if b & 0x80 == 0 {
            parts.push(value);
            value = 0;
            in_progress = false;
        }
    }
    if in_progress {
        return None;
    }
    Some(
        parts
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("."),
    )
}

/// The short name for well-known attribute types (RFC 4514 §3).
fn attribute_name(oid: &str) -> String {
    match oid {
        "2.5.4.3" => "CN".into(),
        "2.5.4.6" => "C".into(),
        "2.5.4.7" => "L".into(),
        "2.5.4.8" => "ST".into(),
        "2.5.4.9" => "STREET".into(),
        "2.5.4.10" => "O".into(),
        "2.5.4.11" => "OU".into(),
        "2.5.4.5" => "SERIALNUMBER".into(),
        "0.9.2342.19200300.100.1.25" => "DC".into(),
        "0.9.2342.19200300.100.1.1" => "UID".into(),
        "1.2.840.113549.1.9.1" => "emailAddress".into(),
        other => other.to_string(),
    }
}

/// Decodes the common ASN.1 string types.
fn decode_string(tlv: Tlv<'_>) -> String {
    match tlv.tag {
        // UTF8String, PrintableString, IA5String, VisibleString,
        // NumericString.
        0x0c | 0x13 | 0x16 | 0x1a | 0x12 => String::from_utf8_lossy(tlv.value).into_owned(),
        // TeletexString: treated as Latin-1.
        0x14 => tlv.value.iter().map(|&b| char::from(b)).collect(),
        // BMPString: UTF-16BE.
        0x1e => {
            let units: Vec<u16> = tlv
                .value
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            String::from_utf16_lossy(&units)
        }
        // UniversalString: UTF-32BE.
        0x1c => tlv
            .value
            .as_chunks::<4>()
            .0
            .iter()
            .map(|quad| {
                char::from_u32(u32::from_be_bytes(*quad)).unwrap_or(char::REPLACEMENT_CHARACTER)
            })
            .collect(),
        _ => tlv
            .value
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
    }
}

/// Formats a Name (RDNSequence) as `CN=..., O=..., C=...`, most specific
/// first as in RFC 4514.
fn format_name(name: &[u8]) -> Option<String> {
    let mut rdns = Vec::new();
    let mut reader = Reader::new(name);
    let mut guard = 0;
    while !reader.is_empty() {
        guard += 1;
        if guard > 256 {
            return None;
        }
        let set = reader.expect(TAG_SET)?;
        let mut attrs = Reader::new(set.value);
        let mut parts = Vec::new();
        while !attrs.is_empty() {
            let atv = attrs.expect(TAG_SEQUENCE)?;
            let mut fields = Reader::new(atv.value);
            let oid = oid_to_string(fields.expect(TAG_OID)?.value)?;
            let value = decode_string(fields.next()?);
            parts.push(format!("{}={}", attribute_name(&oid), value));
        }
        rdns.push(parts.join("+"));
    }
    rdns.reverse();
    Some(rdns.join(", "))
}

/// Formats UTCTime/GeneralizedTime as `YYYY-MM-DD HH:MM:SS UTC`.
fn format_time(tlv: Tlv<'_>) -> Option<String> {
    let text = std::str::from_utf8(tlv.value).ok()?;
    let digits = text.trim_end_matches('Z');
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, rest) = match tlv.tag {
        TAG_UTC_TIME => {
            let yy: u32 = digits.get(..2)?.parse().ok()?;
            // RFC 5280 §4.1.2.5.1.
            (
                if yy >= 50 { 1900 + yy } else { 2000 + yy },
                digits.get(2..)?,
            )
        }
        TAG_GENERALIZED_TIME => (digits.get(..4)?.parse().ok()?, digits.get(4..)?),
        _ => return None,
    };
    let field = |i: usize| rest.get(i..i + 2);
    Some(format!(
        "{year:04}-{}-{} {}:{}:{} UTC",
        field(0)?,
        field(2)?,
        field(4)?,
        field(6)?,
        field(8).unwrap_or("00")
    ))
}

/// Extracts subjectAltName dNSName and iPAddress entries (RFC 5280
/// §4.2.1.6) from the extensions block.
fn subject_alt_names(extensions: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut outer = Reader::new(extensions);
    let Some(list) = outer.expect(TAG_SEQUENCE) else {
        return names;
    };
    let mut reader = Reader::new(list.value);
    while let Some(extension) = reader.expect(TAG_SEQUENCE) {
        let mut fields = Reader::new(extension.value);
        let Some(oid) = fields.expect(TAG_OID).and_then(|t| oid_to_string(t.value)) else {
            continue;
        };
        if oid != "2.5.29.17" {
            continue;
        }
        let mut value = fields.next();
        if value.is_some_and(|t| t.tag == TAG_BOOLEAN) {
            value = fields.next();
        }
        let Some(octets) = value.filter(|t| t.tag == TAG_OCTET_STRING) else {
            continue;
        };
        let mut general_names_reader = Reader::new(octets.value);
        let Some(general_names) = general_names_reader.expect(TAG_SEQUENCE) else {
            continue;
        };
        let mut gn = Reader::new(general_names.value);
        while let Some(name) = gn.next() {
            match name.tag {
                // [2] dNSName (IMPLICIT IA5String).
                0x82 => names.push(String::from_utf8_lossy(name.value).into_owned()),
                // [7] iPAddress.
                0x87 => match name.value.len() {
                    4 => {
                        if let Ok(octets) = <[u8; 4]>::try_from(name.value) {
                            names.push(Ipv4Addr::from(octets).to_string());
                        }
                    }
                    16 => {
                        if let Ok(octets) = <[u8; 16]>::try_from(name.value) {
                            names.push(Ipv6Addr::from(octets).to_string());
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            if names.len() > 1000 {
                break;
            }
        }
    }
    names
}

/// Parses the display fields of a DER-encoded certificate. Returns `None`
/// if the structure is not a well-formed X.509 certificate.
pub(crate) fn parse_certificate(der: &[u8]) -> Option<CertificateInfo> {
    let mut top = Reader::new(der);
    let certificate = top.expect(TAG_SEQUENCE)?;
    let mut cert_fields = Reader::new(certificate.value);
    let tbs = cert_fields.expect(TAG_SEQUENCE)?;
    let mut tbs_fields = Reader::new(tbs.value);
    let mut next = tbs_fields.next()?;
    // version [0] EXPLICIT, optional.
    if next.tag == 0xa0 {
        next = tbs_fields.next()?;
    }
    if next.tag != TAG_INTEGER {
        return None;
    }
    let serial_number = next
        .value
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let _signature = tbs_fields.expect(TAG_SEQUENCE)?;
    let issuer = format_name(tbs_fields.expect(TAG_SEQUENCE)?.value)?;
    let validity = tbs_fields.expect(TAG_SEQUENCE)?;
    let mut validity_fields = Reader::new(validity.value);
    let not_before = validity_fields.next().and_then(format_time);
    let not_after = validity_fields.next().and_then(format_time);
    let subject = format_name(tbs_fields.expect(TAG_SEQUENCE)?.value)?;
    let _spki = tbs_fields.expect(TAG_SEQUENCE)?;
    let mut subject_alt_names = Vec::new();
    while let Some(field) = tbs_fields.next() {
        // extensions [3] EXPLICIT.
        if field.tag == 0xa3 {
            subject_alt_names = self::subject_alt_names(field.value);
        }
    }
    Some(CertificateInfo {
        subject,
        issuer,
        not_before,
        not_after,
        subject_alt_names,
        serial_number,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal DER encoder for building test certificates.
    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = value.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.extend([0x81, len as u8]);
        } else {
            out.extend([0x82, (len >> 8) as u8, len as u8]);
        }
        out.extend_from_slice(value);
        out
    }

    fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
        tlv(TAG_SEQUENCE, &parts.concat())
    }

    fn name(pairs: &[(&[u8], &str)]) -> Vec<u8> {
        let rdns: Vec<Vec<u8>> = pairs
            .iter()
            .map(|(oid, v)| tlv(TAG_SET, &seq(&[tlv(TAG_OID, oid), tlv(0x0c, v.as_bytes())])))
            .collect();
        seq(&rdns)
    }

    fn sample_certificate() -> Vec<u8> {
        const CN: &[u8] = &[0x55, 0x04, 0x03];
        const O: &[u8] = &[0x55, 0x04, 0x0a];
        const C: &[u8] = &[0x55, 0x04, 0x06];
        let san = seq(&[
            tlv(0x82, b"example.com"),
            tlv(0x82, b"www.example.com"),
            tlv(0x87, &[93, 184, 216, 34]),
        ]);
        let extension = seq(&[
            tlv(TAG_OID, &[0x55, 0x1d, 0x11]),
            tlv(TAG_OCTET_STRING, &san),
        ]);
        let extensions = tlv(0xa3, &seq(&[extension]));
        let tbs = seq(&[
            tlv(0xa0, &tlv(TAG_INTEGER, &[2])),
            tlv(TAG_INTEGER, &[0x01, 0xab]),
            seq(&[tlv(
                TAG_OID,
                &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02],
            )]),
            name(&[(C, "US"), (O, "Example CA")]),
            seq(&[
                tlv(TAG_UTC_TIME, b"250101000000Z"),
                tlv(TAG_GENERALIZED_TIME, b"20260101120000Z"),
            ]),
            name(&[(O, "Example Inc"), (CN, "example.com")]),
            seq(&[seq(&[tlv(TAG_OID, &[0x2a])]), tlv(0x03, &[0, 1, 2])]),
            extensions,
        ]);
        seq(&[tbs, seq(&[tlv(TAG_OID, &[0x2a])]), tlv(0x03, &[0, 9])])
    }

    #[test]
    fn parses_display_fields() {
        let info = parse_certificate(&sample_certificate()).unwrap();
        assert_eq!(info.subject, "CN=example.com, O=Example Inc");
        assert_eq!(info.issuer, "O=Example CA, C=US");
        assert_eq!(info.not_before.as_deref(), Some("2025-01-01 00:00:00 UTC"));
        assert_eq!(info.not_after.as_deref(), Some("2026-01-01 12:00:00 UTC"));
        assert_eq!(info.serial_number, "01:AB");
        assert_eq!(
            info.subject_alt_names,
            vec!["example.com", "www.example.com", "93.184.216.34"]
        );
    }

    #[test]
    fn hostile_der_never_panics() {
        let cert = sample_certificate();
        for len in 0..cert.len() {
            let _ = parse_certificate(&cert[..len]);
        }
        let mut mutated = cert.clone();
        for i in 0..mutated.len() {
            mutated[i] ^= 0xff;
            let _ = parse_certificate(&mutated);
            mutated[i] ^= 0xff;
        }
        assert!(parse_certificate(&[0x30, 0x84, 0xff, 0xff, 0xff, 0xff]).is_none());
        assert!(parse_certificate(&[]).is_none());
        assert_eq!(
            oid_to_string(&[0x2a, 0x86, 0x48]).as_deref(),
            Some("1.2.840")
        );
        assert_eq!(oid_to_string(&[0x2a, 0x86]), None);
        assert_eq!(
            oid_to_string(&[0x55, 0x1d, 0x11]).as_deref(),
            Some("2.5.29.17")
        );
    }
}
