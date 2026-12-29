//! Rohdatei-Forensik der Löschabnahme (`B-1004`, `L-3`): sucht Kanarien in allen Dateien und
//! Verzeichnisnamen eines Datenverzeichnisses. Gesucht wird nach dem Kanarienwort ohne seine
//! letzten zwei Zeichen, damit auch ein gestemmter Term als Rest zählt.
//!
//! Die Selbsttests laufen ohne `--features acceptance`: Ein Scanner, der nichts findet, machte
//! jede Abwesenheitsprüfung der Abnahme leer grün (`R-12`).

use std::path::{Path, PathBuf};

use crate::{ensure, Res};

/// Fundstellen je Suchbegriff: `(Kanarie oder `vector[i]`, ["<Pfad> [<Darstellung>]"])`.
pub type Funde = Vec<(String, Vec<String>)>;

fn io<T>(what: &Path, result: std::io::Result<T>) -> Res<T> {
    result.map_err(|e| format!("{}: {e}", what.display()))
}

/// Alle Einträge unter `dir` (rekursiv), Verzeichnisse eingeschlossen.
fn entries(dir: &Path) -> Res<Vec<(PathBuf, bool)>> {
    let mut found = Vec::new();
    for entry in io(dir, std::fs::read_dir(dir))? {
        let entry = io(dir, entry)?;
        let path = entry.path();
        let is_dir = io(&path, entry.file_type())?.is_dir();
        if is_dir {
            found.extend(entries(&path)?);
        }
        found.push((path, is_dir));
    }
    found.sort();
    Ok(found)
}

/// Alle Dateien unter `dir` (rekursiv), sortiert.
///
/// # Errors
/// Verzeichnis oder Eintrag nicht lesbar.
pub fn files(dir: &Path) -> Res<Vec<PathBuf>> {
    Ok(entries(dir)?
        .into_iter()
        .filter_map(|(path, is_dir)| (!is_dir).then_some(path))
        .collect())
}

/// Kopie eines Datenverzeichnisses in ein neues temporäres Verzeichnis.
///
/// # Errors
/// Lesen oder Schreiben schlägt fehl.
pub fn copy_store(from: &Path) -> Res<tempfile::TempDir> {
    let to = tempfile::tempdir().map_err(|e| e.to_string())?;
    for path in files(from)? {
        let target = to
            .path()
            .join(path.strip_prefix(from).map_err(|e| e.to_string())?);
        if let Some(parent) = target.parent() {
            io(parent, std::fs::create_dir_all(parent))?;
        }
        io(&path, std::fs::copy(&path, &target))?;
    }
    Ok(to)
}

/// Kanarienwort ohne die letzten zwei Zeichen.
#[must_use]
pub fn stem(canary: &str) -> &str {
    canary
        .get(..canary.len().saturating_sub(2))
        .unwrap_or(canary)
}

/// Exakte Bytefolgensuche (Boyer-Moore-Horspool) ohne Indexing/Slicing (`R-1`) und
/// schnell genug für mehrstellige MiB-Dateien im Debug-Testprofil (`B-1004`).
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let m = needle.len();
    if m == 0 {
        return true;
    }
    if m > haystack.len() {
        return false;
    }
    let last_idx = m - 1;
    let Some(&needle_last) = needle.last() else {
        return false;
    };
    let mut shift = [m; 256];
    for (idx, &byte) in needle.iter().take(last_idx).enumerate() {
        if let Some(slot) = shift.get_mut(usize::from(byte)) {
            *slot = last_idx - idx;
        }
    }
    let mut pos = 0usize;
    while let Some(end) = pos.checked_add(m) {
        if end > haystack.len() {
            break;
        }
        let Some(&hay_last) = haystack.get(end - 1) else {
            break;
        };
        if hay_last == needle_last && haystack.get(pos..end) == Some(needle) {
            return true;
        }
        let step = shift.get(usize::from(hay_last)).copied().unwrap_or(1);
        pos = pos.saturating_add(step);
    }
    false
}

