"""Local, data-only rehearsal on a private directory of three redacted trees.

Only the caller can supply the trusted, read-only probe. Never load a probe,
instructions or configuration from a tree. No source is imported or rendered.
Screening is a second line of defense. The owner must redact before staging and
keep exclusive access during the run. Only digests and fixed labels may leave.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile
import unicodedata


_VERSIONS = ("base", "parent", "joint")
_STEPS = (
    ("open_base", "base"), ("reopen_base", "base"),
    ("switch_parent", "parent"), ("reopen_parent", "parent"),
    ("switch_joint", "joint"), ("reopen_joint", "joint"),
    ("rollback_parent", "parent"), ("rollback_base", "base"),
    ("restore_joint", "joint"), ("reopen_restored", "joint"),
)
_SHA = re.compile(r"[0-9a-f]{64}")
_DATA = {".json", ".jsonl", ".txt", ".csv", ".tsv", ".py", ".md", ".html",
         ".css", ".js", ".mjs", ".ts", ".jsx", ".tsx"}
_BANNED = re.compile(
    r"(?:^|[._ -])(?:agents?|claude|codex|gemini|skill|instructions?|prompts?|"
    r"policy|policies|rules?|settings?|config(?:uration)?|hooks?|mcp|env|"
    r"credentials?|secrets?|passwords?|tokens?|auth|api[_-]?keys?|id_rsa|"
    r"commands?|cmd|powershell|shell|bat|exe|com|ps1|vbs|lnk)(?:[._ -]|$)", re.I)
_SENSITIVE = re.compile(
    r"""(?ix)
    -----BEGIN[ A-Z0-9]*PRIVATE[ ]KEY----- |
    \b(?:bearer|basic)[ \t]+[a-z0-9_./+=-]{6,} |
    \b(?:sk-|gh[pousr]_|github_pat_|AIza|AKIA|xox[baprs]-)[a-z0-9_-]{12,} |
    \b(?:pass(?:word|wd|phrase)|api[_-]?key|private[_-]?key|authorization|
       (?:access|refresh|auth|session|id|client|api)[_-]?(?:token|secret|key)|
       token|secret|cookie|system[_-]?prompt|developer[_-]?instructions?)
       ["']?\s*[:=] |
    ://[^\s/@:]+:[^\s/@]+@ |
    ignore[ ]+(?:all[ ]+)?(?:previous|prior)[ ]+instructions |
    忽略(?:所有)?(?:之前|上文|以上)(?:的)?指令 |
    (?:^|\n)[ \t]*(?:/(?:resume|clear|init|compact|permissions)\b|::set-env\b) |
    \bpowershell(?:\.exe)?\s+-(?:e|enc|encodedcommand)\b
    """)
_MiB = 1024 * 1024


def _require(condition):
    if not condition:
        raise ValueError("unsafe or inconsistent copy")


def _plain(info, directory):
    _require(not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)
    if directory:
        _require(stat.S_ISDIR(info.st_mode))
    else:
        _require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1)


def _local(folder):
    path = Path(folder)
    _require(".." not in path.parts and not str(path).startswith(("//", "\\\\")))
    _require(not path.drive or path.is_absolute())
    path = path.absolute()
    _require(not path.drive.startswith("\\\\"))
    for item in (*reversed(path.parents), path):
        _require(":" not in item.name and "\\" not in item.name and item.name == item.name.rstrip(" ."))
        _plain(item.lstat(), True)
    return path


def _name(name):
    n = unicodedata.normalize("NFKC", name).casefold()
    _require(n and not n.startswith((".", " ", "-")) and n == n.rstrip(" ."))
    _require(not any(c in '<>:"/\\|?*' or unicodedata.category(c).startswith("C") for c in n))
    _require(not re.match(r"^(?:con|aux|nul|prn|com\d|lpt\d|conin\$|conout\$) *(?:\.|$)", n))
    _require(not _BANNED.search(n))
    return n


def _screen(raw, suffix):
    text = raw.decode("utf-8-sig")
    _require("\x00" not in text and not _SENSITIVE.search(text))
    # Also screen decoded JSON keys and values, including escaped Unicode keys.
    if suffix in {".json", ".jsonl"}:
        for line in ([text] if suffix == ".json" else text.splitlines()):
            decoded = json.dumps(json.loads(line, object_pairs_hook=_unique), ensure_ascii=False)
            _require(not _SENSITIVE.search(decoded))


def _unique(pairs):
    result = dict(pairs)
    _require(len(result) == len(pairs))
    return result


def _scan(folder, copy_to=None, *, screen=True):
    """Hash framed directory and file records in sorted relative-name order."""
    h = hashlib.sha256(b"op-copy-v1\0")
    count = total = files = 0

    def visit(source, target, depth):
        nonlocal count, total, files
        _require(depth <= 24)
        directory = source.lstat()
        _plain(directory, True)
        _require(not getattr(directory, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_HIDDEN)
        if target is not None:
            target.mkdir()
        names = set()
        for entry in sorted(source.iterdir(), key=lambda p: p.name):
            count += 1
            _require(count <= 20_000)
            key = _name(entry.name)
            _require(key not in names)
            names.add(key)
            info = entry.lstat()
            _require(not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_HIDDEN)
            is_dir = stat.S_ISDIR(info.st_mode)
            _plain(info, is_dir)
            rel = entry.relative_to(folder).as_posix().encode("utf-8")
            h.update((b"D" if is_dir else b"F") + len(rel).to_bytes(4) + rel)
            out = target / entry.name if target is not None else None
            if is_dir:
                visit(entry, out, depth + 1)
                continue
            files += 1
            total += info.st_size
            suffix = entry.suffix.lower()
            _require(suffix in _DATA and info.st_size <= 32 * _MiB and total <= 256 * _MiB)
            with entry.open("rb") as stream:
                opened = os.fstat(stream.fileno())
                _plain(opened, False)
                _require(os.path.samestat(info, opened))
                raw = stream.read(info.st_size + 1)
            after = entry.lstat()
            _plain(after, False)
            _require(os.path.samestat(info, after) and info.st_mtime_ns == after.st_mtime_ns
                     and len(raw) == info.st_size == after.st_size)
            if screen:
                _screen(raw, suffix)
            h.update(hashlib.sha256(raw).digest())
            if out is not None:
                with out.open("xb") as stream:
                    _require(stream.write(raw) == len(raw))

    visit(folder, copy_to, 0)
    _require(files > 0 and total > 0)
    return h.hexdigest()


def digest(folder):
    """Return the directory pin. Fail closed without exposing any file names."""
    try:
        return _scan(_local(folder))
    except Exception:
        raise ValueError("invalid data tree") from None


def _matches(folder, names):
    _plain(folder.lstat(), True)
    _require({p.name for p in folder.iterdir()} == set(names))


def _same(folder, original):
    now = folder.lstat()
    _plain(now, True)
    _require(os.path.samestat(now, original))


def _check_sources(root, pins, extra=()):
    _matches(root, (*_VERSIONS, *extra))
    for version in _VERSIONS:
        _require(_scan(root / version, screen=False) == pins[version])


def exercise(root, pins, probe=None):
    """Rehearse a candidate, two rollbacks and restoration at one active path.

    A trusted probe(path, phase) returns exactly ok=True and a SHA-256 of the
    observed behavior, including the identity of the actually loaded version.
    Each pin must have a distinct, stable observation.
    Absent a probe the rehearsal yields structural evidence only. No outcome
    grants authority. Never send the supplied trees or probe output onward.
    """
    result = dict(ok=False, functional=False, structural=False, restored=False,
                  closed=False, adjacent=False, distinct_versions=0,
                  phases=[], authority=False)
    step = "inputs"
    work = owner = None
    try:
        _require(type(pins) is dict and set(pins) == set(_VERSIONS))
        pins = pins.copy()
        _require(all(type(p) is str and _SHA.fullmatch(p) for p in pins.values()))
        _require(pins["base"] != pins["joint"] and (probe is None or callable(probe)))
        root = _local(root)
        initial = root.lstat()
        _matches(root, _VERSIONS)
        step = "staging"
        work = Path(tempfile.mkdtemp(prefix="op-copy-", dir=root))
        owner = work.lstat()
        for version in _VERSIONS:
            _require(_scan(root / version, work / version) == pins[version])
        result["distinct_versions"] = len(set(pins.values()))
        active = work / "active"
        current = None
        seen = {}
        for step, version in _STEPS:
            _same(root, initial)
            _same(work, owner)
            if current != version:
                if current is not None:
                    active.rename(work / current)
                (work / version).rename(active)
                current = version
            pin = pins[version]
            _require(_scan(active, screen=False) == pin)
            record = dict(phase=step, version=version, sha256=pin)
            if probe is not None:
                reply = probe(active, step)
                _require(type(reply) is dict and set(reply) == {"ok", "sha256"})
                observed = reply["sha256"]
                _require(reply["ok"] is True and type(observed) is str and _SHA.fullmatch(observed))
                _require(observed not in pins.values() and seen.setdefault(pin, observed) == observed)
                _require(len(set(seen.values())) == len(seen))
                record["observed"] = observed
            # Reopen from disk, including the parked counterparts. No writable
            # aliases with the source trees or retained probe artifacts allowed.
            _same(root, initial)
            _same(work, owner)
            _matches(work, {"active"} | (set(_VERSIONS) - {version}))
            for other in _VERSIONS:
                path = active if other == version else work / other
                _require(_scan(path, screen=False) == pins[other])
            result["phases"].append(record)
        step = "adjacent"
        _check_sources(root, pins, [work.name])
        result.update(restored=True, adjacent=True, structural=True)
    except Exception:
        result["error"] = step
    finally:
        if owner is not None:
            try:
                _same(root, initial)
                _same(work, owner)
                shutil.rmtree(work)
                _check_sources(root, pins)
                result["closed"] = True
            except Exception:
                result.setdefault("error", "closure")
                result.update(adjacent=False, structural=False)
    if result["structural"] and result["closed"]:
        if probe is None:
            result["error"] = "missing_probe"
        else:
            result.update(ok=True, functional=True)
    return result
