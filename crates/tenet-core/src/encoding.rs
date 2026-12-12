//! Encodage d'un fichier texte : reconnu à l'ouverture, gardé à l'enregistrement. Un fichier
//! UTF-16 ou Windows-1252 (Latin-1) ressort octet pour octet tel qu'il est entré, au lieu d'être
//! réécrit en UTF-8 (ce qui le corrompait).

use std::borrow::Cow;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8 (un BOM éventuel reste dans le texte, U+FEFF, et ressort tel quel).
    #[default]
    Utf8,
    /// UTF-8 abîmé : quelques octets invalides au milieu d'un texte UTF-8, remplacés par U+FFFD.
    /// Enregistré en UTF-8 (les octets invalides sont perdus : c'est dit à l'utilisateur).
    Utf8Lossy,
    Utf16Le { bom: bool },
    Utf16Be { bom: bool },
    /// Windows-1252, sur-ensemble de Latin-1 : chaque octet a son caractère, l'aller-retour
    /// est exact.
    Windows1252,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Lossy => "UTF-8 (octets invalides)",
            Encoding::Utf16Le { .. } => "UTF-16 LE",
            Encoding::Utf16Be { .. } => "UTF-16 BE",
            Encoding::Windows1252 => "Windows-1252",
        }
    }
}

/// Octets 0x80 à 0x9F de Windows-1252. Les cinq trous (0x81, 0x8D, 0x8F, 0x90, 0x9D) gardent
/// le caractère de contrôle de même valeur : l'aller-retour reste exact.
const CP1252_HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}', //
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

/// UTF-16 sans BOM : un octet nul sur deux, toujours du même côté, dans le début du fichier.
fn utf16_without_bom(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < 4 || bytes.len() % 2 != 0 {
        return None;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let pairs = sample.len() / 2;
    let (mut even, mut odd) = (0usize, 0usize);
    for p in sample.chunks_exact(2) {
        even += (p[0] == 0) as usize;
        odd += (p[1] == 0) as usize;
    }
    // Texte latin en UTF-16 : presque tous les octets forts sont nuls.
    if odd * 10 >= pairs * 4 && even * 20 <= pairs {
        Some(true)
    } else if even * 10 >= pairs * 4 && odd * 20 <= pairs {
        Some(false)
    } else {
        None
    }
}

fn decode_utf16(bytes: &[u8], little: bool) -> String {
    let units = bytes.chunks_exact(2).map(|p| if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) });
    char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect()
}

/// Le texte d'un fichier et son encodage.
pub fn decode(bytes: &[u8]) -> (Cow<'_, str>, Encoding) {
    if let [0xFF, 0xFE, rest @ ..] = bytes {
        return (Cow::Owned(decode_utf16(rest, true)), Encoding::Utf16Le { bom: true });
    }
    if let [0xFE, 0xFF, rest @ ..] = bytes {
        return (Cow::Owned(decode_utf16(rest, false)), Encoding::Utf16Be { bom: true });
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        // Valide en UTF-8 mais plein de nuls alternés : de l'UTF-16 sans BOM (texte ASCII).
        if let Some(little) = utf16_without_bom(bytes) {
            return (Cow::Owned(decode_utf16(bytes, little)), if little { Encoding::Utf16Le { bom: false } } else { Encoding::Utf16Be { bom: false } });
        }
        return (Cow::Borrowed(s), Encoding::Utf8);
    }
    if let Some(little) = utf16_without_bom(bytes) {
        return (Cow::Owned(decode_utf16(bytes, little)), if little { Encoding::Utf16Le { bom: false } } else { Encoding::Utf16Be { bom: false } });
    }
    // UTF-8 abîmé ou autre encodage ? S'il y a plus de séquences UTF-8 multi-octets valides que
    // d'erreurs, c'est de l'UTF-8 avec quelques octets cassés.
    let (mut good, mut bad, mut rest) = (0usize, 0usize, bytes);
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                good += s.chars().filter(|c| c.len_utf8() > 1).count();
                break;
            }
            Err(e) => {
                let ok = e.valid_up_to();
                good += std::str::from_utf8(&rest[..ok]).map_or(0, |s| s.chars().filter(|c| c.len_utf8() > 1).count());
                bad += 1;
                rest = &rest[ok + e.error_len().unwrap_or(rest.len() - ok)..];
            }
        }
    }
    if good > bad {
        return (String::from_utf8_lossy(bytes), Encoding::Utf8Lossy);
    }
    let text = bytes.iter().map(|&b| if (0x80..0xA0).contains(&b) { CP1252_HIGH[(b - 0x80) as usize] } else { b as char }).collect();
    (Cow::Owned(text), Encoding::Windows1252)
}

