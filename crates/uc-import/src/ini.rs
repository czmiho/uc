use uc_core::text::{TextEncoding, fold};

pub struct Section {
    pub name: String,
    pub values: Vec<(String, String)>,
}

impl Section {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
    }
    pub fn text(&self, key: &str) -> String {
        self.get(key).unwrap_or_default().to_string()
    }
    pub fn number(&self, key: &str) -> Option<u32> {
        self.get(key)?.trim().parse().ok()
    }
    pub fn flag(&self, key: &str) -> Option<bool> {
        self.number(key).map(|n| n != 0)
    }
}

pub struct Ini(pub Vec<Section>);

impl Ini {
    pub fn parse(data: &[u8]) -> Self {
        let text = TextEncoding::detect(data).decode(data);
        let mut out: Vec<Section> = Vec::new();
        for l in text.trim_start_matches('\u{feff}').lines() {
            let l = l.trim();
            if l.is_empty() || l.starts_with(';') {
                continue;
            }
            // A name may itself contain `]`.
            if let Some(n) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                out.push(Section { name: n.into(), values: Vec::new() });
            } else if let (Some((k, v)), Some(s)) = (l.split_once('='), out.last_mut()) {
                s.values.push((k.trim().into(), v.trim().into()));
            }
        }
        Self(out)
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        let n = fold(name);
        self.0.iter().find(|s| fold(&s.name) == n)
    }
}
