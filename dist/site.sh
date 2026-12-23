#!/usr/bin/env python3
# Offline static docs site (EVE-71): recursively walks docs/ and dist/
# (+ root README if present), emits one HTML page per file plus an
# index. Stdlib only, no network, deterministic output. Minimal
# markdown subset: ATX headers, fenced code, unordered lists,
# paragraphs, inline code.
# Usage: site.sh <out-dir>
import html
import os
import re
import sys

if len(sys.argv) != 2:
    sys.stderr.write("usage: site.sh <out-dir>\n")
    sys.exit(2)
OUT = sys.argv[1]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

SOURCES = []
for base in ("docs", "dist"):
    d = os.path.join(ROOT, base)
    if not os.path.isdir(d):
        continue
    for dirpath, dirnames, filenames in os.walk(d):
        # Sorted traversal keeps the output deterministic; the slug
        # derives from the repo-relative path, so nested files cannot
        # collide and top-level slugs are unchanged.
        dirnames.sort()
        for name in sorted(filenames):
            if name.endswith(".md"):
                SOURCES.append(os.path.relpath(os.path.join(dirpath, name), ROOT))
root_readme = os.path.join(ROOT, "README.md")
if os.path.isfile(root_readme):
    SOURCES.append("README.md")
SOURCES.sort()

CSS = "body{max-width:62em;margin:2em auto;font-family:sans-serif;line-height:1.5;padding:0 1em}pre{background:#f4f4f4;padding:1em;overflow-x:auto}code{background:#f4f4f4}pre code{background:none}nav{border-bottom:1px solid #ccc;padding-bottom:.5em;margin-bottom:1em}"


def inline(text):
    parts = text.split("`")
    out = []
    for i, part in enumerate(parts):
        out.append(html.escape(part) if i % 2 == 0 else "<code>%s</code>" % html.escape(part))
    return "".join(out)


def render(lines):
    body = []
    para = []
    in_code = False
    in_list = False
    code = []

    def flush_para():
        if para:
            body.append("<p>%s</p>" % inline(" ".join(para)))
            del para[:]

    def flush_list():
        nonlocal in_list
        if in_list:
            body.append("</ul>")
            in_list = False

    for line in lines:
        stripped = line.rstrip("\n")
        if stripped.startswith("```"):
            if in_code:
                body.append("<pre><code>%s</code></pre>" % html.escape("".join(code)))
                code = []
                in_code = False
            else:
                flush_para()
                flush_list()
                in_code = True
            continue
        if in_code:
            code.append(line)
            continue
        if not stripped.strip():
            flush_para()
            flush_list()
            continue
        m = re.match(r"^(#{1,4})\s+(.*)", stripped)
        if m:
            flush_para()
            flush_list()
            body.append("<h%d>%s</h%d>" % (len(m.group(1)), inline(m.group(2)), len(m.group(1))))
            continue
        m = re.match(r"^[-*]\s+(.*)", stripped)
        if m:
            flush_para()
            if not in_list:
                body.append("<ul>")
                in_list = True
            body.append("<li>%s</li>" % inline(m.group(1)))
            continue
        flush_list()
        para.append(stripped.strip())
    flush_para()
    flush_list()
    return "\n".join(body)


os.makedirs(OUT, exist_ok=True)
pages = []
for rel in SOURCES:
    path = os.path.join(ROOT, rel)
    with open(path, encoding="utf-8") as f:
        lines = f.readlines()
    title = os.path.basename(path)
    for line in lines:
        m = re.match(r"^#\s+(.*)", line)
        if m:
            title = m.group(1).strip()
            break
    slug = rel.replace("/", "_").replace(".md", ".html")
    pages.append((title, slug))
    with open(os.path.join(OUT, slug), "w", encoding="utf-8") as f:
        f.write(
            "<!doctype html><html><head><meta charset=utf-8><title>%s</title>"
            "<style>%s</style></head><body><nav><a href=index.html>index</a></nav>%s</body></html>"
            % (html.escape(title), CSS, render(lines))
        )

items = "\n".join('<li><a href="%s">%s</a></li>' % (s, html.escape(t)) for t, s in sorted(pages))
with open(os.path.join(OUT, "index.html"), "w", encoding="utf-8") as f:
    f.write(
        "<!doctype html><html><head><meta charset=utf-8><title>wisp docs</title>"
        "<style>%s</style></head><body><h1>wisp docs</h1><ul>%s</ul></body></html>" % (CSS, items)
    )
print("site: %d pages -> %s" % (len(pages), OUT))
