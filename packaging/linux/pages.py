#!/usr/bin/python3
"""Uploads a site built by repo.sh to Cloudflare Pages: pages.py SITE MANIFEST.json < upload-token

The token is the short-lived one from GET /accounts/{id}/pages/projects/driftshare/upload-token. It only takes
files; the last step, a deployment with MANIFEST.json (text field "manifest") and SITE/_headers (a file part),
needs the account: POST /accounts/{id}/pages/projects/driftshare/deployments.
https://developers.cloudflare.com/pages/configuration/api/
"""
import base64, hashlib, json, mimetypes, sys, urllib.request
from pathlib import Path

site, out, token = Path(sys.argv[1]), Path(sys.argv[2]), sys.stdin.read().strip()
API = "https://api.cloudflare.com/client/v4/pages/assets/"


def call(what, body):
    r = urllib.request.Request(API + what, json.dumps(body).encode(), {"Authorization": f"Bearer {token}", "Content-Type": "application/json", "User-Agent": "site-upload"})
    a = json.load(urllib.request.urlopen(r, timeout=120))
    if not a.get("success"):
        sys.exit(f"{what}: {a.get('errors')}")
    return a.get("result")


manifest, files = {}, {}
for f in sorted(p for p in site.rglob("*") if p.is_file()):
    path = f.relative_to(site).as_posix()
    if path == "_headers" or path == "repo/.lock" or path.startswith(("repo/tmp/", "repo/state/")):
        continue  # the rules go with the deployment; the rest is only for building
    data = base64.b64encode(f.read_bytes()).decode()
    # what's under these names never changes, so the name can be the key (and needn't be handed over)
    fixed = path.startswith(("repo/objects/", "repo/deltas/"))
    key = hashlib.sha256((path if fixed else data + f.suffix[1:]).encode()).hexdigest()[:32]
    manifest["/" + path] = key
    kind = mimetypes.guess_type(path)[0] or "application/octet-stream"
    files[key] = {"key": key, "value": data, "metadata": {"contentType": kind}, "base64": True}

missing = call("check-missing", {"hashes": list(files)})
batch, size = [], 0
for key in missing + [None]:
    if batch and (key is None or size + len(files[key]["value"]) > 20_000_000):
        bad = (call("upload", batch) or {}).get("unsuccessful_keys")
        if bad:
            sys.exit(f"not taken: {bad}")
        batch, size = [], 0
    if key:
        batch.append(files[key])
        size += len(files[key]["value"])
call("upsert-hashes", {"hashes": list(files)})
out.write_text(json.dumps(manifest))
# To hand over by hand: grouped by folder, "name key", or just "name" where the key is sha256(path without the first /),
# 32 digits. And a fingerprint of all "path key" lines, sorted, to check the copy with.
folders = {}
for path, key in manifest.items():
    folder, _, name = path.rpartition("/")
    fixed = path.startswith(("/repo/objects/", "/repo/deltas/"))
    folders.setdefault(folder, []).append(name if fixed else f"{name} {key}")
print(json.dumps(folders, separators=(",", ":")))
print(hashlib.sha256("\n".join(sorted(f"{p} {k}" for p, k in manifest.items())).encode()).hexdigest())
print(f"{len(manifest)} files, {len(missing)} new")
