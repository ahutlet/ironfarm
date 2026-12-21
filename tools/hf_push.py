"""Pushes new parts of the farm's game files to the Hugging Face dataset, as
one commit with the updated manifest.json (and, given a template, the dataset
card), then reads the hub's manifest back and reports what it holds.

    HF_TOKEN=... python3 hf_push.py plan.json > result.json

plan.json:
    {"repo": "user/dataset",
     "parts": [{"src": "/data/runs/gen18/3.games", "start": 0, "length": 123,
                "path": "gen18/gen18-f01-p001.games", "generation": "gen18",
                "run": "gen18-f01", "part": 1}],
     "generations": {"gen18": {"dates": "Dec 22 →", "net": "TF17-1024", "nodes": 5000}},
     "card_template": "/data/hf-card-template.md"}          # optional

The farm (Rust) computes each part's SHA-256 itself and records a part as
backed up only when it matches what this script reports from the hub.
The manifest layout (format 2) is the one IronRook's dataset uses.
"""

import hashlib
import json
import os
import sys
from array import array
from datetime import datetime, timezone

os.environ.setdefault("HF_HUB_DISABLE_PROGRESS_BARS", "1")
import zstandard  # noqa: E402
from huggingface_hub import CommitOperationAdd, HfApi, hf_hub_download  # noqa: E402
from huggingface_hub.errors import EntryNotFoundError  # noqa: E402

KIND = "dataset"
SKIP = -32768


def count_games(data):
    """(games, training positions): positions whose score is SKIP do not count."""
    i = games = positions = 0
    while i + 34 <= len(data):
        n = data[i + 32] | data[i + 33] << 8
        end = i + 34 + 4 * n
        if end > len(data):
            break
        scores = array("h", data[i + 34:end])[1::2]
        positions += n - scores.count(SKIP)
        games += 1
        i = end
    if i != len(data):
        raise SystemExit("a part ends inside a game; nothing uploaded")
    return games, positions


def load_manifest(api, repo, tok):
    info = api.repo_info(repo, repo_type=KIND)
    try:
        path = hf_hub_download(repo, "manifest.json", repo_type=KIND, token=tok, revision=info.sha, force_download=True)
        m = json.loads(open(path).read())
    except EntryNotFoundError:
        m = {"format": 2, "generations": {}, "files": {}}
    if m.get("format") != 2:
        raise SystemExit("manifest.json is not layout 2")
    return m, info.sha


def totals(m, meta):
    """Keeps each generation's description, adds new ones, recomputes the counts."""
    gens = m.setdefault("generations", {})
    for g, d in meta.items():  # a generation's existing description is kept
        e = gens.setdefault(g, {})
        for k, v in d.items():
            if v is not None:
                e.setdefault(k, v)
    for g, v in gens.items():
        fs = [e for e in m["files"].values() if e["generation"] == g]
        v.update(runs=len({e["run"] for e in fs}), files=len(fs),
                 games=sum(e["games"] or 0 for e in fs) or None, positions=sum(e["positions"] for e in fs),
                 bytes=sum(e["bytes"] for e in fs), zst_bytes=sum(e["zst_bytes"] for e in fs))
    m["generations"] = dict(sorted(gens.items(), key=lambda kv: int("".join(c for c in kv[0] if c.isdigit()) or 0)))


def card(m, template):
    def mil(x):
        return f"{x / 1e9:.2f}B" if x >= 1e9 else f"{x / 1e6:.1f}M"
    gens = m["generations"]
    games = sum(v["games"] or 0 for v in gens.values())
    positions = sum(v["positions"] for v in gens.values())
    zst = sum(v["zst_bytes"] for v in gens.values())
    intro = (f"All of [IronRook](https://github.com/ahutlet/IronRook)'s self-play data, the\n"
             f"games its networks learn from: **{games / 1e6:.1f} million games, {positions / 1e9:.2f} billion\n"
             f"training positions** in {len(m['files'])} files ({zst / 1e9:.1f} GB compressed). No human\n"
             "games, no other engine's games or evaluations: each generation was played by\n"
             "the engine with the best net of its time, and later nets trained on it.\n"
             "The newest generation grows as it is played. The engine's website,\n"
             "[ironrook.dev](https://ironrook.dev), shows the games it plays on Lichess and\n"
             "how it learned, generation by generation.")
    rows = [f"| {g} | {v.get('dates', '')} | {v.get('net', '')} | {v.get('nodes', 0):,} | {v['runs']} | "
            f"{mil(v['games']) if v['games'] else '–'} | {mil(v['positions'])} | {v.get('notes', '')} |"
            for g, v in gens.items() if v.get("files")]
    return open(template).read().format(intro=intro, table="\n".join(rows))


