//! Tiny wrapper around gettext. Source strings are English; translations
//! live in `po/<lang>.po`.
use gettextrs::{
    LocaleCategory, bind_textdomain_codeset, bindtextdomain, gettext, ngettext, setlocale,
    textdomain,
};
use std::path::PathBuf;

pub const DOMAIN: &str = "ferry";

pub fn init() {
    setlocale(LocaleCategory::LcAll, "");
    let dir = std::env::var_os("COPIATORE_LOCALEDIR")
        .map(PathBuf::from)
        .or_else(|| {
            // <prefix>/bin/ferry  ->  <prefix>/share/locale
            std::env::current_exe()
                .ok()?
                .parent()?
                .parent()
                .map(|p| p.join("share/locale"))
        })
        .unwrap_or_else(|| PathBuf::from("/usr/share/locale"));
    let _ = bindtextdomain(DOMAIN, dir);
    let _ = bind_textdomain_codeset(DOMAIN, "UTF-8");
    let _ = textdomain(DOMAIN);
}

pub fn tr(s: &str) -> String {
    gettext(s)
}

/// Translate and replace `{name}` placeholders.
pub fn trf(s: &str, args: &[(&str, String)]) -> String {
    subst(gettext(s), args)
}

/// Plural-aware version of `trf`.
pub fn trn(singular: &str, plural: &str, n: u32, args: &[(&str, String)]) -> String {
    subst(ngettext(singular, plural, n), args)
}

fn subst(mut s: String, args: &[(&str, String)]) -> String {
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}
