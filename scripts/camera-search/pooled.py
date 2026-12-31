"""Measure how many original targets survive when the four albums are searched together."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile

from benchmark import compare, load, metrics, run


def pooled(albums):
    cases = []
    for album in albums:
        for case in album["cases"]:
            if case["targets"] and case["group"] != "filename":
                targets = {unique_name(album, name): times for name, times in case["targets"].items()}
                cases.append(dict(case, targets=targets))
    return [{"name": "all", "count": sum(a["count"] for a in albums), "cases": cases}]


def unique_name(album, name):
    # Both photo albums use numbered camera filenames.
    return "B_" + name if album["name"] == "final" else name


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("results", type=Path)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--profile", type=Path)
    args = parser.parse_args()
    albums = load(args.fixture / "cases.json") + load(args.fixture / "final.json")
    combined = pooled(albums)
    if args.binary:
        if not args.profile or args.results.exists():
            parser.error("A model profile and unused results path are required")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dest = root / "corpus" / "all"
            dest.mkdir(parents=True)
            for album in albums:
                for f in (args.fixture / "corpus" / album["name"]).iterdir():
                    if f.is_file():
                        shutil.copyfile(f, dest / unique_name(album, f.name))
            run(root, combined, args.binary.resolve(), args.profile, args.results)
    rows = compare(combined, load(args.results))
    # Labels describe original targets only. Other albums can contain good matches too.
    for name in ["all"] + sorted({r["group"] for r in rows}):
        m = metrics([r for r in rows if name in ("all", r["group"])])
        print(name, json.dumps({k: m[k] for k in ["present", "top1", "top5", "found"]}))


if __name__ == "__main__":
    main()
