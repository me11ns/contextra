"""Gemeinsamer Unterbau aller Abschnitte: Hilfen, Prozesse, Kontext und Schritte."""
from __future__ import annotations

import inspect
import json
import os
import re
import shutil
import subprocess
import time
from pathlib import Path
from typing import Callable, Optional

from bench_lib import (
    compute_safe_build_jobs,
    detect_recommended_profile,
    hygiene,
    read_meminfo,
    read_thermal_sensors,
    required_features,
    run_proc_monitored,
    testparse,
    write_atomic,
    write_csv_atomic,
)
from bench_lib.lauf.konstanten import ALL_FEATURES_CRATES, LOAD_PER_CPU_MAX, PROFILES


def cell(s) -> str:
    return str(s).replace("|", "\\|").replace("\n", " ")


def add_cargo_to_path(ctx: Ctx) -> None:
    cb = str(Path.home() / ".cargo" / "bin")
    if cb not in ctx.env["PATH"].split(os.pathsep):
        ctx.env["PATH"] = cb + os.pathsep + ctx.env["PATH"]
        os.environ["PATH"] = ctx.env["PATH"]


def capture(cmd: list, cwd: Path, env: dict, timeout: int):
    try:
        p = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout)
        return p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired:
        return None, "", "Zeitlimit"
    except OSError as e:
        return 127, "", str(e)


def first_errors(text: str, n: int = 3) -> str:
    errs = re.findall(r"^error(?:\[\w+\])?: .+$", text, re.M)
    return " | ".join(errs[:n])


def flatten(obj, prefix="", out=None, limit=300):
    out = {} if out is None else out
    if len(out) >= limit:
        return out
    if isinstance(obj, bool):
        out[prefix] = int(obj)
    elif isinstance(obj, (int, float)):
        out[prefix] = obj
    elif isinstance(obj, dict):
        for k, v in obj.items():
            flatten(v, f"{prefix}.{k}" if prefix else str(k), out, limit)
    elif isinstance(obj, list) and len(obj) <= 32:
        for i, v in enumerate(obj):
            flatten(v, f"{prefix}[{i}]", out, limit)
    return out


def free_gb(path: Path) -> float:
    return shutil.disk_usage(path).free / 2**30


def get_data(outdir: Path, kind: str) -> list:
    out = []
    for f in sorted((outdir / "data").glob(f"{kind}__*.json")):
        try:
            out.append((f.stem.split("__", 1)[1], json.loads(f.read_text())))
        except (OSError, ValueError):
            pass
    return out


def parse_kv_lines(text: str) -> dict:
    """'  Max Recall@10    : 0.9870' und '... : 12.3 ms' -> {name: zahl}."""
    out = {}
    for m in re.finditer(r"^\s*([A-Za-z][^:\n=]{1,40}?)\s*:\s*(-?\d+(?:\.\d+)?)\s*(ms|ns|us|s)?\s*$", text, re.M):
        key = re.sub(r"[^A-Za-z0-9]+", "_", m.group(1).replace("@", " at ")).strip("_").lower()
        out[key + (f"_{m.group(3)}" if m.group(3) else "")] = float(m.group(2))
    return out


def privileged(cmd: list) -> Optional[list]:
    if hasattr(os, "geteuid") and os.geteuid() == 0:
        return cmd
    if shutil.which("sudo") and subprocess.run(["sudo", "-n", "true"], capture_output=True).returncode == 0:
        return ["sudo", "-n"] + cmd
    return None


def put_data(outdir: Path, kind: str, step: str, payload) -> None:
    d = outdir / "data"
    d.mkdir(parents=True, exist_ok=True)
    target = d / f"{kind}__{re.sub(r'[^A-Za-z0-9_.-]', '_', step)}.json"
    write_atomic(target, json.dumps(payload, ensure_ascii=False))


def read_from(p: Path, pos: int) -> str:
    """Logausschnitt ab Byte-Position `pos` (aus fh.tell()). Nie den dekodierten Text mit Byte-Offsets schneiden."""
    try:
        with open(p, "rb") as f:
            f.seek(pos)
            return f.read().decode("utf-8", errors="replace").replace("\r\n", "\n")
    except OSError:
        return ""


