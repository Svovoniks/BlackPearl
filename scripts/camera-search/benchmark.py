"""Replay a camera search fixture with the production GPUI search path. Offline, stdlib only."""

import argparse
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


def run(fixture, albums, binary, profile, output):
    jobs = []
    for album in albums:
        folder = fixture / "corpus" / album["name"]
        if not folder.is_dir():
            raise ValueError(f"Missing fixture {folder}")
        names = {f.name for f in folder.iterdir() if f.is_file()}
        if not all(names.issuperset(c["targets"]) for c in album["cases"]):
            raise ValueError(f"Missing labelled media in {folder}")
        jobs.append({"path": str(folder), "queries": list(dict.fromkeys(c["q"] for c in album["cases"]))})
    with tempfile.TemporaryDirectory() as tmp:
        manifest = Path(tmp) / "albums.json"
        manifest.write_text(json.dumps(jobs), encoding="utf-8")
        subprocess.run([binary, "camera_benchmark", "--ignored", "--nocapture"], check=True,
                       env=dict(os.environ, BLACKPEARL_TEST_CAMERA_MODEL=str(profile.resolve()),
                                BLACKPEARL_BENCHMARK=str(manifest),
                                BLACKPEARL_BENCHMARK_OUTPUT=str(output.resolve())))


def relevant(case, name, ms):
    windows = case["targets"].get(name)
    if windows is None:
        return False
    if not windows:
        return True
    return ms is not None and any(start * 1000 <= ms < end * 1000 for start, end in windows)


def compare(albums, results):
    rows = []
    for album, result in zip(albums, results, strict=True):
        if "count" in album and result["count"] != album["count"]:
            raise ValueError(f"Wrong media count in {album['name']}")
        outputs = {o["q"]: o for o in result["queries"]}
        if set(outputs) != {c["q"] for c in album["cases"]} or len(outputs) != len(result["queries"]):
            raise ValueError(f"Query set mismatch in {album['name']}")
        for case in album["cases"]:
            answer = outputs[case["q"]]
            hits = answer["matches"]
            names = {name for name, _ in hits}
            if len(names) != len(hits):
                raise ValueError("Duplicate result")
            good = [relevant(case, name, ms) for name, ms in hits]
            rows.append(dict(case, answers=hits, good=good, rank=good.index(True)+1 if any(good) else None,
                             exact=names == set(case["targets"]) and all(good), file_hit=bool(names & case["targets"].keys())))
    return rows


def metrics(rows):
    positives = [r for r in rows if r["targets"]]
    absent = [r for r in rows if not r["targets"]]
    shown = sum(len(r["good"]) for r in positives)
    correct = sum(sum(r["good"]) for r in positives)
    total = sum(len(r["targets"]) for r in positives)
    return dict(present=len(positives), negative=len(absent),
                top1=sum(r["rank"] == 1 for r in positives),
                top3=sum(any(r["good"][:3]) for r in positives),
                top5=sum(any(r["good"][:5]) for r in positives),
                found=sum(any(r["good"]) for r in positives),
                file_hit=sum(r["file_hit"] for r in positives),
                empty=sum(not r["answers"] for r in absent),
                exact=sum(r["exact"] for r in rows),
                correct=correct, shown=shown, total=total)


def rating(m):
    # Positive queries, absent subjects and returned-result quality all matter.
    if not m["present"] or not m["negative"]:
        raise ValueError("Rating needs positive and absent queries")
    return round(50*m["top5"]/m["present"] + 25*m["empty"]/m["negative"] +
                 25*m["correct"]/max(m["shown"], 1), 2)


def summarize(albums, results):
    rows = compare(albums, results)
    groups = {g: metrics([r for r in rows if r["group"] == g]) for g in sorted({r["group"] for r in rows})}
    # Only multiply labelled groups have exhaustive relevance judgements.
    selection = metrics([r for r in rows if r["group"] in ("blind", "video")])
    if selection["present"] and selection["negative"]:
        groups["selection"] = dict(selection, score=rating(selection))
    if "final" in groups:
        groups["final"]["score"] = rating(groups["final"])
    timings = {}
    for album, result in zip(albums, results, strict=True):
        us = sorted(q["us"] for q in result["queries"][1:])
        timings[album["name"]] = dict(count=result["count"], ms=result["index_ms"],
                                       warm_ms=result["reuse_ms"], bytes=result["bytes"],
                                       query_us=median(us) if us else None)
    return dict(scores=groups, timings=timings)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("results", type=Path, help="Existing results to score, or a new file with --binary")
    parser.add_argument("--binary", type=Path, help="GPUI unit-test executable with ONNX Runtime beside it")
    parser.add_argument("--profile", type=Path, help="Profile containing the downloaded model assets")
    parser.add_argument("--final", action="store_true", help="Use the untouched final.json photo set")
    args = parser.parse_args()
    fixture = args.fixture.resolve()
    albums = load(fixture / ("final.json" if args.final else "cases.json"))
    if args.binary:
        if not args.profile or args.results.exists():
            parser.error("A model profile and unused results path are required")
        run(fixture, albums, args.binary.resolve(), args.profile, args.results)
    print(json.dumps(summarize(albums, load(args.results)), indent=2))


if __name__ == "__main__":
    main()
