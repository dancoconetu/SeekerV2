"""
SeekerV2 Python Wrapper
=======================
Thin ctypes wrapper around the namescreen_db C API DLL.

Usage — search:

    import namescreen
    ns = namescreen.Database("names_db_50k")

    rec = ns.exact("stevette mctigue")
    for r in ns.fuzzy("stevette", alpha=0.5):
        print(r["score"], r["record"]["name"])
    for r in ns.contains("mcti"):
        print(r["name"])
    ns.close()

Usage — build from scratch:

    ns = namescreen.create("my_db")
    ns.add_batch([
        ("john smith", {"type": "PEP"}),
        ("jane doe", None),
    ])
    ns.save()
    ns.close()
"""

import ctypes
import json
import os
import random
from typing import Any, Optional, Sequence, Tuple

_DLL_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "target", "release")
_DLL_PATH = os.path.join(_DLL_DIR, "namescreen_db.dll")


class _Lib:
    _instance: Optional[ctypes.CDLL] = None

    @classmethod
    def get(cls) -> ctypes.CDLL:
        if cls._instance is None:
            lib = ctypes.CDLL(_DLL_PATH)

            # ── C API signatures ──────────────────────────────────────
            # open / close / create / save
            for fn_name in ("ns_open", "ns_create", "ns_save"):
                fn = getattr(lib, fn_name)
                fn.argtypes = [ctypes.c_char_p] if fn_name != "ns_save" else []
                fn.restype = ctypes.c_int

            lib.ns_close.argtypes = []
            lib.ns_close.restype = None

            # ns_add_batch(json) -> i32
            lib.ns_add_batch.argtypes = [ctypes.c_char_p]
            lib.ns_add_batch.restype = ctypes.c_int

            # ns_num_entries() -> u32
            lib.ns_num_entries.argtypes = []
            lib.ns_num_entries.restype = ctypes.c_uint32

            # ns_search_*(...) -> *mut c_char (returned string must be freed)
            for fn_name in ("ns_search_exact", "ns_search_fuzzy", "ns_search_contains",
                            "ns_search_in_text", "ns_search_fuzzy_in_text"):
                fn = getattr(lib, fn_name)
                fn.restype = ctypes.c_void_p

            lib.ns_search_exact.argtypes = [ctypes.c_char_p]
            lib.ns_search_contains.argtypes = [ctypes.c_char_p]
            lib.ns_search_in_text.argtypes = [ctypes.c_char_p]
            lib.ns_search_fuzzy.argtypes = [ctypes.c_char_p, ctypes.c_double, ctypes.c_char_p]
            lib.ns_search_fuzzy_in_text.argtypes = [ctypes.c_char_p, ctypes.c_double, ctypes.c_char_p]

            # ns_free_string(*mut c_char)
            lib.ns_free_string.argtypes = [ctypes.c_void_p]
            lib.ns_free_string.restype = None

            cls._instance = lib
        return cls._instance


def _call(fn_name: str, *args) -> Any:
    lib = _Lib.get()
    fn = getattr(lib, fn_name)
    ptr = fn(*args)
    if not ptr:
        return None
    try:
        raw = ctypes.cast(ptr, ctypes.c_char_p).value
        if raw is None:
            return None
        return json.loads(raw.decode("utf-8"))
    finally:
        lib.ns_free_string(ptr)


def _download(url: str, path: str) -> None:
    """Download a file if it doesn't already exist."""
    if os.path.exists(path):
        return
    import urllib.request
    print(f"Downloading {url} ...")
    urllib.request.urlretrieve(url, path)
    size_mb = os.path.getsize(path) / 1_000_000
    print(f"Saved {path} ({size_mb:.1f} MB)")


def create(path: str) -> "Database":
    """Create a new (empty) database at *path*.

    Returns a :class:`Database` ready for :meth:`Database.add_batch` and
    :meth:`Database.save`.
    """
    rc = _Lib.get().ns_create(path.encode("utf-8"))
    if rc != 0:
        raise RuntimeError(f"Failed to create database: {path}")
    return Database._from_handle(path)


