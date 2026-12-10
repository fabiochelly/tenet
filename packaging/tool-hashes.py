#!/usr/bin/env python3
"""Vérifie (ou recalcule) l'empreinte SHA-256 et la taille de chaque téléchargement épinglé
dans crates/tenet-app/src/tools.rs.

Monter la version d'un outil : changer ses adresses dans tools.rs, puis

    python3 packaging/tool-hashes.py          # vérifie, signale les différences
    python3 packaging/tool-hashes.py --write  # réécrit empreintes et tailles

Sources : l'empreinte publiée par GitHub pour chaque fichier d'une version (« digest »),
l'en-tête X-Linked-Etag de Hugging Face (le SHA-256 du fichier LFS), SHASUMS256.txt de
nodejs.org ; à défaut, le fichier est téléchargé et haché.
"""
import hashlib
import json
import os
import re
import sys
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOLS = os.path.join(ROOT, "crates", "tenet-app", "src", "tools.rs")
ENTRY = re.compile(r'a\("([^"]+)", "(https://[^"]+)", "([0-9a-f]*)", ([0-9_]+)\)')
UA = {"User-Agent": "tenet-tool-hashes"}


def get(url, accept=None):
    headers = dict(UA)
    if accept:
        headers["Accept"] = accept
    token = os.environ.get("GITHUB_TOKEN")
    if token and url.startswith("https://api.github.com/"):
        headers["Authorization"] = f"Bearer {token}"
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=60) as r:
        return r.read()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


_releases = {}
_shasums = {}


def github(url):
    m = re.match(r"https://github\.com/([^/]+/[^/]+)/releases/download/([^/]+)/(.+)$", url)
    if not m:
        return None
    repo, tag, name = m.groups()
    key = (repo, tag)
    if key not in _releases:
        _releases[key] = json.loads(get(f"https://api.github.com/repos/{repo}/releases/tags/{tag}", "application/vnd.github+json"))
    for asset in _releases[key]["assets"]:
        if asset["name"] == urllib.request.unquote(name) and (asset.get("digest") or "").startswith("sha256:"):
            return asset["digest"][7:], asset["size"]
    return None


def huggingface(url):
    if "huggingface.co/" not in url:
        return None
    opener = urllib.request.build_opener(NoRedirect)
    try:
        r = opener.open(urllib.request.Request(url, method="HEAD", headers=UA), timeout=60)
        headers = r.headers
    except urllib.error.HTTPError as e:
        headers = e.headers
    etag = (headers.get("X-Linked-Etag") or "").strip('"')
    size = headers.get("X-Linked-Size")
    if re.fullmatch(r"[0-9a-f]{64}", etag) and size:
        return etag, int(size)
    return None


def nodejs(url):
    m = re.match(r"(https://nodejs\.org/dist/v[^/]+/)(.+)$", url)
    if not m:
        return None
    base, name = m.groups()
    if base not in _shasums:
        _shasums[base] = dict(reversed(l.split()) for l in get(base + "SHASUMS256.txt").decode().splitlines() if l.strip())
    digest = _shasums[base].get(name)
    if not digest:
        return None
    r = urllib.request.urlopen(urllib.request.Request(url, method="HEAD", headers=UA), timeout=60)
    return digest, int(r.headers.get("Content-Length", "0"))


def download(url):
    h, size = hashlib.sha256(), 0
    with urllib.request.urlopen(urllib.request.Request(url, headers=UA), timeout=120) as r:
        while chunk := r.read(1 << 20):
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size


def main():
    write = "--write" in sys.argv
    text = open(TOOLS, encoding="utf-8").read()
    changed = 0

    def fix(m):
        nonlocal changed
        platform, url, sha, size = m.groups()
        found = github(url) or huggingface(url) or nodejs(url) or download(url)
        new_sha, new_size = found
        if new_sha != sha or int(size.replace("_", "")) != new_size:
            changed += 1
            print(f"{'corrigé' if write else 'DIFFÉRENT'} : {url}\n    {sha or '-'} {size}\n -> {new_sha} {new_size}")
        else:
            print(f"ok : {url}")
        return f'a("{platform}", "{url}", "{new_sha}", {new_size})'

    new = ENTRY.sub(fix, text)
    if write and new != text:
        open(TOOLS, "w", encoding="utf-8").write(new)
    if changed and not write:
        sys.exit(1)


if __name__ == "__main__":
    main()
