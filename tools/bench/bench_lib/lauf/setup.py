"""Gruppe setup und Werkzeug-Pruefschritte (Toolchain, Abhaengigkeiten, Probelaeufe)."""
from __future__ import annotations

import json
import os
import shutil
import sys
import urllib.request
from pathlib import Path
from typing import Callable

from bench_lib import cargo_version_matches_pin, ensure_local_toolchain, toolchain_pin
from bench_lib.lauf.basis import Ctx, Step, add_cargo_to_path, capture, privileged, run_proc, selected_crates


def step_fetch(ctx: Ctx, step: Step):
    # `cargo metadata --no-deps` prueft Cargo.lock nicht gegen Cargo.toml; `cargo fetch --offline --locked`
    # validiert sowohl Lockfile-Konsistenz als auch vollstaendigen Offline-Cache.
    rc_off, _o, err_off = capture(["cargo", "fetch", "--offline", "--locked"], ctx.root, ctx.env, 120)
    if rc_off == 0:
        Path(step.log).write_text("offline cargo fetch --locked ok (Lockfile aktuell, Cache vollstaendig)\n")
        return "PASS", "Abhaengigkeiten offline im Cache vorhanden"
    if "lock file" in err_off and "needs to be updated" in err_off:
        Path(step.log).write_text(err_off)
        last = (err_off.strip().splitlines() or [""])[0][:180]
        return "FAIL", f"Cargo.lock veraltet (--locked): {last}"
    with open(step.log, "w") as fh:
        r = run_proc(["cargo", "fetch", "--locked"], ctx.root, ctx.env, fh, 1800)
    return ("PASS", "Abhaengigkeiten geladen") if r.rc == 0 else ("FAIL", f"cargo fetch rc={r.rc} (Netz? Lockfile?)")


def step_metadata(ctx: Ctx, step: Step):
    rc, out, err = capture(["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked", "--offline"], ctx.root, ctx.env, 600)
    if rc != 0:
        rc, out, err = capture(["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"], ctx.root, ctx.env, 600)
    if rc != 0:
        Path(step.log).write_text(err)
        return "FAIL", "cargo metadata fehlgeschlagen: " + (err.strip().splitlines() or [""])[-1][:160]
    meta = json.loads(out)
    members = set(meta["workspace_members"])
    ctx.target_dir = Path(meta["target_directory"])
    ctx.env["CARGO_TARGET_DIR"] = str(ctx.target_dir)
    for p in meta["packages"]:
        if p["id"] in members:
            ctx.pkgs[p["name"]] = dict(name=p["name"], dir=Path(p["manifest_path"]).parent, features=set(p["features"]),
                                       targets=[dict(name=t["name"], kind=t["kind"], req=t.get("required-features") or [],
                                                     src=t["src_path"]) for t in p["targets"]])
    sel = selected_crates(ctx)
    if step.log:
        Path(step.log).write_text("\n".join(f"{n}: {len(p['targets'])} Ziele" for n, p in sorted(ctx.pkgs.items())))
    return "PASS", f"{len(ctx.pkgs)} Workspace-Crates, {len(sel)} ausgewaehlt, target={ctx.target_dir}"


