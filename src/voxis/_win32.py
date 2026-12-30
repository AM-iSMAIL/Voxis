"""Small Win32 helpers shared by the Windows-only backends.

ctypes only: no new dependency, and nothing here is imported on other platforms
except for the shared tag constant (which is plain data).
"""

from __future__ import annotations

import ctypes
import functools
import sys
from pathlib import Path

# Marks our own injected events in dwExtraInfo so the input hook can tell
# agent input from real user input, like Quartz's kCGEventSourceUserData tag.
OUR_TAG = 0x05C7D1FE

_DPI_AWARE = False


def ensure_dpi_aware() -> None:
    """Put the process in per-monitor DPI-aware mode (once).

    Display rects, cursor positions and mouse injection then all share the
    same physical virtual-screen pixel space instead of being virtualized by
    Windows at non-100% scaling.
    """
    global _DPI_AWARE
    if _DPI_AWARE or sys.platform != "win32":
        return
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    # Windows 10 1703+ supports per-monitor awareness v2.
    set_context = getattr(user32, "SetProcessDpiAwarenessContext", None)
    if set_context and set_context(ctypes.c_void_p(-4)):
        _DPI_AWARE = True
        return

    # Earlier builds support v1. If the host already set a DPI mode, Windows
    # rejects changes. Verify that the current mode still gives physical pixels.
    shcore = ctypes.WinDLL("shcore", use_last_error=True)
    per_monitor = 2
    if shcore.SetProcessDpiAwareness(per_monitor) != 0:
        current = ctypes.c_int()
        if shcore.GetProcessDpiAwareness(None, ctypes.byref(current)) != 0 or current.value != per_monitor:
            raise RuntimeError("Per-monitor DPI awareness unavailable. Run Voxis in a fresh Python process.")
    _DPI_AWARE = True


_TRUSTED_WINDOWS_SIDS = frozenset(
    {
        "S-1-5-18",  # NT AUTHORITY\SYSTEM
        "S-1-5-32-544",  # BUILTIN\Administrators
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",  # TrustedInstaller
    }
)
_WRITE_MASK = (
    0x40000000  # GENERIC_WRITE
    | 0x10000000  # GENERIC_ALL
    | 0x00010000  # DELETE
    | 0x00040000  # WRITE_DAC
    | 0x00080000  # WRITE_OWNER
    | 0x00000002  # FILE_WRITE_DATA
    | 0x00000004  # FILE_APPEND_DATA
    | 0x00000010  # FILE_WRITE_EA
    | 0x00000040  # FILE_DELETE_CHILD
    | 0x00000100  # FILE_WRITE_ATTRIBUTES
)
_READ_MASK = (
    0x80000000  # GENERIC_READ
    | 0x10000000  # GENERIC_ALL
    | 0x00000001  # FILE_READ_DATA
    | 0x00000008  # FILE_READ_EA
    | 0x00000080  # FILE_READ_ATTRIBUTES
)


@functools.lru_cache(maxsize=1)
def _win32_security():
    from ctypes import wintypes

    adv = ctypes.WinDLL("advapi32", use_last_error=True)
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    adv.ConvertSidToStringSidW.argtypes = [ctypes.c_void_p, ctypes.POINTER(wintypes.LPWSTR)]
    adv.ConvertSidToStringSidW.restype = wintypes.BOOL
    adv.ConvertStringSidToSidW.argtypes = [wintypes.LPCWSTR, ctypes.POINTER(ctypes.c_void_p)]
    adv.ConvertStringSidToSidW.restype = wintypes.BOOL
    adv.GetNamedSecurityInfoW.argtypes = [
        wintypes.LPCWSTR,
        ctypes.c_int,
        wintypes.DWORD,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
    ]
    adv.GetNamedSecurityInfoW.restype = wintypes.DWORD
    adv.SetNamedSecurityInfoW.argtypes = [
        wintypes.LPCWSTR,
        ctypes.c_int,
        wintypes.DWORD,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ]
    adv.SetNamedSecurityInfoW.restype = wintypes.DWORD
    adv.GetAclInformation.argtypes = [ctypes.c_void_p, ctypes.c_void_p, wintypes.DWORD, ctypes.c_int]
    adv.GetAclInformation.restype = wintypes.BOOL
    adv.GetAce.argtypes = [ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(ctypes.c_void_p)]
    adv.GetAce.restype = wintypes.BOOL
    adv.GetTokenInformation.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    adv.GetTokenInformation.restype = wintypes.BOOL
    k32.LocalFree.argtypes = [ctypes.c_void_p]
    k32.LocalFree.restype = ctypes.c_void_p
    k32.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
    k32.OpenProcessToken.restype = wintypes.BOOL
    k32.CloseHandle.argtypes = [wintypes.HANDLE]
    k32.CloseHandle.restype = wintypes.BOOL
    k32.GetCurrentProcess.argtypes = []
    k32.GetCurrentProcess.restype = wintypes.HANDLE
    return adv, k32


