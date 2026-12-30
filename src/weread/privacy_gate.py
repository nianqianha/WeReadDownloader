# -*- coding: utf-8 -*-
"""Privacy gate: refuse to push if anything sensitive is about to go public.

WHY THIS EXISTS
    The repository is PUBLIC. Once pushed, a leaked credential is compromised
    the moment a crawler sees it -- rotating it is the only remedy. This script
    is therefore a gate, not a lint: a non-zero exit blocks the push.

WHAT IT CHECKS
    1. hard-coded credentials in any source that would be published
    2. the known credential files (weread-live-settings.lua, session-cookies.json)
    3. untracked artwork / images that are third-party (the icon sources)
    4. an oversized blob (a 2 GB build tree accidentally force-added)
    5. that .gitignore actually covers the credential files

Every run appends a line to privacy-gate.log next to this file, so there is a
dated record of what was checked and what the verdict was -- including the
commit that was about to be published.

Usage:
    python privacy_gate.py            # check the working tree + staged changes
    python privacy_gate.py --strict   # also fail on warnings
    python privacy_gate.py --include-untracked  # also check non-ignored new files
"""
import fnmatch
import hashlib
import os
import re
import stat
import sys
import json
import time
import subprocess

# This file lives in src/weread/, but the gate audits the whole repository, so the
# working directory is the repo root two levels up. git itself finds the repo
# from here; the disk checks and the .gitignore lookup need the explicit root.
HERE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
LOG = os.path.join(HERE, "privacy-gate.log")

# Files that must never be published, by exact name.
NEVER_PUBLISH = (
    "weread-live-settings.lua",
    "session-cookies.json",
    "credentials.json",
    ".env",
)


def _is_never_file(name: str, include_keys: bool = True) -> bool:
    low = name.lower()
    if low in {n.lower() for n in NEVER_PUBLISH} or low.startswith(".env"):
        return True
    if not include_keys:
        return False
    return (low in ("id_rsa", "id_dsa", "id_ecdsa", "id_ed25519")
            or low.endswith((".pem", ".key", ".p12", ".pfx")))

# Directory prefixes that must never be PUBLISHED.
#   MAY_EXIST_ON_DISK: our own material that legitimately sits in the repo
#     directory but must never be committed, so .gitignore has to name it.
#     Failing to ignore it is an error; its mere presence is not.
#   MUST_NOT_EXIST: nothing of ours belongs here at all; presence is an error.
MAY_EXIST_ON_DISK = ("packaging/assets/icon-sources/",)
MUST_NOT_EXIST = ()

# Extensions that carry third-party artwork or binaries we do not own.
ARTWORK = (".jpeg", ".jpg", ".png", ".gif", ".bmp", ".webp", ".tif", ".tiff")

# Artwork we produced ourselves, so tracking it is fine. design/ holds the UI
# reference captures; docs/screenshots/ holds captures of this program used in
# the README. Both are screenshots of software in this repo, not other people's
# images -- which is the only thing the artwork rule exists to stop. Note these
# are matched case-insensitively, and every capture must still be free of
# credentials and personal data before it is committed.
OURS_ARTWORK = ("design/", "docs/screenshots/", "src/rust-gui/assets/")

# Path fragments that mean "vendored, not ours" -- skipped for secret scanning
# because third-party code legitimately contains words like "token".
VENDORED_ROOTS = ("node_modules/", "_internal/", "packaging/_internal/")


def _is_vendored_path(norm: str) -> bool:
    # Only explicit third-party roots are skipped; first-party source folders
    # named build/debug/dist/release must still be scanned for secrets.
    return norm.startswith(VENDORED_ROOTS)

SCANNABLE = (".py", ".lua", ".html", ".css", ".js", ".iss", ".json",
             ".md", ".txt", ".cfg", ".toml", ".yaml", ".yml", ".rs")

