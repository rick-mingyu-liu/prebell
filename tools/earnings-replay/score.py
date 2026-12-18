#!/usr/bin/env python3
"""Scoreboard for a replay output: per metric, acceptances whose value is the
published (stored) figure of that exhibit versus any other value.
usage: score.py OUT.txt [--list METRIC]"""
import sys, collections
out = sys.argv[1]
stored = {}
rows = []
for line in open(out, encoding="utf-8"):
    p = line.rstrip("\n").split("\t")
    if p[0] == "STORED":
        stored[(p[1], p[2])] = float(p[3])
    else:
        rows.append(p)
KEY = {"eps_gaap_diluted": "eps_gaap", "eps_non_gaap_diluted": "eps_non_gaap"}
right = collections.Counter(); wrong = collections.Counter(); nostored = collections.Counter()
wrong_values = collections.defaultdict(set)
for ex, metric, scale, neg, amount, value, quote in rows:
    k = (ex, KEY.get(metric, metric))
    if k not in stored:
        nostored[metric] += 1
    elif abs(float(value) - stored[k]) < 1e-9 * max(1, abs(stored[k])):
        right[metric] += 1
    else:
        wrong[metric] += 1; wrong_values[metric].add((ex, value))
print(f"{'metric':24}{'published value':>16}{'other value':>13}{'distinct other':>16}{'no published':>14}")
for m in sorted(set(right) | set(wrong) | set(nostored)):
    print(f"{m:24}{right[m]:>16}{wrong[m]:>13}{len(wrong_values[m]):>16}{nostored[m]:>14}")
if len(sys.argv) > 3 and sys.argv[2] == "--list":
    for ex, metric, scale, neg, amount, value, quote in rows:
        k = (ex, KEY.get(metric, metric))
        if metric == sys.argv[3] and k in stored and abs(float(value) - stored[k]) >= 1e-9 * max(1, abs(stored[k])):
            print(f"{ex}\t{value}\t(published {stored[k]})\t{quote[:160]}")
