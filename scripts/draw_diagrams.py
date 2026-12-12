#!/usr/bin/env python3
"""Draw the README and architecture diagrams as deterministic SVG.

Writes docs/assets/hero.svg, architecture.svg, sequence.svg and lifecycle.svg. The diagrams
describe the design; they contain no measured data. Each file carries its
own light and dark palette (a prefers-color-scheme media query) on an opaque
background, so it stays legible on either page theme.

Usage: python scripts/draw_diagrams.py [OUT_DIR]
Standard library only.
"""

import sys
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "docs/assets"

SANS = "-apple-system, BlinkMacSystemFont, 'Segoe UI', 'Noto Sans', Helvetica, Arial, sans-serif"
MONO = "ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas, 'Liberation Mono', monospace"

# Light and dark palettes. Hit and miss colours are darkened (light) or
# lightened (dark) to keep lines at >= 3:1 against the background; text
# always uses the neutral inks, and every coloured line also has a label.
STYLE = f"""
.bg {{ fill: #ffffff; stroke: #d0d7de; stroke-width: 1; }}
.card {{ fill: #f6f8fa; stroke: #d0d7de; stroke-width: 1.5; }}
.inner {{ fill: #ffffff; stroke: #d0d7de; stroke-width: 1.25; }}
.key {{ fill: #f6f8fa; stroke: #1f6fd1; stroke-width: 2; }}
.hit {{ fill: #f6f8fa; stroke: #0b8a68; stroke-width: 2; }}
.miss {{ fill: #fff7f2; stroke: #d65a14; stroke-width: 2; stroke-dasharray: 7 4; }}
.zone {{ fill: none; stroke: #8c959f; stroke-width: 1.25; stroke-dasharray: 7 5; }}
.frame-hit {{ fill: none; stroke: #0b8a68; stroke-width: 1.5; }}
.frame-miss {{ fill: none; stroke: #d65a14; stroke-width: 1.5; }}
.tab {{ fill: #f6f8fa; stroke: #d0d7de; stroke-width: 1; }}
.h {{ fill: #191919; font-size: 17px; font-weight: 600; }}
.h2 {{ fill: #191919; font-size: 15px; font-weight: 600; }}
.b {{ fill: #57606a; font-size: 14px; }}
.l {{ fill: #191919; font-size: 13px; }}
.s {{ fill: #57606a; font-size: 13px; }}
.m {{ fill: #57606a; font-family: {MONO}; font-size: 12.5px; }}
.ln {{ fill: none; stroke: #57606a; stroke-width: 1.5; }}
.ln-dash {{ fill: none; stroke: #57606a; stroke-width: 1.5; stroke-dasharray: 5 4; }}
.ln-hit {{ fill: none; stroke: #0b8a68; stroke-width: 2.5; }}
.ln-miss {{ fill: none; stroke: #d65a14; stroke-width: 2; stroke-dasharray: 6 4; }}
.life {{ fill: none; stroke: #afb8c1; stroke-width: 1.25; stroke-dasharray: 3 4; }}
.ah-n {{ fill: #57606a; }}
.ah-hit {{ fill: #0b8a68; }}
.ah-miss {{ fill: #d65a14; }}
.dot {{ fill: #57606a; }}
.ring {{ fill: none; stroke: #57606a; stroke-width: 1.5; }}
@media (prefers-color-scheme: dark) {{
  .bg {{ fill: #0d1117; stroke: #30363d; }}
  .card, .key, .hit, .tab {{ fill: #161b22; }}
  .card, .tab {{ stroke: #3d444d; }}
  .inner {{ fill: #0d1117; stroke: #3d444d; }}
  .key {{ stroke: #58a6ff; }}
  .hit, .frame-hit, .ln-hit {{ stroke: #3fcf9e; }}
  .miss {{ fill: #21160f; stroke: #ff9357; }}
  .frame-miss, .ln-miss {{ stroke: #ff9357; }}
  .zone {{ stroke: #6e7681; }}
  .h, .h2, .l {{ fill: #e6edf3; }}
  .b, .s, .m {{ fill: #9198a1; }}
  .ln, .ln-dash {{ stroke: #9198a1; }}
  .life {{ stroke: #484f58; }}
  .ah-n {{ fill: #9198a1; }}
  .ah-hit {{ fill: #3fcf9e; }}
  .ah-miss {{ fill: #ff9357; }}
  .dot {{ fill: #9198a1; }}
  .ring {{ stroke: #9198a1; }}
}}
"""


