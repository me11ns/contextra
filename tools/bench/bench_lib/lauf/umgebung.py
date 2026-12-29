"""Messumgebung: Gate, Systemabstimmung, Metadaten, Quellstand, Manifest-Patches, Speicher-Scope."""
from __future__ import annotations

import datetime as dt
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Optional

try:
    import resource
except ImportError:  # Windows
    resource = None

from bench_lib import (
    fsync_is_effective,
    fsync_probe,
    hygiene,
    mount_info,
    probe_swap_activity,
    read_cgroup_limits,
    read_thermal_sensors,
    sanitize_paths,
    write_atomic,
)
from bench_lib.lauf.basis import Ctx, Step, mem_available_mb, privileged, put_data, read, sh, swap_used_mb, wait_quiet
from bench_lib.lauf.konstanten import DURABILITY_CRATES, GAP, LOAD_PER_CPU_MAX


def step_messumgebung(ctx: Ctx, step: Step):
    a = ctx.args
    strict_gate = bool(getattr(a, "strict_gate", False))
    block, flag, info = [], [], []
    ctx.data_dir.mkdir(parents=True, exist_ok=True)
    ctx.env["TMPDIR"] = str(ctx.data_dir)          # TempDir::new() der Benches/Tests landet auf dem Messmedium
    ctx.env["BENCH_DATA_DIR"] = str(ctx.data_dir)
    flag_tune = tune_system(ctx) if a.tune else []
    quiet, lpc = wait_quiet(ctx, 0 if ctx.smoke else a.quiet_wait_min)
    if not quiet:
        if strict_gate:
            block.append(f"Last {lpc:.2f} je CPU (Grenze {LOAD_PER_CPU_MAX})")
        else:
            flag.append(f"Last {lpc:.2f} je CPU (Grenze {LOAD_PER_CPU_MAX}; Messungen werden ggf. DEGRADED markiert)")
    gov = sh("cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null")
    if gov and gov != "performance":
        if strict_gate:
            block.append(f"CPU-Governor `{gov}` (--tune oder cpupower frequency-set -g performance)")
        else:
            flag.append(f"CPU-Governor `{gov}` (kein `performance`; im Bericht vermerkt)")
    intel_nt_raw = sh("cat /sys/devices/system/cpu/intel_pstate/no_turbo 2>/dev/null")
    amd_boost_raw = sh("cat /sys/devices/system/cpu/cpufreq/boost 2>/dev/null")
    intel_no_turbo = (intel_nt_raw == "1") if intel_nt_raw in ("0", "1") else None
    amd_boost = (amd_boost_raw == "1") if amd_boost_raw in ("0", "1") else None
    for turbo_reason in hygiene.turbo_gate(amd_boost, intel_no_turbo):
        flag.append(f"Turbo/Boost: {turbo_reason}")
    swap_max_raw = hygiene.cgroup_swap_max()
    for sm_reason in hygiene.swap_limit_gate(swap_max_raw):
        flag.append(sm_reason)
    temps_start = read_thermal_sensors()
    if temps_start.get("cpu_temp_c") is not None and temps_start["cpu_temp_c"] >= hygiene.THERMAL_START_C:
        flag.append(f"Starttemperatur {temps_start['cpu_temp_c']:.1f} C >= {hygiene.THERMAL_START_C:.0f} C (Abkuehlung empfohlen)")
    sw = swap_used_mb()
    if sw > 1:
        sw_act = probe_swap_activity(0.5 if not ctx.smoke else 0.0)
        t_end = time.time() + (0 if ctx.smoke else a.quiet_wait_min * 60)
        while sw_act["active_thrashing"] and time.time() < t_end:
            time.sleep(10)
            sw_act = probe_swap_activity(2.0)
        sw = swap_used_mb()
        if sw_act["active_thrashing"] or strict_gate:
            block.append(f"Swap in Benutzung ({sw:.0f} MiB, I/O={sw_act['swap_io_pages']} Seiten; --tune versucht swapoff, sonst `sudo swapoff -a`)")
        else:
            flag.append(f"Swap belegt ({sw:.0f} MiB), aber ruhend (0 Seiten I/O -> kein Messabbruch)")
    if ctx.mem_total_mb and ctx.mem_total_mb < 6 * 1024:
        flag.append("unter 6 GiB RAM: lto=fat-Builds und scale-Laeufe koennen scheitern (OOM); --jobs 1 empfohlen")
    free = shutil.disk_usage(ctx.root).free / 2**30
    if free < 25:
        flag.append(f"nur {free:.1f} GiB frei: Release-Builds aller Benches brauchen leicht 15-25 GiB")
    if ctx.ncpu == 1:
        flag.append("nur 1 CPU: Parallelitaets-Benches sind nicht aussagekraeftig")
    cg = read_cgroup_limits()
    cg_quota = cg.get("cpu_quota_cpus")
    if cg_quota is not None and cg_quota < ctx.ncpu:
        msg_q = f"Cgroup CPU-Quota aktiv ({cg_quota:g}/{ctx.ncpu} CPUs, z. B. iso.sh): Messwerte gedrosselt"
        (block if strict_gate else flag).append(msg_q)
    cg_nice = cg.get("nice_level")
    if cg_nice is not None and cg_nice > 0:
        msg_n = f"Prozess-Prioritaet abgesenkt (nice={cg_nice}): Messwerte werden DEGRADED markiert"
        (block if strict_gate else flag).append(msg_n)
    cg_mem = cg.get("cgroup_memory_max_mb")
    if cg_mem is not None and cg_mem < 5 * 1024:
        flag.append(f"Cgroup MemoryMax={cg_mem:.0f} MiB: grosse Builds/scale-Laeufe koennen OOM abbrechen")
    ml = None
    if resource is not None:
        soft, hard = resource.getrlimit(resource.RLIMIT_MEMLOCK)
        ml = (soft, hard)
        lim = resource.RLIM_INFINITY
        if hard != lim and hard < 256 * 2**20:
            flag.append(f"RLIMIT_MEMLOCK hard={hard // 1024} KiB: mlock(FailClosed) in sys_bench/Compliance-Profil "
                        "scheitert wahrscheinlich (limits.conf / `ulimit -Hl unlimited`)")
        elif soft != lim and soft < 256 * 2**20:
            info.append(f"RLIMIT_MEMLOCK soft={soft // 1024} KiB wird fuer Kindprozesse auf hard angehoben")
    try:
        probe = fsync_probe(ctx.data_dir, n=200)
        ok, why = fsync_is_effective(probe, a.fsync_min_us)
    except OSError as e:
        probe, ok, why = {"error": str(e)}, False, f"fsync-Probe fehlgeschlagen: {e}"
    ctx.fsync, ctx.durability_valid = probe, ok
    if not ok:
        flag.append(f"Messmedium {ctx.data_dir}: fsync wirkungslos ({why}) -> Durability-Benches "
                    f"({', '.join(sorted(DURABILITY_CRATES))}) sind UNGUELTIG; --data-dir auf Blockgeraet legen")
        # D-01: CONTEXTRA_BENCH_ALLOW_FAST_FS wird NICHT automatisch gesetzt, damit das Rust-Gate
        # require_real_fsync() aktiv bleibt und keine Schein-Durability-Zahlen entstehen.
    if ctx.meta.get("dirty"):
        flag.append("Arbeitsbaum dirty: Lauf nicht exakt reproduzierbar (worktree.patch liegt bei)")
    if not ctx.meta.get("lock_sha256"):
        flag.append("Cargo.lock-Hash leer: Lauf nicht reproduzierbar")
    ctx.env_invalid = [] if ctx.smoke else list(block)
    if block and not ctx.smoke and not a.allow_dirty_env:
        ctx.gate_blocked = True
    put_data(ctx.outdir, "hygiene", "messumgebung",
             {"warnungen": block + flag + flag_tune, "info": info, "blockierend": block, "fsync": probe,
              "durability_valid": ok, "memlock": list(ml) if ml else None, "load_je_cpu": lpc, "swap_mb": sw,
              "amd_boost": amd_boost, "intel_no_turbo": intel_no_turbo, "memory_swap_max": swap_max_raw,
              "cpu_temp_start_c": temps_start.get("cpu_temp_c"), "nvme_temp_start_c": temps_start.get("nvme_temp_c"),
              "gate_blockiert": ctx.gate_blocked})
    Path(step.log).write_text("\n".join(["BLOCKIEREND:"] + block + ["WARNUNGEN:"] + flag + flag_tune + ["INFO:"] + info +
                                        ["FSYNC: " + json.dumps(probe)]) + "\n")
    write_env(ctx)
    if ctx.gate_blocked:
        return "FAIL", ("Messumgebung ungueltig, bench/harness werden uebersprungen: " + "; ".join(block) +
                        " | Abhilfe: --tune (root/sudo), Host beruhigen, oder --allow-dirty-env (Ergebnisse UNGUELTIG)")
    msg = "; ".join(block + flag + flag_tune) or "keine Warnungen"
    if block and a.allow_dirty_env and not ctx.smoke:
        msg = "UNGUELTIG-Modus (--allow-dirty-env): " + msg
    return "INFO", msg