def _sid_to_str(adv, k32, sid_ptr: int | ctypes.c_void_p) -> str | None:
    from ctypes import wintypes

    if not sid_ptr:
        return None
    out = wintypes.LPWSTR()
    if not adv.ConvertSidToStringSidW(sid_ptr, ctypes.byref(out)):
        return None
    try:
        return out.value
    finally:
        k32.LocalFree(out)


@functools.lru_cache(maxsize=1)
def current_user_sid() -> str | None:
    """Return the current Windows user's string SID, or None off Windows."""
    if sys.platform != "win32":
        return None
    from ctypes import wintypes

    adv, k32 = _win32_security()
    tok = wintypes.HANDLE()
    if not k32.OpenProcessToken(k32.GetCurrentProcess(), 0x0008, ctypes.byref(tok)):
        return None
    try:
        size = wintypes.DWORD(0)
        adv.GetTokenInformation(tok, 1, None, 0, ctypes.byref(size))
        if not size.value:
            return None
        buf = (ctypes.c_ubyte * size.value)()
        if not adv.GetTokenInformation(tok, 1, buf, size, ctypes.byref(size)):
            return None
        user_ptr = ctypes.cast(buf, ctypes.POINTER(ctypes.c_void_p))[0]
        return _sid_to_str(adv, k32, user_ptr)
    finally:
        k32.CloseHandle(tok)


def acl_access(path: Path) -> tuple[bool, bool, bool]:
    """Return (owner_ok, others_read, others_write) from the NTFS security descriptor.

    Fails closed ((False, True, True)) if the security descriptor or DACL
    cannot be read or uses an unrecognized grant ACE.
    """
    if sys.platform != "win32":
        return False, True, True
    from ctypes import wintypes

    class ACL_SIZE_INFO(ctypes.Structure):
        _fields_ = [("AceCount", wintypes.DWORD), ("AclBytesInUse", wintypes.DWORD), ("AclBytesFree", wintypes.DWORD)]

    class ACE_HEADER(ctypes.Structure):
        _fields_ = [("AceType", ctypes.c_ubyte), ("AceFlags", ctypes.c_ubyte), ("AceSize", ctypes.c_ushort)]

    class ACCESS_ACE(ctypes.Structure):
        _fields_ = [("Header", ACE_HEADER), ("Mask", wintypes.DWORD), ("SidStart", wintypes.DWORD)]

    user_sid = current_user_sid()
    if not user_sid:
        return False, True, True
    trusted = _TRUSTED_WINDOWS_SIDS | {user_sid}
    adv, k32 = _win32_security()
    sd = ctypes.c_void_p()
    owner = ctypes.c_void_p()
    dacl = ctypes.c_void_p()
    # OWNER_SECURITY_INFORMATION (1) | DACL_SECURITY_INFORMATION (4) = 5
    rc = adv.GetNamedSecurityInfoW(
        str(path), 1, 5, ctypes.byref(owner), None, ctypes.byref(dacl), None, ctypes.byref(sd)
    )
    if rc != 0 or not sd.value:
        return False, True, True
    try:
        owner_sid = _sid_to_str(adv, k32, owner)
        owner_ok = owner_sid in trusted
        if not dacl.value:
            return owner_ok, True, True  # NULL DACL grants Everyone full access
        info = ACL_SIZE_INFO()
        if not adv.GetAclInformation(dacl, ctypes.byref(info), ctypes.sizeof(info), 2):
            return owner_ok, True, True
        others_read = False
        others_write = False
        for i in range(info.AceCount):
            ace_p = ctypes.c_void_p()
            if not adv.GetAce(dacl, i, ctypes.byref(ace_p)) or not ace_p.value:
                return owner_ok, True, True
            hdr = ACE_HEADER.from_address(ace_p.value)
            if hdr.AceFlags & 0x08:  # INHERIT_ONLY_ACE does not govern this object
                continue
            if hdr.AceType == 0:  # ACCESS_ALLOWED_ACE_TYPE
                ace = ACCESS_ACE.from_address(ace_p.value)
                sid = _sid_to_str(adv, k32, ace_p.value + 8)
                mask = ace.Mask
            elif hdr.AceType == 5:  # ACCESS_ALLOWED_OBJECT_ACE_TYPE
                ace = ACCESS_ACE.from_address(ace_p.value)
                obj_flags = ctypes.c_uint32.from_address(ace_p.value + 8).value
                offset = 12 + (16 if obj_flags & 1 else 0) + (16 if obj_flags & 2 else 0)
                sid = _sid_to_str(adv, k32, ace_p.value + offset)
                mask = ace.Mask
            elif hdr.AceType in (1, 6, 2):  # deny / audit ACEs never grant access
                continue
            else:
                return owner_ok, True, True
            if sid is None:
                return owner_ok, True, True
            if sid not in trusted and not (owner_ok and sid == "S-1-3-4"):
                if mask & _WRITE_MASK:
                    others_write = True
                if mask & _READ_MASK:
                    others_read = True
        return owner_ok, others_read, others_write
    finally:
        k32.LocalFree(sd)


