//! Gate Module (`B-955`, `D-248` Nr. 1 und Nr. 2):
//!
//! 1. Jedes optionale Modul (`sandbox`, `kvcache`, `graph` sowie jedes künftige Ring-2-Modul aus
//!    `capabilities.toml` / `crates/contextra/Cargo.toml`) ist in der Fassade `contextra` nur als
//!    optionale Abhängigkeit hinter einem gleichnamigen Feature eingebunden (`default` schaltet es
//!    nicht ein).
//! 2. Im Default-Build der Fassade `contextra` (geprüft über `cargo tree -p contextra`) taucht
//!    weder ein Modul-Crate noch eine modul-exklusive Schwergewichts-Abhängigkeit (z. B. `wasmtime`,
//!    `cranelift-*`) auf.
//! 3. Kein Kern-Crate (Ring 0, 1, 3: `types`, `ports`, `sys`, `simd`, `crypto`, `vector`, `text`,
//!    `store`, `engine` sowie künftige Kern-Crates) darf direkt, über `dev-dependencies`, transitiv
//!    oder in `capabilities.toml` (`may_depend_on`) von einem Modul-Crate abhängen.

use contextra_arch_tests::{load_crates, Krate};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::{Table, Value};

/// Ring-2-Basisadapter, die keine optionalen `D-248`-Module sind.
const BASIS_RING2: &[&str] = &["contextra-ingest", "contextra-infer-http"];

/// Mindestmenge der bereits vorhandenen `D-248`-Module; fehlt eines, prüft das Gate ins Leere.
const PFLICHT_MODULE: &[(&str, &str)] = &[
    ("sandbox", "contextra-sandbox"),
    ("kvcache", "contextra-kvcache"),
    ("graph", "contextra-graph"),
];

/// Mindestmenge der Kern-Crates (Ring 0, 1, 3), die niemals von Modulen abhängen dürfen.
const PFLICHT_KERN_CRATES: &[&str] = &[
    "contextra-types",
    "contextra-ports",
    "contextra-sys",
    "contextra-simd",
    "contextra-crypto",
    "contextra-vector",
    "contextra-text",
    "contextra-store",
    "contextra-engine",
];

/// Bekannte Schwergewichts-Abhängigkeiten, die ausschließlich im zugehörigen Modul stehen dürfen
/// und im Default-Build von `contextra` verboten sind (`(modul_crate, abhaengigkeit)`).
const SCHWERE_MODUL_DEPS: &[(&str, &str)] = &[("contextra-sandbox", "wasmtime")];

