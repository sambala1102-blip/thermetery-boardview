from __future__ import annotations

from pathlib import Path
import re
import sys

root = Path(sys.argv[1])
canvas_path = root / "src" / "board_canvas.py"
viewer_path = root / "src" / "viewer.py"
panels_path = root / "src" / "ui_panels.py"

canvas = canvas_path.read_text(encoding="utf-8")
viewer = viewer_path.read_text(encoding="utf-8")
panels = panels_path.read_text(encoding="utf-8")

# Both CPU and GL canvases start with an empty selected-net overlay.
canvas = canvas.replace(
    '        self._selected_net: Optional[str] = None\n',
    '        self._selected_net: Optional[str] = None\n'
    '        self._net_nodes = ()\n'
    '        self._net_highlight = set()\n',
)
canvas = canvas.replace(
    '            self._selected_net: Optional[str] = None\n',
    '            self._selected_net: Optional[str] = None\n'
    '            self._net_nodes = ()\n'
    '            self._net_highlight = set()\n',
)
if (not re.search(r"(?m)^        self\._net_nodes = \(\)$", canvas)
        or not re.search(r"(?m)^            self\._net_nodes = \(\)$", canvas)):
    raise SystemExit("Could not initialize selected-net state in both render tiers")


def replace_once(source: str, old: str, new: str, label: str) -> str:
    count = source.count(old)
    if count != 1:
        raise SystemExit(f"{label}: expected exactly one match, found {count}")
    return source.replace(old, new, 1)


# 1) Make the selected-net state explicit and independent of trace rendering.
# The board model's signals map contains (reference designator, pin name).
cpu_old = '''    def set_selected_net(self, net_name: Optional[str]) -> None:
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
cpu_new = '''    def set_selected_net(self, net_name: Optional[str]) -> None:
        self._selected_net = net_name
        nodes = self.board.signals.get(net_name, ()) if net_name else ()
        self._net_nodes = tuple(nodes)
        self._net_highlight = {
            refdes for refdes, _pin in self._net_nodes
            if refdes in self.board.components
        }
        self._highlight = (
            set(getattr(self, "_manual_highlight", set()))
            | self._net_highlight
        )
        # Repaint even with Traces OFF: net/component/pin highlighting is
        # a board-view feature, not a trace-topology feature.
        self._redraw()
'''
canvas = replace_once(canvas, cpu_old, cpu_new, "CPU selected-net state")

# BoardCanvasGL is a separate CanvasCommon subclass. Give it the same API.
gl_old = '''        def set_selected_net(self, net_name: Optional[str]) -> None:
            if net_name == self._selected_net:
                return
            self._selected_net = net_name
            if self._show_traces:
                self._schedule_redraw()
'''
gl_new = '''        def set_selected_net(self, net_name: Optional[str]) -> None:
            self._selected_net = net_name
            nodes = self.board.signals.get(net_name, ()) if net_name else ()
            self._net_nodes = tuple(nodes)
            self._net_highlight = {
                refdes for refdes, _pin in self._net_nodes
                if refdes in self.board.components
            }
            self._highlight = (
                set(getattr(self, "_manual_highlight", set()))
                | self._net_highlight
            )
            self._schedule_redraw()
'''
canvas = replace_once(canvas, gl_old, gl_new, "GL selected-net state")

# Ensure a new board clears the old net state in both render tiers.
canvas = canvas.replace(
    '        self._selected_net = None\n        self._show_traces = False\n',
    '        self._selected_net = None\n        self._net_nodes = ()\n        self._net_highlight = set()\n        self._show_traces = False\n',
)
canvas = canvas.replace(
    '            self._selected_net = None\n            self._show_traces = False\n',
    '            self._selected_net = None\n            self._net_nodes = ()\n            self._net_highlight = set()\n            self._show_traces = False\n',
)
# There are two set_board implementations; both must be reset.
if (len(re.findall(r"(?m)^ {8}self\._net_nodes = \(\)$", canvas)) != 2
        or len(re.findall(r"(?m)^ {12}self\._net_nodes = \(\)$", canvas)) != 2):
    raise SystemExit("Expected to reset net selection in both render tiers")

# Preserve the existing manual-highlight API while keeping net highlights.
canvas = re.sub(
    r'(?m)^    def highlight\(self, refdeses: List\[str\]\) -> None:\n'
    r'(?:        .*\n|[ \t]*\n)*?'
    r'(?=^    def \w+\s*\(|^class \w+|\Z)',
    '''    def highlight(self, refdeses: List[str]) -> None:
        self._manual_highlight = set(refdeses)
        self._highlight = (
            self._manual_highlight
            | set(getattr(self, "_net_highlight", set()))
        )
        if refdeses:
            first = self.board.components.get(refdeses[0])
            if first:
                if first.layer != self._view_layer:
                    self.set_view_layer(first.layer)
                if self.zoom > 1.5:
                    self._center_on(first.x, first.y)
        self._redraw()