def read(p: Path) -> str:
    try:
        return p.read_text(errors="replace")
    except OSError:
        return ""


def selected_crates(ctx: Ctx) -> list:
    names = sorted(ctx.pkgs)
    if ctx.args.only:
        want = {short(w.strip()) for w in ctx.args.only.split(",") if w.strip()}
        unknown = want - {short(n) for n in names}
        if unknown:
            raise SystemExit(f"--only: unbekannte Crates {sorted(unknown)}")
        names = [n for n in names if short(n) in want]
    return names


def sh(cmd: str, cwd: Optional[Path] = None, timeout: int = 30) -> str:
    try:
        return subprocess.run(cmd, shell=True, cwd=cwd, capture_output=True, text=True, timeout=timeout).stdout.strip()
    except (subprocess.SubprocessError, OSError):
        return ""


def short(n: str) -> str:
    return n.removeprefix("contextra-") or n


def table(header: list, rows: list, align: Optional[list] = None) -> list:
    out = ["| " + " | ".join(header) + " |", "|" + "|".join(align or ["---"] * len(header)) + "|"]
    return out + ["| " + " | ".join(cell(c) for c in r) + " |" for r in rows]


def test_targets(pkg: dict, excluded: set) -> list:
    sel = []
    for t in pkg["targets"]:
        k = t["kind"]
        if t["name"] in excluded and "test" in k:
            continue
        if "lib" in k or "rlib" in k or "proc-macro" in k:
            sel += ["--lib"]
        elif "bin" in k:
            sel += ["--bin", t["name"]]
        elif "test" in k:
            sel += ["--test", t["name"]]
    return sel


def write_csv(path: Path, header: list, rows: list, root: Optional[Path] = None) -> None:
    write_csv_atomic(path, header, rows, root=root)


def swap_used_mb() -> float:
    v = {m.group(1): int(m.group(2)) for m in
         re.finditer(r"^(SwapTotal|SwapFree):\s+(\d+)", read(Path("/proc/meminfo")), re.M)}
    return max(0.0, (v.get("SwapTotal", 0) - v.get("SwapFree", 0)) / 1024)


def mem_available_mb() -> float:
    m = re.search(r"MemAvailable:\s+(\d+)", read(Path("/proc/meminfo")))
    return int(m.group(1)) / 1024 if m else 0.0


class _LowMemoryAbort(BaseException):
    def __init__(self, avail_mb: float, threshold_mb: float):
        self.avail_mb = avail_mb
        self.threshold_mb = threshold_mb
        super().__init__(f"MemAvailable {avail_mb:.0f} MiB < {threshold_mb:.0f} MiB")


class _ThermalAbort(BaseException):
    def __init__(self, temp_c: float, threshold_c: float):
        self.temp_c = temp_c
        self.threshold_c = threshold_c
        super().__init__(f"CPU-Temperatur {temp_c:.1f} C >= {threshold_c:.1f} C")


class _SwapThrashAbort(BaseException):  # wie Speicherdruck: beendet den Lauf geordnet
    def __init__(self, swap_pages: int, avail_mb: Optional[float]):
        self.swap_pages = swap_pages
        self.avail_mb = avail_mb
        super().__init__(f"Swap-Thrashing ({swap_pages} Seiten, MemAvailable={avail_mb} MiB)")


RUN_ABORTS = (_LowMemoryAbort, _ThermalAbort, _SwapThrashAbort)


def finalize_pending_steps(steps: list, stop_reason: str) -> None:
    """Setzt alle verbliebenen PENDING-Schritte explizit auf ABGEBROCHEN (kein stilles PENDING)."""
    for s in steps:
        if s.status == "PENDING":
            s.status, s.detail = "ABGEBROCHEN", stop_reason or "Lauf endete vor diesem Schritt"
            s.log = s.log or ""


def wait_quiet(ctx, max_min: float) -> tuple:
    """Wartet, bis die 1-min-Last je CPU unter LOAD_PER_CPU_MAX liegt (Messungen nach Builds/Stress)."""
    t_end = time.time() + max_min * 60
    while True:
        lpc = os.getloadavg()[0] / ctx.ncpu
        if lpc < LOAD_PER_CPU_MAX:
            return True, lpc
        if time.time() >= t_end:
            return False, lpc
        time.sleep(10)


