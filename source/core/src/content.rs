//! Reading and writing content streams without losing inline images.
//!
//! lopdf skips most inline images (BI … ID … EI) when it decodes a content
//! stream and can't write back the ones it reads, so an edit would lose them
//! and leave a broken stream. Here an inline image is ONE operation, "BI",
//! whose only operand is the string of bytes between BI and EI, kept as is.

use lopdf::content::{Content, Operation};
use lopdf::{Document as PdfDoc, Object, ObjectId, StringFormat};

use crate::error::EngineError;

fn space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn delimiter(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

/// The next token at or after `i`, as (start, end); comments are skipped.
fn token(d: &[u8], mut i: usize) -> Option<(usize, usize)> {
    loop {
        while i < d.len() && space(d[i]) {
            i += 1;
        }
        if d.get(i) != Some(&b'%') {
            break;
        }
        while i < d.len() && !matches!(d[i], b'\n' | b'\r') {
            i += 1;
        }
    }
    let start = i;
    match *d.get(i)? {
        b'(' => {
            let mut depth = 0;
            while i < d.len() {
                match d[i] {
                    b'\\' => i += 1,
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    break;
                }
            }
        }
        b'<' if d.get(i + 1) == Some(&b'<') => i += 2,
        b'<' => {
            while i < d.len() && d[i] != b'>' {
                i += 1;
            }
            i += 1;
        }
        b if delimiter(b) && b != b'/' => i += 1,
        _ => {
            i += 1;
            while i < d.len() && !space(d[i]) && !delimiter(d[i]) {
                i += 1;
            }
        }
    }
    Some((start, i.min(d.len())))
}

/// Data length of an unfiltered image, when its dictionary tells it.
fn plain_length(dict: &[u8]) -> Option<usize> {
    let mut words = vec![];
    let mut i = 0;
    while let Some((s, e)) = token(dict, i) {
        words.push(&dict[s..e]);
        i = e;
    }
    let get = |a: &[u8], b: &[u8]| words.iter().position(|w| *w == a || *w == b).and_then(|p| words.get(p + 1).copied());
    let n = |a: &[u8], b: &[u8]| get(a, b).and_then(|w| std::str::from_utf8(w).ok()?.parse::<usize>().ok());
    if get(b"/F", b"/Filter").is_some() {
        return None;
    }
    let bits = if get(b"/IM", b"/ImageMask") == Some(b"true") {
        1
    } else {
        let colours = match get(b"/CS", b"/ColorSpace")? {
            b"/G" | b"/DeviceGray" | b"[" => 1, // "[": an Indexed space
            b"/RGB" | b"/DeviceRGB" => 3,
            b"/CMYK" | b"/DeviceCMYK" => 4,
            _ => return None,
        };
        colours * n(b"/BPC", b"/BitsPerComponent")?
    };
    n(b"/W", b"/Width")?.checked_mul(bits)?.div_ceil(8).checked_mul(n(b"/H", b"/Height")?)
}

/// `after` = just past "BI". Returns the ends of the kept bytes and of "EI".
fn image_end(d: &[u8], after: usize) -> Option<(usize, usize)> {
    let mut i = after;
    let data = loop {
        let (s, e) = token(d, i)?;
        i = e;
        if &d[s..e] == b"ID" {
            break e + 1;
        }
    };
    let ends = |p: usize| d.get(p..p + 2) == Some(b"EI") && d.get(p + 2).is_none_or(|b| space(*b) || delimiter(*b));
    if let Some(len) = plain_length(&d[after..i]) {
        let mut p = data.checked_add(len)?;
        while p < d.len() && space(d[p]) && !ends(p) {
            p += 1;
        }
        if ends(p) {
            return Some((p, p + 2));
        }
    }
    // "EI" on its own, followed by something that reads like content.
    (data..d.len()).find(|p| space(d[p - 1]) && ends(*p) && d[p + 2..].iter().take(12).all(|b| space(*b) && *b != 0 || (32..127).contains(b))).map(|p| (p, p + 2))
}

pub(crate) fn decode(data: &[u8]) -> Result<Vec<Operation>, EngineError> {
    let mut out = vec![];
    let (mut from, mut i) = (0, 0);
    let plain = |part: &[u8]| -> Result<Vec<Operation>, EngineError> {
        Ok(if part.iter().all(|b| space(*b)) { vec![] } else { Content::decode(part)?.operations })
    };
    while let Some((s, e)) = token(data, i) {
        i = e;
        if &data[s..e] == b"BI" {
            if let Some((keep, end)) = image_end(data, e) {
                out.extend(plain(&data[from..s])?);
                out.push(Operation::new("BI", vec![Object::String(data[e..keep].to_vec(), StringFormat::Literal)]));
                (from, i) = (end, end);
            }
        }
    }
    out.extend(plain(&data[from..])?);
    Ok(out)
}

pub(crate) fn encode(ops: Vec<Operation>) -> Result<Vec<u8>, EngineError> {
    let mut out = vec![];
    let mut run = vec![];
    for op in ops {
        if let ("BI", Some(Object::String(raw, _))) = (op.operator.as_str(), op.operands.first()) {
            if !run.is_empty() {
                out.extend(Content { operations: std::mem::take(&mut run) }.encode()?);
                out.push(b'\n');
            }
            out.extend(b"BI");
            out.extend(raw);
            out.extend(b"EI\n");
        } else {
            run.push(op);
        }
    }
    out.extend(Content { operations: run }.encode()?);
    Ok(out)
}

/// The operations of a page's content.
pub(crate) fn page_ops(doc: &PdfDoc, page: ObjectId) -> Result<Vec<Operation>, EngineError> {
    decode(&doc.get_page_content(page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_images_come_back_byte_for_byte() {
        // Data holding " EI ", an Indexed colour space, a filter, an unlisted colour space.
        let images: [&[u8]; 4] = [
            b" /W 4 /H 2 /CS /G /BPC 8 ID ab EI \x00\xff\n",
            b"\n/W 2 /H 2 /BPC 8 /CS [/I /RGB 1 (\\)BI(ID)x)]\nID \x01\x00\x01\x00\n",
            b" /W 9 /H 9 /IM true /F /Fl ID \x80 EI \x90\x91zz EIx\n",
            b" /W 1 /H 1 /CS /Mine /BPC 8 ID Q ",
        ];
        let mut data = b"q (text BI in a string) Tj % BI in a comment\n/BI gs ".to_vec();
        for im in images {
            data.extend(b"q BI");
            data.extend(im);
            data.extend(b"EI Q\n");
        }
        data.extend(b"Q");
        let ops = decode(&data).unwrap();
        let found: Vec<&[u8]> = ops.iter().filter(|o| o.operator == "BI").map(|o| o.operands[0].as_str().unwrap()).collect();
        assert_eq!(found, images);
        assert_eq!(ops.len(), 3 + 4 * 3 + 1);
        let again = decode(&encode(ops.clone()).unwrap()).unwrap();
        assert_eq!(format!("{ops:?}"), format!("{again:?}"));
    }
}