''',
    canvas,
)

# 2) Draw every pin belonging to the selected net, on the currently viewed
# outer layer. This is separate from the selected component's own pin marks.
cpu_pin_helper = '''    def _draw_net_pins(self, w: int, h: int) -> None:
        if not self._net_nodes or self._view_layer not in ("TOP", "BOTTOM"):
            return
        radius = max(3.0, 2.0 * (self.zoom ** 0.25))
        for refdes, pin_name in self._net_nodes:
            comp = self.board.components.get(refdes)
            if not comp or comp.layer != self._view_layer:
                continue
            shape = self.board.shapes.get(comp.shape)
            if not shape:
                continue
            theta = math.radians(comp.rotation)
            ct, st = math.cos(theta), math.sin(theta)
            for name, dx, dy in shape.pins:
                if name != pin_name:
                    continue
                wx = comp.x + dx * ct - dy * st
                wy = comp.y + dx * st + dy * ct
                sx, sy = self._project(wx, wy, w, h)
                if -radius <= sx <= w + radius and -radius <= sy <= h + radius:
                    self.create_oval(
                        sx - radius - 1, sy - radius - 1,
                        sx + radius + 1, sy + radius + 1,
                        outline="#ffffff", width=1.5,
                    )
                    self.create_oval(
                        sx - radius, sy - radius, sx + radius, sy + radius,
                        fill="#ffe45b", outline="",
                    )
                break


'''
cpu_anchor = '''    def _draw_pins(self, c: Component, w: int, h: int) -> None:
'''
canvas = replace_once(canvas, cpu_anchor, cpu_pin_helper + cpu_anchor,
                      "CPU net-pin drawing helper")

cpu_call = '''            if self._selected_refdes:
                c = self.board.components.get(self._selected_refdes)
'''
if cpu_call not in canvas:
    raise SystemExit("Could not locate CPU redraw insertion point")
canvas = canvas.replace(
    cpu_call,
    '''            self._draw_net_pins(w, h)

            if self._selected_refdes:
                c = self.board.components.get(self._selected_refdes)
''',
    1,
)

gl_pin_helper = '''        def _draw_net_pins_gl(self, canvas, w: int, h: int) -> None:
            if not self._net_nodes or self._view_layer not in ("TOP", "BOTTOM"):
                return
            radius = max(3.0, 2.0 * (self.zoom ** 0.25))
            fill = _skia.Paint()
            fill.setAntiAlias(True)
            fill.setColor(self._hex_to_skia("#ffe45b"))
            ring = _skia.Paint()
            ring.setAntiAlias(True)
            ring.setStyle(_skia.Paint.Style.kStroke_Style)
            ring.setStrokeWidth(1.5)
            ring.setColor(self._hex_to_skia("#ffffff"))
            for refdes, pin_name in self._net_nodes:
                comp = self.board.components.get(refdes)
                if not comp or comp.layer != self._view_layer:
                    continue
                shape = self.board.shapes.get(comp.shape)
                if not shape:
                    continue
                theta = math.radians(comp.rotation)
                ct, st = math.cos(theta), math.sin(theta)
                for name, dx, dy in shape.pins:
                    if name != pin_name:
                        continue
                    wx = comp.x + dx * ct - dy * st
                    wy = comp.y + dx * st + dy * ct
                    sx, sy = self._project(wx, wy, w, h)
                    if -radius <= sx <= w + radius and -radius <= sy <= h + radius:
                        canvas.drawCircle(sx, sy, radius + 1, ring)
                        canvas.drawCircle(sx, sy, radius, fill)
                    break


