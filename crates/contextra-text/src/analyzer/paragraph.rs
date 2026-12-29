//! Paragrafenangaben als zusätzliche Terme.

/// `§ 4 Abs. 2 Satz 1` ergibt `§4`, `§4abs2`, `§4abs2satz1`. Linear, ohne Rückverfolgung.
///
/// Jede Gliederungsebene kommt je `§` nur einmal vor: Ohne diese Grenze wüchse die Kette mit
/// jeder Wiederholung und ihre Kopien quadratisch mit der Eingabe (B-413).
pub(super) fn paragraph_references(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for after in text.split('§').skip(1) {
        let mut rest = after.trim_start();
        let Some(number) = take_number(&mut rest) else {
            continue;
        };
        let mut reference = format!("§{number}");
        out.push(reference.clone());
        let mut seen: Vec<&str> = Vec::new();
        loop {
            let mut ahead = rest.trim_start();
            let keyword = take_while(&mut ahead, char::is_alphabetic).to_lowercase();
            let keyword = match keyword.as_str() {
                "abs" | "absatz" => "abs",
                "satz" => "satz",
                "nr" | "nummer" => "nr",
                _ => break,
            };
            if seen.contains(&keyword) {
                break;
            }
            seen.push(keyword);
            ahead = ahead.strip_prefix('.').unwrap_or(ahead).trim_start();
            let Some(number) = take_number(&mut ahead) else {
                break;
            };
            reference.push_str(keyword);
            reference.push_str(&number);
            out.push(reference.clone());
            rest = ahead;
        }
    }
    out
}

/// Ziffern mit höchstens einem Buchstaben (`4`, `312b`).
fn take_number(rest: &mut &str) -> Option<String> {
    let mut number = take_while(rest, |c| c.is_ascii_digit()).to_string();
    if number.is_empty() {
        return None;
    }
    let mut chars = rest.chars();
    if let Some(letter) = chars.next().filter(char::is_ascii_lowercase) {
        if !chars.as_str().starts_with(char::is_alphanumeric) {
            number.push(letter);
            *rest = chars.as_str();
        }
    }
    Some(number)
}

fn take_while<'a>(rest: &mut &'a str, keep: impl Fn(char) -> bool) -> &'a str {
    let end = rest.find(|c| !keep(c)).unwrap_or(rest.len());
    let (head, tail) = rest.split_at_checked(end).unwrap_or((rest, ""));
    *rest = tail;
    head
}
