"""`ctx.py toter-code`: Nutzer zaehlen im ganzen Workspace, Testfunktionen sind kein toter Code."""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "audit"))
import dead_code_pruner as pruner  # noqa: E402

FIXTURE = {
    "crates/a/Cargo.toml": "",
    "crates/a/src/lib.rs": r'''
mod helfer;
pub use helfer::nur_exportiert;
pub fn von_b_genutzt() {}
pub fn verwaist() {}
pub fn nur_im_test() {}
pub fn per_serde() -> u8 { 0 }
pub const GRENZE: u8 = 1;
#[derive(Deserialize)]
pub struct Konfig { #[serde(default = "per_serde")] x: u8 }
impl Konfig { pub fn zeige(&self) -> String { let _q = b'"'; format!("{GRENZE}") } }
fn main() { Konfig { x: 0 }.zeige(); }

#[cfg(test)]
mod tests {
    fn testhelfer_ohne_aufruf() {}
    #[test]
    fn prueft() { super::nur_im_test(); }
}
''',
    "crates/a/src/helfer.rs": "pub fn nur_exportiert() {}\n#[tokio::test]\nasync fn einzelner_test() {}\n",
    "crates/b/Cargo.toml": "",
    "crates/b/src/lib.rs": "// verwaist() steht nur im Kommentar\npub(crate) fn main() { a::von_b_genutzt(); }\n",
}


class DeadCodeTest(unittest.TestCase):
    def test_drei_gruppen_ueber_den_ganzen_workspace(self):
        with tempfile.TemporaryDirectory() as td:
            for name, text in FIXTURE.items():
                p = Path(td) / name
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(text)
            result = pruner.analyze(Path(td))
        got = {g: sorted(c["name"] for c in result.get("a", {}).get(g, [])) for g in pruner.GRUPPEN}
        self.assertEqual(got, {"ohne_nutzer": ["verwaist"], "nur_tests": ["nur_im_test"],
                               "nur_reexport": ["nur_exportiert"]})


if __name__ == "__main__":
    unittest.main()
