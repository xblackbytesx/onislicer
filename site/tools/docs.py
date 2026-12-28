#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Builds the documentation: docs/*.md become the pages in site/docs. Needs `mdbook`.

    python3 site/tools/docs.py

mdBook makes the pages. This puts the menu and the logo into each one, so they work without
JavaScript, drops the files our own template does not use, and checks every link.
"""
import re
import subprocess
import sys
from html import unescape
from pathlib import Path
from urllib.parse import unquote, urlsplit

SITE = Path(__file__).resolve().parent.parent
OUT = SITE / "docs"
KEEP = {"elasticlunr.min.js", "searchindex.js"}


def fill(page, mark, text):
    """Replaces a marker that has to be there exactly once."""
    if page.count(mark) != 1:
        sys.exit(f"expected one {mark} in the page, found {page.count(mark)}")
    return page.replace(mark, text)


def menu_of(toc):
    """The menu, written out: mdBook's own nests list items in list items."""
    menu, listing = [], False
    for part, href, title in re.findall(r'class="part-title">(.*?)</li>|<a href="([^"]+)"[^>]*>(.*?)</a>', toc, re.S):
        if part:
            menu.append(("</ul>" if listing else "") + f"<h2>{part}</h2>")
            listing = False
            continue
        if not listing:
            menu.append('<ul role="list">')
            listing = True
        menu.append(f'<li><a href="{href}">{title}</a></li>')
    return "\n".join([*menu, "</ul>"])


def links_of(html):
    return [unescape(u) for u in re.findall(r'(?:href|src)="([^"]*)"', html)]


def broken_links(pages):
    """Links to a file or a heading that is not there. Links to other sites are not followed."""
    ids = {}

    def ids_of(file):
        if file not in ids:
            ids[file] = set(re.findall(r'\bid="([^"]+)"', file.read_text()))
        return ids[file]

    for page in pages:
        for link in links_of(page.read_text()):
            url = urlsplit(link)
            # The workflow fills in SITE_URL.
            if url.scheme or url.netloc or link.startswith("SITE_URL"):
                continue
            target = (page.parent / unquote(url.path)).resolve() if url.path else page
            if target.is_dir():
                target /= "index.html"
            if not target.is_file():
                yield f"{page.relative_to(SITE)}: no such file: {link}"
            elif url.fragment and unquote(url.fragment) not in ids_of(target):
                yield f"{page.relative_to(SITE)}: no such heading: {link}"


def main():
    subprocess.run(["mdbook", "build", str(SITE / "book")], check=True)

    menu = menu_of((OUT / "toc.html").read_text())
    logo = re.search(r"<svg .*?</svg>", (SITE / "index.html").read_text(), re.S).group()

    # Only the pages, the pictures they show and the search are published.
    for name in ("toc.html", "404.html"):
        (OUT / name).unlink(missing_ok=True)
    pages = sorted(OUT.rglob("*.html"))
    for page in pages:
        up = "../" * len(page.relative_to(OUT).parent.parts)
        here = page.relative_to(OUT).as_posix()

        def link(match):
            current = ' aria-current="page"' if match[1] == here else ""
            return f'href="{up}{match[1]}"{current}'

        html = page.read_text()
        # mdBook writes every picture twice, to zoom with its own styles. A link to it does that too.
        html = re.sub(
            r'<label class="checkbox-label"><input [^>]*>(<img src="([^"]+)"[^>]*>)<span class="img-wrapper">.*?</span></label>',
            r'<a href="\2">\1</a>',
            html,
        )
        if "checkbox-img" in html:
            sys.exit(f"{page}: mdBook writes its pictures differently now")
        html = fill(html, "<!-- menu -->", re.sub(r'href="([^"]+)"', link, menu))
        html = fill(html, "<!-- mark -->", logo)
        # mdBook calls a README the index.
        page.write_text(html.replace("master/docs/index.md", "master/docs/README.md"))

    used = {(p.parent / unquote(urlsplit(u).path)).resolve() for p in pages for u in links_of(p.read_text())}
    for file in OUT.rglob("*"):
        if file.is_file() and file.suffix != ".html" and file.name not in KEEP and file.resolve() not in used:
            file.unlink()
    for folder in sorted((d for d in OUT.rglob("*") if d.is_dir()), reverse=True):
        if not any(folder.iterdir()):
            folder.rmdir()

    # The front page links here, so it is checked too.
    broken = list(broken_links([*pages, SITE / "index.html"]))
    if broken:
        sys.exit("\n".join(broken))
    print(f"{len(pages)} pages in {OUT}")


if __name__ == "__main__":
    main()
