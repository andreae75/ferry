//! A small reader of the `po/*.po` files, built into the program. Used where
//! the system has no gettext (Windows); the GTK front end uses gettext itself.
use std::collections::HashMap;

const FILES: [(&str, &str); 5] = [
    ("de", include_str!("../../po/de.po")),
    ("es", include_str!("../../po/es.po")),
    ("fr", include_str!("../../po/fr.po")),
    ("it", include_str!("../../po/it.po")),
    ("pt", include_str!("../../po/pt.po")),
];

#[derive(Default)]
pub struct Catalog {
    /// msgid -> translations (one, or the plural forms).
    entries: HashMap<String, Vec<String>>,
    /// French uses the singular for 0 too.
    zero_is_singular: bool,
}

impl Catalog {
    /// For a locale name such as `it-IT`; English (no translation) if unknown.
    pub fn for_locale(locale: &str) -> Self {
        let lang: String = locale
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect::<String>()
            .to_ascii_lowercase();
        FILES
            .iter()
            .find(|f| f.0 == lang)
            .map(|f| {
                let mut c = Self::parse(f.1);
                c.zero_is_singular = lang == "fr";
                c
            })
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        #[derive(Default)]
        struct Entry {
            id: String,
            strs: Vec<String>,
            fuzzy: bool,
        }
        enum Field {
            None,
            Id,
            Str,
        }
        let mut entries = HashMap::new();
        let mut cur = Entry::default();
        let mut field = Field::None;
        // The empty line added at the end closes the last entry.
        for line in text.lines().chain([""]) {
            let line = line.trim();
            if line.is_empty() {
                let done = std::mem::take(&mut cur);
                if !done.id.is_empty() && !done.fuzzy && done.strs.iter().all(|s| !s.is_empty()) {
                    entries.insert(done.id, done.strs);
                }
                field = Field::None;
            } else if let Some(flags) = line.strip_prefix("#,") {
                cur.fuzzy |= flags.contains("fuzzy");
            } else if line.starts_with('#') {
            } else if line.starts_with("msgid_plural") {
                field = Field::None;
            } else if let Some(rest) = line.strip_prefix("msgid ") {
                cur.id = unquote(rest);
                field = Field::Id;
            } else if line.starts_with("msgstr") {
                let rest = line.split_once(' ').map_or("", |s| s.1);
                cur.strs.push(unquote(rest));
                field = Field::Str;
            } else if line.starts_with('"') {
                // A string continued on the next line.
                match field {
                    Field::Id => cur.id.push_str(&unquote(line)),
                    Field::Str => {
                        if let Some(s) = cur.strs.last_mut() {
                            s.push_str(&unquote(line));
                        }
                    }
                    Field::None => {}
                }
            }
        }
        Self { entries, zero_is_singular: false }
    }

    pub fn tr(&self, id: &str) -> String {
        self.entries.get(id).and_then(|s| s.first()).cloned().unwrap_or_else(|| id.to_string())
    }

    /// `tr`, then replaces the `{name}` placeholders.
    pub fn trf(&self, id: &str, args: &[(&str, String)]) -> String {
        subst(self.tr(id), args)
    }

    pub fn trn(&self, one: &str, many: &str, n: u32, args: &[(&str, String)]) -> String {
        let singular = n == 1 || (n == 0 && self.zero_is_singular);
        let text = match self.entries.get(one) {
            Some(s) => s.get(usize::from(!singular)).or(s.first()).cloned(),
            None => None,
        };
        subst(text.unwrap_or_else(|| (if n == 1 { one } else { many }).to_string()), args)
    }
}

fn subst(mut s: String, args: &[(&str, String)]) -> String {
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

/// The content of a quoted po string, with its escapes.
fn unquote(s: &str) -> String {
    let s = s.trim();
    let inner = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or("");
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_and_falls_back() {
        let it = Catalog::for_locale("it-IT");
        assert_eq!(it.tr("Cancel"), "Annulla");
        assert_eq!(it.trf("Next: {op}", &[("op", "x".into())]), "Prossima: x");
        let n = |n: u32| {
            it.trn(
                "{n} operation in the queue",
                "{n} operations in the queue",
                n,
                &[("n", n.to_string())],
            )
        };
        assert_eq!(n(1), "1 operazione in coda");
        assert_eq!(n(3), "3 operazioni in coda");
        assert_eq!(Catalog::for_locale("ja-JP").tr("Cancel"), "Cancel");
    }

    #[test]
    fn every_language_has_the_same_messages() {
        let count = Catalog::for_locale("it").entries.len();
        for (lang, _) in FILES {
            assert_eq!(Catalog::for_locale(lang).entries.len(), count, "{lang}");
        }
    }
}