def step_rust(ctx: Ctx, step: Step):
    add_cargo_to_path(ctx)
    pin = toolchain_pin(ctx.root)
    ok_local, local_info = ensure_local_toolchain(ctx.root, ctx.env)
    if ok_local:
        Path(step.log).write_text(f"lokale Toolchain ok: {local_info}\n")
        return "PASS", local_info
    log = []
    if not shutil.which("rustup"):
        if ctx.args.no_install:
            return "FAIL", "rustup fehlt und --no-install gesetzt"
        script = ctx.outdir / "rustup-init.sh"
        try:
            urllib.request.urlretrieve("https://sh.rustup.rs", script)
        except OSError as e:
            return "FAIL", f"rustup-Download fehlgeschlagen: {e} (Netz/Proxy pruefen)"
        rc, out, err = capture(["sh", str(script), "-y", "--profile", "minimal", "--default-toolchain", "none"],
                               ctx.root, os.environ.copy(), 900)
        log.append(out + err)
        add_cargo_to_path(ctx)
        if rc != 0 or not shutil.which("rustup"):
            Path(step.log).write_text("\n".join(log))
            return "FAIL", "rustup-Installation fehlgeschlagen"
    elif ctx.args.no_install:
        return "FAIL", f"Toolchain {pin} fehlt lokal und --no-install gesetzt"
    rc, out, err = capture(["rustup", "toolchain", "install", pin, "--profile", "minimal",
                            "-c", "rustfmt", "-c", "clippy"], ctx.root, ctx.env, 1800)
    log.append(out + err)
    rc2, v, e2 = capture(["cargo", "-V"], ctx.root, ctx.env, 600)
    log.append(v + e2)
    Path(step.log).write_text("\n".join(log))
    if rc2 != 0:
        return "FAIL", f"cargo mit Pin {pin} nicht nutzbar: {(e2 or err).strip().splitlines()[-1:]}"
    if not cargo_version_matches_pin(v, pin):
        return "FAIL", (f"cargo meldet {v.strip()}, Pin ist {pin}: vermutlich ein cargo ohne rustup-Proxy im PATH "
                        f"(rust-toolchain.toml greift dort nicht). Bitte rustup-cargo voranstellen.")
    return "PASS", f"{v.strip()} | Pin {pin}"


def step_system_deps(ctx: Ctx, step: Step):
    """C-Compiler (Crate `cc` ist im Lockfile), git, curl."""
    missing = [t for t, alts in (("cc", ("cc", "gcc", "clang")), ("git", ("git",)), ("curl", ("curl",)),
                                 ("make", ("make",))) if not any(shutil.which(a) for a in alts)]
    if not missing:
        return "PASS", "cc, git, curl, make vorhanden"
    if ctx.args.no_system_install:
        return "FAIL", f"fehlt: {missing} (--no-system-install gesetzt)"
    pm = next(((n, c) for n, c in (
        ("apt-get", ["apt-get", "install", "-y", "build-essential", "git", "curl", "pkg-config"]),
        ("dnf", ["dnf", "install", "-y", "gcc", "gcc-c++", "make", "git", "curl", "pkgconf-pkg-config"]),
        ("pacman", ["pacman", "-S", "--noconfirm", "base-devel", "git", "curl"]),
        ("zypper", ["zypper", "-n", "install", "-t", "pattern", "devel_basis"])) if shutil.which(n)), None)
    if sys.platform == "darwin":
        return "FAIL", f"fehlt: {missing}. Bitte `xcode-select --install` ausfuehren."
    if not pm:
        return "FAIL", f"fehlt: {missing}; kein bekannter Paketmanager"
    cmd = privileged(pm[1])
    if cmd is None:
        return "FAIL", f"fehlt: {missing}. Kein root/sudo ohne Passwort. Manuell: sudo {' '.join(pm[1])}"
    with open(step.log, "w") as fh:
        if pm[0] == "apt-get":
            run_proc(privileged(["apt-get", "update"]) or cmd, ctx.root, os.environ.copy(), fh, 900)
        r = run_proc(cmd, ctx.root, os.environ.copy(), fh, 1800)
    ok = all(any(shutil.which(a) for a in alts) for alts in (("cc", "gcc", "clang"), ("git",), ("curl",)))
    return ("PASS", f"installiert via {pm[0]}") if ok else ("FAIL", f"Installation ergebnislos (rc={r.rc}), Log pruefen")


def step_nightly_tooling(ctx: Ctx, step: Step):
    n = ctx.nightly
    with open(step.log, "w") as fh:
        check = run_proc(["cargo", f"+{n}", "miri", "--version"], ctx.root, ctx.env, fh, 60)
        if check.rc == 0:
            sys_chk = run_proc(["cargo", f"+{n}", "miri", "setup", "--print-sysroot"], ctx.root, ctx.env, fh, 120)
            if sys_chk.rc == 0:
                return "PASS", f"{n} mit miri + rust-src bereit (Sysroot vorhanden)"
            r1 = check
        else:
            r1 = run_proc(["rustup", "toolchain", "install", n, "--profile", "minimal", "-c", "miri", "-c", "rust-src"],
                          ctx.root, ctx.env, fh, 1800)
        r2 = run_proc(["cargo", f"+{n}", "miri", "setup"], ctx.root, ctx.env, fh, 1800) if r1.rc == 0 else r1
    ok = r1.rc == 0 and r2.rc == 0
    return ("PASS", f"{n} mit miri + rust-src bereit") if ok else \
        ("FAIL", f"nightly {n} rc={r1.rc}, miri setup rc={r2.rc} (Netz/rustup pruefen)")


