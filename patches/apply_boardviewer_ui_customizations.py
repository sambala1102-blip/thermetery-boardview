from __future__ import annotations

from pathlib import Path
import re
import sys

root = Path(sys.argv[1])
canvas_path = root / "src" / "board_canvas.py"
viewer_path = root / "src" / "viewer.py"
panels_path = root / "src" / "ui_panels.py"

for path in (canvas_path, viewer_path, panels_path):
    if not path.is_file():
        raise SystemExit(f"Required source file is missing: {path}")

canvas = canvas_path.read_text(encoding="utf-8")
viewer = viewer_path.read_text(encoding="utf-8")
panels = panels_path.read_text(encoding="utf-8")

def replace_once(source: str, old: str, new: str, label: str) -> str:
    count = source.count(old)
    if count != 1:
        raise SystemExit(f"{label}: expected exactly one match, found {count}")
    return source.replace(old, new, 1)

# 1) Board appearance: true black canvas and neutral white component outlines.
canvas = replace_once(canvas, '    BG = "#0d1024"\n',
                      '    BG = "#000000"\n', "canvas background")
canvas = replace_once(canvas, '    TOP_COLOR = "#5b8fff"\n',
                      '    TOP_COLOR = "#ffffff"\n', "TOP component outline")
canvas = replace_once(canvas, '    BOTTOM_COLOR = "#ff6b5b"\n',
                      '    BOTTOM_COLOR = "#ffffff"\n', "BOTTOM component outline")
canvas = replace_once(canvas, '    SELECTED_OUTLINE = "#22ddee"\n',
                      '    SELECTED_OUTLINE = "#ffffff"\n', "selected outline")

# 2) A selected net highlights every component that has at least one pin
#    on that net. Keep any independent/manual highlights intact.
old_net = '''    def set_selected_net(self, net_name: Optional[str]) -> None:
        if net_name == self._selected_net:
            return
        self._selected_net = net_name
        if self._show_traces:
            self._redraw()
'''
new_net = '''    def set_selected_net(self, net_name: Optional[str]) -> None:
        if net_name == self._selected_net:
            return
        self._selected_net = net_name
        nodes = self.board.signals.get(net_name, ()) if net_name else ()
        self._net_highlight = {refdes for refdes, _pin in nodes
                               if refdes in self.board.components}
        self._highlight = (set(getattr(self, "_manual_highlight", set()))
                           | self._net_highlight)
        # Component highlighting must work even when trace rendering is off.
        self._redraw()
'''
canvas = replace_once(canvas, old_net, new_net, "selected-net component highlighting")

# Preserve the existing public highlight() API used by other viewer tools.
highlight_pattern = re.compile(
    r'(?m)^    def highlight\(self, refdeses: List\[str\]\) -> None:\n'
    r'(?:        .*\n|[ \t]*\n)*?'
    r'(?=^    def \w+\s*\(|^class \w+|\Z)'
)
matches = list(highlight_pattern.finditer(canvas))
if len(matches) < 1:
    raise SystemExit("Could not find Canvas highlight() method")
replacement = '''    def highlight(self, refdeses: List[str]) -> None:
        self._manual_highlight = set(refdeses)
        self._highlight = (self._manual_highlight
                           | set(getattr(self, "_net_highlight", set())))
        if refdeses:
            first = self.board.components.get(refdeses[0])
            if first:
                if first.layer != self._view_layer:
                    self.set_view_layer(first.layer)
                if self.zoom > 1.5:
                    self._center_on(first.x, first.y)
        self._redraw()


'''
canvas = highlight_pattern.sub(replacement, canvas)
if not compile(canvas, str(canvas_path), "exec"):
    raise SystemExit("Canvas syntax validation failed")

# 3) Component designators scale with zoom in both CPU and Skia renderers.
canvas = replace_once(
    canvas,
    '                    font_size = 9 if label else max(8, min(11,\n'
    '                                                            int(min(poly_w, poly_h) / 12)))\n',
    '                    font_size = (max(7, min(18, int(9 * (self.zoom ** 0.45))))\n'
    '                                 if label else max(8, min(11,\n'
    '                                     int(min(poly_w, poly_h) / 12))) )\n',
    "CPU component label zoom scaling",
)
canvas = replace_once(
    canvas,
    '                fill=label_color, font=("Consolas", 9, "bold"),\n',
    '                fill=label_color,\n'
    '                font=("Consolas", max(7, min(18, int(9 * (self.zoom ** 0.45)))), "bold"),\n',
    "CPU small-component label zoom scaling",
)
canvas = replace_once(
    canvas,
    '                        font_size = 9.0 if want_label else max(\n'
    '                            8.0, min(11.0, min(poly_w, poly_h) / 12.0),\n'
    '                        )\n',
    '                        font_size = (max(7.0, min(18.0, 9.0 * (self.zoom ** 0.45)))\n'
    '                                     if want_label else max(\n'
    '                                         8.0, min(11.0, min(poly_w, poly_h) / 12.0),\n'
    '                                     ))\n',
    "Skia component label zoom scaling",
)