def _sysfs_setzen(ctx: Ctx, wert_cmd: str, undo: str) -> Optional[str]:
    """Setzt einen Systemwert. None bei Erfolg, sonst der Grund; der Rueckgabecode wird ausgewertet, nie verschluckt."""
    cmd = privileged(["sh", "-c", wert_cmd])
    if cmd is None:
        return "kein root/sudo ohne Passwort"
    rc = subprocess.run(cmd, capture_output=True).returncode
    if rc != 0:
        return f"Schreiben fehlgeschlagen (rc={rc})"
    ctx.tuned.append(("sh", undo))
    return None


def tune_system(ctx: Ctx) -> list:
    """Optional: Governor, Turbo, Swap; beim Ende zuruecksetzen. Braucht root/sudo ohne Passwort. Fehlschlaege stehen in der Rueckgabe."""
    msgs = []
    gov_files = sorted(Path("/sys/devices/system/cpu").glob("cpu[0-9]*/cpufreq/scaling_governor"))
    gov_fehler = []
    for f in gov_files:
        old = read(f).strip()
        if not old or old == "performance":
            continue
        err = _sysfs_setzen(ctx, f"echo performance > {f}", f"echo {old} > {f}")
        if err:
            gov_fehler.append(f"{f.parent.parent.name}: {err}")
    if gov_fehler:
        msgs.append(f"Governor nicht auf performance ({len(gov_fehler)} CPUs), erste Meldung: {gov_fehler[0]}")
    nt = Path("/sys/devices/system/cpu/intel_pstate/no_turbo")
    if nt.exists() and read(nt).strip() == "0":
        err = _sysfs_setzen(ctx, f"echo 1 > {nt}", f"echo 0 > {nt}")
        if err:
            msgs.append(f"Intel-Turbo bleibt aktiv ({err})")
    boost = Path("/sys/devices/system/cpu/cpufreq/boost")
    if boost.exists() and read(boost).strip() == "1":
        err = _sysfs_setzen(ctx, f"echo 0 > {boost}", f"echo 1 > {boost}")
        if err:
            msgs.append(f"AMD-Boost bleibt aktiv ({err}): Messung DEGRADED (B-1071)")
    sw = swap_used_mb()
    if sw > 1:
        avail = mem_available_mb()
        if avail > sw * 1.3 + 1024:
            err = _sysfs_setzen(ctx, "swapoff -a", "swapon -a")
            if err:
                msgs.append(f"swapoff fehlgeschlagen ({err})")
        else:
            msgs.append(f"Swap {sw:.0f} MiB belegt, MemAvailable {avail:.0f} MiB reicht fuer swapoff nicht")
    if not ctx.tuned and gov_files and not msgs:
        msgs.append("--tune ohne Wirkung (schon performance)")
    return msgs