def main():
    temps = []
    try:
        push(temps)
    finally:
        for tmp in temps:
            if os.path.exists(tmp):
                os.remove(tmp)


def push(temps):
    plan = json.load(open(sys.argv[1]))
    repo, tok = plan["repo"], os.environ.get("HF_TOKEN") or sys.exit("HF_TOKEN is not set")
    api = HfApi(token=tok)
    m, parent = load_manifest(api, repo, tok)
    work = plan.get("work_dir", ".")
    ops, out = [], []
    for p in plan["parts"]:
        with open(p["src"], "rb") as f:
            f.seek(p["start"])
            data = f.read(p["length"])
        if len(data) != p["length"]:
            raise SystemExit(f"{p['src']}: short read")
        digest = hashlib.sha256(data).hexdigest()
        key = p["path"] + ".zst"
        old = m["files"].get(key)
        if old and old["sha256"] != digest:
            raise SystemExit(f"{key} exists on the hub with other contents; parts are never replaced")
        games, positions = count_games(data)
        zst = zstandard.ZstdCompressor(level=19, threads=-1).compress(data)
        if hashlib.sha256(zstandard.ZstdDecompressor().decompress(zst, max_output_size=len(data))).hexdigest() != digest:
            raise SystemExit(f"{key}: the compressed copy does not match; nothing uploaded")
        if old:
            out.append({"path": key, "zst_bytes": old["zst_bytes"]})
            continue
        tmp = os.path.join(work, f"part-{len(temps)}.zst")
        with open(tmp, "wb") as f:
            f.write(zst)
        temps.append(tmp)
        del zst
        ops.append(CommitOperationAdd(path_in_repo=key, path_or_fileobj=tmp))
        m["files"][key] = {"generation": p["generation"], "run": p["run"], "part": p["part"], "format": "games",
                           "bytes": len(data), "zst_bytes": os.path.getsize(tmp), "sha256": digest, "games": games,
                           "positions": positions, "uploaded": datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")}
        out.append({"path": key, "zst_bytes": os.path.getsize(tmp)})
    totals(m, plan.get("generations", {}))
    if ops:
        ops.append(CommitOperationAdd(path_in_repo="manifest.json", path_or_fileobj=json.dumps(m, indent=1).encode()))
        if plan.get("card_template") and os.path.exists(plan["card_template"]):
            ops.append(CommitOperationAdd(path_in_repo="README.md", path_or_fileobj=card(m, plan["card_template"]).encode()))
        names = ", ".join(o["path"].rsplit("/", 1)[-1] for o in out)
        api.create_commit(repo, ops, repo_type=KIND, parent_commit=parent,
                          commit_message=f"IronFarm backup: {len(out)} part{'s' if len(out) != 1 else ''} ({names})"[:300])
    # Read back what the hub now holds.
    hub, _ = load_manifest(api, repo, tok)
    sizes = {x.path: x.size for x in api.get_paths_info(repo, [o["path"] for o in out], repo_type=KIND)} if out else {}
    for o in out:
        e = hub["files"].get(o["path"], {})
        o.update(hub_bytes=e.get("bytes"), hub_sha256=e.get("sha256"), hub_zst_bytes=sizes.get(o["path"]),
                 games=e.get("games"), positions=e.get("positions"))
    gens = hub["generations"]
    json.dump({"parts": out, "hub_games": sum(v.get("games") or 0 for v in gens.values()),
               "hub_positions": sum(v.get("positions") or 0 for v in gens.values()), "hub_files": len(hub["files"])}, sys.stdout)


if __name__ == "__main__":
    main()