'''
gl_anchor = '''        def _draw_pins_gl(
'''
canvas = replace_once(canvas, gl_anchor, gl_pin_helper + gl_anchor,
                      "GL net-pin drawing helper")
gl_call = '''            if self._selected_refdes:
                c = self.board.components.get(self._selected_refdes)
'''
# Replace only occurrence inside GL redraw, using the redraw block as a scope.
gl_redraw_start = canvas.find("        def redraw(self) -> None:", canvas.find("class BoardCanvasGL"))
gl_redraw_end = canvas.find("        def ", gl_redraw_start + 20)
if gl_redraw_start < 0:
    raise SystemExit("Could not find GL redraw method")
gl_block = canvas[gl_redraw_start:]
gl_block = replace_once(
    gl_block,
    gl_call,
    '''            self._draw_net_pins_gl(canvas, w, h)

            if self._selected_refdes:
                c = self.board.components.get(self._selected_refdes)
''',
    "GL net-pin overlay call",
)
canvas = canvas[:gl_redraw_start] + gl_block

# 3) Scale labels with the actual view zoom, not just a narrow 7–18 px clamp.
# CPU footprint labels, CPU dot labels, and GL labels all use this curve.
canvas = re.sub(
    r'font_size = \(max\(7, min\(18, int\(9 \* \(self\.zoom \*\* 0\.45\)\)\)\)\s*'
    r'if label else max\(8, min\(11,\s*int\(min\(poly_w, poly_h\) / 12\)\)\) \)',
    'font_size = (max(8, min(30, int(10 * (self.zoom ** 0.65))))\n'
    '                                 if label else max(8, min(26, int(8 * (self.zoom ** 0.60)))) )',
    canvas,
)
# If the V1.1 patch left the original CPU formula in place, update that too.
canvas = canvas.replace(
    'font_size = 9 if label else max(8, min(11,\n'
    '                                                            int(min(poly_w, poly_h) / 12)))',
    'font_size = (max(8, min(30, int(10 * (self.zoom ** 0.65))))\n'
    '                                 if label else max(8, min(26, int(8 * (self.zoom ** 0.60)))))',
)
canvas = canvas.replace(
    'font=("Consolas", max(7, min(18, int(9 * (self.zoom ** 0.45)))), "bold"),',
    'font=("Consolas", max(8, min(30, int(10 * (self.zoom ** 0.65)))), "bold"),',
)
canvas = canvas.replace(
    'font=("Consolas", 9, "bold"),',
    'font=("Consolas", max(8, min(30, int(10 * (self.zoom ** 0.65)))), "bold"),',
)
canvas = canvas.replace(
    'font_size = (max(7.0, min(18.0, 9.0 * (self.zoom ** 0.45)))\n'
    '                                     if want_label else max(\n'
    '                                         8.0, min(11.0, min(poly_w, poly_h) / 12.0),\n'
    '                                     ))',
    'font_size = (max(8.0, min(30.0, 10.0 * (self.zoom ** 0.65)))\n'
    '                                     if want_label else max(\n'
    '                                         8.0, min(26.0, 8.0 * (self.zoom ** 0.60)),\n'
    '                                     ))',
)
# GL fallback dot labels use a cached fixed font; create a zoom-aware font.
canvas = canvas.replace(
    '                font = self._font_label\n'
    '                # Anchor west; baseline-aligned manual offset.',
    '                font = _skia.Font(self._typeface, max(8.0, min(30.0, 10.0 * (self.zoom ** 0.65))))\n'
    '                font.setEdging(_skia.Font.Edging.kAntiAlias)\n'
    '                # Anchor west; baseline-aligned manual offset.',
)
if "max(7, min(18, int(9 * (self.zoom ** 0.45))))" in canvas:
    raise SystemExit("A V1.1 CPU label formula remains unpatched")
if "font_size = 9 if label else" in canvas:
    raise SystemExit("The CPU label formula remains fixed at 9 px")

# 4) Make the info column physically compact at startup, not just its text.
viewer = replace_once(
    viewer,
    '''        info_frame = ttk.Frame(paned)
        paned.add(info_frame, weight=1)
''',
    '''        info_frame = ttk.Frame(paned, width=270)
        info_frame.pack_propagate(False)
        paned.add(info_frame, weight=1)
''',
    "right info panel default width",
)
viewer = replace_once(
    viewer,
    '        paned.add(canvas_frame, weight=6)\n',
    '        paned.add(canvas_frame, weight=8)\n',
    "board canvas width weight",
)

# Reduce both panels' initial vertical footprint and default tree density.
panels = panels.replace('super().__init__(parent, padding=3)',
                        'super().__init__(parent, padding=2)')
panels = panels.replace('self, height=8, font=("Consolas", 9)',
                        'self, height=4, font=("Consolas", 9)')
panels = panels.replace('columns=("net",), show="tree headings", height=8,',
                        'columns=("net",), show="tree headings", height=6,')
panels = panels.replace('self.pins_tree.column("#0", width=80, stretch=False, anchor="w")',
                        'self.pins_tree.column("#0", width=58, stretch=False, anchor="w")')
panels = panels.replace('self.pins_tree.column("net", width=150, stretch=True)',
                        'self.pins_tree.column("net", width=115, stretch=True)')
panels = panels.replace('tree_frame, columns=cols, show="tree headings")',
                        'tree_frame, columns=cols, show="tree headings", height=8)')
panels = panels.replace('self.tree.column("#0", width=65, stretch=False, anchor="w")',
                        'self.tree.column("#0", width=58, stretch=False, anchor="w")')
panels = panels.replace('self.tree.column("pin", width=48, stretch=False)',
                        'self.tree.column("pin", width=42, stretch=False)')
panels = panels.replace('self.tree.column("device", width=85, stretch=True)',
                        'self.tree.column("device", width=72, stretch=True)')
panels = panels.replace('self.tree.column("shape", width=90, stretch=True)',
                        'self.tree.column("shape", width=75, stretch=True)')

# Validate that all requested code paths were actually changed.
required = [
    "def _draw_net_pins(",
    "def _draw_net_pins_gl(",
    "def set_selected_net(self, net_name: Optional[str]) -> None:",
    "info_frame = ttk.Frame(paned, width=270)",
]
for marker in required:
    if marker not in canvas + viewer:
        raise SystemExit(f"Required V1.2 implementation missing: {marker}")

for source, path in ((canvas, canvas_path), (viewer, viewer_path), (panels, panels_path)):
    compile(source, str(path), "exec")
    path.write_text(source, encoding="utf-8", newline="\n")

print("PATCH_V1_2_OK: zoom labels, whole-net component and pin highlighting, compact right panel")