HINTS = [
    (r"Unrecognized option: '([^']+)'",
     "HARNESS-DEFEKT: Criterion-Flag '{0}' an Ziel ohne Criterion (Cargo.toml: `harness = false` fehlt)"),
    (r"(?:requires|require) the features?: ([^\n]+)", "FEATURE-DEFEKT: Ziel braucht Features {0}"),
    (r"No space left on device", "Platte voll"),
    (r"(?i)MemoryLockFailed|mlock\b|FailClosed", "mlock/RLIMIT_MEMLOCK moeglich (ulimit -l, Hard-Limit pruefen)"),
    (r"(?i)memory allocation of \d+ bytes failed|out of memory|Cannot allocate memory", "Speichermangel"),
]


def oom_hint() -> str:
    out = sh("dmesg -T 2>/dev/null | grep -i -E 'out of memory|oom-kill|killed process' | tail -2", timeout=15) or \
        sh("journalctl -k --since '-120min' -g 'oom|killed process' --no-pager 2>/dev/null | tail -2", timeout=15)
    return out.replace("\n", " | ")[:240]


def diagnose(text: str, rc: Optional[int]) -> str:
    tail = "\n".join(text.splitlines()[-500:])
    hints = []
    for pat, msg in HINTS:
        m = re.search(pat, tail)
        if m:
            hints.append(msg.format(*m.groups()))
    if rc == -9 and not any("Speicher" in h for h in hints):
        oh = oom_hint()
        hints.append("rc=-9 (SIGKILL): vermutlich OOM-Kill" + (f" [{oh}]" if oh else " (dmesg nicht lesbar)"))
    return "; ".join(hints)


def run_proc(cmd: list, cwd: Path, env: dict, fh, timeout: int, mem_limit_mb: float = 0.0,
             hard_mem_limit: bool = False, sample_sensors: bool = False,
             min_mem_avail_mb: float = 0.0, heartbeat_cb=None, heartbeat_interval_sec: float = 10.0,
             thermal_pause_c: float = 0.0, thermal_resume_c: float = 0.0, thermal_abort_c: float = 0.0,
             allow_thermal_pause: bool = True, swap_thrash_limit: int = 0,
             swap_thrash_mem_mb: float = 1536.0):
    return run_proc_monitored(
        cmd, cwd, env, fh, timeout,
        mem_limit_mb=mem_limit_mb,
        hard_mem_limit=hard_mem_limit,
        sample_sensors=sample_sensors,
        min_mem_avail_mb=min_mem_avail_mb,
        heartbeat_cb=heartbeat_cb,
        heartbeat_interval_sec=heartbeat_interval_sec,
        thermal_pause_c=thermal_pause_c,
        thermal_resume_c=thermal_resume_c,
        thermal_abort_c=thermal_abort_c,
        allow_thermal_pause=allow_thermal_pause,
        swap_thrash_limit=swap_thrash_limit,
        swap_thrash_mem_mb=swap_thrash_mem_mb,
    )


def _check_run_aborts(r, ctx: "Ctx") -> None:
    """Prueft Abbruch-Flags aus run_proc_monitored einheitlich und loest die passende Abort-Exception aus."""
    if getattr(r, "low_mem_abort", False):
        raise _LowMemoryAbort(
            getattr(r, "mem_avail_at_abort_mb", None) or 0.0,
            float(getattr(ctx, "min_mem_avail_mb", 0.0) or 0.0),
        )
    if getattr(r, "thermal_abort", False):
        raise _ThermalAbort(
            getattr(r, "temp_at_abort_c", None) or 0.0,
            float(getattr(ctx, "thermal_abort_c", 0.0) or 0.0),
        )
    if getattr(r, "swap_thrash_abort", False):
        raise _SwapThrashAbort(
            int(getattr(r, "swap_io_pages", 0) or 0),
            getattr(r, "mem_avail_at_abort_mb", None),
        )


