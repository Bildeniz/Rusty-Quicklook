"""Native caption, PDF bar and lifecycle checks for an isolated Windows release."""
import ctypes as ct
import ctypes.wintypes
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

import win32api
import win32gui as gui
import win32process
import win32ui
from PIL import Image
from reportlab.pdfgen import canvas

ct.windll.user32.SetProcessDpiAwarenessContext(ct.c_void_p(-4))
ct.windll.user32.SetThreadDpiAwarenessContext(ct.c_void_p(-4))
exe = Path("target/release/rusty-quicklook.exe").resolve(strict=True)


def wait(predicate):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(.01)
    raise TimeoutError(predicate.__code__.co_firstlineno)


def capture(hwnd, path):
    _, _, w, h = gui.GetClientRect(hwnd)
    dc = gui.GetDC(hwnd)
    source = win32ui.CreateDCFromHandle(dc)
    mem = source.CreateCompatibleDC()
    bitmap = win32ui.CreateBitmap()
    bitmap.CreateCompatibleBitmap(source, w, h)
    old = mem.SelectObject(bitmap)
    try:
        assert ct.windll.user32.PrintWindow(hwnd, mem.GetSafeHdc(), 3)
        image = Image.frombytes("RGB", (w, h), bitmap.GetBitmapBits(True), "raw", "BGRX")
        image.save(path)
    finally:
        mem.SelectObject(old)
        gui.DeleteObject(bitmap.GetHandle())
        mem.DeleteDC()
        gui.ReleaseDC(hwnd, dc)


