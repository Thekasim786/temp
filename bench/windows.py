"""The Windows calls the benchmark needs: windows, their pictures, and process trees.

Only the standard library is used, so the numbers can be reproduced without installing
anything but Python.
"""

import ctypes
import os
import struct
from ctypes import wintypes as w

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
psapi = ctypes.WinDLL("psapi", use_last_error=True)

ENUM = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
user32.EnumWindows.argtypes = [ENUM, w.LPARAM]
user32.GetWindowThreadProcessId.argtypes = [w.HWND, ctypes.POINTER(w.DWORD)]
user32.IsWindowVisible.argtypes = [w.HWND]
user32.GetClientRect.argtypes = [w.HWND, ctypes.POINTER(w.RECT)]
user32.GetWindowRect.argtypes = [w.HWND, ctypes.POINTER(w.RECT)]
user32.GetDC.argtypes = [w.HWND]
user32.GetDC.restype = w.HDC
user32.ReleaseDC.argtypes = [w.HWND, w.HDC]
user32.PrintWindow.argtypes = [w.HWND, w.HDC, w.UINT]
user32.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
gdi32.CreateCompatibleDC.argtypes = [w.HDC]
gdi32.CreateCompatibleDC.restype = w.HDC
gdi32.CreateDIBSection.restype = w.HBITMAP
gdi32.CreateDIBSection.argtypes = [
    w.HDC, ctypes.c_void_p, w.UINT, ctypes.POINTER(ctypes.c_void_p), w.HANDLE, w.DWORD]
gdi32.SelectObject.argtypes = [w.HDC, w.HGDIOBJ]
gdi32.SelectObject.restype = w.HGDIOBJ
gdi32.DeleteObject.argtypes = [w.HGDIOBJ]
gdi32.DeleteDC.argtypes = [w.HDC]
kernel32.CreateToolhelp32Snapshot.restype = w.HANDLE
kernel32.OpenProcess.restype = w.HANDLE
kernel32.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
kernel32.CloseHandle.argtypes = [w.HANDLE]
kernel32.TerminateProcess.argtypes = [w.HANDLE, w.UINT]
kernel32.QueryFullProcessImageNameW.argtypes = [
    w.HANDLE, w.DWORD, w.LPWSTR, ctypes.POINTER(w.DWORD)]
kernel32.GetProcessTimes.argtypes = [w.HANDLE] + [ctypes.POINTER(w.FILETIME)] * 4

QUERY, READ, TERMINATE = 0x1000, 0x10, 0x1
WM_CLOSE = 0x10
WM_MOUSEWHEEL = 0x20A
RENDER_FULL_CONTENT = 2


class Entry(ctypes.Structure):
    _fields_ = [
        ("size", w.DWORD), ("usage", w.DWORD), ("pid", w.DWORD),
        ("heap", ctypes.c_size_t), ("module", w.DWORD), ("threads", w.DWORD),
        ("parent", w.DWORD), ("priority", w.LONG), ("flags", w.DWORD),
        ("exe", w.WCHAR * 260),
    ]


class Memory(ctypes.Structure):
    _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [
        (name, ctypes.c_size_t)
        for name in ("peak_ws", "ws", "qpp", "qp", "qnpp", "qnp", "pagefile",
                     "peak_pagefile", "private", "private_ws")
    ] + [("shared_commit", ctypes.c_ulonglong)]


psapi.GetProcessMemoryInfo.argtypes = [w.HANDLE, ctypes.POINTER(Memory), w.DWORD]
kernel32.Process32FirstW.argtypes = [w.HANDLE, ctypes.POINTER(Entry)]
kernel32.Process32NextW.argtypes = [w.HANDLE, ctypes.POINTER(Entry)]


class BitmapInfo(ctypes.Structure):
    _fields_ = [
        ("size", w.DWORD), ("width", w.LONG), ("height", w.LONG), ("planes", w.WORD),
        ("bits", w.WORD), ("compression", w.DWORD), ("image", w.DWORD),
        ("xppm", w.LONG), ("yppm", w.LONG), ("used", w.DWORD), ("important", w.DWORD),
        ("colors", w.DWORD * 3),
    ]


def _created(pid):
    """When a process started, or None if it can't be asked."""
    handle = kernel32.OpenProcess(QUERY, False, pid)
    if not handle:
        return None
    try:
        times = [w.FILETIME() for _ in range(4)]
        if not kernel32.GetProcessTimes(handle, *map(ctypes.byref, times)):
            return None
        return times[0].dwHighDateTime << 32 | times[0].dwLowDateTime
    finally:
        kernel32.CloseHandle(handle)


def tree(root):
    """The process `root` and everything it started, by id."""
    snapshot = kernel32.CreateToolhelp32Snapshot(2, 0)
    children = {}
    entry = Entry(size=ctypes.sizeof(Entry))
    more = kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
    while more:
        children.setdefault(entry.parent, []).append(entry.pid)
        more = kernel32.Process32NextW(snapshot, ctypes.byref(entry))
    kernel32.CloseHandle(snapshot)
    found, queue = [], [root]
    while queue:
        pid = queue.pop()
        found.append(pid)
        born = _created(pid)
        for child in children.get(pid, []):
            # Windows uses ids again: a "child" older than its parent is a stranger.
            child_born = _created(child)
            if child not in found and born and child_born and child_born >= born:
                queue.append(child)
    return found


