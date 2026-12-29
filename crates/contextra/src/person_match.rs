//! Vergleich der Personensuche (`B-766`): Faltung von Schreibweisen und Treffer in Wortfolgen.
//!
//! Alles hier ist rein und protokolliert nichts.

/// Art eines Treffers, vom stärksten zum schwächsten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchKind {
    /// E-Mail-Adresse.
    Email,
    /// Kennung (Kundennummer, IBAN, Telefonnummer).
    Identifier,
    /// Alle Namensteile nahe beieinander.
    FullName,
    /// Nachname mit Initiale statt Vorname.
    Initial,
    /// Schreibweise mit einem abweichenden Zeichen.
    Similar,
    /// Nur der Nachname.
    SurnameOnly,
}

impl MatchKind {
    /// Kurzname für Ausgaben.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Identifier => "kennung",
            Self::FullName => "voller_name",
            Self::Initial => "initiale",
            Self::Similar => "aehnlich",
            Self::SurnameOnly => "nur_nachname",
        }
    }
}

/// So viele fremde Wörter dürfen zwischen zwei Namensteilen stehen („Müller, Dr. Hans“).
const NAME_WINDOW: usize = 3;
/// Längste Wortfolge, die als eine Adresse oder Kennung gilt (IBAN in Vierergruppen).
const MAX_RUN: usize = 12;
/// Ab dieser Länge gilt ein abweichendes Zeichen als ähnliche Schreibweise.
const MIN_FUZZY_CHARS: usize = 5;

/// Ein gefaltetes Wort mit seiner Lage im Ursprungstext.
#[derive(Debug)]
pub(crate) struct Token {
    pub(crate) text: String,
    pub(crate) part: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// Die zwei Umschriften: `true` löst Umlaute deutsch auf (`ü` → `ue`), `false` streicht die
/// Zeichen nur (`ü` → `u`).
pub(crate) const FOLDS: [bool; 2] = [true, false];

fn fold_char(c: char, german: bool, out: &mut String) {
    let mapped = match c {
        'ä' | 'æ' => {
            if german || c == 'æ' {
                "ae"
            } else {
                "a"
            }
        }
        'ö' | 'ø' | 'œ' => {
            if german || c == 'œ' {
                "oe"
            } else {
                "o"
            }
        }
        'ü' => {
            if german {
                "ue"
            } else {
                "u"
            }
        }
        'å' => {
            if german {
                "aa"
            } else {
                "a"
            }
        }
        'ß' | 'ẞ' => "ss",
        'þ' => "th",
        'à' | 'á' | 'â' | 'ã' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ō' | 'ŏ' | 'ő' => "o",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => {
            out.push(c);
            return;
        }
    };
    out.push_str(mapped);
}

/// Zerlegt `text` in gefaltete Wörter und hängt sie an `out` an.
pub(crate) fn tokenize(text: &str, german: bool, part: usize, out: &mut Vec<Token>) {
    let mut word = String::new();
    let mut start = 0;
    let mut end = 0;
    for (at, c) in text.char_indices() {
        match c {
            // Weiche Trennzeichen und Breite-null-Zeichen trennen kein Wort.
            '\u{00ad}' | '\u{200b}'..='\u{200d}' | '\u{feff}' => {}
            // Zerlegte Umlaute (NFD): Trema hinter a, o, u.
            '\u{0308}' => {
                if german && word.ends_with(['a', 'o', 'u']) {
                    word.push('e');
                }
                end = at + c.len_utf8();
            }
            '\u{0300}'..='\u{036f}' => end = at + c.len_utf8(),
            c if c.is_alphanumeric() => {
                if word.is_empty() {
                    start = at;
                }
                end = at + c.len_utf8();
                for lower in c.to_lowercase() {
                    // `İ` wird zu `i` und einem kombinierenden Punkt.
                    if lower != '\u{0307}' {
                        fold_char(lower, german, &mut word);
                    }
                }
            }
            _ => push_word(&mut word, part, start, end, out),
        }
    }
    push_word(&mut word, part, start, end, out);
}

fn push_word(word: &mut String, part: usize, start: usize, end: usize, out: &mut Vec<Token>) {
    if !word.is_empty() {
        out.push(Token {
            text: std::mem::take(word),
            part,
            start,
            end,
        });
    }
}

/// Die gefalteten Wörter eines Suchbegriffs.
pub(crate) fn words(term: &str, german: bool) -> Vec<String> {
    let mut tokens = Vec::new();
    tokenize(term, german, 0, &mut tokens);
    tokens.into_iter().map(|t| t.text).collect()
}

/// Ein vorbereiteter Suchbegriff in einer Umschrift.
pub(crate) enum Pattern {
    Name(Vec<String>),
    /// Adresse oder Kennung als zusammengezogene Zeichenfolge.
    Joined(MatchKind, String),
}

/// Ein Fund: Wortbereich `first..=last` und Art.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) first: usize,
    pub(crate) last: usize,
    pub(crate) kind: MatchKind,
}

