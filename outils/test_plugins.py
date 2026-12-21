"""Exerce la commande plugins avec des ESM et ESP fictifs. Python 3.10+, sans jeu."""
import argparse
import gzip
import hashlib
import json
import os
import random
import struct
import subprocess
import tempfile
import time
import zlib
from collections import defaultdict
from pathlib import Path

BASE = "FalloutNV.esm"  # Nom attendu par le format FOS. Contenu entièrement synthétique.
LAND = "Rivière.esm"
LIGHT = "Lumières.esp"
CENTRE = "Quartier.esp"
ROUTE = "Passerelles.esp"
GARDEN = "Jardins.esp"
PATCH = "Accord local.esp"
BROKEN = "Brouillard.esp"


def header(kind, size, raw=0, flags=0):
    return struct.pack("<4sIIIII", kind.encode("ascii"), size, flags, raw, 0, 0)


def field(kind, data):
    return struct.pack("<4sH", kind.encode("ascii"), len(data)) + data


def plugin(masters, records, *, master=False):
    groups = defaultdict(bytearray)
    for n, (kind, raw, deleted) in enumerate(records):
        data = field("EDID", f"Exemple_{n:06X}\0".encode("ascii"))
        flags = 0x20 if deleted else 0
        if n % 13 == 2:
            data = struct.pack("<I", len(data)) + zlib.compress(data)
            flags |= 0x40000
        groups[kind].extend(header(kind, len(data), raw, flags) + data)
    fields = field("HEDR", struct.pack("<fII", 1.34, len(records) + len(groups), 0x800))
    for name in masters:
        fields += field("MAST", name.encode("cp1252") + b"\0") + field("DATA", bytes(8))
    result = bytearray(header("TES4", len(fields), flags=int(master)) + fields)
    for name, data in groups.items():
        result += header("GRUP", 24 + len(data))[:8] + name.encode("ascii") + bytes(12) + data
    return result


def install(root, extra=0):
    root.mkdir()
    data = root / "Data"
    data.mkdir()
    # Même numéro dans deux maîtres indépendants. Les deux premiers mods
    # utilisent des ordres locaux opposés pour viser le même fichier de base.
    plan = [
        (BASE, [], [(BASE, i) for i in range(32 + extra)]),
        (LAND, [], [(LAND, i) for i in range(12)]),
        (CENTRE, [BASE, LAND], [(BASE, i) for i in range(16)] + [(CENTRE, 2), (LAND, 1)]),
        (LIGHT, [LAND, BASE], [(BASE, i) for i in [0, 1, 3, 5, 7, 8, 9, 10, 14, 16, 17]] + [(LAND, 5)]),
        (ROUTE, [BASE, LAND], [(BASE, i) for i in [1, 4, 8, 15, 19, 22]] + [(LAND, 5), (LAND, 6)]),
        (GARDEN, [BASE], [(BASE, i) for i in [4, 5, 9, 14, 25, 26]]),
        (PATCH, [BASE, CENTRE, LIGHT], [(BASE, i) for i in [0, 4, 8]] + [(CENTRE, 2)]),
        (BROKEN, ["Climat.esm"], []),
    ]
    if extra:
        for n in range(3):
            plan[2 + n][2].extend((BASE, i) for i in range(32 + n, 32 + extra, 8))
    truth = defaultdict(list)
    for seq, (source, masters, objects) in enumerate(plan):
        entries = []
        for origin, number in objects:
            kind = ("STAT", "DOOR", "NPC_", "LIGH", "REFR", "CONT", "MISC", "WEAP")[number % 8]
            deleted = (source, number) in [(ROUTE, 1), (GARDEN, 25)]
            raw = ((masters + [source]).index(origin) << 24) | (0x800 + number)
            entries.append((kind, raw, deleted))
            truth[origin, number + 0x800].append((source, kind, raw, deleted))
        file = data / source
        file.write_bytes(plugin([n.lower() for n in masters], entries, master=seq < 2))
        age = 1700000000 + 60 * seq
        os.utime(file, (age, age))
    return data, {key: sorted(v) for key, v in truth.items() if len(v) > 1 or v[0][-1]}


def run(exe, data, destination, expected=0, *args):
    result = subprocess.run([exe, "--data", data, "plugins", destination, *args],
                            capture_output=True, timeout=120)
    assert result.returncode == expected, (result.returncode, result.stdout[-320:], result.stderr[:320])