def fmt(v):
    return f"{v:g}"


def marker(name):
    return (
        f'<marker id="{name}" viewBox="0 0 10 10" refX="9" refY="5" markerUnits="userSpaceOnUse" '
        f'markerWidth="10" markerHeight="10" orient="auto-start-reverse">'
        f'<path d="M0 0 L10 5 L0 10 z" class="{name}"/></marker>'
    )


class Svg:
    def __init__(self, w, h, title, desc):
        self.w, self.h = w, h
        self.title, self.desc = title, desc
        self.items = []

    def rect(self, x, y, w, h, cls, rx=10):
        self.items.append(
            f'<rect x="{fmt(x)}" y="{fmt(y)}" width="{fmt(w)}" height="{fmt(h)}" rx="{fmt(rx)}" class="{cls}"/>'
        )

    def text(self, x, y, s, cls, anchor="start"):
        a = "" if anchor == "start" else f' text-anchor="{anchor}"'
        self.items.append(f'<text x="{fmt(x)}" y="{fmt(y)}" class="{cls}"{a}>{escape(s)}</text>')

    def path(self, pts, cls, head=None, tail=None):
        d = " ".join(("M" if i == 0 else "L") + f"{fmt(x)} {fmt(y)}" for i, (x, y) in enumerate(pts))
        m = (f' marker-end="url(#{head})"' if head else "") + (f' marker-start="url(#{tail})"' if tail else "")
        self.items.append(f'<path d="{d}" class="{cls}"{m}/>')

    def curve(self, d, cls, head=None):
        m = f' marker-end="url(#{head})"' if head else ""
        self.items.append(f'<path d="{d}" class="{cls}"{m}/>')

    def circle(self, x, y, r, cls):
        self.items.append(f'<circle cx="{fmt(x)}" cy="{fmt(y)}" r="{fmt(r)}" class="{cls}"/>')

    def end(self, x, y):
        """A terminal state: a ring around a dot."""
        self.circle(x, y, 11, "ring")
        self.circle(x, y, 6, "dot")

    def card(self, x, y, w, h, cls, title, lines, mono=None):
        """A box with a centred title, optional monospace tag and body lines."""
        self.rect(x, y, w, h, cls)
        cx = x + w / 2
        ty = y + 32
        self.text(cx, ty, title, "h", "middle")
        if mono:
            ty += 21
            self.text(cx, ty, mono, "m", "middle")
        for i, line in enumerate(lines):
            self.text(cx, ty + 25 + 20 * i, line, "b", "middle")

    def render(self):
        head = [
            '<?xml version="1.0" encoding="UTF-8"?>',
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {self.w} {self.h}" '
            f'width="{self.w}" height="{self.h}" role="img" aria-labelledby="title desc" '
            f'font-family="{SANS}">',
            f'<title id="title">{escape(self.title)}</title>',
            f'<desc id="desc">{escape(self.desc)}</desc>',
            f"<style>{STYLE}</style>",
            "<defs>" + "".join(marker(n) for n in ("ah-n", "ah-hit", "ah-miss")) + "</defs>",
            f'<rect x="0.5" y="0.5" width="{self.w - 1}" height="{self.h - 1}" rx="12" class="bg"/>',
        ]
        return "\n".join(head + self.items + ["</svg>", ""])