def _invoke_run_proc(ctx: "Ctx", cmd: list, cwd: Path, env: dict, fh, timeout: int,
                     mem_limit_mb: float = 0.0, hard_mem_limit: bool = False,
                     sample_sensors: bool = False, allow_thermal_pause: bool = True):
    """Ruft run_proc kompatibel mit Test-Mocks auf, die weniger Parameter akzeptieren."""
    fn = run_proc
    try:
        sig = inspect.signature(fn)
        params = sig.parameters
        has_varkw = any(p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values())
    except (ValueError, TypeError):
        params, has_varkw = {}, False
    kwargs = {}
    cand = {
        "mem_limit_mb": mem_limit_mb,
        "hard_mem_limit": hard_mem_limit,
        "sample_sensors": sample_sensors,
        "min_mem_avail_mb": float(getattr(ctx, "min_mem_avail_mb", 0.0) or 0.0),
        "heartbeat_cb": getattr(ctx, "heartbeat_cb", None),
        "thermal_pause_c": float(getattr(ctx, "thermal_pause_c", 0.0) or 0.0),
        "thermal_resume_c": float(getattr(ctx, "thermal_resume_c", 0.0) or 0.0),
        "thermal_abort_c": float(getattr(ctx, "thermal_abort_c", 0.0) or 0.0),
        "allow_thermal_pause": allow_thermal_pause,
        "swap_thrash_limit": int(getattr(ctx, "swap_thrash_limit", 0) or 0),
        "swap_thrash_mem_mb": float(getattr(ctx, "swap_thrash_mem_mb", 1536.0) or 1536.0),
    }
    for k, v in cand.items():
        if has_varkw or k in params:
            kwargs[k] = v
    if not kwargs and len(params) >= 6 and mem_limit_mb:
        return fn(cmd, cwd, env, fh, timeout, mem_limit_mb)
    return fn(cmd, cwd, env, fh, timeout, **kwargs)


def dynamic_cargo_env(ctx: "Ctx", base_env: Optional[dict] = None, *, max_cap: Optional[int] = None) -> dict:
    """Berechnet CARGO_BUILD_JOBS dynamisch anhand der aktuellen freien RAM-Menge (sofern --jobs nicht fixiert)."""
    env = dict(ctx.env if base_env is None else base_env)
    if not getattr(ctx.args, "jobs", None):
        prof_name = getattr(ctx, "profile_name", getattr(ctx.args, "profil", ""))
        cap = max_cap
        if prof_name in ("laptop", "eco", "smoke"):
            cap = 2 if cap is None else min(cap, 2)
        env["CARGO_BUILD_JOBS"] = str(compute_safe_build_jobs(ctx.ncpu, mem_available_mb() / 1024.0, max_cap=cap))
    return env


def resolve_profile_name(requested: str, mem_total_mb: float, mem_avail_mb: float,
                         ncpu: int, cpu_temp_c: Optional[float]) -> tuple[str, list[str]]:
    """Loest --profil auto anhand der Hardware auf ('laptop' vs 'standard')."""
    if requested != "auto":
        return requested, []
    return detect_recommended_profile(mem_total_mb, mem_avail_mb, ncpu, cpu_temp_c)