PATTERNS = (
    ("wr_skey literal",   re.compile(r"wr_skey\s*[=:]\s*[\"'](?![\"'])[^\"']{8,}")),
    # JSON writes the key with quotes around it ("api_key": "..."), so the
     # key name may be quoted as well. Both forms are matched.
    ("api_key literal",   re.compile(r"[\"']?api_key[\"']?\s*[=:]\s*[\"'](?![\"'])[^\"']{8,}")),
    ("wrk- token",        re.compile(r"\bwrk-[A-Za-z0-9]{10,}")),
    ("GitHub token",      re.compile(r"\bgh[pous]_[A-Za-z0-9]{20,}")),
    ("AWS access key",    re.compile(r"\bAKIA[0-9A-Z]{12,}")),
    ("private key block", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("generic password",  re.compile(r"[\"']?password[\"']?\s*[=:]\s*[\"'](?![\"'])[^\"']{6,}", re.I)),
)

MAX_BLOB_BYTES = 20 * 1024 * 1024      # 20 MB: bigger means a build tree slipped in

# Only exact pre-reviewed fixture values (hashed) are downgraded to warnings.
# A real credential that merely starts with a common word is never whitelisted.
_TEST_STUB_HASHES = frozenset({
    "1954fc40de0cc9b10784be4ce6434f8f78b13fb7beed51a74d5fd9cf8367bfd6",
    "287fcb3c7ef74ca5aa599df1af9e4bc41f14d580569749f3690619ab07484f7c",
    "3533b02218d54a545a9ecfaa1e1e36fc5431639e6cfedc42a2ca1e8fcc1601b5",
    "59ee37e3258968878a913db81bd885b2cc77cc7d2b68e1865680f2ee9049ce49",
    "6854dcc2a31bef9e5fc6cb2a4e3428d749fb78551d691c8517c4d5b16cb54944",
    "6da90836594d149133c906b9cd143a46487dc74e859507ee06da7155ac75ab46",
    "800d61ef9ecc54ba434300f34111834269b235e251af6340bfaa7bae5e80484f",
    "97b602bb4840cecb417225ccafbd103607ffb446a9ec3dfb736befd68a1c5faf",
    "98761c76ccc2f4b2f8e1332038c907c228e36bd7ea690fdbc73c74c474f72702",
    "c3fa5b97d57d24f8be631abbf55ab85a9ce7b213fcb9c27cc3f34282689c5b81",
    "d0a78ada0838f9660ca54f31469a058aa79e01f2cf6ef85daeb165cd16188997",
    "d269eb854462cdc4347bd545a2421a57df4a94aaf58807de9bcbdd8716513bd0",
    "f3b0926518d80c443e8a174f714108d3ee9152bf0acfa522a483a0a9c8a2c064",
    "fe4fce8cad24bde5160f37359daddb5359358b5e89e4557ebdd368a918338714",
})


def _matched_value(matched: str) -> str:
    parts = re.split(r"[:=]", matched, maxsplit=1)
    raw = parts[1] if len(parts) > 1 else matched
    raw = raw.strip().lstrip("\"'")
    for quote in ("\"", "'"):
        if quote in raw:
            raw = raw.split(quote, 1)[0]
    return raw.strip()


def _is_test_stub(matched: str) -> bool:
    value = _matched_value(matched).strip()
    return hashlib.sha256(value.encode("utf-8")).hexdigest() in _TEST_STUB_HASHES


def git(*args):
    p = subprocess.run(["git"] + list(args), cwd=HERE, capture_output=True,
                       text=True, encoding="utf-8", errors="replace")
    return p.returncode, p.stdout, p.stderr


def git_paths(*args):
    # -z + core.quotepath=false keeps non-ASCII paths unquoted so filters do not skip them.
    p = subprocess.run(["git", "-c", "core.quotepath=false"] + list(args),
                       cwd=HERE, capture_output=True)
    if p.returncode != 0:
        return p.returncode, []
    return 0, [x.decode("utf-8", "surrogateescape")
               for x in p.stdout.split(b"\0") if x]


def git_show(spec: str):
    p = subprocess.run(["git", "show", spec], cwd=HERE, capture_output=True)
    return p.stdout if p.returncode == 0 else None


def git_size(spec: str):
    p = subprocess.run(["git", "cat-file", "-s", spec], cwd=HERE,
                       capture_output=True, text=True)
    if p.returncode != 0:
        return None
    try:
        return int(p.stdout.strip())
    except ValueError:
        return None


def git_blob(path: str):
    return git_show("HEAD:" + path) or git_show(":" + path)


def _display_safe(text: str) -> str:
    return "".join(ch if (ord(ch) >= 32 and ord(ch) != 127) else "?" for ch in str(text))


def _gitignore_covers(path: str, text: str) -> bool:
    """Use git's matcher when in a repo; fallback parser only outside git."""
    rc, _, _ = git("check-ignore", "-q", "--no-index", "--", path)
    if rc in (0, 1):
        return rc == 0
    ignored = False
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        negated = line.startswith("!")
        if negated:
            line = line[1:].strip()
        if not line:
            continue
        anchored = line.startswith("/")
        line = line.lstrip("/")
        dir_only = line.endswith("/")
        pat = line.rstrip("/")
        if not pat:
            continue
        if dir_only:
            hit = path == pat or path.startswith(pat + "/")
        elif anchored or "/" in pat:
            hit = fnmatch.fnmatchcase(path, pat)
        else:
            hit = any(fnmatch.fnmatchcase(part, pat) for part in path.split("/"))
        if hit:
            ignored = not negated
    return ignored


def _history_problems(problems, warnings):
    if not os.path.isdir(os.path.join(HERE, ".git")):
        return
    rc, out, _ = git("rev-list", "--objects", "--branches", "--tags",
                     "HEAD", "--not", "--remotes")
    if rc != 0:
        problems.append("HISTORY scan unavailable (git rev-list failed)")
        return
    seen = set()
    scanned_bytes = 0
    objects = 0
    for line in out.splitlines():
        parts = line.split(" ", 1)
        if len(parts) != 2:
            continue
        oid, path = parts
        if oid in seen:
            continue
        low = path.lower()
        base = os.path.basename(low)
        never = any(_is_never_file(part)
                    for part in path.replace("\\", "/").split("/"))
        scannable = (low.endswith(SCANNABLE) or low.endswith(".env")
                     or base == ".env") and not _is_vendored_path(low)
        if not (never or scannable):
            continue
        seen.add(oid)
        objects += 1
        if objects > 2000:
            problems.append("HISTORY scan truncated (>2000 objects)")
            break
        rc_s, size_s, _ = git("cat-file", "-s", oid)
        if rc_s != 0:
            problems.append("HISTORY scan failed to inspect object %s" % _display_safe(oid))
            continue
        try:
            size = int(size_s.strip() or 0)
        except ValueError:
            size = 0
        if size > MAX_BLOB_BYTES:
            problems.append("HISTORY OVERSIZE %s (%d bytes)" % (path, size))
            continue
        if scanned_bytes + size > 64 * 1024 * 1024:
            problems.append("HISTORY scan truncated (>64 MiB)")
            break
        p = subprocess.run(["git", "cat-file", "-p", oid], cwd=HERE,
                           capture_output=True)
        if p.returncode != 0:
            problems.append("HISTORY scan failed to read object %s" % _display_safe(oid))
            continue
        data = p.stdout
        scanned_bytes += len(data)
        if never:
            problems.append("HISTORY credential file: %s" % _display_safe(path))
        text = data.decode("utf-8", "replace")
        for label, rx in PATTERNS:
            for m in rx.finditer(text):
                if _is_test_stub(m.group(0)):
                    warnings.append("HISTORY STUB %s [%s]" % (_display_safe(path), label))
                else:
                    problems.append("HISTORY SECRET %s [%s]" % (_display_safe(path), label))


def log(verdict, problems, warnings, strict):
    """Append one dated line: what was checked, and what came of it.

    This is the audit trail the user asked for: every push attempt leaves a
    record with the timestamp, the verdict, the commit it was about to publish,
    and what was found. Warnings are counted, not listed, so one line stays
    one line.
    """
    try:
        head = git("rev-parse", "--short", "HEAD")[1].strip() or "(no commit)"
    except Exception:
        head = "(unknown)"
    stamp = time.strftime("%Y-%m-%d %H:%M:%S")
    if problems:
        # Never write matched credential fragments to the repository log file.
        categories = sorted({p.split(" ", 1)[0] for p in problems})
        detail = "%d problem(s): %s" % (len(problems), ", ".join(categories[:6]))
    else:
        detail = "clean"
    head = _display_safe(head)
    detail = _display_safe(detail)
    if os.path.lexists(LOG) and _is_link(os.lstat(LOG)):
        raise ValueError("refusing to write through a linked privacy log")
    with open(LOG, "a", encoding="utf-8") as fh:
        fh.write("%s  %-6s  %-7s  strict=%-5s  files=%-4s  warn=%-3s  %s\n"
                 % (stamp, verdict, head, strict, _file_count(),
                    len(warnings), detail[:380]))


_COUNT = [0]


def _file_count():
    return _COUNT[0]


def _is_link(info):
    return (stat.S_ISLNK(info.st_mode)
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _worktree_stat(path):
    """Git paths use slash separators. Reject links in every path component."""
    full = HERE
    for part in path.split("/"):
        if (part in ("", ".", "..") or os.path.splitdrive(part)[0]
                or (os.name == "nt" and "\\" in part)):
            raise ValueError("invalid repository path")
        full = os.path.join(full, part)
        info = os.lstat(full)
        if _is_link(info):
            raise ValueError("link or reparse point")
    return info


def _disk_payload(path, problems, *, required, size_only=False):
    try:
        info = _worktree_stat(path)
        if not stat.S_ISREG(info.st_mode):
            if required:
                problems.append("UNREADABLE %s (not a regular file)" % path)
            return None
        if info.st_size > MAX_BLOB_BYTES:
            problems.append("OVERSIZE %s (%d bytes)" % (path, info.st_size))
            return None
        if size_only:
            return None
        with open(os.path.join(HERE, path), "rb") as stream:
            data = stream.read(MAX_BLOB_BYTES + 1)
        if len(data) > MAX_BLOB_BYTES:
            problems.append("OVERSIZE %s (working tree)" % path)
            return None
        return data
    except FileNotFoundError:
        if not required:
            return None  # A tracked file may have been deleted locally.
    except ValueError:
        problems.append("UNSAFE path (link or reparse point): %s" % path)
        return None
    except OSError:
        pass
    problems.append("UNREADABLE %s (working tree)" % path)
    return None


def check(problems, strict=False, include_untracked=False):
    """Run every check; returns a list of human-readable problems."""
    # --- what is staged, plus what is already tracked ----------------------
    rc, tracked = git_paths("ls-files", "-z")
    tracked = [f for f in tracked if f.strip()]
    if include_untracked and rc:
        problems.append("UNAVAILABLE tracked file list")

    rc, staged = git_paths("diff", "--cached", "--name-only", "-z",
                           "--diff-filter=ACMR")
    staged = [f for f in staged if f.strip()]
    if include_untracked and rc:
        problems.append("UNAVAILABLE staged file list")
    untracked = set()
    if include_untracked:
        rc, others = git_paths("ls-files", "--others", "--exclude-standard", "-z")
        if rc:
            problems.append("UNAVAILABLE untracked file list")
        else:
            untracked = set(others).difference(tracked, staged)
    _COUNT[0] = len(tracked) + len(untracked)
    candidates = tracked + sorted(untracked)

    # 1. the never-publish list. Checked on DISK as well as in git: a file
    #    that .gitignore already excludes will not show up in git at all, so
    #    asking git alone would silently pass while the file sits there one
    #    `git add -f` away from being published.
    for name in NEVER_PUBLISH:
        if os.path.lexists(os.path.join(HERE, name)):
            problems.append("ON DISK (must not exist here): %s" % name)
    for f in candidates:
        if any(_is_never_file(part)
               for part in f.replace("\\", "/").split("/")):
            problems.append("%s credential file: %s" % ("UNTRACKED" if f in untracked else "TRACKED", f))
    for f in staged:
        if any(_is_never_file(part)
               for part in f.replace("\\", "/").split("/")):
            problems.append("STAGED credential file: %s" % f)
    # Also catch nested credential files sitting on disk (outside .git).
    for base, dirs, files in os.walk(HERE):
        for dirname in dirs[:]:
            directory = os.path.join(base, dirname)
            try:
                skip = dirname == ".git" or _is_link(os.lstat(directory))
                if not skip and include_untracked and dirname.lower() == ".dev":
                    relative = os.path.relpath(directory, HERE).replace(os.sep, "/")
                    skip = _gitignore_covers(relative + "/", "")
            except OSError:
                skip = True
            if skip:
                dirs.remove(dirname)
        for name in files:
            if _is_never_file(name, include_keys=False):
                full = os.path.join(base, name)
                rel = os.path.relpath(full, HERE).replace("\\", "/")
                if rel not in tracked and rel not in staged and rel not in untracked:
                    problems.append("ON DISK nested credential file: %s" % rel)
    for prefix in MUST_NOT_EXIST:
        full = os.path.join(HERE, prefix)
        if os.path.isdir(full):
            problems.append("ON DISK (must not exist here): %s/" % prefix)

    # 2. blocked paths: tracked in git is always an error; present on disk is
    #    only an error for MUST_NOT_EXIST, because the MAY_EXIST set is our own
    #    material that .gitignore is supposed to keep out.
    for f in candidates:
        origin = "UNTRACKED" if f in untracked else "TRACKED"
        norm = f.replace("\\", "/")
        for prefix in MAY_EXIST_ON_DISK + MUST_NOT_EXIST:
            if norm.startswith(prefix):
                problems.append("%s blocked path: %s" % (origin, f))
        if f.lower().endswith(ARTWORK) and not f.lower().startswith(OURS_ARTWORK):
            problems.append("%s artwork (not ours): %s" % (origin, f))
    ignore_text = None
    try:
        if stat.S_ISREG(_worktree_stat(".gitignore").st_mode):
            with open(os.path.join(HERE, ".gitignore"), encoding="utf-8", errors="replace") as stream:
                ignore_text = stream.read()
    except FileNotFoundError:
        pass
    except (OSError, ValueError):
        problems.append("UNREADABLE .gitignore")
    for prefix in MAY_EXIST_ON_DISK:
        try:
            present = stat.S_ISDIR(_worktree_stat(prefix.rstrip("/")).st_mode)
        except FileNotFoundError:
            continue
        except (OSError, ValueError):
            problems.append("UNREADABLE %s" % prefix)
            continue
        if present:
            # presence is fine, but .gitignore MUST name it
            if not _gitignore_covers(prefix + "probe", ignore_text or ""):
                problems.append(".gitignore does not cover %s" % prefix)

    # 3. secret scan over scannable, non-vendored sources.
    #    A hit whose value carries a stub marker is a WARNING (the test suite
    #    plants those on purpose); anything else is a blocker.
    warnings = []
    scan_files = sorted(set(candidates) | set(staged))
    for f in scan_files:
        norm = f.replace("\\", "/")
        if _is_vendored_path(norm):
            if f in untracked:
                _disk_payload(f, problems, required=True, size_only=True)
            continue
        # Untracked files only have working tree content. Do not pass their
        # paths to git show or cat-file, even for unusual file names.
        # Scan every state that could be published: committed HEAD, staged
        # index, and working tree. Check size before reading any payload.
        payloads = []
        specs = () if f in untracked else ("HEAD:" + f, ":" + f)
        for spec in specs:
            size = git_size(spec)
            if size is None:
                continue
            if size > MAX_BLOB_BYTES:
                problems.append("OVERSIZE %s (%d bytes)" % (f, size))
                continue
            data = git_show(spec)
            if data is None:
                problems.append("UNREADABLE %s (%s)" % (f, spec))
                continue
            payloads.append(data)
        data = _disk_payload(f, problems, required=f in untracked)
        if data is not None:
            payloads.append(data)
        seen_blobs = set()
        for data in payloads:
            digest = hashlib.sha256(data).digest()
            if digest in seen_blobs:
                continue
            seen_blobs.add(digest)
            texts = [data.decode("utf-8", errors="replace")]
            if bytes([0]) in data:
                texts.append(data.replace(bytes([0]), b"").decode("utf-8", errors="replace"))
                try:
                    texts.append(data.decode("utf-16", errors="ignore"))
                except Exception:
                    pass
            for text in texts:
                for label, rx in PATTERNS:
                    for m in rx.finditer(text):
                        line = text[:m.start()].count("\n") + 1
                        if _is_test_stub(m.group(0)):
                            warnings.append("STUB %s:%d [%s]" % (f, line, label))
                        else:
                            problems.append("SECRET %s:%d [%s]" % (f, line, label))

    # 4. oversized blobs (a build tree force-added by accident)
    for f in tracked:
        rc, size, _ = git("cat-file", "-s", "HEAD:" + f)
        if rc != 0:
            # maybe not committed yet; check the working file
            try:
                size = str(_worktree_stat(f).st_size)
            except (OSError, ValueError):
                continue
        try:
            if int(size.strip() or 0) > MAX_BLOB_BYTES:
                problems.append("OVERSIZE %s (%s bytes)" % (f, size.strip()))
        except ValueError:
            pass

    # 5. .gitignore must actually cover the credentials
    if ignore_text is None:
        problems.append(".gitignore is MISSING")
    else:
        for name in NEVER_PUBLISH:
            if not _gitignore_covers(name, ignore_text):
                problems.append(".gitignore does not cover %s" % name)

    _history_problems(problems, warnings)

    # de-duplicate both lists, keep order
    def dedup(items):
        seen, out = set(), []
        for p in items:
            if p not in seen:
                seen.add(p)
                out.append(p)
        return out
    return dedup(problems), dedup(warnings)


def main():
    strict = "--strict" in sys.argv
    problems, warnings = check([], strict=strict, include_untracked="--include-untracked" in sys.argv)
    # --strict turns the stub warnings into blockers, for a release check
    if strict:
        problems = problems + warnings
        warnings = []
    problems = [_display_safe(p) for p in problems]
    warnings = [_display_safe(w) for w in warnings]
    verdict = "FAIL" if problems else "PASS"
    log(verdict, problems, warnings, strict)

    print("privacy gate: %s" % verdict)
    if problems:
        print()
        for p in problems[:40]:
            print("  [BLOCKED] %s" % p)
        if len(problems) > 40:
            print("  ... and %d more" % (len(problems) - 40))
        print()
        print("Fix these before pushing. The log line is in privacy-gate.log")
        return 1
    if warnings:
        print("  %d test stub(s) found (not published):" % len(warnings))
        for w in warnings[:5]:
            print("    · %s" % w)
    print("  no credentials, no third-party artwork, no oversized blobs")
    print("  recorded in privacy-gate.log")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())