def parse_html(path):
    doc = path.read_text(encoding="utf-8")
    body = json.loads(doc.split('id="inventory" type="application/json">', 1)[1].split('</script>', 1)[0])
    if "gzip_hex" in body:
        return json.loads(gzip.decompress(bytes.fromhex(body["gzip_hex"])))
    return body


def check(report, truth):
    assert report['format'] == 'rengine-plugins-1'
    names = [p['name'] for p in report['plugins']]
    actual = {}
    for form in report['forms']:
        key = (names[form['origin']], form['object'])
        assert key not in actual
        actual[key] = sorted((names[v['source']], v['kind'], v['slot'] << 24 | form['object'], v['deleted'])
                             for v in form['versions'])
    assert actual == truth, (len(actual), len(truth))
    return names


def signatures(data):
    return {p.name: (p.stat().st_mtime_ns, hashlib.sha256(p.read_bytes()).digest())
            for p in data.iterdir() if p.is_file()}


def verify(exe, root, extra=0):
    data, truth = install(root, extra)
    before = signatures(data)
    html = root / "plugins-demo.html"
    raw = root / "rapport.json"
    start = time.perf_counter()
    run(exe, data, raw)
    elapsed = time.perf_counter() - start
    run(exe, data, html)
    report = json.loads(raw.read_bytes())
    assert report == parse_html(html)
    if extra:
        assert html.stat().st_size < raw.stat().st_size // 3
    names = check(report, truth)
    assert [names[i] for i in report["order"]] == [BASE, LAND, CENTRE, LIGHT, ROUTE, GARDEN, PATCH, BROKEN]
    assert sum(bool(p["problem"]) for p in report["plugins"]) == 1
    assert 'climat.esm' in report["plugins"][names.index(BROKEN)]["problem"].lower()
    assert all(p["declared"] == p["groups"] + p["records"] for p in report["plugins"])
    assert all(p["unresolved"] == 0 for p in report["plugins"])
    assert str(data).encode() not in raw.read_bytes()
    assert b'Exemple_' not in raw.read_bytes()
    old = html.read_bytes()
    run(exe, data, html, 1)
    assert html.read_bytes() == old
    for path in [data / "exclu.json", root / "sortie.txt"]:
        run(exe, data, path, 1)
        assert not path.exists()
    run(exe, data, root / "autre.json", 2, "inattendu")
    assert not (root / "autre.json").exists()
    assert signatures(data) == before
    (root / "selection.txt").write_bytes(("\r\n".join([BASE, LAND, CENTRE, LIGHT, ROUTE]) + "\r\n").encode("cp1252"))
    print(f"{len(names)} plugins, {len(truth)} objets, HTML et JSON concordants, aucun fichier modifié.")
    print(f"Commande JSON en {elapsed * 1000:.0f} ms, premier lancement sur données fictives.")


def permutations(exe, root):
    rng = random.Random(741)
    folder = root / "Données & essais !"
    folder.mkdir()
    masters = ["Base.esm", "Est.esm", "Ouest.esm", "Sud.esm"]
    base_ids = list(range(2048, 2176))
    truth = defaultdict(list)
    for name in masters:
        records = [("STAT", i, False) for i in base_ids]
        (folder / name).write_bytes(plugin([], records, master=True))
        for kind, raw, deleted in records:
            truth[name, raw].append((name, kind, raw, deleted))
    import itertools
    for seq, arrangement in enumerate(itertools.permutations(masters)):
        name = f"Mod {seq:02d}.esp"
        records = []
        for origin in masters:
            for number in rng.sample(base_ids, 23):
                raw = arrangement.index(origin) << 24 | number
                deleted = rng.randrange(19) == 0
                records.append(("STAT", raw, deleted))
                truth[origin, number].append((name, "STAT", raw, deleted))
        (folder / name).write_bytes(plugin(arrangement, records))
    dest = root / "permutations.json"
    run(exe, folder, dest)
    report = json.loads(dest.read_bytes())
    check(report, {key: sorted(v) for key, v in truth.items() if len(v) > 1})
    print("24 permutations de quatre maîtres, 2 208 remplacements vérifiés indépendamment.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--exemple", type=Path, help="Nouveau dossier à conserver")
    parser.add_argument("--grand", action="store_true", help="Ajouter un demi-million d’enregistrements")
    options = parser.parse_args()
    binary = options.executable.resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        verify(binary, options.exemple.resolve() if options.exemple else work / "Démo",
               500000 if options.grand else 0)
        permutations(binary, work)
