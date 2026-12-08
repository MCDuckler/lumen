MacShell's monochrome glyphs (https://github.com/0-ss/MacShell, MIT License, Copyright (c) 2026 Rickky),
converted to SVG unchanged: `glyph2svg.js` runs the `component Glyph` onPaint code of MacShell/MacBar.qml
against a recording Canvas 2D context. White (#fff) is the ink; lumen_shell::glyphs recolours it.

    node glyph2svg.js glyph.qml OUTDIR   # glyph.qml = the `component Glyph: Canvas { … }` block