def untune(ctx: Ctx) -> list:
    """Setzt alle getunten Werte zurueck. Liefert die Fehlschlaege; leer heisst: alles zurueckgesetzt."""
    fehler = []
    for _, c in reversed(ctx.tuned):
        cmd = privileged(["sh", "-c", c])
        if cmd is None:
            fehler.append(f"{c}: kein root/sudo ohne Passwort")
            continue
        rc = subprocess.run(cmd, capture_output=True).returncode
        if rc != 0:
            fehler.append(f"{c} (rc={rc})")
    ctx.tuned = []
    return fehler


def probe_rustc_vv(cwd: Optional[Path] = None, toolchain: Optional[str] = None, timeout: int = 30) -> str:
    """Liest `rustc -vV` fuer die Standard- oder eine benannte Toolchain ohne Absturz."""
    cmd = ["rustc", f"+{toolchain}", "-vV"] if toolchain else ["rustc", "-vV"]
    try:
        p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    except (subprocess.SubprocessError, OSError) as exc:
        return f"nicht verfuegbar ({exc})"
    if p.returncode == 0 and p.stdout.strip():
        return p.stdout.strip()
    detail = (p.stderr or p.stdout).strip().splitlines()
    msg = detail[0][:160] if detail else f"exit {p.returncode}"
    return f"nicht verfuegbar ({msg})"


