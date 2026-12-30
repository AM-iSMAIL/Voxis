"""Accessibility (AX) helpers: read the element under a point, press it.

Reading needs the Accessibility permission. All calls fail soft (return None)
so the agent keeps working from pixels when AX is unavailable.
"""

from __future__ import annotations

import ctypes
import sys
import uuid
from dataclasses import dataclass

from .._win32 import ensure_dpi_aware


@dataclass
class AXElement:
    role: str = ""
    title: str = ""
    description: str = ""
    value: str = ""
    x: float = 0.0
    y: float = 0.0
    w: float = 0.0
    h: float = 0.0
    ref: object = None

    def label(self) -> str:
        name = self.title or self.description or self.value
        name = (name or "").replace("\n", " ")[:60]
        return f"{self.role.removeprefix('AX') or 'element'} {name!r}".strip()


def _attr(AS, elem, name):
    try:
        err, val = AS.AXUIElementCopyAttributeValue(elem, name, None)
    except Exception:
        return None
    return val if err == 0 else None


def _describe(AS, elem) -> AXElement:
    out = AXElement(ref=elem)
    for field, attr in (
        ("role", "AXRole"),
        ("title", "AXTitle"),
        ("description", "AXDescription"),
        ("value", "AXValue"),
    ):
        v = _attr(AS, elem, attr)
        if isinstance(v, (str, int, float)):
            setattr(out, field, str(v))
    pos = _attr(AS, elem, "AXPosition")
    size = _attr(AS, elem, "AXSize")
    try:
        if pos is not None:
            ok, p = AS.AXValueGetValue(pos, AS.kAXValueCGPointType, None)
            if ok:
                out.x, out.y = float(p.x), float(p.y)
        if size is not None:
            ok, s = AS.AXValueGetValue(size, AS.kAXValueCGSizeType, None)
            if ok:
                out.w, out.h = float(s.width), float(s.height)
    except Exception:
        pass
    return out


_UIA_ROLES: dict[int, str] = {
    50000: "button",
    50002: "checkbox",
    50003: "combobox",
    50004: "field",
    50005: "link",
    50006: "image",
    50007: "row",
    50011: "menuitem",
    50013: "radio",
    50015: "slider",
    50016: "slider",
    50019: "tab",
    50020: "text",
    50024: "row",
    50029: "cell",
    50030: "document",
    50031: "button",
    50032: "window",
}
_CLSID_CUIAutomation = "{ff48dba4-60ef-4201-aa87-54103eef594e}"
_IID_IUIAutomation = "{30cbe57d-d9d0-452a-ab13-7ac5ac4825ee}"
_UIA_INVOKE_PATTERN_ID = 10000
_UIA_VALUE_PATTERN_ID = 10002


class _GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]

    @classmethod
    def from_uuid(cls, value: str) -> "_GUID":
        return cls.from_buffer_copy(uuid.UUID(value).bytes_le)


def _vcall(obj: ctypes.c_void_p, idx: int, restype, *argtypes):
    vtable = ctypes.cast(ctypes.cast(obj, ctypes.POINTER(ctypes.c_void_p))[0], ctypes.POINTER(ctypes.c_void_p))
    return ctypes.WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)(vtable[idx])


def _release_com(obj: ctypes.c_void_p | None) -> None:
    if obj and obj.value:
        try:
            _vcall(obj, 2, ctypes.c_ulong)(obj)
        except Exception:
            pass


def _read_bstr(oleaut32, bstr_ptr: ctypes.c_void_p) -> str:
    if not bstr_ptr.value:
        return ""
    try:
        return ctypes.wstring_at(bstr_ptr.value)
    finally:
        oleaut32.SysFreeString(bstr_ptr.value)


def _win_uia_describe(el: ctypes.c_void_p, oleaut32) -> AXElement:
    from ctypes import wintypes

    out = AXElement()
    ct = ctypes.c_int(0)
    if _vcall(el, 21, ctypes.c_long, ctypes.POINTER(ctypes.c_int))(el, ctypes.byref(ct)) >= 0:
        out.role = _UIA_ROLES.get(ct.value, "group")
    name = ctypes.c_void_p()
    if _vcall(el, 23, ctypes.c_long, ctypes.POINTER(ctypes.c_void_p))(el, ctypes.byref(name)) >= 0:
        out.title = _read_bstr(oleaut32, name)
    help_text = ctypes.c_void_p()
    if _vcall(el, 31, ctypes.c_long, ctypes.POINTER(ctypes.c_void_p))(el, ctypes.byref(help_text)) >= 0:
        out.description = _read_bstr(oleaut32, help_text)
    is_pw = ctypes.c_short(0)
    pw_hr = _vcall(el, 35, ctypes.c_long, ctypes.POINTER(ctypes.c_short))(el, ctypes.byref(is_pw))
    is_password = pw_hr >= 0 and bool(is_pw.value)
    if is_password:
        # Mark subrole-like password hint safely by keeping value blank and never calling ValuePattern.
        out.value = ""
    elif ct.value in (50003, 50004):
        pat = ctypes.c_void_p()
        if (
            _vcall(el, 16, ctypes.c_long, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p))(
                el, _UIA_VALUE_PATTERN_ID, ctypes.byref(pat)
            )
            >= 0
            and pat.value
        ):
            try:
                val = ctypes.c_void_p()
                if _vcall(pat, 4, ctypes.c_long, ctypes.POINTER(ctypes.c_void_p))(pat, ctypes.byref(val)) >= 0:
                    out.value = _read_bstr(oleaut32, val)
            finally:
                _release_com(pat)
    rect = wintypes.RECT()
    if _vcall(el, 43, ctypes.c_long, ctypes.POINTER(wintypes.RECT))(el, ctypes.byref(rect)) >= 0:
        out.x = float(rect.left)
        out.y = float(rect.top)
        out.w = float(max(0, rect.right - rect.left))
        out.h = float(max(0, rect.bottom - rect.top))
    return out


