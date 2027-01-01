//! Welcher Text eines WordprocessingML-Teils zum Dokument gehört.
//!
//! Hauptteil, Fußnoten, Kommentare und Kopfzeilen nutzen dieselbe Regel: Text steht nur in
//! `t` und `delText`; Gelöschtes und Ausgeblendetes folgt der [`ExtractPolicy`].

use crate::formats::docx::styles::{is_on, StyleMap};
use crate::limits::ExtractPolicy;
use crate::safe::xml::attribute;
use quick_xml::events::BytesStart;

/// Verbleib eines Textstücks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    Keep,
    /// Wegen `w:vanish` ausgelassen; der Aufrufer meldet das.
    Hidden,
    /// Gelöscht oder kein Dokumenttext.
    Drop,
}

/// Zustand beim Durchlaufen eines Teils. Jedes `Start` und `End` muss durchgereicht werden.
#[derive(Debug, Default)]
pub(super) struct RunFilter<'a> {
    styles: Option<&'a StyleMap>,
    /// Offene Elemente eines ausgelassenen Zweigs.
    skipped: u32,
    /// Je offenem `AlternateContent`: ob schon ein `Choice` gelesen wurde.
    alternates: Vec<bool>,
    /// Offene `del`/`moveFrom`; sie können verschachtelt sein.
    deleted: u32,
    /// Je offenem Lauf. Ein Textfeld im Lauf erbt dessen Zustand.
    runs: Vec<Run>,
    /// Je offenem Absatz: ob seine Vorlage ausblendet.
    paragraphs: Vec<bool>,
    /// Offene `pPr`; ihr `rPr` betrifft nur die Absatzmarke, nicht den Text.
    paragraph_properties: u32,
    in_text: bool,
    in_deleted_text: bool,
}

/// Die Angaben zur Ausblendung eines Laufs.
#[derive(Debug, Default, Clone, Copy)]
struct Run {
    inherited: bool,
    /// `w:vanish` am Lauf selbst; geht allem anderen vor.
    direct: Option<bool>,
    /// Aus der Zeichenvorlage.
    style: bool,
}

impl<'a> RunFilter<'a> {
    pub(super) fn new(styles: &'a StyleMap) -> Self {
        Self {
            styles: Some(styles),
            ..Self::default()
        }
    }

    fn style_hides(&self, element: &BytesStart<'_>) -> bool {
        self.styles
            .zip(attribute(element, b"val"))
            .is_some_and(|(styles, id)| styles.hidden(&id))
    }

    /// `false`: Das Element liegt in einem ausgelassenen Zweig und ist zu übergehen.
    pub(super) fn start(&mut self, element: &BytesStart<'_>) -> bool {
        if self.skipped > 0 {
            self.skipped = self.skipped.saturating_add(1);
            return false;
        }
        match element.local_name().as_ref() {
            b"AlternateContent" => self.alternates.push(false),
            // Von den Zweigen zählt nur der erste `Choice`, sonst stünde der Text doppelt da.
            b"Choice" => {
                if let Some(chosen) = self.alternates.last_mut() {
                    if std::mem::replace(chosen, true) {
                        self.skipped = 1;
                        return false;
                    }
                }
            }
            b"Fallback" if self.alternates.last() == Some(&true) => {
                self.skipped = 1;
                return false;
            }
            // `pPrChange`, `rPrChange` usw. halten die früheren, nicht mehr gültigen Angaben.
            name if name.ends_with(b"Change") => {
                self.skipped = 1;
                return false;
            }
            b"del" | b"moveFrom" => self.deleted = self.deleted.saturating_add(1),
            b"p" => self.paragraphs.push(false),
            b"pPr" => {
                self.paragraph_properties = self.paragraph_properties.saturating_add(1);
            }
            b"pStyle" => {
                let hides = self.style_hides(element);
                if let Some(paragraph) = self.paragraphs.last_mut() {
                    *paragraph = hides;
                }
            }
            b"r" => {
                let inherited = self.hidden();
                self.runs.push(Run {
                    inherited,
                    ..Run::default()
                });
            }
            // Außerhalb eines Laufs betreffen diese Angaben nur die Absatzmarke.
            b"rStyle" if self.paragraph_properties == 0 => {
                let hides = self.style_hides(element);
                if let Some(run) = self.runs.last_mut() {
                    run.style = hides;
                }
            }
            b"vanish" if self.paragraph_properties == 0 => {
                let on = is_on(element);
                if let Some(run) = self.runs.last_mut() {
                    run.direct = Some(on);
                }
            }
            b"t" => self.in_text = true,
            b"delText" => self.in_deleted_text = true,
            _ => {}
        }
        true
    }

    /// `false` wie bei [`RunFilter::start`].
    pub(super) fn end(&mut self, name: &[u8]) -> bool {
        if self.skipped > 0 {
            self.skipped = self.skipped.saturating_sub(1);
            return false;
        }
        match name {
            b"AlternateContent" => {
                self.alternates.pop();
            }
            b"del" | b"moveFrom" => self.deleted = self.deleted.saturating_sub(1),
            b"r" => {
                self.runs.pop();
            }
            b"p" => {
                self.paragraphs.pop();
            }
            b"pPr" => {
                self.paragraph_properties = self.paragraph_properties.saturating_sub(1);
            }
            b"t" => self.in_text = false,
            b"delText" => self.in_deleted_text = false,
            _ => {}
        }
        true
    }

    /// Ob gerade ein Lauf offen ist; `tab` und `br` sind nur dort Zeichen.
    pub(super) fn in_run(&self) -> bool {
        !self.runs.is_empty()
    }

    fn hidden(&self) -> bool {
        let Some(run) = self.runs.last() else {
            return false;
        };
        // Absatz- und Zeichenvorlage sind Umschalter: beide zusammen heben sich auf.
        let paragraph = self.paragraphs.last().copied().unwrap_or(false);
        run.direct
            .unwrap_or(run.inherited || (run.style ^ paragraph))
    }

    /// Verbleib eines Textereignisses.
    pub(super) fn text(&self, policy: &ExtractPolicy) -> Fate {
        if self.skipped > 0 || !(self.in_text || self.in_deleted_text) {
            return Fate::Drop;
        }
        self.mark(policy)
    }

    /// Verbleib eines Zeichens, das ein Element darstellt (Tabulator, Umbruch, Bildunterschrift).
    pub(super) fn mark(&self, policy: &ExtractPolicy) -> Fate {
        let deleted = self.deleted > 0 || self.in_deleted_text;
        if deleted && !policy.include_tracked_deletions {
            Fate::Drop
        } else if self.hidden() && !policy.include_hidden {
            Fate::Hidden
        } else {
            Fate::Keep
        }
    }
}
