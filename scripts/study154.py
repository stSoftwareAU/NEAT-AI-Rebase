"""One-off issue 154 comparison using native scorer processes."""
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import time

binary, root = Path(sys.argv[1]), Path(sys.argv[2])
data = root / "data"
data.mkdir()
rng = random.Random(154)
with (data / "records.bin").open("wb") as records:
    for _ in range(16384):
        a, b = rng.uniform(-1, 1), rng.uniform(-1, 1)
        records.write(struct.pack("<fff", a, b, 0.5 + 0.1 * a + 0.1 * b))


def score(folder, cost, cohort, deadline):
    args = [binary, "--gpu", "off", "--cost", cost]
    if cohort:
        args.append("--cohort")
    result = subprocess.run(args + [folder, data], capture_output=True, check=True,
                            timeout=deadline - time.monotonic(), text=True)
    scores = {k: v["score"] for k, v in json.loads(result.stdout).items()}
    assert set(scores) == {p.stem for p in folder.glob("*.json")}
    return scores, result.stderr


def run(folder, cost, cohort):
    start = time.monotonic()
    deadline = start + 60
    scores, stderr = score(folder, cost, cohort, deadline)
    order = sorted((k for k in scores if k != "baseline"), key=lambda k: (-scores[k], k))
    winner = order[0]
    delta = scores[winner] - scores["baseline"]
    if cohort:
        assert ("fallback to directory mode" in stderr) == (folder.name == "fallback")
        with tempfile.TemporaryDirectory() as tmp:
            pair = Path(tmp)
            for name in ("baseline", winner):
                shutil.copyfile(folder / (name + ".json"), pair / (name + ".json"))
            assert hashlib.sha256((pair / "baseline.json").read_bytes()).hexdigest() == folder.with_suffix(".sha256").read_text()
            verified, _ = score(pair, cost, False, deadline)
            delta = verified[winner] - verified["baseline"]
    return order, winner if delta > 1e-9 else None, delta, time.monotonic() - start


for case in ("small", "capped", "larger", "fallback"):
    for cost in ("MSE", "RMSE"):
        folder = root / case
        times = {False: [], True: []}
        for rep in range(6):
            results = {}
            for mode in (bool(rep % 2), not bool(rep % 2)):
                results[mode] = run(folder, cost, mode)
                times[mode].append(results[mode][3])
            assert results[False][:2] == results[True][:2], results
            print(json.dumps(dict(case=case, cost=cost, rep=rep, members=len(results[False][0])+1,
                winner=results[False][1], directory_delta=results[False][2], verified_delta=results[True][2],
                ordinary_s=results[False][3], cohort_s=results[True][3])), flush=True)