/// Ende der Wortfolge ab `from`, deren Zusammenzug `target` ergibt.
fn run_end(tokens: &[Token], from: usize, target: &str) -> Option<usize> {
    let mut rest = target;
    for (offset, token) in tokens.iter().skip(from).take(MAX_RUN).enumerate() {
        rest = rest.strip_prefix(token.text.as_str())?;
        if rest.is_empty() {
            return Some(from + offset);
        }
    }
    None
}

/// Höchstens ein Zeichen ersetzt, eingefügt, gelöscht oder mit dem Nachbarn vertauscht.
fn one_edit(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let a = a.get(same..).unwrap_or_default();
    let b = b.get(same..).unwrap_or_default();
    let tail = |s: &[char], n: usize| s.get(n..).unwrap_or_default().to_vec();
    tail(a, 1) == tail(b, 1)
        || tail(a, 1) == b
        || a == tail(b, 1)
        || (a.len() >= 2
            && b.len() >= 2
            && a.first() == b.get(1)
            && a.get(1) == b.first()
            && tail(a, 2) == tail(b, 2))
}

/// Wie gut passt das Dokumentwort zum Namensteil: exakt (auch Genitiv), Initiale, ähnlich.
fn part_match(word: &str, part: &str) -> Option<MatchKind> {
    if word == part || word.strip_suffix('s') == Some(part) {
        return Some(MatchKind::FullName);
    }
    if word.chars().count() == 1 && part.starts_with(word) {
        return Some(MatchKind::Initial);
    }
    let long = |s: &str| s.chars().count() >= MIN_FUZZY_CHARS;
    (long(word) && long(part) && one_edit(word, part)).then_some(MatchKind::Similar)
}

fn find_name(tokens: &[Token], parts: &[String], out: &mut Vec<Found>) {
    // Zusammengeschrieben: Benutzername, `HansMueller`, am Zeilenende getrenntes Wort.
    let joined = parts.concat();
    for from in 0..tokens.len() {
        if let Some(last) = run_end(tokens, from, &joined) {
            out.push(Found {
                first: from,
                last,
                kind: MatchKind::FullName,
            });
        }
    }
    let Some((surname, given)) = parts.split_last() else {
        return;
    };
    if given.is_empty() {
        for (at, token) in tokens.iter().enumerate() {
            if let Some(kind) = part_match(&token.text, surname) {
                if kind != MatchKind::Initial {
                    out.push(Found {
                        first: at,
                        last: at,
                        kind,
                    });
                }
            }
        }
        return;
    }
    for (at, token) in tokens.iter().enumerate() {
        let surname_kind = match part_match(&token.text, surname) {
            Some(MatchKind::Initial) | None => continue,
            Some(kind) => kind,
        };
        let reach = NAME_WINDOW + given.len();
        let from = at.saturating_sub(reach);
        let near: Vec<(usize, &Token)> = tokens
            .iter()
            .enumerate()
            .skip(from)
            .take(at - from + reach + 1)
            .filter(|(i, _)| *i != at)
            .collect();
        let (mut first, mut last, mut kind) = (at, at, surname_kind);
        let complete = given.iter().all(|name| {
            let best = near
                .iter()
                .filter_map(|(i, t)| part_match(&t.text, name).map(|k| (k, *i)))
                .min_by_key(|(k, i)| (*k, i.abs_diff(at)));
            best.is_some_and(|(k, i)| {
                (first, last, kind) = (first.min(i), last.max(i), kind.max(k));
                true
            })
        });
        if !complete {
            (first, last) = (at, at);
            kind = if surname_kind == MatchKind::Similar {
                MatchKind::Similar
            } else {
                MatchKind::SurnameOnly
            };
        }
        out.push(Found { first, last, kind });
    }
}

/// Alle Funde eines Musters in `tokens`.
pub(crate) fn find(tokens: &[Token], pattern: &Pattern, out: &mut Vec<Found>) {
    match pattern {
        Pattern::Name(parts) => find_name(tokens, parts, out),
        Pattern::Joined(kind, target) => {
            for first in 0..tokens.len() {
                if let Some(last) = run_end(tokens, first, target) {
                    out.push(Found {
                        first,
                        last,
                        kind: *kind,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn ein_abweichendes_zeichen() {
        for (a, b) in [("meier", "maier"), ("meier", "meir"), ("meier", "meire")] {
            assert!(one_edit(a, b) && one_edit(b, a), "{a} {b}");
        }
        assert!(!one_edit("meier", "mayer"));
        assert!(!one_edit("stephan", "stefan"));
    }

    #[test]
    fn umschriften_und_zerlegte_umlaute() {
        assert_eq!(words("Jürgen Müller", true), ["juergen", "mueller"]);
        assert_eq!(words("Jürgen Müller", false), ["jurgen", "muller"]);
        assert_eq!(words("Mu\u{0308}ller", true), ["mueller"]);
        assert_eq!(words("Mül\u{00ad}ler", true), ["mueller"]);
    }
}