def collect_meta(ctx: Ctx, start: dt.datetime) -> dict:
    r = ctx.root
    mem = re.search(r"MemTotal:\s+(\d+)", read(Path("/proc/meminfo")))
    lock = r / "Cargo.lock"
    lock_hash = hashlib.sha256(lock.read_bytes()).hexdigest() if lock.exists() else ""
    return dict(commit=sh("git rev-parse --short HEAD", r) or "unknown", commit_date=sh("git log -1 --format=%ci", r),
                branch=sh("git rev-parse --abbrev-ref HEAD", r),
                dirty=bool(sh("git status --porcelain -- . ':(exclude)evidence'", r)),
                host=f"{platform.platform()} | {ctx.ncpu} CPUs | {int(mem.group(1)) // 1024 // 1024 if mem else '?'} GiB RAM",
                cpu=sh("lscpu 2>/dev/null | grep 'Model name' | head -1 | cut -d: -f2").strip() or platform.processor(),
                rustc=sh("rustc -V", r),
                rustc_stable_vv=probe_rustc_vv(r),
                rustc_nightly_vv=probe_rustc_vv(r, ctx.nightly),
                start=start.isoformat(timespec="seconds"), duration_min=0.0,
                argv=" ".join(sys.argv), lock_sha256=lock_hash)


def write_env(ctx: Ctx) -> None:
    m, O = ctx.meta, ctx.outdir
    gov = sh("cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null") or "n/a"
    amd_boost_txt = sh("cat /sys/devices/system/cpu/cpufreq/boost 2>/dev/null") or "n/a"
    intel_nt_txt = sh("cat /sys/devices/system/cpu/intel_pstate/no_turbo 2>/dev/null") or "n/a"
    swap_max_txt = hygiene.cgroup_swap_max()
    temps_now = read_thermal_sensors()
    ml = resource.getrlimit(resource.RLIMIT_MEMLOCK) if resource is not None else None
    stable_vv = m.get("rustc_stable_vv") or probe_rustc_vv(ctx.root)
    nightly_vv = m.get("rustc_nightly_vv") or probe_rustc_vv(ctx.root, ctx.nightly)
    L = [f"commit: {m.get('commit')} ({m.get('commit_date')}) branch {m.get('branch')}",
         f"dirty: {m.get('dirty')}", f"Cargo.lock sha256: {m.get('lock_sha256') or 'FEHLT'}",
         f"host: {m.get('host')}", f"cpu: {m.get('cpu')}", f"rustc: {m.get('rustc')}",
         f"profil: {ctx.profile_name} (angefordert={getattr(ctx.args, 'profil', '?')}, gruende={ctx.profile_reasons})",
         f"fine_grained: {ctx.fine_grained} (bench={ctx.bench_granularity}, stress={ctx.stress_granularity}, deep={ctx.deep_granularity})",
         f"limits: mem_limit_mb={round(ctx.mem_limit_mb, 1)} min_mem_avail_mb={ctx.min_mem_avail_mb} swap_thrash_limit={ctx.swap_thrash_limit} thermal_pause_c={ctx.thermal_pause_c} thermal_abort_c={ctx.thermal_abort_c}",
         f"nightly (deep): {ctx.nightly}", f"governor: {gov}",
         f"amd_boost: {amd_boost_txt}", f"intel_no_turbo: {intel_nt_txt}",
         f"memory_swap_max: {swap_max_txt if swap_max_txt is not None else 'n/a'}",
         f"cpu_temp_c: {temps_now.get('cpu_temp_c')}", f"nvme_temp_c: {temps_now.get('nvme_temp_c')}",
         f"swap_in_benutzung_mib: {swap_used_mb():.0f}",
         f"last1_je_cpu: {os.getloadavg()[0] / ctx.ncpu:.2f}", f"memlock(soft,hard): {ml}",
         f"messverzeichnis: {ctx.data_dir}", f"mount_data_dir: {json.dumps(mount_info(ctx.data_dir))}",
         f"target_dir: {ctx.target_dir}", f"mount_target_dir: {json.dumps(mount_info(ctx.target_dir))}",
         f"fsync_probe: {json.dumps(ctx.fsync)}",
         f"durability_valid: {ctx.durability_valid}", f"env_verstoesse: {ctx.env_invalid}",
         f"native: {ctx.args.native}", f"argv: {m.get('argv')}",
         "",
         "--- rustc -vV (stable/default) ---",
         stable_vv,
         f"--- rustc -vV ({ctx.nightly}) ---",
         nightly_vv]
    write_atomic(O / "env.txt", sanitize_paths("\n".join(L) + "\n", ctx.root))


