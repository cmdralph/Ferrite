//! Pseudo-attributes of processing instructions such as `xml-stylesheet`
//! (Associating Style Sheets with XML documents 1.0, Second Edition, §2,
//! productions \[2\]–\[4\]), as used by CSSOM §6.3.2 "The xml-stylesheet
//! processing instruction".

use crate::chars::first_invalid_char;
use crate::cursor::Cur;

/// Parse the data of a processing instruction as pseudo-attributes
/// (`(PseudoAtt (S PseudoAtt)*)? S?`). Values have their character
/// references and predefined entity references decoded. `None` if the data
/// does not match the grammar (a style sheet PI is then ignored).
pub fn parse_pseudo_attributes(data: &str) -> Option<Vec<(String, String)>> {
    let mut c = Cur::new(data, 0);
    let mut out: Vec<(String, String)> = Vec::new();
    loop {
        let had_space = c.skip_s();
        if c.eof() {
            return Some(out);
        }
        if !had_space && !out.is_empty() {
            return None;
        }
        let name = c.name()?;
        c.skip_s();
        if !c.eat("=") {
            return None;
        }
        c.skip_s();
        let q = c.peek_byte().filter(|&b| b == b'"' || b == b'\'')?;
        c.i += 1;
        let quote = if q == b'"' { "\"" } else { "'" };
        let raw = c.until(quote)?;
        if raw.contains('<') || first_invalid_char(raw).is_some() {
            return None;
        }
        let value = decode_references(raw)?;
        if !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), value));
        }
    }
}

/// Decode `CharRef` and `PredefEntityRef` (production \[4\]); any other
/// `&` makes the value invalid.
fn decode_references(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(rest.get(..i)?);
        rest = rest.get(i + 1..)?;
        let end = rest.find(';')?;
        let name = rest.get(..end)?;
        rest = rest.get(end + 1..)?;
        let ch = match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "apos" => '\'',
            "quot" => '"',
            _ => {
                let n = if let Some(hex) = name.strip_prefix("#x") {
                    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return None;
                    }
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    let dec = name.strip_prefix('#')?;
                    if dec.is_empty() || !dec.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    dec.parse::<u32>().ok()?
                };
                char::from_u32(n).filter(|&c| crate::chars::is_xml_char(c))?
            }
        };
        out.push(ch);
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pseudo_attributes() {
        let p = parse_pseudo_attributes(r#" type="text/css" href='a&amp;b.css'  media="screen" "#)
            .unwrap();
        assert_eq!(
            p,
            vec![
                ("type".to_string(), "text/css".to_string()),
                ("href".to_string(), "a&b.css".to_string()),
                ("media".to_string(), "screen".to_string()),
            ]
        );
        assert_eq!(parse_pseudo_attributes("").unwrap(), vec![]);
        assert!(parse_pseudo_attributes("href=x").is_none());
        assert!(parse_pseudo_attributes("href='a'type='b'").is_none());
        assert!(parse_pseudo_attributes("href='&bogus;'").is_none());
        assert!(parse_pseudo_attributes("href='<'").is_none());
        assert_eq!(
            parse_pseudo_attributes("href='&#x41;&#66;'").unwrap()[0].1,
            "AB"
        );
    }
}
