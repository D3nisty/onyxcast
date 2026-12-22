//! What the image transition has to know about a GIF, read from its blocks
//! without decoding a picture: how long it plays, to play it exactly once,
//! and whether libobs can load it at all. libobs tries a GIF it can't make
//! sense of again and again, for ever, so it mustn't get one.

/// A GIF libobs can load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Gif {
    /// How long its frames take together, in ms, as libobs plays them;
    /// `None` for a still.
    pub(crate) length_ms: Option<u64>,
}

/// Reads a GIF; `None` if it is something else or damaged. One that ends
/// early counts as far as it goes, if that is a whole picture.
pub(crate) fn read_gif(bytes: &[u8]) -> Option<Gif> {
    let mut reader = Reader(bytes);
    if !matches!(reader.take(6)?, b"GIF87a" | b"GIF89a") {
        return None;
    }
    let screen = reader.take(7)?;
    reader.skip_colors(screen[4])?;
    let (mut frames, mut length, mut delay) = (0u32, 0u64, 0u64);
    let (mut whole, mut damaged) = (false, false);
    // `None` inside: the file ends here.
    let mut block = || -> Option<()> {
        match reader.byte()? {
            // An extension; a graphic control one has the next frame's
            // delay in hundredths of a second.
            0x21 => {
                let label = reader.byte()?;
                if label == 0xF9 && reader.0.first() == Some(&4) {
                    let control = reader.0.get(1..5)?;
                    delay = u64::from(u16::from_le_bytes([control[1], control[2]]));
                }
                reader.skip_blocks()
            }
            // A picture.
            0x2C => {
                let place = reader.take(9)?;
                reader.skip_colors(place[8])?;
                // How many bits its codes have; colours have at most 8.
                if reader.byte()? > 8 {
                    damaged = true;
                    return None;
                }
                frames += 1;
                // Without a delay libobs shows a frame for 100 ms.
                length += if delay == 0 { 100 } else { delay * 10 };
                delay = 0;
                reader.skip_blocks()?;
                whole = true;
                Some(())
            }
            0x3B => None,
            _ => {
                damaged = true;
                None
            }
        }
    };
    while block().is_some() {}
    (whole && !damaged).then_some(Gif {
        length_ms: (frames > 1).then_some(length),
    })
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    /// Skips the colour table the flags announce, if they do.
    fn skip_colors(&mut self, flags: u8) -> Option<()> {
        if flags & 0x80 != 0 {
            self.take(3 << ((flags & 7) + 1))?;
        }
        Some(())
    }

    /// Skips data blocks up to and with the empty one that ends them.
    fn skip_blocks(&mut self) -> Option<()> {
        loop {
            match self.byte()? {
                0 => return Some(()),
                n => self.take(usize::from(n))?,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GIF of 1×1 frames with these delays (hundredths of a second;
    /// `None`: no graphic control block).
    fn gif(delays: &[Option<u16>]) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        // 1×1, a global table of two colours.
        out.extend([1, 0, 1, 0, 0x80, 0, 0]);
        out.extend([0; 6]);
        // Loops for ever.
        out.extend([0x21, 0xFF, 11]);
        out.extend(b"NETSCAPE2.0");
        out.extend([3, 1, 0, 0, 0]);
        for (i, delay) in delays.iter().enumerate() {
            if let Some(delay) = delay {
                let [low, high] = delay.to_le_bytes();
                out.extend([0x21, 0xF9, 4, 0, low, high, 0, 0]);
            }
            // Every other frame with colours of its own.
            let local = i % 2 == 1;
            out.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, if local { 0x80 } else { 0 }]);
            if local {
                out.extend([0; 6]);
            }
            out.extend([2, 2, 0x44, 0x01, 0]);
        }
        out.push(0x3B);
        out
    }

    fn length(delays: &[Option<u16>]) -> Option<u64> {
        read_gif(&gif(delays)).unwrap().length_ms
    }

    #[test]
    fn adds_the_delays_up() {
        assert_eq!(length(&[Some(5), Some(300)]), Some(3050));
        // No delay, or none given.
        assert_eq!(length(&[Some(7), Some(0), None, Some(1)]), Some(280));
        assert_eq!(length(&[Some(5)]), None);
    }

    #[test]
    fn other_and_damaged_files_are_none() {
        assert_eq!(read_gif(&gif(&[])), None);
        assert_eq!(read_gif(b""), None);
        assert_eq!(read_gif(b"GIF89a and no more"), None);
        assert_eq!(read_gif(b"\x89PNG\r\n\x1a\n0123456789"), None);
        // Something else where the next block should start.
        let mut bytes = gif(&[Some(5), Some(6)]);
        *bytes.last_mut().unwrap() = 0x77;
        assert_eq!(read_gif(&bytes), None);
        // Codes of 33 bits.
        let mut bytes = gif(&[Some(5)]);
        assert_eq!(bytes[56], 2);
        bytes[56] = 33;
        assert_eq!(read_gif(&bytes), None);
    }

    #[test]
    fn a_cut_off_file_counts_as_far_as_it_goes() {
        let whole = gif(&[Some(5), Some(6), Some(7)]);
        for end in 0..whole.len() {
            let read = read_gif(&whole[..end]);
            let length = read.and_then(|g| g.length_ms);
            assert!(
                matches!(length, None | Some(110 | 180)),
                "{end}: {length:?}"
            );
            // Up to the end of the first picture: 13 + 6 + 19 for what
            // comes before it, 8 for its delay, 15 for itself.
            assert_eq!(read.is_some(), end >= 61, "{end}");
        }
    }
}
