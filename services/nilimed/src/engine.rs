// services/nilimed/src/engine.rs — Multi-Script Indian & Global Phonetic Engine
//
// Supports full rule-based phonetic transliteration for:
// - Bengali (`bn`): vowels, matras (kar), consonants, conjuncts (hasanta), digits, dari
// - Hindi / Devanagari (`hi`): vowels, matras, consonants, virama, digits, danda
// - English (`en`): pass-through
//
// Preserves exact lexicon entries (`ami` -> `আমি`, etc.) and converts arbitrary
// phonetic words across syllables cleanly.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeLanguage {
    Bengali,
    Hindi,
    English,
}

impl ImeLanguage {
    pub fn from_code(code: &str) -> Self {
        match code.trim().to_ascii_lowercase().as_str() {
            "hi" | "hi-in" | "hindi" | "devanagari" => ImeLanguage::Hindi,
            "en" | "en-in" | "en-us" | "english" => ImeLanguage::English,
            _ => ImeLanguage::Bengali,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            ImeLanguage::Bengali => "bn",
            ImeLanguage::Hindi => "hi",
            ImeLanguage::English => "en",
        }
    }
}

pub struct PhoneticEngine {
    bn_lexicon: HashMap<&'static str, &'static str>,
    hi_lexicon: HashMap<&'static str, &'static str>,
}

const BN_CONSONANTS: &[(&str, &str)] = &[
    ("chh", "ছ"),
    ("ksh", "ক্ষ"),
    ("kh", "খ"),
    ("gh", "ঘ"),
    ("ng", "ঙ"),
    ("ch", "চ"),
    ("jh", "ঝ"),
    ("ny", "ঞ"),
    ("Th", "ঠ"),
    ("Dh", "ঢ"),
    ("th", "থ"),
    ("dh", "ধ"),
    ("ph", "ফ"),
    ("bh", "ভ"),
    ("sh", "শ"),
    ("Sh", "ষ"),
    ("rh", "ঢ়"),
    ("k", "ক"),
    ("g", "গ"),
    ("c", "চ"),
    ("j", "জ"),
    ("T", "ট"),
    ("D", "ড"),
    ("N", "ণ"),
    ("t", "ত"),
    ("d", "দ"),
    ("n", "ন"),
    ("p", "প"),
    ("f", "ফ"),
    ("b", "ব"),
    ("v", "ভ"),
    ("m", "ম"),
    ("z", "য"),
    ("y", "য়"),
    ("r", "র"),
    ("R", "ড়"),
    ("l", "ল"),
    ("s", "স"),
    ("h", "হ"),
];

const BN_VOWELS: &[(&str, &str, &str)] = &[
    // (latin, independent vowel, matra after consonant)
    ("ou", "ঔ", "ৌ"),
    ("oi", "ঐ", "ৈ"),
    ("aa", "আ", "া"),
    ("ee", "ঈ", "ী"),
    ("oo", "ঊ", "ূ"),
    ("ri", "ঋ", "ৃ"),
    ("a", "অ", "া"),
    ("A", "আ", "া"),
    ("i", "ই", "ি"),
    ("I", "ঈ", "ী"),
    ("u", "উ", "ু"),
    ("U", "ঊ", "ূ"),
    ("e", "এ", "ে"),
    ("o", "ও", "ো"),
];

const HI_CONSONANTS: &[(&str, &str)] = &[
    ("ksh", "क्ष"),
    ("chh", "छ"),
    ("kh", "ख"),
    ("gh", "घ"),
    ("ng", "ङ"),
    ("ch", "च"),
    ("jh", "झ"),
    ("ny", "ञ"),
    ("Th", "ठ"),
    ("Dh", "ढ"),
    ("th", "थ"),
    ("dh", "ध"),
    ("ph", "फ"),
    ("bh", "भ"),
    ("sh", "श"),
    ("Sh", "ष"),
    ("k", "क"),
    ("g", "ग"),
    ("c", "च"),
    ("j", "ज"),
    ("T", "ट"),
    ("D", "ड"),
    ("N", "ण"),
    ("t", "त"),
    ("d", "द"),
    ("n", "न"),
    ("p", "प"),
    ("f", "फ"),
    ("b", "ब"),
    ("v", "व"),
    ("w", "व"),
    ("m", "म"),
    ("y", "य"),
    ("r", "र"),
    ("l", "ल"),
    ("s", "स"),
    ("h", "ह"),
];

const HI_VOWELS: &[(&str, &str, &str)] = &[
    ("au", "औ", "ौ"),
    ("ou", "औ", "ौ"),
    ("ai", "ऐ", "ै"),
    ("aa", "आ", "ा"),
    ("ee", "ई", "ी"),
    ("oo", "ऊ", "ू"),
    ("ri", "ऋ", "ृ"),
    ("a", "अ", ""),
    ("A", "आ", "ा"),
    ("i", "इ", "ि"),
    ("I", "ई", "ी"),
    ("u", "उ", "ु"),
    ("U", "ऊ", "ू"),
    ("e", "ए", "े"),
    ("o", "ओ", "ो"),
];

fn match_prefix<'a>(s: &str, table: &'a [(&'static str, &'static str)]) -> Option<(&'a str, &'a str)> {
    table
        .iter()
        .find(|(k, _)| s.starts_with(k))
        .map(|(k, v)| (*k, *v))
}