def source_fingerprint(root: Path) -> str:
    """Hash ueber den build-relevanten Stand (Quellen, Manifeste, Lockfile). Reine Doku-Commits aendern ihn nicht."""
    spec = "-- '*.rs' '*.toml' Cargo.lock ':(exclude)evidence'"
    names = sh(f"git ls-files --cached --others --exclude-standard {spec}", root, timeout=120).splitlines()
    parts = []
    for name in sorted(set(names)):
        f = root / name
        parts.append(name + "\n" + (hashlib.sha256(f.read_bytes()).hexdigest() if f.is_file() else "fehlt"))
    return hashlib.sha256("\0".join(parts).encode()).hexdigest()


def resume_conflict(prev: dict, meta: dict) -> str:
    """Grund, warum Ergebnisse eines frueheren Laufs nicht zu diesem Quellstand gehoeren; leer = passt."""
    if prev.get("source_fp"):
        return "" if prev["source_fp"] == meta["source_fp"] else (
            f"Quellstand weicht ab (Lauf: {prev.get('commit')}, jetzt: {meta.get('commit')})")
    if prev.get("commit") != meta.get("commit") or prev.get("dirty") or meta.get("dirty"):
        return f"Quellstand nicht nachweisbar gleich (Lauf: {prev.get('commit')}, jetzt: {meta.get('commit')})"
    return ""


def check_source_drift(step: Step, ctx: Ctx) -> None:
    """Wurde waehrend des Laufs editiert, gehoert das Ergebnis nicht zum protokollierten Stand."""
    if not ctx.source_fp or step.group == "setup" or step.status in GAP | {"ABGEBROCHEN"}:
        return
    if source_fingerprint(ctx.root) == ctx.source_fp:
        return
    why = "Quellstand seit Laufbeginn geaendert (Ergebnis nicht dem protokollierten Stand zuordenbar)"
    if step.status in ("PASS", "INFO"):
        step.status = "UNGUELTIG"
    step.validity = "; ".join(x for x in (step.validity, why) if x)
    step.detail = f"{step.detail} | {why}".strip(" |")


def save_worktree(ctx: Ctx) -> None:
    """Bei dirty-Baum: git diff als worktree.patch (Plan C6)."""
    if not ctx.meta.get("dirty"):
        return
    diff = sh("git diff HEAD -- . ':(exclude)evidence'", ctx.root, timeout=120)
    untracked = sh("git ls-files --others --exclude-standard -- . ':(exclude)evidence'", ctx.root)
    patch_txt = diff + ("\n# untracked:\n" + untracked if untracked else "") + "\n"
    write_atomic(ctx.outdir / "worktree.patch", sanitize_paths(patch_txt, ctx.root))


def build_memory_scope_cmd(argv: list[str], memory_max: str, swap_max: str = "0") -> list[str]:
    """Erzeugt einen systemd-run --user --scope Wrapper mit MemoryMax/MemorySwapMax."""
    return [
        "systemd-run",
        "--user",
        "--scope",
        "-p",
        f"MemoryMax={memory_max}",
        "-p",
        f"MemorySwapMax={swap_max}",
        "--",
        sys.executable,
        *argv,
    ]


def maybe_reexec_in_memory_scope(args, argv: list[str]) -> Optional[int]:
    """Startet den Lauf einmalig in einem systemd-run Memory-Scope neu, falls --memory-scope gesetzt."""
    scope = getattr(args, "memory_scope", None)
    if not scope or os.environ.get("CONTEXTRA_IN_MEMORY_SCOPE") == "1":
        return None
    if not shutil.which("systemd-run"):
        print("Fehler: --memory-scope benoetigt `systemd-run` im PATH.", file=sys.stderr)
        return 2
    swap_max = getattr(args, "memory_swap_max", "0") or "0"
    cmd = build_memory_scope_cmd(argv, str(scope), str(swap_max))
    env = dict(os.environ)
    env["CONTEXTRA_IN_MEMORY_SCOPE"] = "1"
    return subprocess.run(cmd, env=env).returncode


def check_clean_worktree(dirty: bool, allow_dirty_worktree: bool) -> Optional[str]:
    """Blockiert Start bei geaendertem Arbeitsbaum ohne explizites --allow-dirty-worktree."""
    if dirty and not allow_dirty_worktree:
        return (
            "Fehler: Arbeitsbaum hat ungespeicherte Aenderungen (git status nicht sauber). "
            "Bitte committen/stashen oder explizit mit --allow-dirty-worktree starten."
        )
    return None