class Database:
    """SeekerV2 name screening database."""

    def __init__(self, path: str):
        self.path = path
        rc = _Lib.get().ns_open(path.encode("utf-8"))
        if rc != 0:
            raise RuntimeError(f"Failed to open database: {path}")

    @classmethod
    def _from_handle(cls, path: str) -> "Database":
        self = cls.__new__(cls)
        self.path = path
        return self

    # ── Build API ─────────────────────────────────────────────────────

    def add_batch(self, items: Sequence[Tuple[str, Optional[dict]]]) -> int:
        """Add multiple entries at once.

        Args:
            items: Sequence of ``(name, metadata_or_None)`` pairs.

        Returns:
            Number of entries added.
        """
        payload = json.dumps(
            [[name, meta] for name, meta in items],
            ensure_ascii=False,
        ).encode("utf-8")
        n = _Lib.get().ns_add_batch(payload)
        if n < 0:
            raise RuntimeError("ns_add_batch failed")
        return n

    def save(self) -> None:
        """Persist all in-memory entries to disk."""
        if _Lib.get().ns_save() != 0:
            raise RuntimeError("ns_save failed")

    @property
    def num_entries(self) -> int:
        """Number of entries currently in the database."""
        return _Lib.get().ns_num_entries()

    # ── Search API ────────────────────────────────────────────────────

    def exact(self, name: str) -> Optional[dict]:
        result = _call("ns_search_exact", name.encode("utf-8"))
        if result is None or result == "null":
            return None
        return result

    def fuzzy(self, query: str, alpha: float = 0.7, measure: str = "cosine") -> list:
        result = _call("ns_search_fuzzy", query.encode("utf-8"), alpha, measure.encode("utf-8"))
        if isinstance(result, dict) and "error" in result:
            raise RuntimeError(result["error"])
        return result if isinstance(result, list) else []

    def contains(self, substring: str) -> list:
        result = _call("ns_search_contains", substring.encode("utf-8"))
        if isinstance(result, dict) and "error" in result:
            raise RuntimeError(result["error"])
        return result if isinstance(result, list) else []

    def in_text(self, text: str) -> list:
        result = _call("ns_search_in_text", text.encode("utf-8"))
        if isinstance(result, dict) and "error" in result:
            raise RuntimeError(result["error"])
        return result if isinstance(result, list) else []

    def fuzzy_in_text(self, text: str, alpha: float = 0.7, measure: str = "cosine") -> list:
        result = _call("ns_search_fuzzy_in_text", text.encode("utf-8"), alpha, measure.encode("utf-8"))
        if isinstance(result, dict) and "error" in result:
            raise RuntimeError(result["error"])
        return result if isinstance(result, list) else []

    def close(self) -> None:
        _Lib.get().ns_close()


# ── High-level init: download names + build DB ─────────────────────────

FIRST_NAMES_URL = "https://raw.githubusercontent.com/Debdut/names.io/master/first_names.all.txt"
LAST_NAMES_URL = "https://raw.githubusercontent.com/Debdut/names.io/master/last_names.all.txt"


def init_db(
    output_dir: str,
    total: int = 100_000,
    first_names_path: Optional[str] = None,
    last_names_path: Optional[str] = None,
) -> Database:
    """Download name lists (if needed) and build a database.

    Args:
        output_dir: Directory for the database (must not exist yet).
        total: Number of first+last name combinations to generate.
        first_names_path: Path to first names file (auto-downloaded to TEMP if omitted).
        last_names_path: Path to last names file (auto-downloaded to TEMP if omitted).

    Returns:
        An opened :class:`Database` ready for searching.
    """
    import tempfile

    temp = tempfile.gettempdir()
    first_path = first_names_path or os.path.join(temp, "first_names.all.txt")
    last_path = last_names_path or os.path.join(temp, "last_names.all.txt")

    _download(FIRST_NAMES_URL, first_path)
    _download(LAST_NAMES_URL, last_path)

    with open(first_path, "r", encoding="utf-8") as f:
        first_names = [line.strip() for line in f if line.strip()]
    with open(last_path, "r", encoding="utf-8") as f:
        last_names = [line.strip() for line in f if line.strip()]

    print(f"Read {len(first_names)} first names, {len(last_names)} last names")

    # Remove existing output directory
    import shutil
    if os.path.exists(output_dir):
        shutil.rmtree(output_dir)

    ns = create(output_dir)
    batch: list = []
    rng = random.Random(42)
    seen: set = set()

    while len(seen) < total:
        fi = rng.randrange(len(first_names))
        li = rng.randrange(len(last_names))
        if (fi, li) in seen:
            continue
        seen.add((fi, li))
        batch.append((f"{first_names[fi]} {last_names[li]}", {
            "first": first_names[fi],
            "last": last_names[li],
            "type": "full",
        }))
        if len(batch) >= 10_000:
            ns.add_batch(batch)
            batch.clear()
            if len(seen) % 50_000 == 0:
                print(f"  ... {len(seen)} entries")

    if batch:
        ns.add_batch(batch)

    print(f"Added {len(seen)} entries, saving...")
    ns.save()
    print(f"Done. {ns.num_entries} entries in {output_dir}")
    return ns