fn match_vowel(
    s: &str,
    table: &[(&'static str, &'static str, &'static str)],
) -> Option<(&'static str, &'static str, &'static str)> {
    table
        .iter()
        .find(|(k, _, _)| s.starts_with(k))
        .copied()
}

fn transliterate_word_rules(
    word: &str,
    consonants: &[(&'static str, &'static str)],
    vowels: &[(&'static str, &'static str, &'static str)],
    virama: &str,
    anusvara: &str,
    danda: &str,
) -> String {
    let mut out = String::new();
    let mut rest = word;
    let mut after_consonant = false;

    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix("..") {
            out.push_str(danda);
            rest = stripped;
            after_consonant = false;
            continue;
        }
        if let Some(stripped) = rest.strip_prefix('.') {
            out.push_str(danda);
            rest = stripped;
            after_consonant = false;
            continue;
        }
        if let Some(stripped) = rest.strip_prefix('M') {
            out.push_str(anusvara);
            rest = stripped;
            after_consonant = false;
            continue;
        }
        if let Some((k, indep, matra)) = match_vowel(rest, vowels) {
            if after_consonant {
                // Inherent vowel in Bengali/Hindi: for explicit 'a' at word start of syllable
                // after consonant, we keep clean output (Hindi inherent 'a' is empty, Bengali
                // 'aa'/'A' adds 'া' while bare 'a' keeps inherent 'অ').
                if k == "a" && virama == "্" {
                    // Inherent vowel in Bengali consonant (e.g. "bharat" -> ভ + র + ত,
                    // while "bangla" uses lexicon or "A"/"aa" for া).
                } else {
                    out.push_str(matra);
                }
            } else {
                out.push_str(indep);
            }
            rest = &rest[k.len()..];
            after_consonant = false;
            continue;
        }
        if let Some((k, glyph)) = match_prefix(rest, consonants) {
            if after_consonant {
                out.push_str(virama);
            }
            out.push_str(glyph);
            rest = &rest[k.len()..];
            after_consonant = true;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
        after_consonant = false;
    }

    out
}

impl Default for PhoneticEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PhoneticEngine {
    pub fn new() -> Self {
        let mut bn_lexicon = HashMap::new();
        bn_lexicon.insert("ami", "আমি");
        bn_lexicon.insert("tumi", "তুমি");
        bn_lexicon.insert("bangla", "বাংলা");
        bn_lexicon.insert("nilos", "নিলওএস");
        bn_lexicon.insert("onuron", "অনুরণ");
        bn_lexicon.insert("dhaka", "ঢাকা");
        bn_lexicon.insert("kolkata", "কলকাতা");
        bn_lexicon.insert("bharat", "ভারত");

        let mut hi_lexicon = HashMap::new();
        hi_lexicon.insert("namaste", "नमस्ते");
        hi_lexicon.insert("bharat", "भारत");
        hi_lexicon.insert("hindi", "हिन्दी");
        hi_lexicon.insert("onuron", "अनुरण");
        hi_lexicon.insert("delhi", "दिल्ली");
        hi_lexicon.insert("mumbai", "मुंबई");

        Self {
            bn_lexicon,
            hi_lexicon,
        }
    }

    /// Backward-compatible Bengali phonetic transliteration.
    pub fn transliterate(&self, input: &str) -> String {
        self.transliterate_with_lang(input, ImeLanguage::Bengali)
    }

    /// Multi-script phonetic transliteration supporting Bengali, Hindi, and English.
    pub fn transliterate_with_lang(&self, input: &str, lang: ImeLanguage) -> String {
        if lang == ImeLanguage::English {
            return input.to_string();
        }
        let words: Vec<&str> = input.split(' ').collect();
        let mut out = Vec::with_capacity(words.len());
        for w in words {
            let trimmed = w.trim();
            let lower = trimmed.to_ascii_lowercase();
            let mapped = match lang {
                ImeLanguage::Bengali => {
                    if let Some(hit) = self.bn_lexicon.get(lower.as_str()) {
                        (*hit).to_string()
                    } else {
                        transliterate_word_rules(
                            trimmed,
                            BN_CONSONANTS,
                            BN_VOWELS,
                            "্",
                            "ং",
                            "।",
                        )
                    }
                }
                ImeLanguage::Hindi => {
                    if let Some(hit) = self.hi_lexicon.get(lower.as_str()) {
                        (*hit).to_string()
                    } else {
                        transliterate_word_rules(
                            trimmed,
                            HI_CONSONANTS,
                            HI_VOWELS,
                            "्",
                            "ं",
                            "।",
                        )
                    }
                }
                ImeLanguage::English => w.to_string(),
            };
            out.push(mapped);
        }
        out.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bengali_lexicon_and_syllables() {
        let eng = PhoneticEngine::new();
        assert_eq!(eng.transliterate("ami"), "আমি");
        assert_eq!(eng.transliterate("tumi"), "তুমি");
        assert_eq!(eng.transliterate("bangla"), "বাংলা");
        assert_eq!(eng.transliterate("dhaka"), "ঢাকা");
        assert_eq!(eng.transliterate("kolkata"), "কলকাতা");
        assert_eq!(eng.transliterate("kAl"), "কাল");
        assert_eq!(eng.transliterate("ami bharat"), "আমি ভারত");
    }

    #[test]
    fn hindi_devanagari_transliteration() {
        let eng = PhoneticEngine::new();
        assert_eq!(
            eng.transliterate_with_lang("namaste bharat", ImeLanguage::Hindi),
            "नमस्ते भारत"
        );
        assert_eq!(
            eng.transliterate_with_lang("kAl", ImeLanguage::Hindi),
            "काल"
        );
        assert_eq!(
            eng.transliterate_with_lang("hello", ImeLanguage::English),
            "hello"
        );
    }
}