def hero():
    s = Svg(
        1000,
        292,
        "How BuildCache serves a build step",
        "The build step's inputs are hashed into an action key. On a hit the action cache returns "
        "the manifest, its blobs are downloaded from the content-addressed blob store, verified "
        "and moved into place. On a miss the build runs locally and its outputs and manifest are "
        "uploaded for the next build.",
    )
    w, g, x0, y, h = 152, 48, 24, 52, 118
    xs = [x0 + i * (w + g) for i in range(5)]
    s.card(xs[0], y, w, h, "card", "Build step", ["inputs, toolchain,", "env, command"])
    s.card(xs[1], y, w, h, "key", "Action key", ["SHA-256 of the", "canonical spec"])
    s.card(xs[2], y, w, h, "card", "Action cache", ["key → manifest,", "never overwritten"])
    s.card(xs[3], y, w, h, "card", "Blob store", ["addressed by", "SHA-256 + size"])
    s.card(xs[4], y, w, h, "hit", "Restore", ["verify each blob,", "then move it", "into place"])
    mid = y + h / 2
    s.path([(xs[0] + w, mid), (xs[1] - 2, mid)], "ln", "ah-n")
    for i in (1, 2, 3):
        s.path([(xs[i] + w, mid), (xs[i + 1] - 2, mid)], "ln-hit", "ah-hit")

    # Miss path under the action cache and blob store.
    my, mh = 222, 50
    s.rect(xs[1], my, xs[3] + w - xs[1], mh, "miss")
    s.text(
        (xs[1] + xs[3] + w) / 2,
        my + 31,
        "Miss: run the build locally, then upload its outputs and manifest",
        "l",
        "middle",
    )
    bottom = y + h
    down = xs[2] + 34
    s.path([(down, bottom), (down, my - 2)], "ln-miss", "ah-miss")
    s.text(down + 8, bottom + 32, "404", "s")
    up_m = xs[2] + w - 34
    s.path([(up_m, my), (up_m, bottom + 2)], "ln-miss", "ah-miss")
    s.text(up_m + 8, bottom + 32, "manifest", "s")
    up_b = xs[3] + w / 2
    s.path([(up_b, my), (up_b, bottom + 2)], "ln-miss", "ah-miss")
    s.text(up_b + 8, bottom + 32, "outputs", "s")

    # Legend.
    lx, ly = 24, 28
    s.path([(lx, ly - 4), (lx + 28, ly - 4)], "ln-hit")
    s.text(lx + 36, ly, "hit", "s")
    s.path([(lx + 76, ly - 4), (lx + 104, ly - 4)], "ln-miss")
    s.text(lx + 112, ly, "miss", "s")
    return s


def architecture():
    s = Svg(
        1000,
        514,
        "BuildCache components and trust boundaries",
        "Left, the client side: the buildcache command line (cache-cli and cache-client) computes "
        "action keys, verifies every download and drives the build in the workspace. Middle: HTTP "
        "with a bearer token, loopback by default and without TLS. Right, the server host: "
        "buildcache serve (cache-server) handles auth, admission limits, metrics and GC, and the "
        "store (cache-storage) keeps CAS files and SQLite metadata. Bottom: cache-core, shared by "
        "both sides. The server re-hashes every upload; write access is the trust boundary.",
    )
    # Zones.
    s.rect(20, 20, 380, 400, "zone", rx=14)
    s.text(40, 48, "Client: build machine or CI agent", "s")
    s.rect(600, 20, 380, 400, "zone", rx=14)
    s.text(620, 48, "Server host", "s")

    # Client side.
    s.card(
        50,
        70,
        320,
        140,
        "key",
        "buildcache run · put · get",
        ["computes action keys", "verifies every download", "retries only retryable errors"],
        mono="cache-cli + cache-client",
    )
    s.card(
        50,
        260,
        320,
        140,
        "card",
        "Workspace",
        ["declared inputs are hashed", "the build command runs on a miss", "outputs restored on a hit"],
    )
    s.path([(160, 212), (160, 258)], "ln", "ah-n", "ah-n")
    s.text(172, 240, "hash inputs · restore outputs", "s")

    # Server side.
    s.card(
        630,
        70,
        320,
        140,
        "card",
        "buildcache serve",
        ["bearer token per namespace", "admission limits, 503 + Retry-After", "metrics · access log · GC · scrub"],
        mono="cache-server",
    )
    s.rect(630, 260, 320, 140, "card")
    s.text(650, 288, "Store", "h")
    s.text(930, 288, "cache-storage", "m", "end")
    s.rect(645, 304, 140, 82, "inner", rx=8)
    s.text(715, 328, "CAS files", "h2", "middle")
    s.text(715, 350, "cas/<ns>/…/<hash>", "m", "middle")
    s.text(715, 372, "one copy per ns", "s", "middle")
    s.rect(795, 304, 140, 82, "inner", rx=8)
    s.text(865, 328, "SQLite (WAL)", "h2", "middle")
    s.text(865, 350, "blob, action and", "s", "middle")
    s.text(865, 370, "namespace rows", "s", "middle")
    s.path([(790, 212), (790, 258)], "ln", "ah-n", "ah-n")
    s.text(802, 240, "bounded blocking pool", "s")

    # The wire.
    s.path([(370, 125), (628, 125)], "ln", "ah-n")
    s.path([(630, 165), (372, 165)], "ln", "ah-n")
    s.text(500, 115, "HTTP + bearer token", "l", "middle")
    s.text(500, 186, "verified blobs, manifests", "s", "middle")
    s.text(500, 206, "loopback by default, no TLS", "s", "middle")
    for i, line in enumerate(
        ["The server re-hashes", "every upload and checks", "that a manifest's blobs", "exist. Write access is", "the trust boundary."]
    ):
        s.text(500, 284 + 20 * i, line, "s", "middle")

    # Shared library.
    s.rect(20, 440, 960, 52, "card")
    s.text(44, 472, "cache-core", "m")
    s.text(140, 472, "digests, action keys, canonical manifests and protocol types; no I/O; used by both sides", "b")
    return s


