#!/usr/bin/env python3
"""Display self-test (M13 S2c): run the badline GUI on a headless Hyprland output at
several refresh rates, record the presentation log, analyse it, grab a screenshot.

KC's screens and focus stay untouched: the output sits far away from the others
(unreachable for the pointer) and the window opens there silently. Audio goes to
a null sink.

usage: display_selftest.py <badline binary> <prg> [--rates 50,60,99.982,…]
                           [--seconds S] [--size WxH] [--out DIR] [--keep]
                           [--bfi] [--no-scan] [--shots N] [--real-audio]
                           [--machine c64|ntsc|ntsc-old|…]
"""
import argparse, json, os, shutil, subprocess, sys, time

OUTPUT = "BLTEST"


def hypr(*args):
    return subprocess.run(["hyprctl", *args], capture_output=True, text=True).stdout


def monitors():
    return json.loads(hypr("monitors", "-j"))


def ensure_output():
    if not any(m["name"] == OUTPUT for m in monitors()):
        hypr("output", "create", "headless", OUTPUT)
        time.sleep(1)


def set_mode(size, rate):
    hypr("eval", f'hl.monitor({{ output = "{OUTPUT}", mode = "{size}@{rate}", '
                 f'position = "20000x20000", scale = 1 }})')
    time.sleep(1)
    m = next(m for m in monitors() if m["name"] == OUTPUT)
    return m["activeWorkspace"]["id"], m["refreshRate"]


def pids(binary):
    out = subprocess.run(["pgrep", "-x", os.path.basename(binary)[:15]],
                         capture_output=True, text=True).stdout
    return {int(p) for p in out.split()}


def stop(binary, before):
    """Terminate the instances of `binary` started since `before` (the window has
    no class, only the title, so go by process)."""
    new = pids(binary) - before
    for p in new:
        os.kill(p, 15)
    for _ in range(20):
        if not (pids(binary) & new):
            return
        time.sleep(0.25)
    for p in pids(binary) & new:
        os.kill(p, 9)


def set_display(path, values):
    set_table(path, "display", values)


def set_table(path, table, values):
    """Set keys of a top-level table in a config file (created if missing)."""
    lines = open(path).read().splitlines() if os.path.exists(path) else []
    start = next((i for i, l in enumerate(lines) if l.strip() == f"[{table}]"), None)
    if start is None:
        lines += ["", f"[{table}]"]
        start = len(lines) - 1
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith("[")),
               len(lines))
    body = [l for l in lines[start + 1:end]
            if l.split("=")[0].strip() not in values]
    body = [f"{k} = {v}" for k, v in values.items()] + body
    lines[start + 1:end] = body
    open(path, "w").write("\n".join(lines) + "\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("prg")
    ap.add_argument("--rates", default="50,60,75,99.982,100,120,144")
    ap.add_argument("--seconds", type=float, default=15)
    ap.add_argument("--size", default="1280x1024")
    ap.add_argument("--out", default="target/display-selftest")
    ap.add_argument("--keep", action="store_true", help="keep the headless output")
    ap.add_argument("--disturb", type=int, default=0,
                    help="screen captures during the measurement (stall the compositor)")
    ap.add_argument("--bfi", action="store_true", help="black frame insertion on")
    ap.add_argument("--no-scan", action="store_true", help="BFI without rolling scan")
    ap.add_argument("--shots", type=int, default=1,
                    help="screenshots in the warm-up (BFI: lit/dark refreshes, scan bands)")
    ap.add_argument("--real-audio", action="store_true",
                    help="real audio device at volume 0 (underrun check) instead of the null sink")
    ap.add_argument("--keep-pitch", action="store_true", help="WSOLA time stretch on")
    ap.add_argument("--machine", help="machine preset (e.g. ntsc), default from the config")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    binary = os.path.abspath(a.binary)
    prg = os.path.abspath(a.prg)
    base_cfg = "/tmp/guitest/cfg/badline/config.toml"
    asound = "/tmp/guitest/asound.conf"
    if not os.path.exists(asound):
        os.makedirs(os.path.dirname(asound), exist_ok=True)
        open(asound, "w").write("pcm.!default { type null }\n")
    ensure_output()
    summary = []
    try:
        for rate in a.rates.split(","):
            ws, real = set_mode(a.size, rate)
            tag = rate.replace(".", "_")
            cfg = os.path.abspath(f"{a.out}/cfg-{tag}")
            shutil.rmtree(cfg, ignore_errors=True)
            os.makedirs(f"{cfg}/badline")
            if os.path.exists(base_cfg):
                shutil.copy(base_cfg, f"{cfg}/badline/config.toml")
            if a.real_audio:
                set_table(f"{cfg}/badline/config.toml", "audio", {"volume": "0"})
            if a.keep_pitch:
                set_table(f"{cfg}/badline/config.toml", "audio", {"keep_pitch": "true"})
            if a.bfi:
                set_display(f"{cfg}/badline/config.toml",
                            {"bfi": "true", "rolling_scan": str(not a.no_scan).lower()})
            log = os.path.abspath(f"{a.out}/{tag}.tsv")
            stats = os.path.abspath(f"{a.out}/{tag}.stats.txt")
            alsa = "" if a.real_audio else f"ALSA_CONFIG_PATH={asound} "
            machine = f"--machine {a.machine} " if a.machine else ""
            cmd = (f"env XDG_CONFIG_HOME={cfg} {alsa}"
                   f"BADLINE_GUI_STATS=1 BADLINE_PRESENT_LOG={log} {binary} {machine}{prg} "
                   f"> {stats} 2>&1")
            before = pids(binary)
            hypr("eval", f'hl.exec_cmd([[sh -c "{cmd}"]], {{ workspace = "{ws} silent" }})')
            # Screenshot inside the warm-up (the analysis skips the first 3 s): a
            # capture can delay a refresh.
            time.sleep(2)
            subprocess.run(["grim", "-o", OUTPUT, f"{a.out}/{tag}.png"])
            for i in range(1, a.shots):
                time.sleep(0.013)
                subprocess.run(["grim", "-o", OUTPUT, f"{a.out}/{tag}-{i}.png"])
            rest = a.seconds - 2
            for _ in range(a.disturb):
                time.sleep(rest / (a.disturb + 1))
                subprocess.run(["grim", "-o", OUTPUT, "/dev/null"])
            time.sleep(rest / (a.disturb + 1))
            stop(binary, before)
            rep = subprocess.run([binary, "present-log", log], capture_output=True,
                                 text=True).stdout
            open(f"{a.out}/{tag}.report.txt", "w").write(rep)
            lines = dict(l.split(None, 1) for l in rep.splitlines() if l.strip())
            summary.append((rate, real, lines.get("verdict", "?"),
                            lines.get("strategy", "?"), lines.get("frames", "?"),
                            lines.get("onsets", "?")))
            print(f"== {rate} Hz (output {real:.3f})\n{rep}", flush=True)
    finally:
        if not a.keep:
            hypr("output", "remove", OUTPUT)
    print("rate      verdict     strategy / frames")
    for r in summary:
        print(f"{r[0]:<9} {r[2]:<11} {r[3]} | {r[4]}")


if __name__ == "__main__":
    sys.exit(main())