def names(pids):
    """The program each of `pids` runs, such as "node.exe"."""
    found = []
    for pid in pids:
        handle = kernel32.OpenProcess(QUERY, False, pid)
        if not handle:
            continue
        size = w.DWORD(1024)
        path = ctypes.create_unicode_buffer(size.value)
        if kernel32.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size)):
            found.append(path.value.rsplit("\\", 1)[-1].lower())
        kernel32.CloseHandle(handle)
    return found


def usage(pids):
    """Private memory in RAM (what Task Manager shows), private bytes in all, and CPU
    seconds, of `pids` together."""
    resident = private = cpu = 0
    for pid in pids:
        handle = kernel32.OpenProcess(QUERY | READ, False, pid)
        if not handle:
            continue
        memory = Memory(cb=ctypes.sizeof(Memory))
        if psapi.GetProcessMemoryInfo(handle, ctypes.byref(memory), memory.cb):
            resident += memory.private_ws
            private += memory.private
        times = [w.FILETIME() for _ in range(4)]
        if kernel32.GetProcessTimes(handle, *map(ctypes.byref, times)):
            for t in times[2:]:
                cpu += (t.dwHighDateTime << 32 | t.dwLowDateTime) / 1e7
        kernel32.CloseHandle(handle)
    return resident, private, cpu


def windows(pids):
    """The visible top-level windows of `pids`, largest first."""
    found = []

    def visit(hwnd, _):
        pid = w.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value in pids and user32.IsWindowVisible(hwnd):
            rect = w.RECT()
            user32.GetClientRect(hwnd, ctypes.byref(rect))
            if rect.right > 300 and rect.bottom > 200:
                found.append((rect.right * rect.bottom, hwnd))
        return True

    user32.EnumWindows(ENUM(visit), 0)
    return [hwnd for _, hwnd in sorted(found, reverse=True)]


def _capture(hwnd):
    """The width, height and BGRA bytes of a window's inside, or None if it is tiny."""
    rect = w.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rect))
    width, height = rect.right, rect.bottom
    if width < 300 or height < 200:
        return None
    screen = user32.GetDC(None)
    dc = gdi32.CreateCompatibleDC(screen)
    info = BitmapInfo(size=40, width=width, height=-height, planes=1, bits=32)
    bits = ctypes.c_void_p()
    bitmap = gdi32.CreateDIBSection(dc, ctypes.byref(info), 0, ctypes.byref(bits), None, 0)
    try:
        if not bitmap:
            return None
        old = gdi32.SelectObject(dc, bitmap)
        user32.PrintWindow(hwnd, dc, RENDER_FULL_CONTENT | 1)
        gdi32.GdiFlush()
        pixels = ctypes.string_at(bits.value, width * height * 4)
        gdi32.SelectObject(dc, old)
        return width, height, pixels
    finally:
        gdi32.DeleteObject(bitmap)
        gdi32.DeleteDC(dc)
        user32.ReleaseDC(None, screen)


def bright_share(hwnd):
    """The share of light pixels in the middle of a window, sampled on a grid."""
    captured = _capture(hwnd)
    if not captured:
        return 0.0
    width, height, pixels = captured
    light = total = 0
    for row in range(24):
        y = int(height * (0.25 + 0.30 * row / 24))
        for column in range(24):
            x = int(width * (0.30 + 0.30 * column / 24))
            at = (y * width + x) * 4
            light += sum(pixels[at:at + 3]) > 360
            total += 1
    return light / total


# Which values of a colour channel count as light, as a table for bytes.translate.
LIGHT = bytes(value > 120 for value in range(256))


def light_pixels(hwnd, area):
    """How many pixels are light in `area`: left, top, right, bottom as shares of the
    window."""
    captured = _capture(hwnd)
    if not captured:
        return 0
    width, height, pixels = captured
    left, right = int(width * area[0]), int(width * area[2])
    return sum(
        pixels[(y * width + left) * 4 + 1:(y * width + right) * 4:4].translate(LIGHT).count(1)
        for y in range(int(height * area[1]), int(height * area[3])))


def picture(hwnd, path):
    """Saves what a window shows, as a BMP file."""
    captured = _capture(hwnd)
    if captured:
        width, height, pixels = captured
        header = struct.pack("<2sIHHIIiiHHIIiiII", b"BM", 54 + len(pixels), 0, 0, 54, 40,
                             width, -height, 1, 32, 0, len(pixels), 0, 0, 0, 0)
        path.write_bytes(header + pixels)


def wheel(hwnd, notches):
    """Turns the mouse wheel over the middle of a window; negative scrolls down."""
    rect = w.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rect))
    x, y = (rect.left + rect.right) // 2, (rect.top + rect.bottom) // 2
    turn = ctypes.c_uint32(notches * 120 << 16).value
    user32.PostMessageW(hwnd, WM_MOUSEWHEEL, turn, (y & 0xFFFF) << 16 | x & 0xFFFF)


def close(hwnd):
    user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)


def end(pids):
    """Ends processes this benchmark started. Never call it with others."""
    for pid in pids:
        if pid == os.getpid():
            continue
        handle = kernel32.OpenProcess(TERMINATE, False, pid)
        if handle:
            kernel32.TerminateProcess(handle, 1)
            kernel32.CloseHandle(handle)