/// Präfixe modul-exklusiver Abhängigkeiten, die im Default-Build von `contextra` verboten sind.
const VERBOTENE_DEFAULT_PRAEFIXE: &[&str] = &["wasmtime", "cranelift-"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ModulEintrag {
    feature: String,
    crate_name: String,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn parse_toml_datei(pfad: &Path) -> Result<Table, String> {
    std::fs::read_to_string(pfad)
        .map_err(|e| format!("{}: {e}", pfad.display()))?
        .parse()
        .map_err(|e| format!("{}: {e}", pfad.display()))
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

/// Ermittelt alle optionalen `D-248`-Module dynamisch aus `capabilities.toml` (Ring 2 außer
/// [`BASIS_RING2`]) und den optionalen `contextra-*`-Abhängigkeiten von `crates/contextra/Cargo.toml`.
fn entdecke_module(caps: &Table, fassade: &Table) -> Result<Vec<ModulEintrag>, String> {
    let crate_entries = caps
        .get("crates")
        .and_then(Value::as_table)
        .ok_or_else(|| "capabilities.toml: [crates] fehlt".to_string())?;

    let mut gefunden: BTreeSet<ModulEintrag> = BTreeSet::new();

    for (name, wert) in crate_entries {
        let ring = wert.get("ring").and_then(Value::as_str).unwrap_or_default();
        if ring == "Ring 2" && !BASIS_RING2.contains(&name.as_str()) {
            let feature = name
                .strip_prefix("contextra-")
                .ok_or_else(|| format!("{name}: Modulname beginnt nicht mit 'contextra-'"))?
                .to_string();
            gefunden.insert(ModulEintrag {
                feature,
                crate_name: name.clone(),
            });
        }
    }

    for (dep, wert) in abhaengigkeiten(fassade) {
        let optional = wert.get("optional").and_then(Value::as_bool) == Some(true);
        if optional && dep.starts_with("contextra-") && !BASIS_RING2.contains(&dep.as_str()) {
            let feature = dep
                .strip_prefix("contextra-")
                .unwrap_or(dep.as_str())
                .to_string();
            gefunden.insert(ModulEintrag {
                feature,
                crate_name: dep.clone(),
            });
        }
    }

    let liste: Vec<ModulEintrag> = gefunden.into_iter().collect();
    for (feature, crate_name) in PFLICHT_MODULE {
        if !liste
            .iter()
            .any(|m| m.feature == *feature && m.crate_name == *crate_name)
        {
            return Err(format!(
                "Pflicht-Modul ({feature}, {crate_name}) nicht entdeckt; Gate prüft ins Leere"
            ));
        }
    }
    Ok(liste)
}

/// Ermittelt alle Kern-Crates (Ring 0, 1, 3) aus `capabilities.toml`.
fn entdecke_kern_crates(caps: &Table) -> Result<BTreeSet<String>, String> {
    let crate_entries = caps
        .get("crates")
        .and_then(Value::as_table)
        .ok_or_else(|| "capabilities.toml: [crates] fehlt".to_string())?;

    let mut kern = BTreeSet::new();
    for (name, wert) in crate_entries {
        let ring = wert.get("ring").and_then(Value::as_str).unwrap_or_default();
        if matches!(ring, "Ring 0" | "Ring 1" | "Ring 3") {
            kern.insert(name.clone());
        }
    }
    for pflicht in PFLICHT_KERN_CRATES {
        if !kern.contains(*pflicht) {
            return Err(format!(
                "Kern-Crate '{pflicht}' fehlt in capabilities.toml; Gate prüft ins Leere"
            ));
        }
    }
    Ok(kern)
}

fn verstoesse_manifest(name: &str, doc: &Table, module: &[ModulEintrag]) -> Vec<String> {
    let mut v = Vec::new();
    let features = doc.get("features").and_then(Value::as_table);

    for (modul, schwer) in SCHWERE_MODUL_DEPS {
        for (dep, _wert) in abhaengigkeiten(doc) {
            if dep == schwer && name != *modul {
                v.push(format!("{name}: {dep} nur in {modul} erlaubt"));
            }
        }
    }

    for m in module {
        let feature = m.feature.as_str();
        let modul = m.crate_name.as_str();
        let mut modul_in_fassade_gefunden = false;

        for (dep, wert) in abhaengigkeiten(doc) {
            let optional = wert.get("optional").and_then(Value::as_bool) == Some(true);
            if dep == modul {
                if name == "contextra" {
                    modul_in_fassade_gefunden = true;
                    if !optional {
                        v.push(format!(
                            "contextra: {modul} muss in [dependencies] optional = true sein"
                        ));
                    }
                } else {
                    v.push(format!("{name}: {modul} nur optional in der Fassade"));
                }
            }
            let eingeschaltet = wert
                .get("features")
                .and_then(Value::as_array)
                .is_some_and(|f| f.iter().any(|x| x.as_str() == Some(feature)));
            if dep == "contextra" && eingeschaltet {
                v.push(format!("{name}: schaltet Feature '{feature}' fest ein"));
            }
        }

        if name == "contextra" {
            if !modul_in_fassade_gefunden {
                v.push(format!(
                    "contextra: Modul-Crate {modul} fehlt als optionale Abhängigkeit"
                ));
            }
            let dep_key = format!("dep:{modul}");
            let nennt = |f: &str, ziel: &str| {
                features
                    .and_then(|t| t.get(f))
                    .and_then(Value::as_array)
                    .is_some_and(|l| l.iter().any(|x| x.as_str() == Some(ziel)))
            };
            if !nennt(feature, &dep_key) {
                v.push(format!(
                    "contextra: Feature '{feature}' bindet '{dep_key}' nicht"
                ));
            }
            for andere in features.into_iter().flat_map(|t| t.keys()) {
                if andere != feature
                    && (nennt(andere, &dep_key) || nennt(andere, feature) || nennt(andere, modul))
                {
                    v.push(format!(
                        "contextra: Feature '{andere}' zieht Modul-Feature '{feature}' mit"
                    ));
                }
            }
        }
    }
    v
}

/// Prüft, dass kein Kern-Crate (Ring 0, 1, 3) direkt, in `dev-dependencies`, transitiv über
/// `prod_deps` oder in `capabilities.toml` (`may_depend_on`) von einem Modul-Crate abhängt.
fn verstoesse_kern_und_capabilities(
    caps: &Table,
    crates: &[Krate],
    kern: &BTreeSet<String>,
    module: &[ModulEintrag],
) -> Vec<String> {
    let mut v = Vec::new();
    let modul_namen: BTreeSet<&str> = module.iter().map(|m| m.crate_name.as_str()).collect();

    // 1. capabilities.toml: kein Kern-Crate darf ein Modul in `may_depend_on` erlauben;
    //    jedes Modul muss in `capabilities.toml` eingetragen sein.
    if let Some(entries) = caps.get("crates").and_then(Value::as_table) {
        for modul in &modul_namen {
            if !entries.contains_key(*modul) {
                v.push(format!(
                    "capabilities.toml: Modul-Crate '{modul}' fehlt unter [crates]"
                ));
            }
        }
        for kern_name in kern {
            if let Some(may_depend) = entries
                .get(kern_name)
                .and_then(|e| e.get("may_depend_on"))
                .and_then(Value::as_array)
            {
                for dep in may_depend.iter().filter_map(Value::as_str) {
                    if modul_namen.contains(dep) {
                        v.push(format!(
                            "capabilities.toml: Kern-Crate '{kern_name}' darf nicht von Modul '{dep}' abhängen"
                        ));
                    }
                }
            }
        }
    }

    // 2. Direkte Kanten (prod_deps UND dev_deps) von Kern-Crates auf Modul-Crates.
    let mut prod_graph: BTreeMap<&str, &[String]> = BTreeMap::new();
    for k in crates {
        prod_graph.insert(k.name.as_str(), k.prod_deps.as_slice());
        if !kern.contains(&k.name) {
            continue;
        }
        for dep in &k.prod_deps {
            if modul_namen.contains(dep.as_str()) {
                v.push(format!(
                    "Kern-Crate '{}' hängt direkt (dependencies) von Modul '{dep}' ab",
                    k.name
                ));
            }
        }
        for dep in &k.dev_deps {
            if modul_namen.contains(dep.as_str()) {
                v.push(format!(
                    "Kern-Crate '{}' hängt in dev-dependencies von Modul '{dep}' ab",
                    k.name
                ));
            }
        }
    }

    // 3. Transitive Kanten über prod_deps von Kern-Crates auf Modul-Crates.
    for kern_name in kern {
        let mut besucht: BTreeSet<&str> = BTreeSet::new();
        let mut warteschlange: VecDeque<&str> = VecDeque::new();
        if let Some(direkt) = prod_graph.get(kern_name.as_str()) {
            for dep in *direkt {
                if besucht.insert(dep.as_str()) {
                    warteschlange.push_back(dep.as_str());
                }
            }
        }
        while let Some(knoten) = warteschlange.pop_front() {
            if modul_namen.contains(knoten) {
                // Direkte Kanten wurden oben schon gemeldet; hier fangen wir indirekte Pfade auf.
                let ist_direkt = prod_graph
                    .get(kern_name.as_str())
                    .is_some_and(|d| d.iter().any(|x| x == knoten));
                if !ist_direkt {
                    v.push(format!(
                        "Kern-Crate '{kern_name}' erreicht Modul '{knoten}' transitiv"
                    ));
                }
                continue;
            }
            if let Some(nachbarn) = prod_graph.get(knoten) {
                for next in *nachbarn {
                    if besucht.insert(next.as_str()) {
                        warteschlange.push_back(next.as_str());
                    }
                }
            }
        }
    }

    v
}

/// Liest die aufgelösten normalen und Build-Pakete im Default-Build der Fassade `contextra`
/// über `cargo tree --locked --offline`.
fn default_build_pakete_von_contextra(ws_root: &Path) -> Result<BTreeSet<String>, String> {
    let cargo = env!("CARGO");
    let ausgabe = Command::new(cargo)
        .current_dir(ws_root)
        .args([
            "tree",
            "-p",
            "contextra",
            "-e",
            "normal,build",
            "--locked",
            "--offline",
            "--prefix",
            "none",
            "--format",
            "{p}",
        ])
        .output()
        .map_err(|e| format!("cargo tree fehlgeschlagen: {e}"))?;

    if !ausgabe.status.success() {
        let stderr = String::from_utf8_lossy(&ausgabe.stderr);
        return Err(format!(
            "cargo tree -p contextra beendet mit {}: {stderr}",
            ausgabe.status
        ));
    }

    let stdout = String::from_utf8(ausgabe.stdout)
        .map_err(|e| format!("cargo tree Ausgabe kein UTF-8: {e}"))?;
    let mut pakete = BTreeSet::new();
    for zeile in stdout.lines() {
        if let Some(name) = zeile.split_whitespace().next() {
            if !name.is_empty() {
                pakete.insert(name.to_string());
            }
        }
    }
    if !pakete.contains("contextra") {
        return Err("cargo tree lieferte 'contextra' nicht zurück; Gate prüft ins Leere".into());
    }
    Ok(pakete)
}

/// Prüft, dass im Default-Build von `contextra` weder ein Modul-Crate noch eine
/// modul-exklusive Abhängigkeit erscheint.
fn verstoesse_default_build(
    default_pakete: &BTreeSet<String>,
    module: &[ModulEintrag],
) -> Vec<String> {
    let mut v = Vec::new();
    for m in module {
        if default_pakete.contains(&m.crate_name) {
            v.push(format!(
                "Default-Build von contextra enthält Modul-Crate '{}' ohne aktiviertes Feature '{}'",
                m.crate_name, m.feature
            ));
        }
    }
    for paket in default_pakete {
        if VERBOTENE_DEFAULT_PRAEFIXE
            .iter()
            .any(|p| paket == p || paket.starts_with(p))
        {
            v.push(format!(
                "Default-Build von contextra enthält modul-exklusive Abhängigkeit '{paket}'"
            ));
        }
    }
    v
}

#[test]
fn module_bleiben_ohne_feature_draussen() -> Result<(), String> {
    let ws_root = root();
    let caps = parse_toml_datei(&ws_root.join("capabilities.toml"))?;
    let fassade = parse_toml_datei(&ws_root.join("crates/contextra/Cargo.toml"))?;
    let module = entdecke_module(&caps, &fassade)?;
    let kern = entdecke_kern_crates(&caps)?;
    let crates = load_crates(&ws_root)?;

    let mut alle = Vec::new();
    let mut gefunden = 0usize;
    for krate in &crates {
        let doc = parse_toml_datei(&krate.dir.join("Cargo.toml"))?;
        gefunden += module.iter().filter(|m| m.crate_name == krate.name).count();
        alle.extend(verstoesse_manifest(&krate.name, &doc, &module));
    }
    if gefunden != module.len() {
        return Err(format!(
            "Modul-Crate fehlt im Workspace (erwartet {}, gefunden {gefunden}); Gate prüft ins Leere",
            module.len()
        ));
    }

    alle.extend(verstoesse_kern_und_capabilities(
        &caps, &crates, &kern, &module,
    ));

    let default_pakete = default_build_pakete_von_contextra(&ws_root)?;
    alle.extend(verstoesse_default_build(&default_pakete, &module));

    if alle.is_empty() {
        Ok(())
    } else {
        Err(format!("D-248 / B-955 verletzt:\n{}", alle.join("\n")))
    }
}

/// Rot-Probe (`R-12`): Manifest-, Kern-, Capabilities- und Default-Build-Regeln schlagen auf
/// absichtlichen Verstößen an, einschließlich künftiger Module.
#[test]
fn modul_gate_erkennt_verstoesse() -> Result<(), String> {
    let module = vec![
        ModulEintrag {
            feature: "sandbox".into(),
            crate_name: "contextra-sandbox".into(),
        },
        ModulEintrag {
            feature: "kvcache".into(),
            crate_name: "contextra-kvcache".into(),
        },
        ModulEintrag {
            feature: "graph".into(),
            crate_name: "contextra-graph".into(),
        },
        ModulEintrag {
            feature: "checkpoint".into(),
            crate_name: "contextra-checkpoint".into(),
        },
    ];
    let pruefe_manifest = |name: &str, manifest: &str| -> Result<Vec<String>, String> {
        let doc: Table = manifest.parse().map_err(|e| format!("{e}"))?;
        Ok(verstoesse_manifest(name, &doc, &module))
    };

    let fassade_ok = "[dependencies]\n\
        contextra-sandbox = { optional = true }\n\
        contextra-kvcache = { optional = true }\n\
        contextra-graph = { optional = true }\n\
        contextra-checkpoint = { optional = true }\n\
        [features]\n\
        sandbox = [\"dep:contextra-sandbox\"]\n\
        kvcache = [\"dep:contextra-kvcache\"]\n\
        graph = [\"dep:contextra-graph\"]\n\
        checkpoint = [\"dep:contextra-checkpoint\"]\n";
    assert!(pruefe_manifest("contextra", fassade_ok)?.is_empty());

    // 1. Modul im default-Feature eingeschaltet -> rot.
    assert_eq!(
        pruefe_manifest(
            "contextra",
            &format!("{fassade_ok}default = [\"sandbox\"]\n")
        )?
        .len(),
        1
    );
    // 2. Künftiges Modul nicht optional -> rot.
    assert_eq!(
        pruefe_manifest(
            "contextra",
            &fassade_ok.replace(
                "contextra-checkpoint = { optional = true }",
                "contextra-checkpoint = { optional = false }",
            )
        )?
        .len(),
        1
    );
    // 3. Schwere Abhängigkeit außerhalb des Moduls -> rot.
    assert_eq!(
        pruefe_manifest("x", "[dependencies]\nwasmtime = \"36\"\n")?.len(),
        1
    );
    // 4. Fremdes Crate aktiviert Feature an contextra fest -> rot.
    assert_eq!(
        pruefe_manifest(
            "x",
            "[target.'cfg(unix)'.dependencies]\ncontextra = { features = [\"graph\"] }\n"
        )?
        .len(),
        1
    );

    // 5. Kern-Crate hängt direkt, in dev-deps, transitiv oder via capabilities.toml von Modul ab -> rot.
    let caps: Table = r#"
[crates.contextra-types]
ring = "Ring 0"
may_depend_on = []

[crates.contextra-store]
ring = "Ring 1"
may_depend_on = ["contextra-graph"]

[crates.contextra-engine]
ring = "Ring 3"
may_depend_on = ["contextra-store"]

[crates.contextra-sandbox]
ring = "Ring 2"
may_depend_on = []

[crates.contextra-kvcache]
ring = "Ring 2"
may_depend_on = []

[crates.contextra-graph]
ring = "Ring 2"
may_depend_on = []

[crates.contextra-checkpoint]
ring = "Ring 2"
may_depend_on = []
"#
    .parse()
    .map_err(|e| format!("{e}"))?;
    let kern: BTreeSet<String> = ["contextra-types", "contextra-store", "contextra-engine"]
        .into_iter()
        .map(String::from)
        .collect();
    let crates = vec![
        Krate {
            name: "contextra-types".into(),
            dir: PathBuf::from("/ws/crates/contextra-types"),
            prod_deps: Vec::new(),
            dev_deps: vec!["contextra-kvcache".into()],
        },
        Krate {
            name: "contextra-store".into(),
            dir: PathBuf::from("/ws/crates/contextra-store"),
            prod_deps: vec!["contextra-graph".into()],
            dev_deps: Vec::new(),
        },
        Krate {
            name: "contextra-engine".into(),
            dir: PathBuf::from("/ws/crates/contextra-engine"),
            prod_deps: vec!["contextra-store".into()],
            dev_deps: Vec::new(),
        },
    ];
    let kern_v = verstoesse_kern_und_capabilities(&caps, &crates, &kern, &module);
    assert!(
        kern_v
            .iter()
            .any(|m| m.contains("capabilities.toml") && m.contains("contextra-graph")),
        "capabilities-Verstoß nicht erkannt: {kern_v:?}"
    );
    assert!(
        kern_v
            .iter()
            .any(|m| m.contains("contextra-store") && m.contains("direkt")),
        "direkter Kern-Verstoß nicht erkannt: {kern_v:?}"
    );
    assert!(
        kern_v
            .iter()
            .any(|m| m.contains("contextra-types") && m.contains("dev-dependencies")),
        "dev-deps Kern-Verstoß nicht erkannt: {kern_v:?}"
    );
    assert!(
        kern_v
            .iter()
            .any(|m| m.contains("contextra-engine") && m.contains("transitiv")),
        "transitiver Kern-Verstoß nicht erkannt: {kern_v:?}"
    );

    // 6. Default-Build enthält Modul-Crate oder wasmtime/cranelift -> rot.
    let mut pakete = BTreeSet::from(["contextra".to_string(), "contextra-engine".to_string()]);
    assert!(verstoesse_default_build(&pakete, &module).is_empty());
    pakete.insert("contextra-sandbox".into());
    pakete.insert("wasmtime".into());
    pakete.insert("cranelift-codegen".into());
    assert_eq!(verstoesse_default_build(&pakete, &module).len(), 3);

    Ok(())
}
