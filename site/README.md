# The OniSlicer website

Plain HTML and CSS, with nothing loaded from another site. The front page has no JavaScript and no
build step. The documentation is built from `docs/`, and only its search uses a script.
`make site` shows it on <http://localhost:8000>.

| Path | What it is |
|---|---|
| `index.html` | The page |
| `design.html` | Every part of the design system on one page |
| `css/tokens.css` | Colors, type and spacing. **The file to change for another project** |
| `css/system.css` | Base styles and components, the same for every project |
| `css/site.css` | What only this page has |
| `css/docs.css`, `css/docs.js` | The layout and the search of the documentation |
| `book/` | mdBook settings and the page template of the documentation. Not published |
| `brand/` | The mascot and the logo |
| `img/`, `fonts/` | Compressed pictures, and the two fonts with their licenses |
| `tools/` | Makes the pictures and the documentation. Not published |

## Documentation

The pages are Markdown files in `docs/`, readable on GitHub too. `docs/SUMMARY.md` is the menu: a page
that is not in it is not published. `make docs` builds them into `site/docs` and stops on a link that
goes nowhere.

- Link to other pages with the `.md` file, so the link works in both places.
- Something that is not released yet starts with "From" and the version it will
  be in.
- `make docs-pictures` makes the screenshots in `docs/img` again.

## Publishing

`.github/workflows/pages.yml` publishes this folder and the documentation when either changes on
`master`.

1. **Settings > Pages > Build and deployment**: set the source to **GitHub Actions**.
2. **Settings > Pages > Custom domain**: enter the domain and save.
3. Point the domain at GitHub:

   | Name | Type | Value |
   |---|---|---|
   | `@` | A | `185.199.108.153`, `185.199.109.153`, `185.199.110.153`, `185.199.111.153` |
   | `@` | AAAA | `2606:50c0:8000::153`, `2606:50c0:8001::153`, `2606:50c0:8002::153`, `2606:50c0:8003::153` |
   | `www` | CNAME | `xblackbytesx.github.io` |

4. Turn on **Enforce HTTPS** once GitHub offers it.
5. Run the **Website** workflow once more, so the page's own links use the new address.

GitHub Pages serves one domain per repository. Let any other domain redirect to it at your
registrar. `SITE_URL` in `index.html` is filled in from the Pages settings.

## Pictures

`make site-pictures` makes them all again: the app slices the built-in oni and takes the screenshots,
and `tools/pictures.py` crops them. Run it when the look of the app changes. `make oni` sculpts the
model itself with `tools/oni.py`, for when you change its shape, and the daruma with `tools/daruma.py`.

`img/social.png` (1200 x 630) and `img/touch-icon.png` (180 x 180) are browser screenshots of
`tools/social.html` and `tools/touch-icon.html`.

## Rules

- Mobile first. Let content set the size, then use a container query. No media queries on width.
- Colors come from the surface (`data-surface`), so text always has enough contrast.
- Movement only for people who have not asked for less of it, and the page works without it.
- Say what the app does today. No promises and no superlatives.