class Ctx:
    def __init__(self, root: Path, outdir: Path, args):
        self.root, self.outdir, self.args = root, outdir, args
        self.ncpu = os.cpu_count() or 1
        mem = re.search(r"MemTotal:\s+(\d+)", read(Path("/proc/meminfo")))
        self.mem_total_mb = int(mem.group(1)) / 1024 if mem else 0.0
        mem_avail = mem_available_mb()
        cpu_temp = read_thermal_sensors().get("cpu_temp_c")
        self.profile_name, self.profile_reasons = resolve_profile_name(
            getattr(args, "profil", "auto"), self.mem_total_mb, mem_avail, self.ncpu, cpu_temp
        )
        self.prof = PROFILES[self.profile_name]
        self.smoke = self.profile_name == "smoke"
        self.pkgs: dict = {}      # name -> {dir, features, targets}
        self.target_dir = Path(args.target_dir).resolve() if args.target_dir else root / "target"
        self.cargo_ok: Optional[bool] = None
        self.tuned: list = []
        self.start_ts = time.time()
        self.deadline = self.start_ts + args.max_minuten * 60 if args.max_minuten else None
        if args.mem_limit_gib:
            self.mem_limit_mb = args.mem_limit_gib * 1024
        elif self.profile_name in ("laptop", "eco", "smoke") and self.mem_total_mb:
            self.mem_limit_mb = min(6144.0, 0.65 * self.mem_total_mb)
        else:
            self.mem_limit_mb = 0.8 * self.mem_total_mb
        raw_min_mem = getattr(args, "min_mem_avail_mb", None)
        if raw_min_mem is None:
            self.min_mem_avail_mb = 768.0 if (self.mem_total_mb and self.mem_total_mb <= 12288) else 512.0
        else:
            self.min_mem_avail_mb = float(raw_min_mem)
        fg_arg = getattr(args, "fine_grained", None)
        self.fine_grained = bool(self.prof.get("fine_grained", False)) if fg_arg is None else bool(fg_arg)
        bg_arg = getattr(args, "bench_granularity", None)
        self.bench_granularity = bg_arg or str(self.prof.get("bench_granularity", "group" if self.fine_grained else "auto"))
        sg_arg = getattr(args, "stress_granularity", None)
        self.stress_granularity = sg_arg or str(self.prof.get("stress_granularity", "run"))
        dg_arg = getattr(args, "deep_granularity", None)
        self.deep_granularity = dg_arg or str(self.prof.get("deep_granularity", "target"))
        sw_arg = getattr(args, "max_swap_thrash_pages", None)
        self.swap_thrash_limit = int(self.prof.get("swap_thrash_limit", 0)) if sw_arg is None else int(sw_arg)
        self.swap_thrash_mem_mb = max(1536.0, self.min_mem_avail_mb + 512.0)
        self.hard_rlimit_as = bool(getattr(args, "hard_rlimit_as", False))
        self.prune_deep_targets = bool(getattr(args, "prune_deep_targets", self.prof.get("prune_deep_targets", False)))
        tp_arg = getattr(args, "thermal_pause_c", None)
        ta_arg = getattr(args, "thermal_abort_c", None)
        self.thermal_pause_c = float(self.prof.get("thermal_pause_c", hygiene.THERMAL_PAUSE_C)) if tp_arg is None else float(tp_arg)
        self.thermal_resume_c = float(self.prof.get("thermal_resume_c", max(70.0, self.thermal_pause_c - 9.0)))
        self.thermal_abort_c = float(self.prof.get("thermal_abort_c", hygiene.THERMAL_INVALID_C)) if ta_arg is None else float(ta_arg)
        self.stress_excluded: dict[str, set] = {}
        self.stress_feat_fail: dict[str, bool] = {}
        self.bench_bins: dict[str, dict] = {}
        self.heartbeat_cb = None
        self.save_progress_cb = None
        base = Path(args.data_dir).resolve() / f"contextra-bench-{os.getpid()}" if args.data_dir else outdir / "tmp"
        self.data_dir = base
        self.own_data_dir = True
        self.gate_blocked = False       # Messumgebung verletzt: bench/harness werden uebersprungen
        self.env_invalid: list = []     # Verstoesse, die bei --allow-dirty-env zu UNGUELTIG fuehren
        self.durability_valid = True    # fsync im Messverzeichnis wirksam?
        self.fsync: dict = {}
        self.media: dict = {}           # Verzeichnis -> "" (fsync wirkt) oder Grund
        self.meta: dict = {}
        self.manifest_orig: dict = {}
        self.telemetry_rows: list = []
        self.source_fp = ""
        self.clippy_rows: list = []
        self.host = ""
        self.nightly = self._nightly()
        self.env = os.environ.copy()
        self.env.update({"CARGO_TERM_COLOR": "never", "RUST_BACKTRACE": "1", "CARGO_TARGET_DIR": str(self.target_dir)})
        # Debug-Info aus: spart Platz und Linkzeit; Messwerte bleiben gleich
        for prof in ("RELEASE", "BENCH", "TEST", "DEV"):
            self.env.setdefault(f"CARGO_PROFILE_{prof}_DEBUG", "false")
        rf = self.env.get("RUSTFLAGS", "")
        if args.native:
            rf = (rf + " -C target-cpu=native").strip()
        if rf:
            self.env["RUSTFLAGS"] = rf
        if args.no_overflow_checks:
            self.env["CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS"] = "false"
            self.env["CARGO_PROFILE_BENCH_OVERFLOW_CHECKS"] = "false"
        for kv in args.env or []:
            k, _, v = kv.partition("=")
            if not _:
                raise SystemExit(f"--env erwartet KEY=VALUE: {kv!r}")
            self.env[k] = v
        if args.jobs:
            self.env["CARGO_BUILD_JOBS"] = str(args.jobs)
        elif "CARGO_BUILD_JOBS" not in self.env:
            self.env["CARGO_BUILD_JOBS"] = str(compute_safe_build_jobs(self.ncpu, mem_available_mb() / 1024.0))

    def _nightly(self) -> str:
        v = read(self.root / "tools" / "nightly-version").strip()
        return v or "nightly"

    def host_triple(self) -> str:
        if not self.host:
            m = re.search(r"^host:\s*(\S+)", sh("rustc -vV", self.root), re.M)
            self.host = m.group(1) if m else "x86_64-unknown-linux-gnu"
        return self.host


