"""Windows release diagnostic with synthetic data, psutil and reportlab."""
import ctypes as ct
import json
import math
import os
from pathlib import Path
import runpy
import statistics
import subprocess
import tempfile
import time

import psutil
from reportlab.pdfgen import canvas


def snapshot(host):
    # PROCESS_MEMORY_COUNTERS_EX2 starts with two DWORDs and 11 SIZE_Ts.
    class Counters(ct.Structure):
        _fields_ = [("cb", ct.c_ulong), ("faults", ct.c_ulong),
                    ("sizes", ct.c_size_t * 11)]

    private = resident = handles = 0
    tree = [host, *host.children(recursive=True)]
    for process in tree:
        try:
            handles += process.num_handles()
            private += process.memory_info().private
            handle = ct.c_void_p(ct.windll.kernel32.OpenProcess(0x410, False, process.pid))
            if not handle.value:
                raise ct.WinError()
            try:
                data = Counters(ct.sizeof(Counters))
                if not ct.windll.psapi.GetProcessMemoryInfo(handle, ct.byref(data), data.cb):
                    raise ct.WinError()
                resident += data.sizes[9]
            finally:
                ct.windll.kernel32.CloseHandle(handle)
        except psutil.NoSuchProcess:
            continue
    return round(private / 2**20, 2), round(resident / 2**20, 2), handles, len(tree)


def main(root):
    exe = Path("target/release/rusty-quicklook.exe").resolve(strict=True)
    env = dict(os.environ, QUICKLOOK_WRUST_DATA_DIR=str(root), QUICKLOOK_WRUST_TRACE="1")
    (root / "settings.json").write_text('{"schema_version":1,"show_tray":false}')
    (root / "sample.png").write_bytes(runpy.run_path("scripts/loading-benchmark.py")["png"](17))
    (root / "sample.txt").write_text("alpha " * 500)
    (root / "broken.pdf").write_bytes(b"%PDF-broken")
    page = canvas.Canvas(str(root / "sample.pdf"))
    page.drawString(50, 500, "Synthetic PDF")
    page.save()
    trace = root / "preview-trace.jsonl"
    proc = subprocess.Popen([exe], env=env)
    host = psutil.Process(proc.pid)
    offset = 0
    samples = []

    def command(*args):
        subprocess.run([exe, *args], env=env, timeout=8, check=True)

    def wait(event):
        nonlocal offset
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError("Host exited")
            if trace.exists():
                with trace.open("rb") as stream:
                    stream.seek(offset)
                    for line in stream:
                        if not line.endswith(b"\n"):
                            break
                        offset += len(line)
                        row = json.loads(line)
                        assert set(row) <= {"event", "window", "generation", "time_us", "duration_us", "lookup"}
                        if row["event"] == event:
                            return row
            samples.append(snapshot(host))
            time.sleep(.01)
        raise TimeoutError(event)

    def stats(values):
        return [round(x / 1000, 2) for x in (statistics.median(values),
                sorted(values)[math.ceil(.95 * len(values)) - 1])]

    try:
        ready = wait("resident_ready")
        host.cpu_percent()
        time.sleep(1)
        print("startup ms", ready["time_us"]/1000, "idle CPU %", host.cpu_percent())
        print("private MiB, private WS MiB, handles, processes")
        print("idle", snapshot(host))
        for name in ("sample.png", "sample.pdf", "sample.txt", "broken.pdf"):
            samples.clear()
            times, shells, closes = [], [], []
            for _ in range(11):
                command("--invoke", root / name)
                dispatch = wait("render_dispatched")
                shell = wait("shell_painted")
                paint = wait("content_committed" if name == "broken.pdf" else "native_content_painted")
                samples.append(snapshot(host))
                command("--close")
                release = wait("window_released")
                assert len({(e["window"], e["generation"]) for e in
                            [dispatch, shell, paint, release]}) == 1
                times.append(paint["duration_us"])
                shells.append(shell["duration_us"])
                closes.append(release["duration_us"])
            print(name, "first ms", times[0]/1000, "warm p50/p95", stats(times[1:]),
                  "shell", stats(shells), "release", stats(closes),
                  "sampled peaks", list(map(max, zip(*samples))), flush=True)
        for cycle in range(2):
            for _ in range(15):
                command("--invoke", root / "sample.pdf")
                dispatch = wait("render_dispatched")
                command("--close")
                release = wait("window_released")
                assert (dispatch["window"], dispatch["generation"]) == (
                    release["window"], release["generation"])
            time.sleep(5)
            print("rapid close cycle", cycle + 1, "after 5s", snapshot(host), flush=True)
            assert not host.children(recursive=True)
        command("--invoke", root / "sample.pdf")
        wait("native_content_painted")
    finally:
        if proc.poll() is None:
            children = host.children(recursive=True)
            command("--quit")
            assert proc.wait(8) == 0
            assert not psutil.wait_procs(children, timeout=5)[1]


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        main(Path(directory))