/// Reines Rust-SHA-256 nach FIPS 180-4 ohne externe Abhängigkeiten und ohne `[]`-Indexing.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = u64::try_from(data.len())
        .unwrap_or(u64::MAX)
        .wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len().saturating_add(72));
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (dst, chunk) in w.iter_mut().take(16).zip(block.chunks_exact(4)) {
            if let Ok(arr) = <[u8; 4]>::try_from(chunk) {
                *dst = u32::from_be_bytes(arr);
            }
        }
        for i in 16..64 {
            let w15 = w.get(i - 15).copied().unwrap_or(0);
            let w2 = w.get(i - 2).copied().unwrap_or(0);
            let w16 = w.get(i - 16).copied().unwrap_or(0);
            let w7 = w.get(i - 7).copied().unwrap_or(0);
            let s0 = w15.rotate_right(7) ^ w15.rotate_right(18) ^ (w15 >> 3);
            let s1 = w2.rotate_right(17) ^ w2.rotate_right(19) ^ (w2 >> 10);
            if let Some(slot) = w.get_mut(i) {
                *slot = w16.wrapping_add(s0).wrapping_add(w7).wrapping_add(s1);
            }
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (&wi, &ki) in w.iter().zip(K.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    let mut out = [0u8; 32];
    for (dst, word) in out.chunks_exact_mut(4).zip(state) {
        dst.copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn utf16_le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn utf16_be(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

fn f32_le_bytes(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|v| v.to_le_bytes()).collect()
}

struct Needle {
    label: String,
    utf8_exact: String,
    utf8_lower: String,
    raw_patterns: Vec<(&'static str, Vec<u8>)>,
}

fn needles(canaries: &[&str], vectors: &[&[f32]]) -> Vec<Needle> {
    let mut all = Vec::with_capacity(canaries.len().saturating_add(vectors.len()));
    for &canary in canaries {
        let exact = stem(canary).to_string();
        let lower = exact.to_ascii_lowercase();
        let canary_lower = canary.to_ascii_lowercase();
        let mut raw_patterns = vec![
            ("utf16le", utf16_le(&exact)),
            ("utf16be", utf16_be(&exact)),
            ("sha256", sha256(canary.as_bytes()).to_vec()),
            ("sha256-stem", sha256(exact.as_bytes()).to_vec()),
        ];
        if lower != exact {
            raw_patterns.push(("utf16le-lower", utf16_le(&lower)));
            raw_patterns.push(("utf16be-lower", utf16_be(&lower)));
        }
        if canary_lower != canary {
            raw_patterns.push(("sha256-lower", sha256(canary_lower.as_bytes()).to_vec()));
        }
        all.push(Needle {
            label: canary.to_string(),
            utf8_exact: exact,
            utf8_lower: lower,
            raw_patterns,
        });
    }
    for (idx, vector) in vectors.iter().enumerate() {
        all.push(Needle {
            label: format!("vector[{idx}]"),
            utf8_exact: String::new(),
            utf8_lower: String::new(),
            raw_patterns: vec![("f32-le", f32_le_bytes(vector))],
        });
    }
    all
}

/// Durchsucht Inhalt und Namen aller Einträge unter `data`: UTF-8 (ohne Rücksicht auf Groß- und
/// Kleinschreibung), UTF-16LE/BE, ungesalzener SHA-256-Digest (32 Rohbytes) und
/// IEEE-754-`f32`-LE-Bytefolgen der Vektoren.
///
/// # Errors
/// Ein Eintrag ist nicht lesbar.
pub fn scan(data: &Path, canaries: &[&str], vectors: &[&[f32]]) -> Res<Funde> {
    let needles = needles(canaries, vectors);
    let mut found: Funde = needles
        .iter()
        .map(|n| (n.label.clone(), Vec::new()))
        .collect();
    for (path, is_dir) in entries(data)? {
        let bytes = if is_dir {
            Vec::new()
        } else {
            io(&path, std::fs::read(&path))?
        };
        // `str::contains` statt Fensterschleife: Die vorkompilierte Standardbibliothek sucht
        // auch im Debug-Testlauf schnell.
        let exact_text = String::from_utf8_lossy(&bytes);
        let lower_text = exact_text.to_ascii_lowercase();
        let name = path
            .strip_prefix(data)
            .unwrap_or(&path)
            .display()
            .to_string();
        let lower_name = name.to_ascii_lowercase();
        for (needle, (_, hits)) in needles.iter().zip(found.iter_mut()) {
            if !needle.utf8_exact.is_empty()
                && (exact_text.contains(&needle.utf8_exact)
                    || lower_text.contains(&needle.utf8_lower)
                    || name.contains(&needle.utf8_exact)
                    || lower_name.contains(&needle.utf8_lower))
            {
                hits.push(format!("{name} [utf8]"));
            }
            for (encoding, pattern) in &needle.raw_patterns {
                if contains_bytes(&bytes, pattern) {
                    hits.push(format!("{name} [{encoding}]"));
                }
            }
        }
    }
    Ok(found)
}

/// Positivkontrolle: Jeder Suchbegriff liegt wirklich auf der Platte.
///
/// # Errors
/// Mindestens eine Kanarie oder ein Vektor fehlt; dann bewiese eine spätere Abwesenheit nichts.
pub fn assert_present(data: &Path, canaries: &[&str], vectors: &[&[f32]], phase: &str) -> Res {
    let missing: Vec<String> = scan(data, canaries, vectors)?
        .into_iter()
        .filter(|(_, hits)| hits.is_empty())
        .map(|(label, _)| label)
        .collect();
    ensure(
        missing.is_empty(),
        format!("{phase}: Positivkontrolle ungültig, nicht gefunden: {missing:?}"),
    )
}

/// Kein Suchbegriff liegt in irgendeiner Darstellung auf der Platte.
///
/// # Errors
/// Fundstellen als `LÖSCHREST`.
pub fn assert_absent(data: &Path, canaries: &[&str], vectors: &[&[f32]], phase: &str) -> Res {
    let left: Funde = scan(data, canaries, vectors)?
        .into_iter()
        .filter(|(_, hits)| !hits.is_empty())
        .collect();
    ensure(left.is_empty(), format!("{phase}: LÖSCHREST {left:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "KqzScannerProbeVwx";
    const VECTOR: [f32; 4] = [0.137_254_9, -0.419_607_85, 0.725_490_2, -0.827_451];

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> Res {
        let path = dir.join(name);
        io(&path, std::fs::write(&path, bytes))
    }

    /// FIPS 180-4, Beispiel "abc".
    #[test]
    fn sha256_standardvektor() -> Res {
        let expected: [u8; 32] = [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ];
        ensure(sha256(b"abc") == expected, "SHA-256 falsch")
    }

    #[test]
    fn jede_darstellung_wird_erkannt() -> Res {
        let cases: [(&str, Vec<u8>, &str); 6] = [
            ("utf8", stem(CANARY).as_bytes().to_vec(), "[utf8]"),
            (
                "utf8-klein",
                stem(CANARY).to_ascii_lowercase().into_bytes(),
                "[utf8]",
            ),
            ("utf16le", utf16_le(stem(CANARY)), "[utf16le]"),
            ("utf16be", utf16_be(stem(CANARY)), "[utf16be]"),
            ("sha256", sha256(CANARY.as_bytes()).to_vec(), "[sha256]"),
            ("f32-le", f32_le_bytes(&VECTOR), "[f32-le]"),
        ];
        for (name, payload, tag) in cases {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let mut blob = vec![0xAA_u8; 64];
            blob.extend_from_slice(&payload);
            blob.extend_from_slice(&[0x55_u8; 64]);
            write(dir.path(), "probe.bin", &blob)?;
            let found = scan(dir.path(), &[CANARY], &[&VECTOR])?;
            ensure(
                found
                    .iter()
                    .any(|(_, hits)| hits.iter().any(|h| h.contains(tag))),
                format!("{name} ({tag}) nicht erkannt: {found:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn namen_von_dateien_und_leeren_verzeichnissen_zaehlen() -> Res {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let sub = dir.path().join("quarantaene").join(CANARY);
        io(&sub, std::fs::create_dir_all(&sub))?;
        assert_present(dir.path(), &[CANARY], &[], "Verzeichnisname")?;
        ensure(
            assert_absent(dir.path(), &[CANARY], &[], "Verzeichnisname").is_err(),
            "leeres Verzeichnis mit Kanarie im Namen gilt als sauber",
        )
    }

    #[test]
    fn sauber_und_fehlend_sind_unterscheidbar() -> Res {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        write(dir.path(), "sauber.bin", b"voellig fremder inhalt")?;
        assert_absent(dir.path(), &[CANARY], &[&VECTOR], "sauber")?;
        ensure(
            assert_present(dir.path(), &[CANARY], &[], "fehlt").is_err(),
            "Positivkontrolle ohne Fund gilt als bestanden",
        )?;
        ensure(
            scan(&dir.path().join("gibt-es-nicht"), &[CANARY], &[]).is_err(),
            "fehlendes Verzeichnis gilt als leer",
        )
    }
}