class Step:
    def __init__(self, group: str, name: str, cmd: Optional[list] = None, *, py: Optional[Callable] = None,
                 timeout: int = 3600, env: Optional[dict] = None, cwd: Optional[Path] = None, repeat: int = 1,
                 post: Optional[Callable] = None, dep: str = "", cargo: bool = True, info: bool = False,
                 crit_base: Optional[Path] = None, note: str = "", crate: str = "", mem_mb: Optional[float] = None,
                 adaptive: bool = False, criterion: bool = False):
        self.group, self.name, self.cmd, self.py = group, name, cmd or [], py
        self.timeout, self.env, self.cwd, self.repeat = timeout, env or {}, cwd, max(1, repeat)
        self.post, self.dep, self.cargo, self.info = post, dep, cargo, info
        self.crit_base, self.note, self.crate, self.mem_mb = crit_base, note, crate, mem_mb
        self.adaptive, self.criterion = adaptive, criterion
        self.skip_grund = ""  # gesetzt: Schritt wird als SKIPPED mit diesem Grund protokolliert (z. B. --only)
        self.status, self.rc, self.seconds, self.detail, self.log = "PENDING", None, 0.0, "", ""
        self.cpu_user = self.cpu_sys = self.rss_mb = 0.0
        self.metrics: dict = {}
        self.acc: list = []
        self.recall_rows: list = []
        self.force_fail = False
        self.force_invalid = False
        self.validity = ""
        self.reason = ""
        self.quality = ""
        self.quality_reasons: list = []
        self.telemetry: dict = {}
        self.t0 = 0.0
        self.medium: Optional[Path] = None   # Verzeichnis, auf das der Schritt schreibt (None = ctx.data_dir)
        self.retrying = False                # Wiederholung nach Thermik-Abbruch: Teilfortschritt uebernehmen


def test_features(pkg: dict) -> list:
    """Ohne diese Features werden Teile der Tests still nicht kompiliert (ASan/TSan/Miri/Clippy/Stress)."""
    if pkg.get("name") in ALL_FEATURES_CRATES:
        return sorted(f for f in pkg["features"] if f != "default")
    return sorted({f for f in testparse.TEST_FEATURES if f in pkg["features"]} | required_features(pkg))


def _check_mem_avail_before_step(ctx: Ctx, step: Step) -> None:
    min_mb = float(getattr(ctx, "min_mem_avail_mb", 0.0) or 0.0)
    if min_mb <= 0:
        return
    avail = read_meminfo().get("mem_available_mb")
    if avail is not None and 0 < avail < min_mb:
        step.status = "ABGEBROCHEN"
        step.detail = f"Speicherschutz: MemAvailable {avail:.0f} MiB < {min_mb:.0f} MiB"
        Path(step.log).write_text(step.detail + "\n")
        raise _LowMemoryAbort(avail, min_mb)
