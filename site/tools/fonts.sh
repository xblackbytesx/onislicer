#!/bin/sh
# Cuts the two fonts down to the characters the site uses. Needs `pip install fonttools brotli` and
# DelaGothicOne-Regular.ttf and MPLUS2[wght].ttf from https://github.com/google/fonts (ofl/).
#   fonts.sh <DelaGothicOne-Regular.ttf> <MPLUS2[wght].ttf> <output folder>
set -eu
LATIN="U+0020-007E,U+00A0-00FF,U+2013,U+2018-201D,U+2022,U+2026,U+2190-2193,U+00B5,U+03BC"
JAPANESE="鬼は内泣いた赤"
cut() { pyftsubset "$1" --unicodes="$LATIN" --text="$JAPANESE" --layout-features="kern,liga,mark,mkmk,ccmp,locl,tnum" --flavor=woff2 --output-file="$2"; }
cut "$1" "$3/dela.woff2"
cut "$2" "$3/mplus2.woff2"
