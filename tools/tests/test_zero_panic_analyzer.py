"""`ctx.py panics`: Testmodule und Compilezeit-Zusicherungen sind keine Produktionsverstoesse."""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "audit"))
import zero_panic_analyzer as zpa  # noqa: E402

FIXTURE = {
    "src/lib.rs": '''
#[cfg(test)]
use std::fmt;
pub fn nach_cfg_test_item(x: Option<u8>) -> u8 { x.unwrap() }
#[cfg(test)]
mod hilfen;
const _: () = {
    assert!(size_of::<u8>() == 1);
};
const _: () =
    assert!(size_of::<u8>() == 1);
pub fn inline<const R: u8>() {
    const { assert!(R > 0, "Klammer } im Text") };
}
#[cfg(all(test, not(loom)))]
mod tests {
    fn t() { None::<u8>.unwrap(); }
}
#[cfg(all(test, unix))]
mod unix_tests {
    fn t(a: [u8; 2]) { None::<u8>.expect("x"); }
}
''',
    "src/hilfen.rs": "pub fn h() { assert!(true); }\n",
}


class ZeroPanicTest(unittest.TestCase):
    def test_nur_echter_produktionscode_zaehlt(self):
        with tempfile.TemporaryDirectory() as tmp:
            for rel, text in FIXTURE.items():
                p = Path(tmp) / "a" / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(text)
            report = zpa.analyze_crate(Path(tmp) / "a")
        self.assertEqual([(f["line"], f["kind"]) for f in report["findings_prod"]], [(4, "unwrap")])
        self.assertEqual(report["summary"]["test_panics"], 3)


if __name__ == "__main__":
    unittest.main()
