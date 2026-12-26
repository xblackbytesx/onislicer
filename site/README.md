# The OniSlicer website

Plain HTML and CSS. No JavaScript, no build step, and nothing loaded from another site.
`make site` shows it on <http://localhost:8000>.

| Path | What it is |
|---|---|
| `index.html` | The page |
| `design.html` | Every part of the design system on one page |
| `css/tokens.css` | Colors, type and spacing. **The file to change for another project** |
| `css/system.css` | Base styles and components, the same for every project |
| `css/site.css` | What only this page has |
| `brand/` | The mascot and the logo |
| `img/`, `fonts/` | Compressed pictures, and the two fonts with their licenses |
| `tools/` | Makes the pictures. Not published |

## Publishing

`.github/workflows/pages.yml` publishes this folder when it changes on `master`.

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

`make site-pictures` makes them all again: `tools/oni.py` sculpts the mascot, the app slices it and
takes the screenshots, and `tools/pictures.py` crops them. Run it when the look of the app changes.

`img/social.png` (1200 x 630) and `img/touch-icon.png` (180 x 180) are browser screenshots of
`tools/social.html` and `tools/touch-icon.html`.

## Rules

- Mobile first. Let content set the size, then use a container query. No media queries on width.
- Colors come from the surface (`data-surface`), so text always has enough contrast.
- Movement only for people who have not asked for less of it, and the page works without it.
- Say what the app does today. No promises and no superlatives.
