//! Language codes: "en-US" on the web, "eng" inside media files, "English" for people.

const KNOWN: [(&str, &str, &str); 47] = [
    ("ar", "ara", "Arabic"),
    ("az", "aze", "Azerbaijani"),
    ("bg", "bul", "Bulgarian"),
    ("bn", "ben", "Bangla"),
    ("cs", "ces", "Czech"),
    ("da", "dan", "Danish"),
    ("de", "deu", "German"),
    ("el", "ell", "Greek"),
    ("en", "eng", "English"),
    ("es", "spa", "Spanish"),
    ("fa", "fas", "Persian"),
    ("fi", "fin", "Finnish"),
    ("fil", "fil", "Filipino"),
    ("fr", "fra", "French"),
    ("gu", "guj", "Gujarati"),
    ("he", "heb", "Hebrew"),
    ("hi", "hin", "Hindi"),
    ("hr", "hrv", "Croatian"),
    ("hu", "hun", "Hungarian"),
    ("id", "ind", "Indonesian"),
    ("it", "ita", "Italian"),
    ("iw", "heb", "Hebrew"),
    ("ja", "jpn", "Japanese"),
    ("kn", "kan", "Kannada"),
    ("ko", "kor", "Korean"),
    ("ml", "mal", "Malayalam"),
    ("mr", "mar", "Marathi"),
    ("ms", "msa", "Malay"),
    ("ne", "nep", "Nepali"),
    ("nl", "nld", "Dutch"),
    ("no", "nor", "Norwegian"),
    ("pa", "pan", "Punjabi"),
    ("pl", "pol", "Polish"),
    ("pt", "por", "Portuguese"),
    ("ro", "ron", "Romanian"),
    ("ru", "rus", "Russian"),
    ("si", "sin", "Sinhala"),
    ("sk", "slk", "Slovak"),
    ("sv", "swe", "Swedish"),
    ("ta", "tam", "Tamil"),
    ("te", "tel", "Telugu"),
    ("th", "tha", "Thai"),
    ("tr", "tur", "Turkish"),
    ("uk", "ukr", "Ukrainian"),
    ("ur", "urd", "Urdu"),
    ("vi", "vie", "Vietnamese"),
    ("zh", "zho", "Chinese"),
];

/// "en" of "en-US".
pub fn base(code: &str) -> String {
    code.split(['-', '_', '.']).next().unwrap_or("").to_lowercase()
}

fn known(code: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let b = base(code);
    KNOWN.iter().find(|(two, three, _)| *two == b || *three == b)
}

/// The three letters that media files use.
pub fn three_letters(code: &str) -> String {
    known(code).map_or_else(|| Some(base(code)).filter(|b| b.len() == 3).unwrap_or_else(|| "und".into()), |k| k.1.into())
}

pub fn name(code: &str) -> String {
    known(code).map_or_else(|| code.to_string(), |k| k.2.into())
}

/// Whether a list like "en,ur" or "all" asks for a language.
pub fn wanted(list: &str, code: &str) -> bool {
    list.split(',').map(str::trim).any(|w| w.eq_ignore_ascii_case("all") || w.eq_ignore_ascii_case(code) || (!w.is_empty() && w.to_lowercase() == base(code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!((three_letters("en-US"), three_letters("zxx"), three_letters("q")), ("eng".into(), "zxx".into(), "und".into()));
        assert_eq!((name("ur"), name("xx")), ("Urdu".into(), "xx".into()));
        assert!(wanted("en, UR", "ur-PK") && wanted("all", "xx") && wanted("en-GB", "en-gb"));
        assert!(!wanted("", "en") && !wanted("en-GB", "en-US") && !wanted("ja", "en"));
    }
}
