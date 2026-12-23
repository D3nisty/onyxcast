//! Reads the closed captions out of H.264 frames: CEA-608 pop-on captions
//! in ATSC A/53 user data, as viewers' players do.

/// The captions shown by the frame `data` (length-prefixed NAL units).
/// A cleared picture is an empty text.
pub fn texts(mut data: &[u8]) -> Vec<String> {
    let mut texts = Vec::new();
    while data.len() > 4 {
        let length = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        let Some(nal) = data.get(4..4 + length) else {
            break;
        };
        // 6 is supplemental enhancement information.
        if nal.first().is_some_and(|b| b & 0x1F == 6) {
            texts.extend(message(&unescaped(&nal[1..])));
        }
        data = &data[4 + length..];
    }
    texts
}

/// Without the bytes that keep a start code from showing up inside.
fn unescaped(nal: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut zeros = 0;
    for &byte in nal {
        if byte == 3 && zeros >= 2 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

fn message(mut sei: &[u8]) -> Vec<String> {
    let number = |sei: &mut &[u8]| {
        let mut sum = 0;
        while let Some((&byte, rest)) = sei.split_first() {
            *sei = rest;
            sum += usize::from(byte);
            if byte != 0xFF {
                break;
            }
        }
        sum
    };
    let mut texts = Vec::new();
    while sei.len() > 2 {
        let (kind, size) = (number(&mut sei), number(&mut sei));
        let Some(payload) = sei.get(..size) else {
            break;
        };
        // User data registered by ITU-T T.35: USA, ATSC, "GA94", cc_data.
        if kind == 4
            && let Some(cc) = payload.strip_prefix(b"\xB5\x00\x31GA94\x03")
            && let Some((&flags, triples)) = cc.split_first()
        {
            let pairs = (triples
                .get(1..)
                .unwrap_or_default()
                .as_chunks::<3>()
                .0
                .iter())
            .take(usize::from(flags & 0x1F))
            // Valid, and of the first CEA-608 field.
            .filter(|t| t[0] & 0x07 == 0x04)
            .map(|t| (t[1] & 0x7F, t[2] & 0x7F));
            texts.extend(decode(pairs));
        }
        sei = &sei[size..];
    }
    texts
}

fn decode(pairs: impl Iterator<Item = (u8, u8)>) -> Vec<String> {
    let mut texts = Vec::new();
    let mut hidden = String::new();
    let mut last = None;
    for pair in pairs {
        // Control codes come twice, for bad reception.
        if pair.0 < 0x20 && last == Some(pair) {
            last = None;
            continue;
        }
        last = Some(pair);
        let extended = match pair {
            (0x12, 0x24) => Some('Ü'),
            (0x12, 0x25) => Some('ü'),
            (0x13, 0x30) => Some('Ä'),
            (0x13, 0x31) => Some('ä'),
            (0x13, 0x32) => Some('Ö'),
            (0x13, 0x33) => Some('ö'),
            (0x13, 0x34) => Some('ß'),
            _ => None,
        };
        match pair {
            _ if extended.is_some() => {
                // It replaces the plain letter before it.
                hidden.pop();
                hidden.extend(extended);
            }
            (0x14, 0x2E) => hidden.clear(),
            (0x14, 0x2C) => {}
            (0x14, 0x2F) => texts.push(std::mem::take(&mut hidden).trim().to_owned()),
            // A new row.
            (0x10..=0x17, 0x40..) if !hidden.is_empty() => hidden.push('\n'),
            (0x20.., second) => {
                hidden.push(char::from(pair.0));
                if second >= 0x20 {
                    hidden.push(char::from(second));
                }
            }
            _ => {}
        }
    }
    texts
}
