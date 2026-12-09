Inter Tight 4.x (Regular, SemiBold), from Google Fonts, under the SIL Open
Font License 1.1 (OFL.txt).

Modified for Lookout: the private use area (U+E000 to U+F8FF) is unmapped
from the cmap tables, so the Phosphor icon font, which uses those code
points, is drawn instead of Inter's own glyphs there. No glyph is changed.
The script that did it: scripts/strip-pua.js.