def sequence():
    s = Svg(
        920,
        806,
        "Cache miss and cache hit, message by message",
        "Miss: buildcache run asks the server for the action key and gets 404, runs the build, "
        "uploads each output the server lacks (HEAD, then PUT; the server stages, hashes, fsyncs, "
        "renames and commits), then publishes the manifest (201, or 409 if the key already maps to "
        "a different manifest). Hit: the lookup returns the manifest, each blob is pinned and "
        "streamed, and the client verifies SHA-256 and size before moving outputs into place.",
    )
    cx, sx, tx = 180, 500, 780
    for x, title, tag in ((cx, "buildcache run", "client"), (sx, "buildcache serve", "server"), (tx, "Store", "files + SQLite")):
        s.rect(x - 100, 22, 200, 54, "card")
        s.text(x, 46, title, "h2", "middle")
        s.text(x, 66, tag, "m", "middle")
        s.path([(x, 76), (x, 790)], "life")

    def msg(y, a, b, label, cls="ln", head="ah-n"):
        s.path([(a, y), (b + (-2 if b > a else 2), y)], cls, head)
        s.text((a + b) / 2, y - 8, label, "l", "middle")

    def note(y, lines, cls):
        h = 18 + 19 * len(lines)
        s.rect(cx - 150, y, 300, h, cls, rx=8)
        for i, line in enumerate(lines):
            s.text(cx, y + 24 + 19 * i, line, "l", "middle")

    def frame(y0, y1, label, cls):
        s.rect(20, y0, 880, y1 - y0, cls, rx=10)
        s.rect(20, y0, 182, 26, "tab", rx=6)
        s.text(32, y0 + 18, label, "h2")

    frame(100, 505, "Miss: first build", "frame-miss")
    msg(150, cx, sx, "GET actions/{key}")
    msg(180, sx, cx, "404 not found", "ln-miss", "ah-miss")
    note(198, ["run the build locally, then check", "every declared output exists"], "miss")
    msg(276, cx, sx, "HEAD blobs/{hash}/{size}")
    msg(306, sx, cx, "404 (absent)", "ln-dash")
    msg(336, cx, sx, "PUT blob, streamed")
    msg(366, sx, tx, "stage, hash, fsync, rename, commit")
    msg(396, sx, cx, "201 created", "ln-dash")
    msg(426, cx, sx, "PUT actions/{key} manifest")
    msg(456, sx, tx, "check its blobs exist, insert row")
    msg(486, sx, cx, "201, or 409 on a different manifest", "ln-dash")

    frame(525, 782, "Hit: same inputs", "frame-hit")
    msg(575, cx, sx, "GET actions/{key}")
    msg(605, sx, cx, "200 manifest", "ln-hit", "ah-hit")
    msg(635, cx, sx, "GET blobs/{hash}/{size}")
    msg(665, sx, tx, "pin the blob, stream the file")
    msg(695, sx, cx, "200 bytes", "ln-hit", "ah-hit")
    note(714, ["verify SHA-256 and size in staging,", "then move outputs into place"], "hit")
    return s


