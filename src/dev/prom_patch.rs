//! Load-time patch of a PROM image: words for image offsets, pinned to the blake3 of the
//! image they are for (HELP.md has the file format). A different image is refused whole.

/// A parsed patch: the unpatched image's hash and the words to store, at image offsets.
#[derive(Debug)]
pub struct PromPatch {
    blake3: String,
    words: Vec<(usize, u32)>,
}

impl PromPatch {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut blake3 = None;
        let mut words: Vec<(usize, u32)> = Vec::new();
        for (n, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l.trim())) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.split_whitespace();
            let first = it.next().unwrap_or_default();
            let err = |what: &str| format!("line {n}: {what}");
            if first == "prom-blake3" {
                let hex = it.next().ok_or_else(|| err("prom-blake3 needs a hash"))?;
                if blake3.is_some() || it.next().is_some() {
                    return Err(err("one prom-blake3 line with one hash"));
                }
                if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(err("the hash is not 64 hex digits"));
                }
                blake3 = Some(hex.to_ascii_lowercase());
                continue;
            }
            let off = usize::from_str_radix(first, 16).map_err(|_| err("offset is not hex"))?;
            let word = it.next().ok_or_else(|| err("a word follows the offset"))?;
            let word = u32::from_str_radix(word, 16).map_err(|_| err("word is not hex"))?;
            if it.next().is_some() {
                return Err(err("trailing text"));
            }
            if off % 4 != 0 {
                return Err(err("offset is not word aligned"));
            }
            if words.iter().any(|&(o, _)| o == off) {
                return Err(err("offset listed twice"));
            }
            words.push((off, word));
        }
        let blake3 = blake3.ok_or("no prom-blake3 line: a patch names the image it is for")?;
        Ok(Self { blake3, words })
    }

    /// Stores the words into `image` if its hash is the patch's; otherwise leaves it as it was.
    pub fn apply(&self, image: &mut [u8]) -> Result<(), String> {
        let have = blake3::hash(image).to_hex();
        if have.as_str() != self.blake3 {
            return Err(format!("the PROM image hashes to {have} (blake3), not the {} this patch is for", self.blake3));
        }
        if let Some(&(off, _)) = self.words.iter().find(|&&(off, _)| off + 4 > image.len()) {
            return Err(format!("offset {off:#x} lies outside the {}-byte image", image.len()));
        }
        for &(off, word) in &self.words {
            image[off..off + 4].copy_from_slice(&word.to_be_bytes());
        }
        Ok(())
    }
}

/// Patches `image` with the file `path` names.
pub fn apply_file(image: &mut [u8], path: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("prom_patch {path}: {e}"))?;
    let patch = PromPatch::parse(&text).map_err(|e| format!("prom_patch {path}: {e}"))?;
    patch.apply(image).map_err(|e| format!("prom_patch {path}: {e}"))?;
    println!("Patched the PROM image with {} words from {path}", patch.words.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(image: &[u8]) -> String {
        format!("prom-blake3 {}\n", blake3::hash(image).to_hex())
    }

    #[test]
    fn a_patch_for_this_image_stores_its_words_big_endian_and_nothing_else() {
        let mut image = vec![0xffu8; 64];
        let patch = PromPatch::parse(&format!("# note\n{}8 12345678\n\n3c cafef00d\n", header(&image))).unwrap();
        patch.apply(&mut image).unwrap();
        assert_eq!(&image[8..12], [0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&image[0x3c..0x40], [0xca, 0xfe, 0xf0, 0x0d]);
        assert_eq!(image.iter().filter(|&&b| b != 0xff).count(), 8);
    }

    #[test]
    fn another_image_is_refused_and_left_alone() {
        let patch = PromPatch::parse(&format!("{}0 1\n", header(&[0xff; 64]))).unwrap();
        let mut other = vec![0xfeu8; 64];
        let e = patch.apply(&mut other).unwrap_err();
        assert!(e.contains("not the"), "{e}");
        assert!(other.iter().all(|&b| b == 0xfe));
    }

    #[test]
    fn a_word_outside_the_image_is_refused_before_any_is_stored() {
        let mut image = vec![0u8; 16];
        let patch = PromPatch::parse(&format!("{}0 1\n10 2\n", header(&image))).unwrap();
        assert!(patch.apply(&mut image).unwrap_err().contains("outside"));
        assert!(image.iter().all(|&b| b == 0));
    }

    #[test]
    fn malformed_files_are_refused() {
        let h = format!("prom-blake3 {}\n", "0".repeat(64));
        for (text, why) in [
            ("0 1\n".to_string(), "no prom-blake3"),
            (format!("{h}{h}"), "one prom-blake3"),
            ("prom-blake3 abc\n".to_string(), "64 hex"),
            (format!("{h}2 1\n"), "aligned"),
            (format!("{h}4 1\n4 2\n"), "twice"),
            (format!("{h}zz 1\n"), "offset is not hex"),
            (format!("{h}4\n"), "a word follows"),
            (format!("{h}4 1 2\n"), "trailing"),
        ] {
            let e = PromPatch::parse(&text).unwrap_err();
            assert!(e.contains(why), "{text:?}: {e}");
        }
    }
}
