//! Kennungen und gruppiert geschriebene IBAN: reine Prädikate über einen Textabschnitt.

/// Längste IBAN nach ISO 13616; weitere Zifferngruppen gehören nicht mehr dazu (B-414).
const IBAN_MAX_CHARS: usize = 34;

pub(super) fn is_surrounding_punctuation(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '"'
            | '\''
            | '„'
            | '“'
            | '”'
            | '‚'
            | '‘'
            | '’'
            | '»'
            | '«'
    )
}

/// E-Mail, URL oder Zeichenfolge mit Ziffer und innerem Trennzeichen (Version, Aktenzeichen).
pub(super) fn is_identifier(chunk: &str) -> bool {
    let email = chunk
        .split_once('@')
        .is_some_and(|(user, host)| !user.is_empty() && host.contains('.'));
    let url = chunk.contains("://");
    let numbered = chunk.chars().any(|c| c.is_ascii_digit())
        && chunk
            .trim_matches(|c: char| !c.is_alphanumeric())
            .contains(['.', '-', '/', ':', '_']);
    email || url || numbered || is_symbolic_identifier(chunk)
}

/// Robotik- und Code-Kennungen ohne Ziffer (B-404): `base_link` (Unterstrich zwischen
/// Buchstaben/Ziffern) oder Pfad mit führendem `/` (`/arm/joint`).
fn is_symbolic_identifier(chunk: &str) -> bool {
    let snake = chunk
        .trim_matches(|c: char| !c.is_alphanumeric())
        .split('_')
        .filter(|p| !p.is_empty())
        .count()
        > 1;
    let path = chunk
        .strip_prefix('/')
        .is_some_and(|rest| rest.chars().next().is_some_and(char::is_alphanumeric));
    snake || path
}

/// Ländercode plus zwei Prüfziffern, danach nur Buchstaben und Ziffern.
pub(super) fn is_iban_head(chunk: &str) -> bool {
    let mut chars = chunk.chars();
    chunk.len() <= IBAN_MAX_CHARS
        && chars
            .by_ref()
            .take(2)
            .filter(char::is_ascii_uppercase)
            .count()
            == 2
        && chars.by_ref().take(2).filter(char::is_ascii_digit).count() == 2
        && chars.all(|c| c.is_ascii_alphanumeric())
}

/// Passt die nächste Gruppe noch in eine IBAN? Gruppen sind reines ASCII, Bytes = Zeichen.
pub(super) fn iban_passt(iban: &str, chunk: &str) -> bool {
    let group = chunk.trim_matches(is_surrounding_punctuation);
    iban.len().saturating_add(group.len()) <= IBAN_MAX_CHARS
}

/// Folgegruppe einer gruppiert geschriebenen IBAN.
pub(super) fn is_iban_group(chunk: &str) -> bool {
    let group = chunk.trim_matches(is_surrounding_punctuation);
    (1..=4).contains(&group.len())
        && group.chars().all(|c| c.is_ascii_alphanumeric())
        && group.chars().any(|c| c.is_ascii_digit())
}