def _win_uia_session():
    ole32_raw = ctypes.WinDLL("ole32")
    ole32 = ctypes.OleDLL("ole32")
    oleaut32 = ctypes.WinDLL("oleaut32")
    oleaut32.SysFreeString.argtypes = [ctypes.c_void_p]
    oleaut32.SysFreeString.restype = None
    hr = ole32_raw.CoInitializeEx(None, 2)
    uia = ctypes.c_void_p()
    clsid = _GUID.from_uuid(_CLSID_CUIAutomation)
    iid = _GUID.from_uuid(_IID_IUIAutomation)
    ole32.CoCreateInstance(ctypes.byref(clsid), None, 1, ctypes.byref(iid), ctypes.byref(uia))
    return ole32_raw, oleaut32, hr, uia


def _win_element_chain(gx: float, gy: float, depth: int = 4) -> list[AXElement]:
    from ctypes import wintypes

    ensure_dpi_aware()
    ole32_raw = None
    hr = -1
    uia = ctypes.c_void_p()
    walker = ctypes.c_void_p()
    held: list[ctypes.c_void_p] = []
    try:
        ole32_raw, oleaut32, hr, uia = _win_uia_session()
        if not uia.value:
            return []
        cur = ctypes.c_void_p()
        pt = wintypes.POINT(int(round(gx)), int(round(gy)))
        if (
            _vcall(uia, 7, ctypes.c_long, wintypes.POINT, ctypes.POINTER(ctypes.c_void_p))(uia, pt, ctypes.byref(cur))
            < 0
        ):
            return []
        if not cur.value:
            return []
        held.append(cur)
        chain = [_win_uia_describe(cur, oleaut32)]
        if (
            depth > 0
            and _vcall(uia, 14, ctypes.c_long, ctypes.POINTER(ctypes.c_void_p))(uia, ctypes.byref(walker)) >= 0
        ):
            for _ in range(depth):
                if not walker.value:
                    break
                parent = ctypes.c_void_p()
                if (
                    _vcall(walker, 3, ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p))(
                        walker, cur, ctypes.byref(parent)
                    )
                    < 0
                    or not parent.value
                ):
                    break
                held.append(parent)
                desc = _win_uia_describe(parent, oleaut32)
                chain.append(desc)
                if desc.role == "window":
                    break
                cur = parent
        return chain
    except Exception:
        return []
    finally:
        for obj in held:
            _release_com(obj)
        _release_com(walker)
        _release_com(uia)
        if ole32_raw is not None and hr in (0, 1):
            try:
                ole32_raw.CoUninitialize()
            except Exception:
                pass


def _win_press(element: AXElement) -> bool:
    if element.w <= 0 or element.h <= 0:
        return False
    from ctypes import wintypes

    ensure_dpi_aware()
    ole32_raw = None
    hr = -1
    uia = ctypes.c_void_p()
    el = ctypes.c_void_p()
    pat = ctypes.c_void_p()
    try:
        ole32_raw, _, hr, uia = _win_uia_session()
        if not uia.value:
            return False
        pt = wintypes.POINT(int(round(element.x + element.w / 2)), int(round(element.y + element.h / 2)))
        if (
            _vcall(uia, 7, ctypes.c_long, wintypes.POINT, ctypes.POINTER(ctypes.c_void_p))(uia, pt, ctypes.byref(el))
            < 0
        ):
            return False
        if not el.value:
            return False
        if (
            _vcall(el, 16, ctypes.c_long, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p))(
                el, _UIA_INVOKE_PATTERN_ID, ctypes.byref(pat)
            )
            < 0
            or not pat.value
        ):
            return False
        return _vcall(pat, 3, ctypes.c_long)(pat) >= 0
    except Exception:
        return False
    finally:
        _release_com(pat)
        _release_com(el)
        _release_com(uia)
        if ole32_raw is not None and hr in (0, 1):
            try:
                ole32_raw.CoUninitialize()
            except Exception:
                pass


def element_chain(gx: float, gy: float, depth: int = 4) -> list[AXElement]:
    """The element at a global point plus up to `depth` ancestors."""
    if sys.platform == "win32":
        return _win_element_chain(gx, gy, depth)
    try:
        import ApplicationServices as AS
    except Exception:
        return []
    try:
        system = AS.AXUIElementCreateSystemWide()
        err, elem = AS.AXUIElementCopyElementAtPosition(system, gx, gy, None)
    except Exception:
        return []
    if err != 0 or elem is None:
        return []
    chain = [_describe(AS, elem)]
    cur = elem
    for _ in range(depth):
        cur = _attr(AS, cur, "AXParent")
        if cur is None:
            break
        d = _describe(AS, cur)
        if d.role in {"AXApplication"}:
            break
        chain.append(d)
    return chain


def press(element: AXElement) -> bool:
    """AXPress / UIA Invoke the element (live mode only). True on success."""
    if sys.platform == "win32":
        return _win_press(element)
    try:
        import ApplicationServices as AS

        return AS.AXUIElementPerformAction(element.ref, "AXPress") == 0
    except Exception:
        return False


def is_trusted() -> bool:
    if sys.platform == "win32":
        return True
    try:
        import ApplicationServices as AS

        return bool(AS.AXIsProcessTrusted())
    except Exception:
        return False