def check_monitor_moves(hwnd):
    monitors = win32api.EnumDisplayMonitors()
    if len(monitors) < 2:
        print("Skipping monitor transitions on a single display")
        return
    user = ct.windll.user32
    for monitor, _, _ in monitors + monitors[:1]:
        previous = user.GetDpiForWindow(hwnd)
        x, y, _, _ = win32api.GetMonitorInfo(monitor)["Work"]
        gui.SetWindowPos(hwnd, 0, x + 40, y + 35, 0, 0, 0x15)
        time.sleep(.25)
        current = user.GetDpiForWindow(hwnd)
        if previous == current:
            continue
        # Sample the strip between the old and new 40-DIP caption edges.
        edge = round(40 * min(previous, current) / 96)
        width = gui.GetClientRect(hwnd)[2]

        def strip():
            dc = gui.GetDC(hwnd)
            try:
                return [ct.windll.gdi32.GetPixel(dc, width * i // 20, row)
                        for row in range(edge, edge + 4) for i in (4, 5, 6)]
            finally:
                gui.ReleaseDC(hwnd, dc)

        before = strip()
        assert user.RedrawWindow(hwnd, None, None, 0x185)
        after = strip()
        assert -1 not in after and before == after, (previous, current, before, after)
        print(f"Caption repaint passed at {previous} -> {current} DPI")


def test(root, theme, taskbar):
    folder = root / theme
    folder.mkdir()
    settings = dict(schema_version=1, theme=theme, show_tray=False, show_in_taskbar=taskbar)
    (folder / "settings.json").write_text(json.dumps(settings))
    env = dict(os.environ, QUICKLOOK_WRUST_DATA_DIR=str(folder), QUICKLOOK_WRUST_TRACE="1")
    host = subprocess.Popen([exe, "--invoke", root / "Alpine Journal.pdf"], env=env)

    def find():
        found = []
        def match(h, _):
            if (gui.IsWindowVisible(h) and gui.GetClassName(h) == "RustyQuicklook.NativePreview"
                    and win32process.GetWindowThreadProcessId(h)[1] == host.pid):
                found.append(h)
        gui.EnumWindows(match, None)
        return found and found[0]

    try:
        h = wait(find)
        def control(i):
            return ct.windll.user32.GetDlgItem(h, i)
        def label(i):
            return gui.GetWindowText(control(i))
        def click(i):
            assert gui.IsWindowVisible(control(i)) and gui.IsWindowEnabled(control(i)), i
            gui.SendMessage(control(i), 0xf5, 0, 0)
        def wake():
            gui.SendMessage(h, 0x200, 0, 0)
        wait(lambda: control(82) and "Page 1 of 12" in gui.GetWindowText(h))
        initial = gui.GetWindowRect(h)
        assert gui.GetClientRect(h)[3] == initial[3] - initial[1]
        assert bool(gui.IsWindowVisible(control(22))) == taskbar
        assert not gui.IsWindowEnabled(control(81))
        assert label(85) == "100%"

        click(2)
        wait(lambda: label(2) == "Unpin")
        click(2)
        wait(lambda: label(2) == "Pin")
        # Check auto-hide before focusing any PDF buttons. Move only the
        # isolated test window if the pointer would keep its toolbar open.
        pointer = ct.wintypes.POINT()
        if (ct.windll.user32.GetCursorPos(ct.byref(pointer))
                and initial[3] - 100 <= pointer.y <= initial[3]):
            gui.SetWindowPos(h, 0, initial[0], initial[1]+90, 0, 0, 0x15)
        canvas_size = gui.GetClientRect(control(12))
        wait(lambda: not gui.IsWindowVisible(control(83)))
        assert gui.GetClientRect(control(12)) == canvas_size
        wake()
        assert gui.IsWindowVisible(control(83))
        gui.SetWindowPos(h, 0, initial[0], initial[1], 0, 0, 0x15)
        click(84)
        assert label(85) == "80%"
        click(87)
        click(86)
        for n in range(2, 13):
            wake()
            click(83)
            wait(lambda: f"Page {n} of 12" in gui.GetWindowText(h))
            assert label(82).replace(" ", "") == f"{n}/12"
            if n == 2:
                assert label(85) == "125%"
                click(87)
            if n == 3:
                capture(h, root / f"{theme}.png")
        assert not gui.IsWindowEnabled(control(83))
        click(81)
        wait(lambda: "Page 11 of 12" in gui.GetWindowText(h))
        def durations():
            rows = (folder / "preview-trace.jsonl").read_bytes().split(b"\n")[:-1]
            events = [json.loads(row) for row in rows]
            values = [e["duration_us"] / 1000 for e in events if e["event"] == "native_content_painted"][1:]
            return values if len(values) == 12 else None
        turns = wait(durations)
        print(theme, "turns", len(turns), "median ms", round(statistics.median(turns), 2),
              "max ms", round(max(turns), 2), flush=True)
        wake()
        assert gui.IsWindowVisible(control(83))
        left, top, right, bottom = gui.GetWindowRect(control(9))
        packed = (((top + bottom) // 2 & 65535) << 16) | ((left + right) // 2 & 65535)
        assert gui.SendMessage(h, 0x84, 0, packed) == 9
        click(9)
        wait(lambda: ct.windll.user32.IsZoomed(h))
        wait(lambda: label(9) == "Restore size")
        click(9)
        wait(lambda: gui.GetWindowRect(h) == initial)
        def fullscreen():
            subprocess.run([exe, "--fullscreen"], env=env, check=True, timeout=8)
        fullscreen()
        wait(lambda: label(9) == "Exit fullscreen")
        assert gui.IsWindowVisible(control(11))
        fullscreen()
        wait(lambda: gui.GetWindowRect(h) == initial)
        check_monitor_moves(h)
        gui.SetWindowPos(h, 0, initial[0], initial[1], 400, 350, 0x14)
        wake()
        time.sleep(.1)
        capture(h, root / f"{theme}-compact.png")
        for i in (1, 2, 3, 8, 9, 11, 81, 83, 87):
            assert gui.IsWindowVisible(control(i)), i
        click(11)
        wait(lambda: not gui.IsWindow(h))
    finally:
        if host.poll() is None:
            subprocess.run([exe, "--quit"], env=env, check=True, timeout=8)
            assert host.wait(8) == 0


if __name__ == "__main__":
    parent = Path("artifacts/native-smoke")
    parent.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=parent)).resolve()
    print(root, flush=True)
    doc = canvas.Canvas(str(root / "Alpine Journal.pdf"), pagesize=(480, 640))
    for page in range(1, 13):
        doc.setFillColorRGB(.97, .97, .94)
        doc.rect(0, 0, 480, 640, fill=1, stroke=0)
        doc.setFillColorRGB(.08, .21, .22)
        doc.setFont("Helvetica-Bold", 11)
        doc.drawString(36, 604, "N O R T H    /    F I E L D")
        doc.drawRightString(444, 604, "FIELD NOTES   /   2026")
        doc.line(36, 588, 444, 588)
        doc.setFont("Times-Roman", 50)
        doc.drawString(36, 530, "High country")
        doc.setFont("Helvetica", 15)
        doc.drawString(36, 500, "A walking journal from the northern Alps")
        doc.setFillColorRGB(.89, .84, .72)
        doc.rect(0, 185, 480, 290, fill=1, stroke=0)
        doc.setFillColorRGB(.95, .61, .39)
        doc.circle(330, 405, 35, fill=1, stroke=0)
        for j in range(4):
            doc.setFillColorRGB(.48 - .13*j, .65 - .14*j, .61 - .12*j)
            path = doc.beginPath()
            path.moveTo(0, 185)
            for x in range(0, 481, 60):
                path.lineTo(x, 352 - 45*j + ((x//60 + j + page) % 3)*30)
            path.lineTo(480, 185)
            doc.drawPath(path, fill=1, stroke=0)
        doc.setFont("Helvetica-Bold", 12)
        doc.drawString(36, 148, f"{page:02}    /    ON THE TRAIL")
        doc.setFont("Times-Roman", 25)
        doc.drawString(36, 106, "Above the tree line")
        doc.setFont("Times-Roman", 14)
        doc.drawString(36, 80, "The trail turned east, following a narrow ridge toward the pass.")
        doc.line(36, 45, 444, 45)
        doc.drawRightString(444, 20, f"{page:02}")
        doc.showPage()
    doc.save()
    test(root, "dark", False)
    test(root, "light", True)
    print("passed")