def set_private_acl(path: Path) -> bool:
    """Protect `path` with an explicit DACL granting only this user, SYSTEM, and Administrators."""
    if sys.platform != "win32":
        return True
    from ctypes import wintypes

    class TRUSTEE_W(ctypes.Structure):
        _fields_ = [
            ("pMultipleTrustee", ctypes.c_void_p),
            ("MultipleTrusteeOperation", ctypes.c_int),
            ("TrusteeForm", ctypes.c_int),
            ("TrusteeType", ctypes.c_int),
            ("ptstrName", ctypes.c_void_p),
        ]

    class EXPLICIT_ACCESS_W(ctypes.Structure):
        _fields_ = [
            ("grfAccessPermissions", wintypes.DWORD),
            ("grfAccessMode", ctypes.c_int),
            ("grfInheritance", wintypes.DWORD),
            ("Trustee", TRUSTEE_W),
        ]

    user_sid = current_user_sid()
    if not user_sid:
        return False
    adv, k32 = _win32_security()
    adv.SetEntriesInAclW.argtypes = [
        wintypes.ULONG,
        ctypes.POINTER(EXPLICIT_ACCESS_W),
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    adv.SetEntriesInAclW.restype = wintypes.DWORD
    sids = [user_sid, "S-1-5-18", "S-1-5-32-544"]
    ptrs: list[ctypes.c_void_p] = []
    new_dacl = ctypes.c_void_p()
    try:
        inherit = 3 if path.is_dir() else 0  # OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        ea = (EXPLICIT_ACCESS_W * len(sids))()
        for idx, sid_s in enumerate(sids):
            sp = ctypes.c_void_p()
            if not adv.ConvertStringSidToSidW(sid_s, ctypes.byref(sp)):
                return False
            ptrs.append(sp)
            ea[idx].grfAccessPermissions = 0x1F01FF  # FILE_ALL_ACCESS
            ea[idx].grfAccessMode = 2  # SET_ACCESS
            ea[idx].grfInheritance = inherit
            ea[idx].Trustee.TrusteeForm = 0  # TRUSTEE_IS_SID
            ea[idx].Trustee.TrusteeType = 5
            ea[idx].Trustee.ptstrName = sp.value
        if adv.SetEntriesInAclW(len(sids), ea, None, ctypes.byref(new_dacl)) != 0:
            return False
        # DACL_SECURITY_INFORMATION (4) | PROTECTED_DACL_SECURITY_INFORMATION (0x80000000)
        rc = adv.SetNamedSecurityInfoW(str(path), 1, 0x80000004, None, None, new_dacl, None)
        return rc == 0
    finally:
        if new_dacl.value:
            k32.LocalFree(new_dacl)
        for sp in ptrs:
            k32.LocalFree(sp)
