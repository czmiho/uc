//! Entry names: old encodings and hostile paths.

/// Encoding of names in ZIP files that do not say they are UTF-8. Archivers
/// on DOS and Windows used the OEM code page of the country.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OemCodepage {
    #[default]
    Cp437,
    /// Western Europe.
    Cp850,
    /// Central Europe.
    Cp852,
    /// Cyrillic.
    Cp866,
    /// Simplified Chinese.
    Gbk,
    /// Traditional Chinese.
    Big5,
    ShiftJis,
    /// Korean.
    EucKr,
    Windows1250,
    Windows1251,
    Windows1252,
}

impl OemCodepage {
    pub const ALL: [Self; 11] = [
        Self::Cp437,
        Self::Cp850,
        Self::Cp852,
        Self::Cp866,
        Self::Windows1250,
        Self::Windows1251,
        Self::Windows1252,
        Self::Gbk,
        Self::Big5,
        Self::ShiftJis,
        Self::EucKr,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Cp437 => "CP437 (DOS, US)",
            Self::Cp850 => "CP850 (DOS, Western Europe)",
            Self::Cp852 => "CP852 (DOS, Central Europe)",
            Self::Cp866 => "CP866 (DOS, Cyrillic)",
            Self::Gbk => "GBK (简体中文)",
            Self::Big5 => "Big5 (繁體中文)",
            Self::ShiftJis => "Shift_JIS (日本語)",
            Self::EucKr => "EUC-KR (한국어)",
            Self::Windows1250 => "Windows-1250 (Central Europe)",
            Self::Windows1251 => "Windows-1251 (Cyrillic)",
            Self::Windows1252 => "Windows-1252 (Western Europe)",
        }
    }

    /// The one that was usual where people speak the language.
    pub fn of_language(tag: &str) -> Self {
        match tag.split('-').next().unwrap_or("") {
            "de" | "es" | "fr" | "it" | "pt" => Self::Cp850,
            "cs" | "pl" => Self::Cp852,
            "uk" => Self::Cp866,
            "zh" => Self::Gbk,
            "ja" => Self::ShiftJis,
            _ => Self::Cp437,
        }
    }
}

const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
const CP850: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";
const CP852: &str = "ÇüéâäůćçłëŐőîŹÄĆÉĹĺôöĽľŚśÖÜŤťŁ×čáíóúĄąŽžĘę¬źČş«»░▒▓│┤ÁÂĚŞ╣║╗╝Żż┐└┴┬├─┼Ăă╚╔╩╦╠═╬¤đĐĎËďŇÍÎě┘┌█▄ŢŮ▀ÓßÔŃńňŠšŔÚŕŰýÝţ´\u{ad}˝˛ˇ˘§÷¸°¨˙űŘř■\u{a0}";

pub fn decode(raw: &[u8], oem: OemCodepage) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.into();
    }
    let (table, encoding) = match oem {
        OemCodepage::Cp437 => (CP437, None),
        OemCodepage::Cp850 => (CP850, None),
        OemCodepage::Cp852 => (CP852, None),
        OemCodepage::Cp866 => (CP437, Some(encoding_rs::IBM866)),
        OemCodepage::Gbk => (CP437, Some(encoding_rs::GBK)),
        OemCodepage::ShiftJis => (CP437, Some(encoding_rs::SHIFT_JIS)),
        OemCodepage::Big5 => (CP437, Some(encoding_rs::BIG5)),
        OemCodepage::EucKr => (CP437, Some(encoding_rs::EUC_KR)),
        OemCodepage::Windows1250 => (CP437, Some(encoding_rs::WINDOWS_1250)),
        OemCodepage::Windows1251 => (CP437, Some(encoding_rs::WINDOWS_1251)),
        OemCodepage::Windows1252 => (CP437, Some(encoding_rs::WINDOWS_1252)),
    };
    // A name from elsewhere falls back to the table, where any two different
    // names stay different.
    if let Some(s) =
        encoding.and_then(|e| e.decode_without_bom_handling_and_without_replacement(raw))
    {
        return s.into_owned();
    }
    let table: Vec<char> = table.chars().collect();
    raw.iter().map(|&b| if b < 128 { b as char } else { table[b as usize - 128] }).collect()
}

/// Name parts of an entry, always inside the archive: absolute paths, drive
/// letters and `..` lose their meaning. `None` when nothing is left.
pub fn parts(name: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for (i, p) in name.split('/').enumerate() {
        let drive =
            i == 0 && p.len() == 2 && p.ends_with(':') && p.as_bytes()[0].is_ascii_alphabetic();
        match p {
            "" | "." => {}
            _ if drive => {}
            // Not resolved: `a/../../etc` must not become a surprise elsewhere.
            ".." => out.push("__".into()),
            p => out.push(p.replace('\0', "_")),
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_complete() {
        assert_eq!(CP437.chars().count(), 128);
        assert_eq!(CP850.chars().count(), 128);
        assert_eq!(CP852.chars().count(), 128);
    }

    #[test]
    fn old_czech_names() {
        // "Příliš.txt" as written by DOS and Windows archivers.
        let raw = b"P\xfd\xa1li\xe7.txt";
        assert_eq!(decode(raw, OemCodepage::Cp852), "Příliš.txt");
        assert_eq!(decode("Příliš".as_bytes(), OemCodepage::Cp437), "Příliš");
    }

    #[test]
    fn old_names_of_other_countries() {
        for (raw, tag, name) in [
            (&b"Informa\x87\xe4es.txt"[..], "pt-BR", "Informações.txt"),
            (b"\x9d\xa2d\xab.txt", "pl-PL", "Łódź.txt"),
            (b"\x8a\xa8\xf5\xa2.txt", "uk-UA", "Київ.txt"),
            (b"\xce\xc4\xbc\xfe.txt", "zh-CN", "文件.txt"),
            // The second byte of a character may be a backslash.
            (b"\x95\x5c.txt", "ja-JP", "表.txt"),
            (b"\x82.txt", "ja-JP", "é.txt"),
        ] {
            assert_eq!(decode(raw, OemCodepage::of_language(tag)), name, "{tag}");
        }
    }

    #[test]
    fn nothing_escapes() {
        let p = |s| parts(s).map(|v| v.join("/"));
        assert_eq!(p("/etc/passwd").unwrap(), "etc/passwd");
        assert_eq!(p("../../x").unwrap(), "__/__/x");
        assert_eq!(p("C:/Windows/./a").unwrap(), "Windows/a");
        assert_eq!(p("./"), None);
    }
}
