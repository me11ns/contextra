//! Gate Module (`D-248` Nr. 2): Ohne das Fassaden-Feature kompiliert keine Abhängigkeit des
//! Moduls mit. Feature standardmäßig aus, Kante nur optional über die Fassade.

use contextra_arch_tests::load_crates;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// (Feature der Fassade, Modul-Crate, schwere Abhängigkeit, die nur das Modul nennen darf)
const MODULE: [(&str, &str, Option<&str>); 3] = [
    ("sandbox", "contextra-sandbox", Some("wasmtime")),
    ("kvcache", "contextra-kvcache", None),
    ("graph", "contextra-graph", None),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Abhängigkeiten außer `dev-dependencies`, auch unter `[target.*]`.
fn abhaengigkeiten(doc: &Table) -> Vec<(&String, &Value)> {
    let mut tabellen = vec![doc];
    if let Some(ziele) = doc.get("target").and_then(Value::as_table) {
        tabellen.extend(ziele.values().filter_map(Value::as_table));
    }
    tabellen
        .into_iter()
        .flat_map(|t| ["dependencies", "build-dependencies"].map(|k| t.get(k)))
        .filter_map(|t| t.and_then(Value::as_table))
        .flatten()
        .collect()
}

fn verstoesse(name: &str, doc: &Table) -> Vec<String> {
    let mut v = Vec::new();
    let features = doc.get("features").and_then(Value::as_table);
    for (feature, modul, schwer) in MODULE {
        for (dep, wert) in abhaengigkeiten(doc) {
            let optional = wert.get("optional").and_then(Value::as_bool) == Some(true);
            if Some(dep.as_str()) == schwer && name != modul {
                v.push(format!("{name}: {dep} nur in {modul} erlaubt"));
            }
            if dep == modul && (name != "contextra" || !optional) {
                v.push(format!("{name}: {modul} nur optional in der Fassade"));
            }
            let eingeschaltet = wert
                .get("features")
                .and_then(Value::as_array)
                .is_some_and(|f| f.iter().any(|f| f.as_str() == Some(feature)));
            if dep == "contextra" && eingeschaltet {
                v.push(format!("{name}: schaltet {feature} fest ein"));
            }
        }
        if name == "contextra" {
            let dep = format!("dep:{modul}");
            let nennt = |f: &str, wert: &str| {
                features
                    .and_then(|t| t.get(f))
                    .and_then(Value::as_array)
                    .is_some_and(|l| l.iter().any(|x| x.as_str() == Some(wert)))
            };
            if !nennt(feature, &dep) {
                v.push(format!("contextra: Feature {feature} bindet {modul} nicht"));
            }
            for andere in features.into_iter().flat_map(|t| t.keys()) {
                if andere != feature && (nennt(andere, &dep) || nennt(andere, feature)) {
                    v.push(format!("contextra: Feature {andere} zieht {feature} mit"));
                }
            }
        }
    }
    v
}

#[test]
fn module_bleiben_ohne_feature_draussen() -> Result<(), String> {
    let mut alle = Vec::new();
    let mut gefunden = 0;
    for krate in load_crates(&root())? {
        let pfad = krate.dir.join("Cargo.toml");
        let doc: Table = std::fs::read_to_string(&pfad)
            .map_err(|e| format!("{}: {e}", pfad.display()))?
            .parse()
            .map_err(|e| format!("{}: {e}", pfad.display()))?;
        gefunden += MODULE.iter().filter(|m| m.1 == krate.name).count();
        alle.extend(verstoesse(&krate.name, &doc));
    }
    if gefunden != MODULE.len() {
        return Err("Modul-Crate fehlt; Gate prüft ins Leere".into());
    }
    if alle.is_empty() {
        Ok(())
    } else {
        Err(format!("D-248 Nr. 2 verletzt: {alle:?}"))
    }
}

/// Rot-Probe (R-12).
#[test]
fn modul_gate_erkennt_verstoesse() -> Result<(), String> {
    let pruefe = |name: &str, manifest: &str| -> Result<usize, String> {
        let doc: Table = manifest.parse().map_err(|e| format!("{e}"))?;
        Ok(verstoesse(name, &doc).len())
    };
    let fassade = "[dependencies]\ncontextra-sandbox = { optional = true }\n\
                   contextra-kvcache = { optional = true }\n\
                   contextra-graph = { optional = true }\n[features]\n\
                   graph = [\"dep:contextra-graph\"]\n\
                   sandbox = [\"dep:contextra-sandbox\"]\n\
                   kvcache = [\"dep:contextra-kvcache\"]\n";
    assert_eq!(pruefe("contextra", fassade)?, 0);
    assert_eq!(
        pruefe("contextra", &format!("{fassade}default = [\"sandbox\"]\n"))?,
        1
    );
    assert_eq!(
        pruefe(
            "contextra",
            &fassade.replace("optional = true", "optional = false")
        )?,
        3
    );
    assert_eq!(pruefe("x", "[dependencies]\nwasmtime = \"36\"\n")?, 1);
    assert_eq!(
        pruefe(
            "x",
            "[target.'cfg(unix)'.dependencies]\ncontextra = { features = [\"sandbox\"] }\n"
        )?,
        1
    );
    Ok(())
}