/// Les octets à écrire pour `text` dans `enc`. Windows-1252 ne connaît que 256 caractères : un
/// autre (emoji, idéogramme…) est refusé plutôt que perdu, avec le caractère et sa ligne.
pub fn encode(text: &str, enc: Encoding) -> std::io::Result<Cow<'_, [u8]>> {
    match enc {
        Encoding::Utf8 | Encoding::Utf8Lossy => Ok(Cow::Borrowed(text.as_bytes())),
        Encoding::Utf16Le { bom } | Encoding::Utf16Be { bom } => {
            let little = matches!(enc, Encoding::Utf16Le { .. });
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if bom {
                out.extend_from_slice(if little { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            }
            for u in text.encode_utf16() {
                out.extend_from_slice(&if little { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            Ok(Cow::Owned(out))
        }
        Encoding::Windows1252 => {
            let mut out = Vec::with_capacity(text.len());
            for (i, c) in text.char_indices() {
                let b = match c as u32 {
                    0..=0x7F | 0xA0..=0xFF => c as u8,
                    _ => match CP1252_HIGH.iter().position(|&h| h == c) {
                        Some(k) => 0x80 + k as u8,
                        None => {
                            let line = text[..i].matches('\n').count() + 1;
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!("« {c} » (ligne {line}) n'existe pas en Windows-1252, l'encodage de ce fichier : rien n'a été écrit"),
                            ));
                        }
                    },
                };
                out.push(b);
            }
            Ok(Cow::Owned(out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(bytes: &[u8], want: Encoding) {
        let (text, enc) = decode(bytes);
        assert_eq!(enc, want, "{bytes:?}");
        assert_eq!(encode(&text, enc).unwrap().as_ref(), bytes, "{enc:?}");
    }

    #[test]
    fn every_encoding_round_trips_byte_for_byte() {
        round("é€ 👍\n".as_bytes(), Encoding::Utf8);
        round("\u{FEFF}<?php\n".as_bytes(), Encoding::Utf8);
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Été 👍\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        round(&le, Encoding::Utf16Le { bom: true });
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain("Été\n".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        round(&be, Encoding::Utf16Be { bom: true });
        let le_nobom: Vec<u8> = "<?php echo 'hello world';\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        round(&le_nobom, Encoding::Utf16Le { bom: false });
        // Latin-1 / Windows-1252 : « Café, 5 € » et les 256 octets (trous compris).
        round(b"Caf\xe9, 5 \x80\n", Encoding::Windows1252);
        let all: Vec<u8> = (0..=255u8).cycle().take(512).collect();
        let (_, enc) = decode(&all);
        assert_eq!(encode(&decode(&all).0, enc).unwrap().as_ref(), all.as_slice());
    }

    #[test]
    fn mostly_utf8_with_a_broken_byte_stays_utf8() {
        let (text, enc) = decode(b"\xc3\xa9t\xc3\xa9 \xff caf\xc3\xa9");
        assert_eq!(enc, Encoding::Utf8Lossy);
        assert!(text.starts_with("été"));
    }

    #[test]
    fn windows1252_refuses_what_it_cannot_write() {
        let err = encode("Caf\u{e9}\n👍", Encoding::Windows1252).unwrap_err();
        assert!(err.to_string().contains("ligne 2"), "{err}");
    }

    /// Ouvert, modifié et enregistré par le document : l'encodage du fichier est gardé (avant,
    /// un fichier UTF-16 ou Latin-1 ressortait en UTF-8, corrompu pour son programme).
    #[test]
    fn a_document_saves_in_its_file_encoding() {
        let dir = std::env::temp_dir().join(format!("tenet-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases: Vec<(&str, Vec<u8>, Box<dyn Fn(&str) -> Vec<u8>>)> = vec![
            ("u16.txt", [0xFF, 0xFE].into_iter().chain("Été\n".encode_utf16().flat_map(u16::to_le_bytes)).collect(), Box::new(|t: &str| [0xFF, 0xFE].into_iter().chain(t.encode_utf16().flat_map(u16::to_le_bytes)).collect())),
            ("l1.txt", b"Caf\xe9\n".to_vec(), Box::new(|t: &str| t.chars().map(|c| c as u8).collect())),
        ];
        for (name, bytes, enc) in cases {
            let path = dir.join(name);
            std::fs::write(&path, &bytes).unwrap();
            let mut doc = crate::document::Document::open(&path).unwrap();
            assert_ne!(doc.encoding, Encoding::Utf8, "{name}");
            let end = doc.rope.len_chars();
            doc.set_cursor(end, false);
            doc.type_text("à");
            doc.save().unwrap();
            let text = doc.rope.to_string();
            assert_eq!(std::fs::read(&path).unwrap(), enc(&text), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