# 4) Put the board canvas first and the information notebook on the right.
layout_pattern = re.compile(
    r'(?ms)^        # Main paned layout:.*?'
    r'(?=^        # Status bar)'
)
layout_matches = list(layout_pattern.finditer(viewer))
if len(layout_matches) != 1:
    print("DEBUG_VIEWER_CLASSES:")
    for n, line in enumerate(viewer.splitlines(), 1):
        if re.match(r"^class ", line) or any(k in line for k in (
            "Panedwindow", "Notebook(", "ComponentInfoPanel", "NetInfoPanel",
            "make_board_canvas", "canvas_frame", "info_frame", "BoardTab",
        )):
            print(f"{n}: {line}")
    print("DEBUG_SOURCE_PY_FILES:")
    for candidate in sorted((root / "src").glob("*.py")):
        print(candidate.name)
    raise SystemExit(
        "Could not uniquely locate main paned layout in viewer.py "
        f"(found {len(layout_matches)}); see DEBUG output."
    )
new_layout = '''        # Main paned layout: board canvas on the left, info tabs on the right.
        paned = ttk.Panedwindow(self, orient="horizontal")
        paned.pack(fill="both", expand=True, padx=4, pady=4)

        canvas_frame = ttk.Frame(paned)
        paned.add(canvas_frame, weight=6)
        self.canvas = make_board_canvas(canvas_frame, self.board)
        self.canvas.pack(fill="both", expand=True)
        self.canvas.set_traces_change_callback(self._on_traces_change)

        info_frame = ttk.Frame(paned)
        paned.add(info_frame, weight=1)
        self.info_tabs = ttk.Notebook(info_frame)
        self.info_tabs.pack(fill="both", expand=True)

        self.comp_panel = ComponentInfoPanel(
            self.info_tabs, self.board,
            on_pin_select=self._on_comp_panel_pin_pick,
        )
        self.info_tabs.add(self.comp_panel, text="Component")

        self.net_panel = NetInfoPanel(
            self.info_tabs, self.board,
            on_pin_jump=self._on_net_panel_jump,
        )
        self.info_tabs.add(self.net_panel, text="Net")

'''
viewer = layout_pattern.sub(new_layout, viewer)

# 5) Reduce the default density of the two information lists.
panels = panels.replace('super().__init__(parent, padding=6)',
                        'super().__init__(parent, padding=3)')
panels = replace_once(
    panels,
    'self, columns=("net",), show="tree headings", height=10,\n',
    'self, columns=("net",), show="tree headings", height=8,\n',
    "component pin list height",
)
panels = replace_once(
    panels,
    'self.pins_tree.column("net", width=240, stretch=True)\n',
    'self.pins_tree.column("net", width=150, stretch=True)\n',
    "component net column width",
)
panels = replace_once(
    panels,
    'self.tree.column("#0", width=80, stretch=False, anchor="w")\n'
    '        self.tree.column("pin", width=60, stretch=False)\n'
    '        self.tree.column("layer", width=30, stretch=False, anchor="center")\n'
    '        self.tree.column("device", width=120, stretch=True)\n'
    '        self.tree.column("shape", width=140, stretch=True)\n',
    'self.tree.column("#0", width=65, stretch=False, anchor="w")\n'
    '        self.tree.column("pin", width=48, stretch=False)\n'
    '        self.tree.column("layer", width=24, stretch=False, anchor="center")\n'
    '        self.tree.column("device", width=85, stretch=True)\n'
    '        self.tree.column("shape", width=90, stretch=True)\n',
    "net list column widths",
)

for source, path in ((canvas, canvas_path), (viewer, viewer_path), (panels, panels_path)):
    compile(source, str(path), "exec")
    path.write_text(source, encoding="utf-8", newline="\\n")

print("PATCH_OK: black canvas, white component outlines, zoom-scaled labels, "
      "right-side compact panels, and whole-net component highlighting")