def lifecycle():
    s = Svg(
        1000,
        396,
        "Blob lifecycle and garbage collection",
        "An admitted upload is staged in a temporary file and hashed as it arrives. A length or "
        "hash mismatch, a cancel or a crash removes it. After fsync, a no-clobber rename and the "
        "row commit it is Ready and served; reads pin it and a duplicate upload re-hashes the "
        "stored copy. GC marks a Ready blob for deletion only if no manifest references it, it is "
        "past its grace period and not pinned; the same bytes uploaded again before deletion bring "
        "it back to Ready, otherwise the file is unlinked under its stripe and the row deleted. "
        "Scrub or verify moves a corrupt blob to quarantine, and its row and referencing actions "
        "are deleted. A crash in any state is resolved at the next open.",
    )
    bw, bh, by = 150, 60, 100
    mid = by + bh / 2

    def state(cx, cy, cls, name, desc):
        s.rect(cx - bw / 2, cy - bh / 2, bw, bh, cls, rx=12)
        s.text(cx, cy - 4, name, "h2", "middle")
        s.text(cx, cy + 16, desc, "s", "middle")

    staged, ready, deleting = 175, 505, 835
    state(staged, mid, "card", "Staged", "temp file, hashed")
    state(ready, mid, "hit", "Ready", "file + row, served")
    state(deleting, mid, "card", "Deleting", "marked by GC")
    qy = 290
    state(ready, qy, "card", "Quarantined", "moved aside")

    # Start.
    s.circle(48, mid, 8, "dot")
    s.path([(56, mid), (staged - bw / 2 - 2, mid)], "ln", "ah-n")
    s.text(48, mid + 32, "upload", "s", "middle")
    s.text(48, mid + 50, "admitted", "s", "middle")

    # Staged -> Ready.
    s.path([(staged + bw / 2, mid), (ready - bw / 2 - 2, mid)], "ln", "ah-n")
    s.text((staged + ready) / 2, mid - 26, "fsync, no-clobber", "s", "middle")
    s.text((staged + ready) / 2, mid - 9, "rename, row commit", "s", "middle")

    # Staged -> removed.
    s.path([(staged, by + bh), (staged, qy - 13)], "ln-dash", "ah-n")
    s.end(staged, qy)
    s.text(staged + 12, 206, "length or hash mismatch,", "s")
    s.text(staged + 12, 223, "cancel, crash", "s")

    # Ready self-loop.
    s.curve(f"M{ready - 36} {by} C {ready - 36} {by - 50}, {ready + 36} {by - 50}, {ready + 36} {by - 2}", "ln", "ah-n")
    s.text(ready, by - 50, "read (pinned) · duplicate upload (stored copy re-hashed)", "s", "middle")

    # Ready <-> Deleting.
    a, b = ready + bw / 2, deleting - bw / 2
    s.path([(a, mid + 14), (b - 2, mid + 14)], "ln", "ah-n")
    s.text((a + b) / 2, mid + 38, "GC: unreferenced, past", "s", "middle")
    s.text((a + b) / 2, mid + 55, "grace, not pinned", "s", "middle")
    s.path([(b, mid - 14), (a + 2, mid - 14)], "ln-dash", "ah-n")
    s.text((a + b) / 2, mid - 24, "same bytes uploaded again", "s", "middle")

    # Deleting -> removed.
    s.path([(deleting, by + bh), (deleting, qy - 13)], "ln", "ah-n")
    s.end(deleting, qy)
    s.text(deleting + 12, 206, "file unlinked under", "s")
    s.text(deleting + 12, 223, "its stripe, row deleted", "s")

    # Ready -> Quarantined -> removed.
    s.path([(ready, by + bh), (ready, qy - bh / 2 - 2)], "ln-dash", "ah-n")
    s.text(ready - 12, 206, "scrub or verify", "s", "end")
    s.text(ready - 12, 223, "finds bad bytes", "s", "end")
    s.path([(ready - bw / 2, qy), (342, qy)], "ln", "ah-n")
    s.end(330, qy)
    s.text(380, qy + 34, "row and its", "s", "middle")
    s.text(380, qy + 51, "actions deleted", "s", "middle")

    s.text(500, 372, "A crash in any state is resolved at the next open: staged files are deleted, marked deletions finish.", "s", "middle")
    return s


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    for name, build in (("hero", hero), ("architecture", architecture), ("sequence", sequence), ("lifecycle", lifecycle)):
        path = OUT / f"{name}.svg"
        path.write_bytes(build().render().encode("utf-8"))
        print(f"wrote {path.relative_to(ROOT) if path.is_relative_to(ROOT) else path}")


if __name__ == "__main__":
    main()
