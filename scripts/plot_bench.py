#!/usr/bin/env python3
"""Plot the committed benchmark summary as deterministic SVG.

Reads only docs/benchmarks/summary.json (written by `buildcache-bench
--publish docs/benchmarks`) and writes docs/assets/bench-*.svg. Every value
drawn comes from that file; nothing is simulated. Bars and points are the
median across repetitions, whiskers the min and max.

Usage: python scripts/plot_bench.py [SUMMARY_JSON] [OUT_DIR]
Requires matplotlib.
"""

import io
import json
import math
import sys
from pathlib import Path

import matplotlib

matplotlib.use("svg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.ticker import FuncFormatter  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
SUMMARY = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "docs/benchmarks/summary.json"
OUT = Path(sys.argv[2]) if len(sys.argv) > 2 else ROOT / "docs/assets"

# Reference categorical slots 1-3 (validated adjacent-pair CVD dE >= 12.6 on
# white); text stays in neutral inks, never in the series colour.
SERIES = ["#257de0", "#f47230", "#00b894"]
MARKERS = ["o", "s", "^"]
TEXT = "#191919"
TEXT_2 = "#666666"
GRID = "#e6e6e6"
SURFACE = "#ffffff"
MIB = 1024 * 1024

plt.rcParams.update(
    {
        "svg.hashsalt": "buildcache-bench",
        "svg.fonttype": "none",
        "font.family": "sans-serif",
        "font.size": 10,
        "text.color": TEXT,
        "axes.labelcolor": TEXT_2,
        "axes.edgecolor": GRID,
        "axes.linewidth": 1,
        "xtick.color": TEXT_2,
        "ytick.color": TEXT_2,
        "axes.spines.top": False,
        "axes.spines.right": False,
        "axes.grid": True,
        "axes.axisbelow": True,
        "grid.color": GRID,
        "grid.linewidth": 0.8,
        "figure.facecolor": SURFACE,
        "axes.facecolor": SURFACE,
        "savefig.facecolor": SURFACE,
    }
)


def load():
    s = json.loads(SUMMARY.read_text(encoding="utf-8"))
    if s.get("quick"):
        sys.exit("refusing to plot a --quick summary")
    return s


def find(results, workload, **params):
    for r in results:
        if r["workload"] == workload and all(r["params"].get(k) == v for k, v in params.items()):
            return r
    sys.exit(f"missing series {workload} {params}")


def spread(d, scale=1.0):
    return d["median"] / scale, (d["median"] - d["min"]) / scale, (d["max"] - d["median"]) / scale


def footer(fig, s, text):
    e = s["env"]
    fig.text(
        0.01,
        0.01,
        f"{text}  ·  {s['reps']} reps, median with min-max  ·  loopback, {e['profile']} build, "
        f"commit {e['commit'][:7]}",
        fontsize=7.5,
        color=TEXT_2,
    )


def save(fig, name):
    OUT.mkdir(parents=True, exist_ok=True)
    buf = io.StringIO()
    fig.savefig(buf, format="svg", metadata={"Date": None, "Creator": None})
    plt.close(fig)
    # LF line endings and no trailing blanks: identical bytes on every OS.
    text = "\n".join(line.rstrip() for line in buf.getvalue().splitlines()) + "\n"
    (OUT / name).write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {OUT / name}")


def plot_build(s):
    modes = [("disabled", "Cache disabled"), ("cold", "Cold cache (miss + upload)"), ("warm", "Warm cache (verified hit)")]
    rows = [(label, find(s["results"], "fixture_build", mode=m)["latency_ms"]["p50"]) for m, label in modes]
    fig, ax = plt.subplots(figsize=(7.2, 2.6))
    ys = list(range(len(rows)))[::-1]
    for y, (label, d) in zip(ys, rows):
        med, lo, hi = spread(d)
        ax.barh(y, med, height=0.55, color=SERIES[0], zorder=2)
        ax.errorbar(med, y, xerr=[[lo], [hi]], fmt="none", ecolor=TEXT, elinewidth=1, capsize=3, zorder=3)
        ax.text(med + hi + 12, y, f"{med:.0f} ms", va="center", fontsize=9, color=TEXT)
    ax.set_yticks(ys, [r[0] for r in rows])
    ax.tick_params(axis="y", length=0)
    ax.grid(axis="y", visible=False)
    ax.set_xlabel("Wall-clock of `buildcache run` (ms)")
    ax.set_xlim(0, max(spread(d)[0] + spread(d)[2] for _, d in rows) * 1.18)
    ax.set_title("Example fixture build: cache disabled vs cold vs warm", loc="left", fontsize=11)
    fig.subplots_adjust(left=0.28, right=0.97, top=0.85, bottom=0.3)
    footer(fig, s, "examples/fixture, whole-process wall-clock")
    save(fig, "bench-build.svg")


def plot_transfers(s):
    sizes = [1024, 65536, 1048576, 8388608]
    names = ["1 KiB", "64 KiB", "1 MiB", "8 MiB"]
    series = [("warm_download", "Warm download"), ("duplicate_upload", "Duplicate upload"), ("cold_upload", "Cold upload")]
    fig, ax = plt.subplots(figsize=(7.2, 3.8))
    xs = list(range(len(sizes)))
    ends = []
    for i, (w, label) in enumerate(series):
        pts = [spread(find(s["results"], w, size_bytes=z)["throughput_bytes_per_s"], MIB) for z in sizes]
        med = [p[0] for p in pts]
        ax.errorbar(
            xs,
            med,
            yerr=[[p[1] for p in pts], [p[2] for p in pts]],
            color=SERIES[i],
            marker=MARKERS[i],
            markersize=7,
            markeredgecolor=SURFACE,
            markeredgewidth=1.5,
            linewidth=2,
            elinewidth=1,
            capsize=3,
            zorder=3,
        )
        ends.append((med[-1], f"{label}  {med[-1]:.0f} MiB/s"))
    # End labels, nudged apart in log space so that close values stay legible.
    gap = 0.17
    placed = []
    for v, text in sorted(ends):
        y = math.log10(v)
        if placed and y - placed[-1][0] < gap:
            y = placed[-1][0] + gap
        placed.append((y, text, v))
    for y, text, v in placed:
        ax.annotate(
            text,
            (xs[-1], v),
            xytext=(xs[-1] + 0.15, 10**y),
            textcoords="data",
            va="center",
            fontsize=9,
            color=TEXT,
        )
    ax.set_yscale("log")
    ax.yaxis.set_major_formatter(FuncFormatter(lambda v, _: f"{v:g}"))
    ax.set_xticks(xs, names)
    ax.set_xlim(-0.3, len(xs) - 1 + 1.6)
    ax.set_xlabel("Payload size")
    ax.set_ylabel("Throughput, one client (MiB/s, log scale)")
    ax.set_title("Blob transfer throughput by payload size (one sequential client)", loc="left", fontsize=11)
    fig.subplots_adjust(left=0.11, right=0.97, top=0.9, bottom=0.2)
    footer(fig, s, "real client and server, SHA-256 verified both ways")
    save(fig, "bench-transfers.svg")


def plot_concurrency(s):
    clients = [1, 4, 8, 16]
    rows = [find(s["results"], "concurrent_download", clients=c, size_bytes=65536) for c in clients]
    fig, (a, b) = plt.subplots(1, 2, figsize=(7.2, 3.0))
    xs = list(range(len(clients)))
    for ax, key, scale, ylabel, title, fmt in [
        (a, "throughput_bytes_per_s", MIB, "MiB/s", "Aggregate throughput", "{:.0f}"),
        (b, "p50", 1.0, "ms", "Median latency per request", "{:.2f}"),
    ]:
        pts = [spread(r["latency_ms"]["p50"] if key == "p50" else r[key], scale) for r in rows]
        med = [p[0] for p in pts]
        ax.bar(xs, med, width=0.6, color=SERIES[0], zorder=2)
        ax.errorbar(xs, med, yerr=[[p[1] for p in pts], [p[2] for p in pts]], fmt="none", ecolor=TEXT, elinewidth=1, capsize=3, zorder=3)
        for x, m, p in zip(xs, med, pts):
            ax.text(x, m + p[2], fmt.format(m), ha="center", va="bottom", fontsize=8.5, color=TEXT)
        ax.set_xticks(xs, [str(c) for c in clients])
        ax.set_xlabel("Concurrent clients")
        ax.set_ylabel(ylabel)
        ax.set_title(title, loc="left", fontsize=10)
        ax.grid(axis="x", visible=False)
        ax.set_ylim(0, max(p[0] + p[2] for p in pts) * 1.2)
    fig.suptitle("Concurrent 64 KiB downloads", x=0.01, ha="left", fontsize=11)
    fig.subplots_adjust(left=0.09, right=0.98, top=0.8, bottom=0.25, wspace=0.35)
    footer(fig, s, "client and server share 12 logical CPUs")
    save(fig, "bench-concurrency.svg")


def main():
    s = load()
    plot_build(s)
    plot_transfers(s)
    plot_concurrency(s)


if __name__ == "__main__":
    main()