def step_fuzz_tooling(ctx: Ctx, step: Step):
    n = ctx.nightly
    with open(step.log, "w") as fh:
        r_n = run_proc(["cargo", f"+{n}", "--version"], ctx.root, ctx.env, fh, 60)
        if shutil.which("cargo-fuzz", path=ctx.env.get("PATH")) and r_n.rc == 0:
            return "PASS", f"{n} + cargo-fuzz bereit"
        if r_n.rc != 0:
            r_n = run_proc(["rustup", "toolchain", "install", n, "--profile", "minimal"], ctx.root, ctx.env, fh, 1800)
        if r_n.rc == 0 and not shutil.which("cargo-fuzz", path=ctx.env.get("PATH")):
            r2 = run_proc(["cargo", f"+{n}", "install", "cargo-fuzz", "--locked"], ctx.root, ctx.env, fh, 3600)
        else:
            r2 = r_n
    ok = r_n.rc == 0 and r2.rc == 0
    return ("PASS", f"{n} + cargo-fuzz bereit") if ok else ("FAIL", f"nightly rc={r_n.rc}, cargo-fuzz rc={r2.rc}")


def step_check_tooling(ctx: Ctx, step: Step):
    miss, log = [], []
    for sub, crate in (("deny", "cargo-deny"), ("audit", "cargo-audit")):
        rc, o, e = capture(["cargo", sub, "--version"], ctx.root, ctx.env, 60)
        log.append(f"{sub}: rc={rc}")
        if rc == 0:
            continue
        if ctx.args.no_install:
            miss.append(crate)
            continue
        rc2, o, e = capture(["cargo", "install", crate, "--locked"], ctx.root, ctx.env, 3600)
        log.append(f"install {crate}: rc={rc2} {e[-200:]}")
        if rc2 != 0:
            miss.append(crate)
    Path(step.log).write_text("\n".join(log))
    return ("FAIL", f"fehlt/nicht installierbar: {miss}") if miss else ("PASS", "cargo-deny, cargo-audit vorhanden")


def step_harness_probe(ctx: Ctx, step: Step):
    rel = ctx.target_dir / "release"
    need = {
        "scale-100k": ["--docs", "--step", "--dim", "--seed", "--out"],
        "contextra-bench": ["--ann", "--de-mini"],
        "r1-measure": ["--phase", "--docs", "--queries", "--data-dir", "--out"],
        "storebench": ["all", "--seed", "--out"],
    }
    miss, fehlt, log = [], [], []
    for b, flags in need.items():
        rc, o, e = capture([str(rel / b), "--help"], ctx.root, ctx.env, 60)
        txt = o + e
        log.append(f"$ {b} --help (rc={rc})\n{txt[:3000]}")
        if rc == 127:  # capture liefert 127 bei OSError: Binary nicht vorhanden
            fehlt.append(b)
            continue
        lost = [f for f in flags if f not in txt]
        if lost:
            miss.append(f"{b}: Hilfe nennt {lost} nicht")
    Path(step.log).write_text("\n\n".join(log))
    if fehlt:
        return "FAIL", f"Binary fehlt (rc 127) unter {rel}: {', '.join(fehlt)}"
    return ("FAIL", "CLI-Flags fehlen laut --help: " + "; ".join(miss)) if miss else ("PASS", "CLI-Flags laut --help vorhanden")


def make_manifest_defect(crate: str, name: str) -> Callable:
    def fn(ctx: Ctx, step: Step):
        return "FAIL", (f"HARNESS-DEFEKT: {crate}/benches/{name}.rs nutzt Criterion, aber Cargo.toml hat keinen "
                        f'`[[bench]] name = "{name}" harness = false`; ohne --no-fix-manifests wird das automatisch ergaenzt')
    return fn
