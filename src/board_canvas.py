# SPDX-License-Identifier: LGPL-3.0-or-later
# Copyright (C) 2026 Thermetery Technology LLC
"""
Shared board-rendering core: the two render-tier canvas classes and the
startup factory that picks between them.

  Tier 1  BoardCanvasGL   pyopengltk OpenGLFrame + Skia GrDirectContext —
                          sub-10 ms frames at heavy zoom on 13k+ trace
                          boards. Only defined when pyopengltk + PyOpenGL
                          + skia-python are all importable.
  Tier 2  BoardCanvasCPU  tk.Canvas + optional Skia CPU surface for the
                          trace layer; falls back to per-segment tk lines
                          when Skia/numpy are missing.

Both classes share `CanvasCommon` (projection application, hit-testing,
measurement tool, selection/callback API) and expose the identical public
surface, so `make_board_canvas` can swap tiers invisibly to the app.

Used by both the maintained viewer (`src/viewer.py`) and the experimental
repair walker (`src/walker.py`) — this module is the single home for code
that was previously copy-pasted between them.
"""

import math
import os
import threading
import time
import traceback
from typing import Any, Callable, Dict, List, Optional, Set, Tuple

import tkinter as tk

from .parsers.boardview import BoardModel, Component
from .units import (MILS_PER_MM, pin_min_distance, shape_outline_bbox,
                    shape_pin_pitch,
                    units_per_mm_for_span)

# Optional Skia + numpy stack for fast trace rendering. The trace layer
# can have 40 k+ segments; tk.Canvas's per-line round-trip makes that
# unworkable. With Skia we render the whole frame to an off-screen surface
# (~30-50 ms), composite the premultiplied-alpha output onto the canvas
# background colour in numpy, build a binary PPM byte string, and hand it
# to tk.PhotoImage(data=ppm) — that path uses Tcl's C image loader (~10 ms
# for 1920×1080) and avoids the 2-second-per-frame ImageTk un-premul cost.
# Falls back to the tk-line path if any dep is missing.
try:
    import numpy as _np
    import skia as _skia
    _SKIA_AVAILABLE = True
except ImportError:
    _SKIA_AVAILABLE = False


# Optional GPU rendering stack: pyopengltk's OpenGLFrame + Skia's GL
# backend. When available the BoardCanvasGL class subclasses OpenGLFrame
# and drives a Skia GrDirectContext-backed surface for sub-10ms frames
# even at heavy zoom on 13k+ trace boards. Falls through to BoardCanvasCPU
# (the CPU+PPM path) if either pyopengltk or PyOpenGL is missing,
# or if the GL probe at startup fails.
try:
    from pyopengltk import OpenGLFrame as _OpenGLFrame  # type: ignore
    from OpenGL import GL as _GL  # type: ignore
    _GL_AVAILABLE = _SKIA_AVAILABLE  # GL path needs skia too
except ImportError:
    _OpenGLFrame = None  # type: ignore
    _GL = None  # type: ignore
    _GL_AVAILABLE = False

# ----- Layer palette ------------------------------------------------------

# ----- Colour theme ---------------------------------------------------------
# Black canvas; everything on it is white, yellow or red (no blues, greens
# or cyans). All canvas colours live here so the look can be changed in one
# place. Roles: component outlines are white on both sides, a highlighted
# component is filled yellow, the selected component is outlined red, and
# pins that belong to the selected net light up yellow with a white ring.
THEME_BG = "#000000"
THEME_OUTLINE = "#ffffff"           # component outlines, TOP and BOTTOM
THEME_HIGHLIGHT = "#ffe45b"         # highlighted component fill / net pins
THEME_SELECTED = "#ff4040"          # selected component outline
THEME_SELECTED_PIN = "#ff3b3b"
THEME_GHOST = "#3d3d3d"             # components seen from an inner layer
THEME_VIA = "#ff9a3c"
THEME_LABEL_TOP = "#8c8c8c"
THEME_LABEL_BOTTOM = "#8c8c8c"
THEME_LABEL_HIGHLIGHT = "#ffffcc"
THEME_LABEL_SELECTED = "#ffffff"
THEME_PIN_NAME = "#ffffff"
THEME_STATUS_TEXT = "#cccccc"

# Per-layer colors used by both the CPU and GL trace renderers. Inner layers
# come from a 6-entry palette cycled by the index in the layer name; the
# outer copper keeps a TOP=white / BOTTOM=red identity.
# Each tuple is (bright, dim) — bright is for the highlighted-net overlay,
# dim is for the all-traces background. The cross-layer highlight uses
# the bright variant for the *currently-viewed* layer's TRACE_HIGHLIGHT
# (yellow), and the bright palette color for off-current-layer segments
# so it's still obvious which layer a stretch of trace is on.
_LAYER_OUTER = {
    "TOP":    ("#ffffff", "#555555"),
    "BOTTOM": ("#ff6b5b", "#3a1c14"),
}


LABEL_MIN_PX = 7
LABEL_MAX_PX = 220
_LABEL_H_FRAC = 0.7       # font size / box height
_LABEL_CHAR_W = 0.62      # average glyph width / font size (monospace-ish)


def fit_label_font(text: str, box_w: float, box_h: float,
                   min_px: int = LABEL_MIN_PX,
                   max_px: int = LABEL_MAX_PX):
    """Integer font size that lets ``text`` fit inside a component's
    on-screen box, or ``None`` when it would be unreadable (< min_px) so
    the caller hides the label. Pure function, no GUI dependency."""
    if not text or box_w <= 0 or box_h <= 0:
        return None
    by_height = box_h * _LABEL_H_FRAC
    by_width = (box_w * 0.92) / (len(text) * _LABEL_CHAR_W)
    size = int(min(by_height, by_width, max_px))
    return size if size >= min_px else None


LABEL_BIG_PX = 36          # labels this big are drawn dimmer (like the old viewer)
THEME_LABEL_BIG = "#8c8c8c"


def fit_label_oriented(text: str, box_w: float, box_h: float):
    """Like fit_label_font but also tries the text rotated 90 degrees
    (reading bottom-to-top) for tall, narrow parts. Returns
    (size_px, rotated) or None when neither orientation is readable."""
    flat = fit_label_font(text, box_w, box_h)
    rot = fit_label_font(text, box_h, box_w)
    if flat is None and rot is None:
        return None
    if rot is not None and (flat is None or rot > flat):
        return rot, True
    return flat, False


_LAYER_INNER_PALETTE = [
    ("#ffe45b", "#4d4418"),  # yellow
    ("#ff9a3c", "#4d2d10"),  # orange
    ("#ff6b8a", "#4d1c28"),  # rose
    ("#e8d8a8", "#403a28"),  # sand
    ("#ffc87a", "#4d3a20"),  # peach
    ("#ff8a5b", "#4d2a1c"),  # coral
]


def layer_color(layer: str, *, dim: bool = False) -> str:
    """Return the palette color for a layer name. `dim=False` gives the
    bright (highlight) tone, `dim=True` gives the muted background tone.
    Unknown layer names fall back to TOP."""
    if layer in _LAYER_OUTER:
        bright, dimmed = _LAYER_OUTER[layer]
        return dimmed if dim else bright
    if layer.startswith("INNER_"):
        try:
            idx = int(layer.split("_", 1)[1]) - 1
        except (ValueError, IndexError):
            idx = 0
        bright, dimmed = _LAYER_INNER_PALETTE[idx % len(_LAYER_INNER_PALETTE)]
        return dimmed if dim else bright
    bright, dimmed = _LAYER_OUTER["TOP"]
    return dimmed if dim else bright


def available_layers_for(board: BoardModel) -> List[str]:
    """Layers the user can switch the viewport to. Always at least
    [TOP, BOTTOM] — the data model's `Component.layer` is constrained to
    those two regardless of how many copper layers a board has. Boards
    with a built trace topology contribute their `_layer_names` so inner
    copper (INNER_1..N on multi-layer GPU PCBs) shows up too.

    The topology is NOT built here — that's a 3-6 s scan we don't want
    to trigger just to populate a dropdown. We only read `_layer_names`
    if the topology was already cached (i.e. the user has enabled the
    trace overlay at least once); before that, the dropdown shows just
    TOP/BOTTOM. This matches the UX where inner-layer view is only
    meaningful once you can actually see traces."""
    base = ["TOP", "BOTTOM"]
    topo = getattr(board, "_topology", None)
    if topo is None:
        return base
    extra = list(getattr(topo, "_layer_names", []) or [])
    if not extra:
        return base
    seen = set(base)
    out = list(base)
    for name in extra:
        if name not in seen:
            out.append(name)
            seen.add(name)
    return out

def _segments_by_layer(topo) -> Dict[str, list]:
    """Per-layer partition of `topo.segments`, built lazily and cached on
    the topology object (mirroring the GL tier's `_gl_seg_arrays` pattern).
    The CPU tier's dimmed-traces phase previously re-scanned the full
    segment list on every frame — at drag/zoom rates on a 40k-segment
    board most of that work filtered out other layers' segments."""
    cache = getattr(topo, "_segs_by_layer", None)
    if cache is None:
        cache = {}
        for seg in topo.segments:
            cache.setdefault(seg.layer, []).append(seg)
        topo._segs_by_layer = cache
    return cache


# ----- Shared canvas behavior ---------------------------------------------


class _PinTooltip:
    """Small borderless popup shown next to the mouse while it rests on a
    pad: part name, pin, net and the part's pin list (like the old viewer)."""

    def __init__(self, owner: "tk.Misc") -> None:
        self._owner = owner
        self._top: Optional[tk.Toplevel] = None
        self._head: Optional[tk.Label] = None
        self._body: Optional[tk.Label] = None
        self.visible = False

    def _ensure(self) -> None:
        if self._top is not None:
            return
        top = tk.Toplevel(self._owner)
        top.withdraw()
        top.overrideredirect(True)
        try:
            top.attributes("-topmost", True)
        except tk.TclError:
            pass
        frame = tk.Frame(top, background="#ffffff", highlightthickness=1,
                         highlightbackground="#8a8a8a")
        frame.pack()
        self._head = tk.Label(frame, background="#ffffff", foreground="#000000",
                              font=("Segoe UI", 10, "bold"), anchor="w",
                              justify="left")
        self._head.pack(fill="x", padx=8, pady=(6, 0))
        self._body = tk.Label(frame, background="#ffffff", foreground="#222222",
                              font=("Consolas", 9), anchor="w", justify="left")
        self._body.pack(fill="x", padx=8, pady=(0, 6))
        self._top = top

    def show(self, x_root: int, y_root: int, head: str, body: str) -> None:
        self._ensure()
        assert self._top and self._head and self._body
        self._head.config(text=head)
        self._body.config(text=body)
        self._top.update_idletasks()
        tw, th = self._top.winfo_reqwidth(), self._top.winfo_reqheight()
        sw, sh = self._top.winfo_screenwidth(), self._top.winfo_screenheight()
        x = x_root + 16
        y = y_root + 16
        if x + tw > sw:
            x = max(0, x_root - tw - 8)
        if y + th > sh:
            y = max(0, y_root - th - 8)
        self._top.geometry(f"+{x}+{y}")
        self._top.deiconify()
        self.visible = True

    def hide(self) -> None:
        if self._top is not None and self.visible:
            self._top.withdraw()
        self.visible = False


class CanvasCommon:
    """Behavior shared verbatim by BoardCanvasCPU and BoardCanvasGL:
    view/projection transforms, hit-testing, the measurement tool, and
    the selection/callback surface. Subclasses must provide the painting
    pipeline (`_redraw` / `redraw`), `_schedule_redraw`, `_project` /
    `_unproject`, and initialise the instance state these methods read
    (see either subclass's `__init__`).

    Extracted from the previously copy-pasted CPU/GL classes — every
    method here was byte-for-byte identical (modulo docstrings) in both
    tiers, verified by AST comparison during the split."""


    DOT_RADIUS = 1.4
    BG = THEME_BG
    TOP_COLOR = THEME_OUTLINE
    BOTTOM_COLOR = THEME_OUTLINE
    HIGHLIGHT = THEME_HIGHLIGHT
    HIGHLIGHT_RING = "#ffffff"
    SELECTED_OUTLINE = THEME_SELECTED
    PIN_COLOR = "#ffff88"
    SELECTED_PIN_COLOR = THEME_SELECTED_PIN
    SELECTED_PIN_RING = "#ffffff"
    TRACE_HIGHLIGHT = "#ffff66"
    TRACE_DIMMED_ZOOM_THRESHOLD = 2.0
    # Via markers: small open circles drawn on top of the trace layer.
    # Click → flip view layer (TOP↔BOTTOM). Cyan because the trace dim
    # palette is blue/red and yellow is reserved for net highlight, so
    # this stays unambiguously a via and not a trace or pad. Drawn only
    # at TRACE_DIMMED_ZOOM_THRESHOLD or higher — at low zoom the markers
    # would salt-and-pepper the board into noise.
    VIA_COLOR = THEME_VIA
    VIA_MARKER_R_PX = 3.5
    VIA_MARKER_THICKNESS_PX = 1.2
    # Click hit-test radius. A bit looser than the visual marker so the
    # user doesn't have to land exactly on the ring. Tighter than the
    # component-pick radius (18 px) so vias only "win" the click race
    # when the cursor is genuinely on a marker.
    VIA_CLICK_RADIUS_PX = 8
    # Faint outline colour used when an inner copper layer is in view.
    # Components live on TOP/BOTTOM only, so on an inner-layer view we
    # render every component as a ghost in this colour for orientation —
    # so the user can see "the trace I'm looking at runs under the
    # CPU socket" without losing the layer they care about.
    GHOST_OUTLINE = THEME_GHOST
    MIN_ZOOM = 0.4
    MAX_ZOOM = 60.0
    WHEEL_FACTOR = 1.32      # per wheel notch (was 1.15)
    DRAG_THRESHOLD_PX = 3
    CLICK_RADIUS_PX = 18
    PIN_CLICK_RADIUS_PX = 10
    # Screen-space tolerance for the component pick: a click within this
    # many px of a component outline edge still counts as inside, so
    # slim chip passives are selectable at any zoom without having to
    # land on the refdes label.
    NEAR_MISS_PX = 6.0
    # "Always show pads" overlay (View menu / P key / Pads toolbar
    # toggle). Pin dots for every component on the viewed outer layer,
    # so a pad can be picked with a single click instead of component-
    # then-pin. Slightly dimmer than the selected component's pins so
    # those still read as the active set.
    ALL_PINS_COLOR = "#d0d0d0"
    # Zoom gate: skip the overlay while the layer's median pin pitch is
    # under this many screen px — the dots would be an unreadable smear
    # (and, on the tk tier, tens of thousands of canvas items). The same
    # threshold is applied per component: a part whose own pitch is
    # below it on screen (a fine-pitch BGA at a zoom where the passives
    # resolve) is neither drawn nor clickable, so a click can't pick an
    # arbitrary pad out of a blob.
    ALL_PINS_MIN_PITCH_PX = 3.0
    # Item budget: pins the overlay may draw per frame. The tk tier
    # creates one canvas item per pin and tk then paints each one
    # (~3 us to create + ~9 us to paint, measured on a 150 % DPI
    # desktop), so ~4k pins keep a full redraw near the 60 ms a
    # drag-pan tolerates. When more resolvable pins than that are in
    # the viewport the budget goes to the parts with the fewest pins
    # first (passives, connectors) and the big BGAs are left out until
    # the user zooms into them — see `_overlay_budget` — so the overlay
    # never flips off wholesale the moment a BGA's pitch resolves. The
    # GL tier draws one drawPoints per footprint and raises this so it
    # effectively never limits (BoardCanvasGL.ALL_PINS_MAX_VISIBLE).
    ALL_PINS_MAX_VISIBLE = 4_000

    # ---- Measurement tool -----------------------------------------------

    @property
    def measure_mode(self) -> bool:
        return self._measure_mode


    def set_measure_change_callback(
        self, cb: Optional[Callable[[], None]],
    ) -> None:
        self._on_measure_change = cb


    def measurement_distance_units(self) -> Optional[float]:
        """Length of the current measurement in raw file units (None if
        fewer than two points are placed). Used by the App's status bar."""
        if len(self._measure_pts) < 2:
            return None
        (x1, y1), (x2, y2) = self._measure_pts[0], self._measure_pts[1]
        return ((x2 - x1) ** 2 + (y2 - y1) ** 2) ** 0.5


    def measurement_distance_preview_units(self) -> Optional[float]:
        """Length from the placed first point to the live hover position
        (None if not in single-point-pending state)."""
        if len(self._measure_pts) != 1 or self._measure_hover is None:
            return None
        (x1, y1) = self._measure_pts[0]
        x2, y2 = self._measure_hover
        return ((x2 - x1) ** 2 + (y2 - y1) ** 2) ** 0.5


    def units_per_mm(self) -> float:
        """Heuristic file-unit-to-mm scale.

        TVW stores coords in centi-mil (1/100,000 inch) -> 3937 u/mm;
        every other supported format normalises to mil (1/1,000 inch)
        -> 39.37 u/mm. The span heuristic lives in units.py (shared
        with board_export.py). Cached after first computation.
        """
        cached = getattr(self, "_units_per_mm_cache", None)
        if cached is not None:
            return cached
        xs = [c.x for c in self.board.components.values()]
        ys = [c.y for c in self.board.components.values()]
        if not xs:
            scale = MILS_PER_MM
        else:
            span = max(max(xs) - min(xs), max(ys) - min(ys))
            scale = units_per_mm_for_span(span)
        self._units_per_mm_cache = scale
        return scale


    def _format_distance(self, d_units: float) -> str:
        """Pretty-print a distance in mm + mil. mm shown to 3 dp above 1 mm,
        as μm below that. Useful for both BGA pin pitches (~0.4 mm) and
        full board diagonals (~300 mm)."""
        upm = self.units_per_mm()
        mm = d_units / upm
        mil = mm * 39.3701
        if mm >= 1.0:
            return f"{mm:.3f} mm  ({mil:.1f} mil)"
        return f"{mm * 1000:.1f} um  ({mil:.2f} mil)"


    # Tab support. A hidden tab keeps its canvas alive (so its zoom, pan,
    # selection and GL context survive) but must not redraw; `set_active`
    # switches painting on and off. `release_resources` is the final call
    # before the widget is destroyed. Class-level defaults so both render
    # tiers get them without touching their __init__.
    _tab_active = True
    _tab_closed = False

    def set_active(self, active: bool) -> None:
        """Show/hide painting. Going inactive stops queued redraws from
        painting; going active repaints once (the board may have changed
        size while hidden)."""
        active = bool(active)
        was = self._tab_active
        self._tab_active = active
        if not active:
            self._hide_hover()
        if active and not was and not self._tab_closed:
            self._schedule_redraw()


    def release_resources(self) -> None:
        """Free renderer resources ahead of `destroy()`. The CPU tier has
        nothing beyond the widget itself; the GL tier overrides this."""
        self._hide_hover()
        self._tab_active = False
        self._tab_closed = True


    @property
    def view_layer(self) -> str:
        return self._view_layer


    @property
    def selected_pin(self) -> Optional[str]:
        return self._selected_pin


    @property
    def selected_refdes(self) -> Optional[str]:
        return self._selected_refdes


    def set_select_callback(self, cb: Callable[[Optional[str]], None]) -> None:
        self._on_select = cb


    def set_layer_change_callback(self, cb: Callable[[str], None]) -> None:
        self._on_layer_change = cb


    def set_pin_select_callback(self, cb: Callable[[Optional[str]], None]) -> None:
        self._on_pin_select = cb


    def set_blank_click_callback(self, cb: Callable[[], None]) -> None:
        """Called after a click on empty board has cleared every
        selection / highlight (the app clears its panels and search
        boxes there)."""
        self._on_blank_click = cb


    def _blank_click(self) -> None:
        """Click on empty board: drop the selected part, pin, net and
        every highlight (net-lit parts and pins go with the net)."""
        had_part = self._selected_refdes is not None
        had_pin = self._selected_pin is not None
        self._selected_refdes = None
        self._selected_pin = None
        self._selected_net = None
        self._highlight = set()
        self._schedule_redraw()
        if had_part and self._on_select:
            self._on_select(None)
        if had_pin and self._on_pin_select:
            self._on_pin_select(None)
        cb = getattr(self, "_on_blank_click", None)
        if cb:
            cb()


    def set_traces_change_callback(
        self, cb: Callable[[bool], None],
    ) -> None:
        self._on_traces_change = cb


    @property
    def show_traces(self) -> bool:
        return self._show_traces


    def set_view_layer(self, layer: str) -> None:
        if layer == self._view_layer:
            return
        if layer not in available_layers_for(self.board):
            return
        self._reorient(lambda: setattr(self, "_view_layer", layer))
        if self._on_layer_change:
            self._on_layer_change(layer)


    def _render_bounds(self) -> Tuple[float, float, float, float]:
        """World bbox after applying rotation. Mirror doesn't change bbox."""
        x0, y0, x1, y1 = self.bounds
        if self._rotation_quadrant % 2 == 0:
            return (x0, y0, x1, y1)
        cx_w = (x0 + x1) / 2
        cy_w = (y0 + y1) / 2
        bw = y1 - y0
        bh = x1 - x0
        return (cx_w - bw / 2, cy_w - bh / 2,
                cx_w + bw / 2, cy_w + bh / 2)


    def _apply_view_transform(self, x: float, y: float) -> Tuple[float, float]:
        """World → rotated/mirrored world coords. Layer flip and user mirror
        are XORed (a board flipped to BOTTOM and then user-mirrored is back to
        un-mirrored). Rotation is screen-CCW for positive quadrants."""
        x0, y0, x1, y1 = self.bounds
        cx_w = (x0 + x1) / 2
        cy_w = (y0 + y1) / 2
        if (self._view_layer == "BOTTOM") ^ self._mirror_x:
            x = x0 + x1 - x
        q = self._rotation_quadrant % 4
        if q == 0:
            return (x, y)
        if q == 1:  # 90° screen-CCW (= 90° world-CW because screen y is flipped)
            return (cx_w + (y - cy_w), cy_w - (x - cx_w))
        if q == 2:
            return (2 * cx_w - x, 2 * cy_w - y)
        return (cx_w - (y - cy_w), cy_w + (x - cx_w))  # 90° screen-CW


    def _invert_view_transform(self, rx: float, ry: float) -> Tuple[float, float]:
        x0, y0, x1, y1 = self.bounds
        cx_w = (x0 + x1) / 2
        cy_w = (y0 + y1) / 2
        q = self._rotation_quadrant % 4
        if q == 0:
            x, y = rx, ry
        elif q == 1:
            x = cx_w - (ry - cy_w)
            y = cy_w + (rx - cx_w)
        elif q == 2:
            x = 2 * cx_w - rx
            y = 2 * cy_w - ry
        else:
            x = cx_w + (ry - cy_w)
            y = cy_w - (rx - cx_w)
        if (self._view_layer == "BOTTOM") ^ self._mirror_x:
            x = x0 + x1 - x
        return (x, y)


    @property
    def mirror_x(self) -> bool:
        """The user's Mirror toggle on its own (BOTTOM's automatic flip is
        not counted; see `is_mirrored` for what is actually drawn)."""
        return self._mirror_x


    @property
    def is_mirrored(self) -> bool:
        """True when the board is currently drawn left-right mirrored.
        BOTTOM mirrors automatically (as if the board were flipped over)
        and the user's Mirror toggle XORs with that, so BOTTOM + Mirror is
        drawn un-mirrored again. Same rule as `_apply_view_transform`."""
        return (self._view_layer == "BOTTOM") ^ self._mirror_x


    def set_mirror_x(self, on: bool) -> None:
        on = bool(on)
        if on == self._mirror_x:
            return
        self._reorient(lambda: setattr(self, "_mirror_x", on))


    def toggle_mirror_x(self) -> None:
        self.set_mirror_x(not self._mirror_x)


    def _measure_status_text(self) -> str:
        d = self.measurement_distance_units()
        d_prev = self.measurement_distance_preview_units()
        if d is not None:
            readout = f"measured: {self._format_distance(d)}"
        elif d_prev is not None:
            readout = (f"preview: {self._format_distance(d_prev)} "
                       "(click for 2nd pt)")
        else:
            readout = "click first point"
        return f"Measure  •  {readout}  •  Esc clears  •  D exits"


    def _layer_indicator(self) -> str:
        """Short text for the viewed layer and whether it is drawn mirrored."""
        mirrored = self.is_mirrored
        if self._view_layer == "TOP":
            return "TOP (mirrored)" if mirrored else "TOP (looking down)"
        return ("BOTTOM (mirrored, as if board flipped)" if mirrored
                else "BOTTOM (not mirrored)")


    def rotate(self, steps: int) -> None:
        """Rotate by `steps` × 90° screen-CCW (negative = CW)."""
        self._reorient(lambda: setattr(
            self, "_rotation_quadrant", (self._rotation_quadrant + steps) % 4
        ))


    def _component_polygon_world(self, c: Component) -> Optional[List[Tuple[float, float]]]:
        shape = self.board.shapes.get(c.shape)
        if not shape or not shape.pins:
            return None
        x0, y0, x1, y1 = shape.bbox()
        if (x1 - x0) < 0.5 and (y1 - y0) < 0.5:
            return None
        # The parser already added a 5% per-axis margin to bbox_override.
        # Adding another 10% here ON TOP (and using max(extent_x, extent_y)
        # for both axes) used to inflate the short axis of elongated chips
        # like DDR4 by ~5× — exactly the same bug class I just fixed in
        # the parser. The pad rule lives in units.shape_outline_bbox
        # (shared with board_export so Android matches): a 5-unit floor,
        # plus any axis thinner than ~0.6 × the shape's min pin pitch is
        # grown to that — TVW 0402/0603 pins sit on one axis, so their
        # bbox is zero wide and the old fixed pad drew a 0.0025 mm sliver
        # nobody could see or click. Memoised on the shape object.
        x0, y0, x1, y1 = shape_outline_bbox(
            shape, self.units_per_mm(), bbox=(x0, y0, x1, y1))
        corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
        theta = math.radians(c.rotation)
        ct, st = math.cos(theta), math.sin(theta)
        return [(c.x + rx * ct - ry * st, c.y + rx * st + ry * ct) for rx, ry in corners]


    def _component_polygon_screen(
        self, c: Component, w: int, h: int
    ) -> Optional[List[Tuple[float, float]]]:
        world = self._component_polygon_world(c)
        if world is None:
            return None
        return [self._project(wx, wy, w, h) for wx, wy in world]


    @staticmethod
    def _bbox_of_points(points: List[Tuple[float, float]]) -> Tuple[float, float, float, float]:
        xs = [p[0] for p in points]
        ys = [p[1] for p in points]
        return (min(xs), min(ys), max(xs), max(ys))


    def _viewport_world(self, w: int, h: int) -> Tuple[float, float, float, float]:
        """Visible region in WORLD coords (after inverting all view xform).
        Used for AABB culling of segments/polylines."""
        u_tl = self._unproject(0, 0)
        u_tr = self._unproject(w, 0)
        u_bl = self._unproject(0, h)
        u_br = self._unproject(w, h)
        rx0 = min(u_tl[0], u_tr[0], u_bl[0], u_br[0])
        rx1 = max(u_tl[0], u_tr[0], u_bl[0], u_br[0])
        ry0 = min(u_tl[1], u_tr[1], u_bl[1], u_br[1])
        ry1 = max(u_tl[1], u_tr[1], u_bl[1], u_br[1])
        return rx0, ry0, rx1, ry1


    def _on_wheel(self, event: tk.Event) -> None:
        self._hide_hover()
        f = self.WHEEL_FACTOR if event.delta > 0 else 1 / self.WHEEL_FACTOR
        self._apply_zoom(event.x, event.y, f)


    def _on_wheel_x11(self, event: tk.Event) -> None:
        self._hide_hover()
        f = self.WHEEL_FACTOR if event.num == 4 else 1 / self.WHEEL_FACTOR
        self._apply_zoom(event.x, event.y, f)


    def _on_press(self, event: tk.Event) -> None:
        self._hide_hover()
        # Take keyboard focus from the Component/Net search boxes so
        # Space, M, R etc. act as shortcuts instead of typing there.
        try:
            self.focus_set()
        except tk.TclError:
            pass
        self._drag_start = (event.x, event.y, self.pan_x, self.pan_y)
        self._has_dragged = False
        self.config(cursor="fleur")


    def _on_drag(self, event: tk.Event) -> None:
        if not self._drag_start:
            return
        x0, y0, p0x, p0y = self._drag_start
        dx, dy = event.x - x0, event.y - y0
        if abs(dx) > self.DRAG_THRESHOLD_PX or abs(dy) > self.DRAG_THRESHOLD_PX:
            self._has_dragged = True
        self.pan_x = p0x + dx
        self.pan_y = p0y + dy
        # Coalesced redraw — bursts of motion events collapse into a
        # single repaint per Tk idle slice. Synchronous _redraw() here
        # was the biggest single source of pan lag on weaker rigs.
        self._schedule_redraw()


    def _on_release(self, event: tk.Event) -> None:
        was_drag = self._has_dragged
        self._drag_start = None
        self._has_dragged = False
        self.config(cursor="")
        if not was_drag:
            self._handle_click(event.x, event.y)


    def _find_via_at(self, cx: int, cy: int) -> Optional[Any]:
        """Hit-test the click against rendered vias. Returns the closest
        Via within VIA_CLICK_RADIUS_PX, or None."""
        return self._nearest_via(cx, cy)[0]


    def _nearest_via(self, cx: int, cy: int) -> Tuple[Optional[Any], float]:
        """(closest Via within VIA_CLICK_RADIUS_PX or None, its screen
        distance in px).

        Gated on `show_traces`: vias aren't drawn when traces are off,
        so they shouldn't be clickable either. Synthetic ratsnest
        topologies have no vias (empty list); the loop short-circuits.

        We don't viewport-cull here — the per-via screen-distance check
        is cheap enough (a few thousand subtractions and a single sqrt
        per visible via) that it stays well under 1 ms even on a
        Z490 with 9 k vias. Skipping cull keeps the code small."""
        none = (None, float("inf"))
        if not self._show_traces:
            return none
        topo = getattr(self.board, "topology", None)
        if topo is None:
            return none
        vias = getattr(topo, "vias", None) or []
        if not vias:
            return none
        w, h = self.winfo_width(), self.winfo_height()
        r = self.VIA_CLICK_RADIUS_PX
        r2 = r * r
        best = None
        best_d2 = r2 + 1
        for v in vias:
            sx, sy = self._project(v.x, v.y, w, h)
            ddx = sx - cx
            ddy = sy - cy
            if abs(ddx) > r or abs(ddy) > r:
                continue
            d2 = ddx * ddx + ddy * ddy
            if d2 < best_d2:
                best_d2 = d2
                best = v
        if best is None:
            return none
        return best, best_d2 ** 0.5


    def _click_via_or_pad(self, cx: int, cy: int) -> bool:
        """First stage of `_handle_click` on both tiers: the via
        punch-through and the all-pins one-click pad pick.

        Vias win over component selection because they are small
        targets and clicking near one is almost always intentional (the
        user wants to "punch through" to the other layer). With the
        all-pins overlay on, a pad is just as small and deliberate a
        target, and on dense boards fan-out / via-in-pad vias sit
        within a few px of pads — so when both are within their click
        radius the CLOSER one wins rather than the via unconditionally
        flipping the layer out from under a pad click. Returns True
        when the click was consumed."""
        via, via_d = self._nearest_via(cx, cy)
        pad = self._find_any_pin_hit(cx, cy) if self._show_all_pins else None
        if pad is not None and (via is None or pad[2] <= via_d):
            self._select_any_pin(pad[0], pad[1])
            return True
        if via is not None:
            self._flip_layer_for_via(via)
            return True
        return False


    def _flip_layer_for_via(self, via: Any) -> None:
        """Click on a via → flip the view to the OTHER side of this via.

        For a 2-layer board (the common case) this is just TOP↔BOTTOM.
        For multi-layer boards (GPU PCBs with INNER_n layers) the via
        is still strictly TOP↔BOTTOM — we don't model inner-layer
        microvias yet — so the flip rule is the same: if currently
        TOP, go to BOTTOM; otherwise go to TOP. An inner-layer view
        flips to TOP (so the user lands on a side the via actually
        traverses).
        """
        cur = self._view_layer
        target = "BOTTOM" if cur == "TOP" else "TOP"
        if target != cur:
            self.set_view_layer(target)


    def _pin_reach_px(self, shape, w: int, h: int) -> float:
        """Click/hover reach of one pin in px: at least PIN_CLICK_RADIUS_PX,
        and at least the drawn pad radius, so any point inside a pad ring
        picks that pad (not just its centre)."""
        floor = max(0.8, 1.2 * (getattr(self, "zoom", 1.0) ** 0.35))
        pad = self._pad_radius_px(self._pad_pitch(shape),
                                  self._px_per_unit(w, h), floor,
                                  self.PAD_PITCH_FRAC_ALL)
        return max(float(self.PIN_CLICK_RADIUS_PX), pad)


    def _find_pin_at(
        self, comp: Component, shape: Any, cx: int, cy: int
    ) -> Optional[str]:
        w, h = self.winfo_width(), self.winfo_height()
        theta = math.radians(comp.rotation)
        ct, st = math.cos(theta), math.sin(theta)
        best_pin: Optional[str] = None
        reach = self._pin_reach_px(shape, w, h)
        best_dist = reach
        for pin_name, dx, dy in shape.pins:
            wx = comp.x + dx * ct - dy * st
            wy = comp.y + dx * st + dy * ct
            sx, sy = self._project(wx, wy, w, h)
            if abs(sx - cx) > reach or abs(sy - cy) > reach:
                continue
            d = ((sx - cx) ** 2 + (sy - cy) ** 2) ** 0.5
            if d < best_dist:
                best_dist = d
                best_pin = pin_name
        return best_pin


    # ---- "Always show pads" overlay -------------------------------------

    @property
    def show_all_pins(self) -> bool:
        return getattr(self, "_show_all_pins", False)


    def set_show_all_pins(self, on: bool) -> None:
        """Enable/disable the all-pins overlay. A user setting (the app
        persists it), so `set_board` deliberately leaves it alone."""
        on = bool(on)
        if on == getattr(self, "_show_all_pins", False):
            return
        self._show_all_pins = on
        self._schedule_redraw()


    def toggle_show_all_pins(self) -> None:
        self.set_show_all_pins(not self.show_all_pins)


    def _net_pin_points(self) -> Tuple[List[float], List[float]]:
        """World coords of EVERY pin of the selected net on the layer in
        view (no cap). Cached per (board, net, layer): a GND net with
        thousands of pins is resolved once, then each frame only
        projects/draws the cached arrays."""
        net = self._selected_net
        layer = self._view_layer
        sigs = getattr(self.board, "signals", None)
        if not net or not sigs or net not in sigs:
            return [], []
        key = (id(self.board), net, layer)
        cache = getattr(self, "_net_pin_cache", None)
        if cache is not None and cache[0] == key:
            return cache[1], cache[2]

        comps = self.board.components
        shapes = self.board.shapes
        pin_maps: Dict[str, Dict[str, Tuple[float, float]]] = {}
        xs: List[float] = []
        ys: List[float] = []
        by_shape: Dict[str, Tuple[Optional[float], List[float], List[float]]] = {}
        for refdes, pin_name in sigs[net]:
            comp = comps.get(refdes)
            if comp is None or comp.layer != layer:
                continue
            pm = pin_maps.get(comp.shape)
            if pm is None:
                shape = shapes.get(comp.shape)
                pm = {}
                if shape and shape.pins:
                    for nm, dx, dy in shape.pins:
                        pm.setdefault(nm, (dx, dy))
                pin_maps[comp.shape] = pm
            d = pm.get(pin_name)
            if d is None:
                continue
            th = math.radians(comp.rotation)
            ct, st = math.cos(th), math.sin(th)
            wx = comp.x + d[0] * ct - d[1] * st
            wy = comp.y + d[0] * st + d[1] * ct
            xs.append(wx)
            ys.append(wy)
            g = by_shape.get(comp.shape)
            if g is None:
                shp = shapes.get(comp.shape)
                g = (self._pad_pitch(shp) if shp else None, [], [])
                by_shape[comp.shape] = g
            g[1].append(wx)
            g[2].append(wy)
        groups = list(by_shape.values())
        self._net_pin_cache = (key, xs, ys, groups)
        return xs, ys

    def _net_pin_groups(self) -> List[Tuple[Optional[float], List[float], List[float]]]:
        """The selected net's pins grouped by footprint:
        [(pad_pitch, xs, ys)], so each footprint's dots can use its own
        pad size."""
        xs, _ys = self._net_pin_points()
        if not xs:
            # No net (or none of its pins on this layer): never hand back
            # the previous net's cached groups, or its dots stay lit.
            return []
        cache = getattr(self, "_net_pin_cache", None)
        return cache[3] if cache else []

    def _net_components(self) -> List[Component]:
        """Components of the selected net that sit on the layer in view
        (cached next to the pin points)."""
        net = self._selected_net
        sigs = getattr(self.board, "signals", None)
        if not net or not sigs or net not in sigs:
            return []
        key = (id(self.board), net, self._view_layer)
        cache = getattr(self, "_net_comp_cache", None)
        if cache is not None and cache[0] == key:
            return cache[1]
        seen = set()
        out: List[Component] = []
        for refdes, _pin in sigs[net]:
            if refdes in seen:
                continue
            seen.add(refdes)
            c = self.board.components.get(refdes)
            if c is not None and c.layer == self._view_layer:
                out.append(c)
        self._net_comp_cache = (key, out)
        return out

    def _net_visible_polys(self, w: int, h: int):
        """Screen polygons (flat coordinate lists) of the selected net's
        components that are on screen and at least 3 px big."""
        for c in self._net_components():
            poly = self._component_polygon_screen(c, w, h)
            if not poly:
                continue
            x0, y0, x1, y1 = self._bbox_of_points(poly)
            if x1 < -10 or x0 > w + 10 or y1 < -10 or y0 > h + 10:
                continue
            if (x1 - x0) < 3 and (y1 - y0) < 3:
                continue
            yield poly

    NET_PIN_COLOR = "#fff000"
    NET_COMP_COLOR = "#ffe800"

    def _net_pin_radius_px(self, pad_pitch, ppu: float) -> float:
        """Radius of a lit net pin: ~85% of that footprint's pad, never
        below 3 px so it stays visible zoomed out."""
        pad = self._pad_radius_px(pad_pitch, ppu, 0.0, self.PAD_PITCH_FRAC_ALL)
        return max(3.0, 0.85 * pad)

    def _ensure_pin_index(self) -> Dict[str, Dict[str, Any]]:
        """Per-layer index of every placed pin, built once per board.

        {layer: {"xs": [...], "ys": [...]            # world pin coords
                 "comps": [(Component, Shape, minx, miny, maxx, maxy,
                            pitch | None, n_pins)],
                 "groups": {shape name: {"pitch": float | None,
                                         "n": pins per part,
                                         "xs": [...], "ys": [...]}},
                 "median_pitch": float | None,       # world units
                 "proxy_pitch": float}}              # world units

        The per-component world AABB (pin extent) is what both the
        draw pass and the click hit-test cull with, so neither is
        O(all pins) per frame / per click. median_pitch (over the
        layer's shapes) drives the zoom gate; proxy_pitch —
        sqrt(layer pin-cloud area / pin count) — stands in for it on a
        layer whose shapes carry no pitch at all (all single-pin).
        `groups` bucket the pins by shape so the GL tier can batch one
        drawPoints per footprint and still honour the per-component
        pitch predicate. Invalidated by `set_board` (`_pin_index =
        None`)."""
        idx = getattr(self, "_pin_index", None)
        if idx is not None:
            return idx
        idx = {}
        inf = float("inf")
        for c in self.board.components.values():
            shape = self.board.shapes.get(c.shape)
            if not shape or not shape.pins:
                continue
            entry = idx.get(c.layer)
            if entry is None:
                entry = {"xs": [], "ys": [], "comps": [], "groups": {},
                         "_pitches": []}
                idx[c.layer] = entry
            pitch = shape_pin_pitch(shape)
            group = entry["groups"].get(c.shape)
            if group is None:
                group = {"pitch": pitch, "n": len(shape.pins),
                         "pad_pitch": self._pad_pitch(shape),
                         "xs": [], "ys": []}
                entry["groups"][c.shape] = group
            theta = math.radians(c.rotation)
            ct, st = math.cos(theta), math.sin(theta)
            xs, ys = entry["xs"], entry["ys"]
            gxs, gys = group["xs"], group["ys"]
            minx = miny = inf
            maxx = maxy = -inf
            for _name, dx, dy in shape.pins:
                wx = c.x + dx * ct - dy * st
                wy = c.y + dx * st + dy * ct
                xs.append(wx)
                ys.append(wy)
                gxs.append(wx)
                gys.append(wy)
                if wx < minx: minx = wx
                if wx > maxx: maxx = wx
                if wy < miny: miny = wy
                if wy > maxy: maxy = wy
            entry["comps"].append((c, shape, minx, miny, maxx, maxy,
                                   pitch, len(shape.pins)))
            if pitch:
                entry["_pitches"].append(pitch)
        for entry in idx.values():
            pitches = sorted(entry.pop("_pitches"))
            entry["median_pitch"] = (pitches[len(pitches) // 2]
                                     if pitches else None)
            xs, ys = entry["xs"], entry["ys"]
            area = (max(xs) - min(xs)) * (max(ys) - min(ys))
            entry["proxy_pitch"] = (area / len(xs)) ** 0.5 if area > 0 else 0.0
        self._pin_index = idx
        self._all_pins_gate_cache = None
        return idx


    def _pins_resolvable(self, pitch: Optional[float], ppu: float) -> bool:
        """Per-component predicate shared by the overlay's draw passes
        and its hit-test: a part's pins are shown/clickable when its own
        pitch is at least ALL_PINS_MIN_PITCH_PX on screen (pitch-less
        single-pin parts always are)."""
        return pitch is None or pitch * ppu >= self.ALL_PINS_MIN_PITCH_PX


    def _overlay_budget(self, entry: Dict[str, Any], w: int, h: int,
                        ppu: float) -> Tuple[int, int, Optional[int]]:
        """(in_view, drawn, max_pins) for the current view.

        in_view: resolvable pins estimated inside the viewport — each
        part's pin count scaled by the fraction of its pin AABB that is
        in view, so a BGA half off-screen counts half. drawn: how many
        of those the overlay will draw after applying
        ALL_PINS_MAX_VISIBLE, which it spends on the parts with the
        fewest pins first. max_pins: a part with more pins than this is
        left out (None when everything fits; 0 when nothing does).
        ~4k AABB compares per call, memoised on the view so the gate,
        the hint, the draw pass and the hit-test share one result per
        frame."""
        rx0, ry0, rx1, ry1 = self._viewport_world(w, h)
        key = (self._view_layer, rx0, ry0, rx1, ry1, ppu,
               self.ALL_PINS_MAX_VISIBLE)
        cached = getattr(self, "_all_pins_gate_cache", None)
        if cached is not None and cached[0] == key:
            return cached[1]
        per_n: Dict[int, float] = {}
        for _c, _shape, minx, miny, maxx, maxy, pitch, n in entry["comps"]:
            if maxx < rx0 or minx > rx1 or maxy < ry0 or miny > ry1:
                continue
            if not self._pins_resolvable(pitch, ppu):
                continue
            frac = 1.0
            if minx < rx0 or maxx > rx1:
                aw = maxx - minx
                if aw > 0:
                    frac *= (min(maxx, rx1) - max(minx, rx0)) / aw
            if miny < ry0 or maxy > ry1:
                ah = maxy - miny
                if ah > 0:
                    frac *= (min(maxy, ry1) - max(miny, ry0)) / ah
            per_n[n] = per_n.get(n, 0.0) + n * frac
        in_view = sum(per_n.values())
        drawn = in_view
        max_pins: Optional[int] = None
        if in_view > self.ALL_PINS_MAX_VISIBLE:
            drawn = 0.0
            max_pins = 0
            for n in sorted(per_n):
                if drawn + per_n[n] > self.ALL_PINS_MAX_VISIBLE:
                    break
                drawn += per_n[n]
                max_pins = n
        result = (int(round(in_view)), int(round(drawn)), max_pins)
        self._all_pins_gate_cache = (key, result)
        return result


    def _visible_pin_estimate(self, entry: Dict[str, Any], w: int, h: int,
                              ppu: float) -> int:
        """Resolvable pins estimated in the viewport (see
        `_overlay_budget`)."""
        return self._overlay_budget(entry, w, h, ppu)[0]


    def _comp_pins_shown(self, pitch: Optional[float], n: int, ppu: float,
                         max_pins: Optional[int]) -> bool:
        """The per-component predicate both draw passes and the hit-test
        apply: the part's pitch resolves on screen AND it is within the
        frame's item budget."""
        if not self._pins_resolvable(pitch, ppu):
            return False
        return max_pins is None or n <= max_pins


    # Pad radius as a fraction of the part's pin pitch, matching the
    # Android renderer (viewer.js: pitch * 0.27 for a part's pins, 0.3 for
    # the all-pins overlay). Both stay under 0.5 so neighbours never touch.
    PAD_PITCH_FRAC = 0.27
    PAD_PITCH_FRAC_ALL = 0.30
    PAD_RING_MIN_R = 3.0     # pad radius (px) from which it is a hollow ring
    PAD_NAME_MIN_R = 7.0     # ... and from which the pin name is shown
    PAD_RING_COLOR = "#d0d0d0"

    # ---- pin hover tooltip ----------------------------------------------

    HOVER_DELAY_MS = 40
    HOVER_MAX_ROWS = 10

    def _pin_net_lookup(self) -> Dict[Tuple[str, str], str]:
        cache = getattr(self, "_pin_net_cache", None)
        if cache is not None and cache[0] == id(self.board):
            return cache[1]
        m: Dict[Tuple[str, str], str] = {}
        for net, pins in (getattr(self.board, "signals", None) or {}).items():
            for refdes, pin in pins:
                m[(refdes, pin)] = net
        self._pin_net_cache = (id(self.board), m)
        return m

    @property
    def hover_enabled(self) -> bool:
        return getattr(self, "_hover_enabled", True)

    def set_hover_enabled(self, on: bool) -> None:
        """Tooltip on/off (user setting; the app persists it)."""
        self._hover_enabled = bool(on)
        if not on:
            self._hide_hover()

    def _schedule_hover(self, x: int, y: int) -> None:
        if (self._tab_closed or not self._tab_active
                or not self.hover_enabled):
            return
        self._hover_xy = (x, y)
        job = getattr(self, "_hover_job", None)
        if job is not None:
            try:
                self.after_cancel(job)
            except (tk.TclError, ValueError):
                pass
        self._hover_job = self.after(self.HOVER_DELAY_MS, self._eval_hover)

    def _hide_hover(self) -> None:
        job = getattr(self, "_hover_job", None)
        if job is not None:
            try:
                self.after_cancel(job)
            except (tk.TclError, ValueError):
                pass
            self._hover_job = None
        tip = getattr(self, "_pin_tip", None)
        if tip is not None:
            tip.hide()
        self._hover_key = None

    def _hover_hit(self, x: int, y: int) -> Optional[Tuple[str, str]]:
        if self._show_all_pins:
            hit = self._find_any_pin_hit(x, y)
            if hit is not None:
                return hit[0], hit[1]
        refdes = self._selected_refdes
        comp = self.board.components.get(refdes) if refdes else None
        if comp is not None and comp.layer == self._view_layer:
            shape = self.board.shapes.get(comp.shape)
            if shape:
                pin = self._find_pin_at(comp, shape, x, y)
                if pin is not None:
                    return refdes, pin
        return None

    def _eval_hover(self) -> None:
        self._hover_job = None
        if (self._tab_closed or not self._tab_active
                or self._drag_start is not None or self._measure_mode):
            self._hide_hover()
            return
        x, y = getattr(self, "_hover_xy", (0, 0))
        try:
            hit = self._hover_hit(x, y)
        except Exception:
            hit = None
        tip = getattr(self, "_pin_tip", None)
        if hit is None:
            self._hide_hover()
            return
        if tip is None:
            tip = self._pin_tip = _PinTooltip(self)
        if hit == getattr(self, "_hover_key", None) and tip.visible:
            return
        self._hover_key = hit
        refdes, pin = hit
        comp = self.board.components.get(refdes)
        shape = self.board.shapes.get(comp.shape) if comp else None
        nets = self._pin_net_lookup()
        rows = [(str(nm), nets.get((refdes, str(nm)), "")) for nm, _dx, _dy
                in (shape.pins if shape else [])]
        cur = next((i for i, r in enumerate(rows) if r[0] == pin), 0)
        lo = max(0, min(cur - self.HOVER_MAX_ROWS // 2,
                        len(rows) - self.HOVER_MAX_ROWS))
        window = rows[lo:lo + self.HOVER_MAX_ROWS]
        lines = [
            f"{'▶' if nm == pin else ' '} {nm}: {net or '-'}"
            for nm, net in window
        ]
        if lo > 0:
            lines.insert(0, "  ...")
        if lo + self.HOVER_MAX_ROWS < len(rows):
            lines.append("  ...")
        info = (comp.device if comp and comp.device else "—")
        body = (f" Pin: {pin}\n Net: {nets.get((refdes, pin), '-')}\n"
                f" Info: {info}\n" + "─" * 22 + "\n" + "\n".join(lines))
        tip.show(self.winfo_pointerx(), self.winfo_pointery(), refdes, body)


    def _pad_pitch(self, shape) -> Optional[float]:
        """Pitch used to size pads: the pin pitch, but never more than
        the footprint body's short side, so the two pads of a resistor
        or capacitor stay inside its (padded) outline like the old
        viewer instead of spilling over its ends."""
        cached = getattr(shape, "_pad_pitch_cache", None)
        if cached is not None:
            return cached[0]
        pitch = shape_pin_pitch(shape)
        out = pitch
        if pitch:
            try:
                closest = pin_min_distance(shape.pins, pitch)
                if closest:
                    # Pads may never overlap their closest neighbour
                    # (connector rows with a few far-away pins).
                    out = min(out, 1.4 * closest)
            except Exception:
                pass
            try:
                x0, y0, x1, y1 = shape_outline_bbox(shape, self.units_per_mm())
                short = min(x1 - x0, y1 - y0)
                if short > 0:
                    out = min(out, 0.97 * short)
            except Exception:
                out = pitch
        try:
            shape._pad_pitch_cache = (out,)
        except (AttributeError, TypeError):
            pass
        return out

    def _pad_name_px(self, shape, pin_r: float) -> Optional[int]:
        """Font px for the pin name inside a ring of radius pin_r, sized for
        this footprint's LONGEST pin name (so '259' fits as well as '1'),
        or None when it would be unreadable."""
        if pin_r < self.PAD_NAME_MIN_R:
            return None
        cached = getattr(shape, "_max_pin_name_len", None)
        if cached is None:
            cached = max((len(str(p[0])) for p in shape.pins), default=1)
            try:
                shape._max_pin_name_len = cached
            except (AttributeError, TypeError):
                pass
        return fit_label_font("0" * max(1, cached), 2 * pin_r, 2 * pin_r,
                              6, 14)

    @staticmethod
    def _pad_radius_px(pitch, ppu: float, floor: float,
                       frac: float = PAD_PITCH_FRAC) -> float:
        """World-scaled pad radius in px (pitch * frac * px-per-unit), so
        pads grow with zoom like real copper; never below `floor`, the
        legacy fixed-pixel radius, which is also the no-pitch fallback."""
        if not pitch or pitch <= 0 or ppu <= 0:
            return floor
        return max(floor, pitch * ppu * frac)


    def _px_per_unit(self, w: int, h: int) -> float:
        """Current screen pixels per world unit (zoom-dependent). Goes
        through `_project` so rotation/mirror and both tiers' projection
        caches are honoured."""
        x0, y0, x1, y1 = self.bounds
        cx_w, cy_w = (x0 + x1) / 2, (y0 + y1) / 2
        ax, ay = self._project(cx_w, cy_w, w, h)
        bx, by = self._project(cx_w + 1000.0, cy_w, w, h)
        return math.hypot(bx - ax, by - ay) / 1000.0


    def _all_pins_visible(self, w: int, h: int) -> bool:
        """True when the all-pins overlay is drawn AND clickable: toggle
        on, an outer layer in view, the layer's median pin pitch at
        least ALL_PINS_MIN_PITCH_PX on screen, and at least one part
        fits the ALL_PINS_MAX_VISIBLE item budget. One predicate for
        both tiers so draw and hit-test can never disagree."""
        if not self.show_all_pins:
            return False
        if self._view_layer not in ("TOP", "BOTTOM"):
            return False
        entry = self._ensure_pin_index().get(self._view_layer)
        if not entry or not entry["xs"]:
            return False
        ppu = self._px_per_unit(w, h)
        pitch = entry["median_pitch"]
        if pitch is None:
            pitch = entry["proxy_pitch"]
        if pitch * ppu < self.ALL_PINS_MIN_PITCH_PX:
            return False
        return self._overlay_budget(entry, w, h, ppu)[1] > 0


    def _all_pins_hint(self, w: int, h: int) -> str:
        """Status-strip fragment describing the overlay state."""
        if not self.show_all_pins:
            return ""
        if self._view_layer not in ("TOP", "BOTTOM"):
            return "  •  pads: outer layers only"
        if self._all_pins_visible(w, h):
            entry = self._ensure_pin_index()[self._view_layer]
            max_pins = self._overlay_budget(entry, w, h,
                                            self._px_per_unit(w, h))[2]
            if max_pins is None:
                return "  •  pads: ON (click any pad)  •  P=hide pads"
            return (f"  •  pads: ON (parts over {max_pins} pins hidden — "
                    "zoom in for those)  •  P=hide pads")
        return "  •  pads: zoom in  •  P=hide pads"


    def _find_any_pin_hit(
        self, cx: int, cy: int,
    ) -> Optional[Tuple[str, str, float]]:
        """All-pins hit-test: (refdes, pin, screen distance px) of the
        nearest pin within PIN_CLICK_RADIUS_PX across every component
        on the view layer, or None. Components are culled by their
        world AABB (expanded by the click radius in world units) and by
        `_comp_pins_shown` (pitch + item budget) before any pin is
        projected, so a part whose pins aren't drawn can't be picked
        either."""
        w, h = self.winfo_width(), self.winfo_height()
        if not self._all_pins_visible(w, h):
            return None
        entry = self._ensure_pin_index().get(self._view_layer)
        if not entry:
            return None
        ppu = self._px_per_unit(w, h)
        if ppu <= 0:
            return None
        wx_click, wy_click = self._unproject(cx, cy)
        max_pins = self._overlay_budget(entry, w, h, ppu)[2]
        best: Optional[Tuple[str, str, float]] = None
        best_d = float("inf")
        floor = max(0.8, 1.2 * (getattr(self, "zoom", 1.0) ** 0.35))
        base_r = float(self.PIN_CLICK_RADIUS_PX)
        for c, shape, minx, miny, maxx, maxy, pitch, n in entry["comps"]:
            # Reach = the pad's drawn radius (never below the base click
            # radius), so clicking anywhere inside a ring picks that pad.
            r_px = max(base_r, self._pad_radius_px(
                self._pad_pitch(shape), ppu, floor,
                self.PAD_PITCH_FRAC_ALL))
            r_world = r_px / ppu
            if (wx_click < minx - r_world or wx_click > maxx + r_world
                    or wy_click < miny - r_world or wy_click > maxy + r_world):
                continue
            if not self._comp_pins_shown(pitch, n, ppu, max_pins):
                continue
            theta = math.radians(c.rotation)
            ct, st = math.cos(theta), math.sin(theta)
            for pin_name, dx, dy in shape.pins:
                wx = c.x + dx * ct - dy * st
                wy = c.y + dx * st + dy * ct
                sx, sy = self._project(wx, wy, w, h)
                ddx = sx - cx
                ddy = sy - cy
                if abs(ddx) > r_px or abs(ddy) > r_px:
                    continue
                d = (ddx * ddx + ddy * ddy) ** 0.5
                if d <= r_px and d < best_d:
                    best_d = d
                    best = (c.refdes, pin_name, d)
        return best


    def _find_any_pin_at(
        self, cx: int, cy: int,
    ) -> Optional[Tuple[str, str]]:
        """(refdes, pin) form of `_find_any_pin_hit`."""
        hit = self._find_any_pin_hit(cx, cy)
        return None if hit is None else (hit[0], hit[1])


    def _click_any_pin(self, cx: int, cy: int) -> bool:
        """Click path for the all-pins overlay (pad only — the via
        arbitration lives in `_click_via_or_pad`). Returns True when a
        pin was hit, so the caller stops there."""
        hit = self._find_any_pin_hit(cx, cy)
        if hit is None:
            return False
        self._select_any_pin(hit[0], hit[1])
        return True


    def _select_any_pin(self, refdes: str, pin: str) -> None:
        """Select a component AND one of its pins in one go, firing the
        same callbacks the two-click path fires (`_on_select` only when
        the component changed, then `_on_pin_select`)."""
        comp_changed = refdes != self._selected_refdes
        pin_changed = comp_changed or pin != self._selected_pin
        self._selected_refdes = refdes
        self._selected_pin = pin
        if pin_changed:
            self._schedule_redraw()
        if comp_changed and self._on_select:
            self._on_select(refdes)
        if pin_changed and self._on_pin_select:
            self._on_pin_select(pin)


    @staticmethod
    def _dist_to_poly_edges(
        px: float, py: float, poly: List[Tuple[float, float]],
    ) -> float:
        """Shortest distance from a point to any edge of a polygon."""
        best = float("inf")
        n = len(poly)
        for i in range(n):
            x1, y1 = poly[i]
            x2, y2 = poly[(i + 1) % n]
            vx, vy = x2 - x1, y2 - y1
            seg2 = vx * vx + vy * vy
            if seg2 <= 1e-12:
                t = 0.0
            else:
                t = ((px - x1) * vx + (py - y1) * vy) / seg2
                t = 0.0 if t < 0.0 else 1.0 if t > 1.0 else t
            ex, ey = x1 + t * vx - px, y1 + t * vy - py
            d = (ex * ex + ey * ey) ** 0.5
            if d < best:
                best = d
        return best


    def _find_component_at(self, cx: int, cy: int) -> Optional[str]:
        # When several components contain the click, the original rule
        # "smallest screen area wins" works fine for normal nesting (a
        # chip drawn over a connector outline) but breaks when the .cad
        # file annotates a chip's keep-out zone with a duplicate
        # rectangle that has only a handful of mounting pins. On the
        # ROG Maximus Z690 .cad, `LGA_1200_HOLE` (4 corner pins, slightly
        # smaller bbox) was stealing every click from `LGA1700` (1708
        # real socket pins) — the user never saw the actual socket pins.
        #
        # Fix: weight the area by a pin-density factor. Sparsely-pinned
        # components get a penalty so they lose ties to densely-pinned
        # ones with similar bbox. Tuned so an 8+ pin component beats a
        # 4-pin HOLE annotation of similar size; nested chips inside
        # outlines still win because their area is much smaller.
        #
        # Near-miss pass: a click that lands within NEAR_MISS_PX of an
        # outline edge (but outside every outline) picks the nearest
        # such component. Slim parts — 0402s are a few px wide at
        # moderate zoom — were otherwise only pickable via the 18 px
        # centre-distance fallback, which fails on anything elongated.
        w, h = self.winfo_width(), self.winfo_height()
        candidates = [c for c in self.board.components.values()
                      if c.layer == self._view_layer]
        tol = self.NEAR_MISS_PX
        best_refdes = None
        best_score = float("inf")
        near_refdes = None
        near_dist = tol
        near_score = float("inf")
        for c in candidates:
            poly = self._component_polygon_screen(c, w, h)
            if not poly:
                continue
            x0p, y0p, x1p, y1p = self._bbox_of_points(poly)
            if (cx < x0p - tol or cx > x1p + tol
                    or cy < y0p - tol or cy > y1p + tol):
                continue
            area = self._poly_area(poly)
            shape = self.board.shapes.get(c.shape)
            n_pins = len(shape.pins) if shape else 0
            # Sparsity factor: 8x penalty for pin-less or 1-pin
            # components (board outlines, mechanical anchors), down
            # to 1x at 8+ pins. Real chips with ≥8 pins are
            # unaffected so dense-pin nesting still resolves to
            # the innermost chip.
            if n_pins >= 8:
                factor = 1.0
            else:
                factor = 8.0 / max(1, n_pins)
            score = area * factor
            if self._point_in_poly(cx, cy, poly):
                if score < best_score:
                    best_score = score
                    best_refdes = c.refdes
            elif best_refdes is None:
                d = self._dist_to_poly_edges(cx, cy, poly)
                if d <= tol and (d < near_dist
                                 or (d == near_dist and score < near_score)):
                    near_dist = d
                    near_score = score
                    near_refdes = c.refdes
        if best_refdes:
            return best_refdes
        if near_refdes:
            return near_refdes
        best_dist = self.CLICK_RADIUS_PX
        for c in candidates:
            sx, sy = self._project(c.x, c.y, w, h)
            d = ((sx - cx) ** 2 + (sy - cy) ** 2) ** 0.5
            if d < best_dist:
                best_dist = d
                best_refdes = c.refdes
        return best_refdes


    @staticmethod
    def _point_in_poly(px: float, py: float, poly: List[Tuple[float, float]]) -> bool:
        n = len(poly)
        inside = False
        j = n - 1
        for i in range(n):
            xi, yi = poly[i]
            xj, yj = poly[j]
            if ((yi > py) != (yj > py)) and \
                    (px < (xj - xi) * (py - yi) / (yj - yi + 1e-9) + xi):
                inside = not inside
            j = i
        return inside


    @staticmethod
    def _poly_area(poly: List[Tuple[float, float]]) -> float:
        n = len(poly)
        total = 0.0
        for i in range(n):
            x1, y1 = poly[i]
            x2, y2 = poly[(i + 1) % n]
            total += x1 * y2 - x2 * y1
        return abs(total) / 2


# ----- Board canvas (Tier 2: CPU) -----------------------------------------


class BoardCanvasCPU(CanvasCommon, tk.Canvas):
    """Wireframe board renderer with TOP/BOTTOM layer toggle and pin-level
    selection while an IC is highlighted.

    This is the CPU fallback (Tier 2/3) path: trace overlay goes through
    `_draw_traces_skia` (Skia raster → PPM → tk.PhotoImage) when numpy +
    skia are available, else `_draw_traces_tk` (per-segment create_line).
    Components, pins, and labels are always plain tk.Canvas items.

    The GPU-accelerated counterpart is `BoardCanvasGL`. Both classes
    expose the same public API; `make_board_canvas()` picks the best
    backend at startup."""

    render_tier = "cpu"


    def __init__(self, parent: tk.Misc, board: BoardModel, **kw):
        super().__init__(parent, bg=self.BG, highlightthickness=0, **kw)
        self.board = board
        self._highlight: Set[str] = set()
        self._selected_refdes: Optional[str] = None
        self._selected_pin: Optional[str] = None
        self._on_select: Optional[Callable[[Optional[str]], None]] = None
        self._on_layer_change: Optional[Callable[[str], None]] = None
        self._on_pin_select: Optional[Callable[[Optional[str]], None]] = None
        self._view_layer: str = "TOP"
        self._mirror_x: bool = False
        self._rotation_quadrant: int = 0  # 0/1/2/3 = 0°/90°/180°/270° screen-CCW
        self.zoom = 1.0
        self.pan_x = 0.0
        self.pan_y = 0.0
        self._drag_start: Optional[Tuple[int, int, float, float]] = None
        self._has_dragged = False
        self._show_traces: bool = False
        self._selected_net: Optional[str] = None
        self._on_traces_change: Optional[Callable[[bool], None]] = None
        # Measurement-tool state. _measure_mode: when True, click captures
        # endpoints instead of selecting components. _measure_pts: world
        # (file-unit) coords, len 0/1/2. _measure_hover: live preview of
        # the second endpoint as the mouse moves with one point already
        # placed. _on_measure_change fires whenever the visible measurement
        # changes so the App can update the status bar.
        self._measure_mode: bool = False
        self._measure_pts: List[Tuple[float, float]] = []
        self._measure_hover: Optional[Tuple[float, float]] = None
        self._on_measure_change: Optional[Callable[[], None]] = None
        # Skia-rasterised trace overlay state. Buffer & surface are sized
        # to the current canvas dimensions and recreated on resize. The
        # PhotoImage reference must be held on the instance — Tk drops
        # the rendered pixels the moment its only Python ref dies.
        self._skia_buf = None  # numpy.ndarray (H, W, 4) RGBA, lazy
        self._skia_surface = None
        self._skia_photo = None
        # Pending-redraw flag — coalesces bursty events (drag motion at
        # ~150 Hz, configure storms on resize) into a single actual paint
        # via after_idle. The GL canvas has the same machinery; the CPU
        # canvas was previously calling _redraw() synchronously on every
        # motion event, which cratered drag responsiveness on slow rigs.
        self._redraw_pending = False
        # Selected-net geometry cache. geometry_on_net does an O(N)
        # numpy mask over every trace segment to find the matching ones;
        # repeating that 60×/sec for the same net while the user is
        # panning/zooming is pure waste. Cache the (segs, polys) tuple
        # and recompute only when sel_net_id changes. Invalidated in
        # set_board (new topology). Net changes auto-invalidate via
        # the key (sel_net_id) being part of the cache tuple.
        self._geometry_net_cache: Tuple[
            Optional[int], Tuple[List[Any], List[Any]]
        ] = (None, ([], []))
        # Per-layer component count cache. Used in the status-bar text
        # ("N components on this layer") which the previous code
        # recomputed via sum(1 for ...) on every redraw — small but
        # measurable at drag-pan rates on big boards.
        self._comp_count_by_layer: Dict[str, int] = {}
        # "Always show pads" overlay (see CanvasCommon). The per-board
        # pin index is built lazily on first use and dropped in set_board.
        self._show_all_pins: bool = False
        self._pin_index: Optional[Dict[str, Dict[str, Any]]] = None
        self._compute_bounds()
        self._area_cache: Dict[str, float] = {}
        self._sorted_components: List[Component] = []
        self._reorder_components()

        self.bind("<Configure>", lambda e: self._redraw())
        self.bind("<MouseWheel>", self._on_wheel)
        self.bind("<Button-4>", self._on_wheel_x11)
        self.bind("<Button-5>", self._on_wheel_x11)
        self.bind("<ButtonPress-1>", self._on_press)
        self.bind("<B1-Motion>", self._on_drag)
        self.bind("<ButtonRelease-1>", self._on_release)
        # Bare cursor motion (no button held) — only consumed by the
        # measurement live-preview when one endpoint is already placed.
        # Cheap when measure mode is off (just a None check + return).
        self.bind("<Motion>", self._on_motion)
        self.bind("<Leave>", lambda e: self._hide_hover(), add="+")


    def set_measure_mode(self, on: bool) -> None:
        """Enter or leave measurement mode. Leaving clears any in-progress
        measurement (one-point pending, two-point displayed)."""
        if self._measure_mode == on:
            return
        self._measure_mode = on
        self._measure_pts = []
        self._measure_hover = None
        self.config(cursor="crosshair" if on else "")
        self._redraw()
        if self._on_measure_change:
            self._on_measure_change()


    def clear_measurement(self) -> None:
        """Wipe the placed measurement points (e.g. Esc key). Mode stays on."""
        if not self._measure_pts and not self._measure_hover:
            return
        self._measure_pts = []
        self._measure_hover = None
        self._redraw()
        if self._on_measure_change:
            self._on_measure_change()


    def _on_motion(self, event: tk.Event) -> None:
        self._schedule_hover(event.x, event.y)
        if not self._measure_mode or len(self._measure_pts) != 1:
            return
        wx, wy = self._unproject(event.x, event.y)
        # Coalesce sub-pixel jitter — only redraw if hover moved more than
        # half a pixel in screen space (cheap visible-stability win).
        prev = self._measure_hover
        if prev is not None:
            w, h = self.winfo_width(), self.winfo_height()
            psx, psy = self._project(prev[0], prev[1], w, h)
            if abs(psx - event.x) < 0.5 and abs(psy - event.y) < 0.5:
                return
        self._measure_hover = (wx, wy)
        self._redraw()
        if self._on_measure_change:
            self._on_measure_change()


    def _compute_bounds(self) -> None:
        xs = [c.x for c in self.board.components.values()]
        ys = [c.y for c in self.board.components.values()]
        if not xs or not ys:
            self.bounds = (0.0, 0.0, 1.0, 1.0)
            return
        self.bounds = (min(xs), min(ys), max(xs), max(ys))


    def _reorder_components(self) -> None:
        def area_of(c: Component) -> float:
            cached = self._area_cache.get(c.refdes)
            if cached is not None:
                return cached
            s = self.board.shapes.get(c.shape)
            if not s or not s.pins:
                a = 0.0
            else:
                x0, y0, x1, y1 = s.bbox()
                a = (x1 - x0) * (y1 - y0)
            self._area_cache[c.refdes] = a
            return a
        self._sorted_components = sorted(
            self.board.components.values(), key=lambda c: -area_of(c)
        )


    def set_selected_net(self, net_name: Optional[str]) -> None:
        if net_name == self._selected_net:
            return
        self._selected_net = net_name
        self._redraw()      # net pins light up even with Traces off


    def toggle_traces(self) -> None:
        if not getattr(self.board, "topology_available", False):
            return
        self._show_traces = not self._show_traces
        # First-time activation: force the lazy topology build now so the
        # next redraw doesn't stall mid-paint. Tk has no progress dial here,
        # so swap the cursor to "wait" while we block.
        if self._show_traces:
            try:
                self.config(cursor="watch")
                self.update_idletasks()
                topo = self.board.topology
                # Eagerly warm the SpatialHash on a background thread so
                # the user's first net click doesn't stall ~200 ms on a
                # Z490. The native build path defers the spatial-hash
                # to "first net_at()", which lands inside the click.
                #
                # Safety: _ensure_spatial builds into a private local
                # SpatialHash and publishes it with one atomic pointer
                # store (self._spatial = sh). Readers (net_at) use the
                # returned local and never re-read self._spatial;
                # geometry_on_net never touches _spatial at all. The
                # frozen _node_xy / _node_layer inputs make the build
                # deterministic, so if this thread and a concurrent
                # net_at() both see _spatial is None they each build an
                # equivalent hash and one is harmlessly discarded — a
                # wasted ~200 ms rebuild, never corruption. (On a
                # free-threaded / no-GIL interpreter the publish/read is
                # a formal data race, but the worst case stays "wasted
                # rebuild", not a torn or partial structure.)
                ensure_spatial = getattr(topo, "_ensure_spatial", None)
                if ensure_spatial is not None:
                    threading.Thread(
                        target=ensure_spatial, daemon=True,
                        name="topology-spatial-warmup",
                    ).start()
            finally:
                self.config(cursor="")
        self._redraw()
        if self._on_traces_change:
            self._on_traces_change(self._show_traces)


    def set_board(self, board: BoardModel) -> None:
        self.board = board
        self._highlight = set()
        self._selected_refdes = None
        self._selected_pin = None
        self._selected_net = None
        self._net_pin_cache = None
        self._net_comp_cache = None
        self._show_traces = False
        self._area_cache = {}
        self._sorted_components = []
        # New board → new topology object → drop the geometry-on-net
        # cache. Failing to do this would risk serving stale segments
        # if the new board reuses a net_id from the old.
        self._geometry_net_cache = (None, ([], []))
        # And the per-layer count cache — keyed off the old board's
        # components — so the status bar reflects the new one.
        self._comp_count_by_layer = {}
        # And the memoized unit scale: swapping a mil-scaled board for a
        # centi-mil TVW (or vice versa) must re-run the span heuristic,
        # or the measure tool reports 100x-off distances.
        self._units_per_mm_cache = None
        # And the all-pins index (world pin coords of the OLD board).
        # `_show_all_pins` itself is a user setting and survives.
        self._pin_index = None
        self._compute_bounds()
        self._reorder_components()
        self.zoom = 1.0
        self.pan_x = 0.0
        self.pan_y = 0.0
        self._view_layer = "TOP"
        self._mirror_x = False
        self._rotation_quadrant = 0
        self._redraw()
        if self._on_layer_change:
            self._on_layer_change(self._view_layer)
        if self._on_traces_change:
            self._on_traces_change(self._show_traces)


    def highlight(self, refdeses: List[str]) -> None:
        self._highlight = set(refdeses)
        if refdeses:
            first = self.board.components.get(refdeses[0])
            if first:
                if first.layer != self._view_layer:
                    self.set_view_layer(first.layer)
                if self.zoom > 1.5:
                    self._center_on(first.x, first.y)
        self._redraw()


    def select_refdes(self, refdes: Optional[str], center: bool = False) -> None:
        if refdes != self._selected_refdes:
            self._selected_pin = None
        if refdes:
            comp = self.board.components.get(refdes)
            if comp and comp.layer != self._view_layer:
                self.set_view_layer(comp.layer)
        self._selected_refdes = refdes
        if center and refdes:
            comp = self.board.components.get(refdes)
            if comp:
                self._center_on(comp.x, comp.y)
        self._redraw()


    def select_pin(self, pin_name: Optional[str], center: bool = False) -> None:
        if not self._selected_refdes:
            return
        self._selected_pin = pin_name
        if center and pin_name:
            comp = self.board.components.get(self._selected_refdes)
            if comp and comp.layer != self._view_layer:
                self.set_view_layer(comp.layer)
            shape = self.board.shapes.get(comp.shape) if comp else None
            if comp and shape:
                for name, dx, dy in shape.pins:
                    if name == pin_name:
                        theta = math.radians(comp.rotation)
                        ct, st = math.cos(theta), math.sin(theta)
                        wx = comp.x + dx * ct - dy * st
                        wy = comp.y + dx * st + dy * ct
                        if self.zoom < 8:
                            self.zoom = 12.0
                        self._center_on(wx, wy)
                        break
        self._redraw()
        if self._on_pin_select:
            self._on_pin_select(pin_name)


    def reset_view(self) -> None:
        self.zoom = 1.0
        self.pan_x = 0.0
        self.pan_y = 0.0
        self._redraw()


    def _project(self, x: float, y: float, w: int, h: int) -> Tuple[float, float]:
        rx, ry = self._apply_view_transform(x, y)
        rx0, ry0, rx1, ry1 = self._render_bounds()
        bw = max(rx1 - rx0, 1.0)
        bh = max(ry1 - ry0, 1.0)
        pad = 12
        base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
        base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
        base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
        base_sx = base_ox + (rx - rx0) * base_scale
        base_sy = base_oy + (ry1 - ry) * base_scale
        cx, cy = w / 2, h / 2
        sx = cx + (base_sx - cx) * self.zoom + self.pan_x
        sy = cy + (base_sy - cy) * self.zoom + self.pan_y
        return sx, sy


    def _unproject(self, sx: float, sy: float) -> Tuple[float, float]:
        w, h = self.winfo_width(), self.winfo_height()
        cx, cy = w / 2, h / 2
        rx0, ry0, rx1, ry1 = self._render_bounds()
        bw = max(rx1 - rx0, 1.0)
        bh = max(ry1 - ry0, 1.0)
        pad = 12
        base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
        base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
        base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
        base_sx = (sx - cx - self.pan_x) / self.zoom + cx
        base_sy = (sy - cy - self.pan_y) / self.zoom + cy
        rx = (base_sx - base_ox) / base_scale + rx0
        ry = ry1 - (base_sy - base_oy) / base_scale
        return self._invert_view_transform(rx, ry)


    def _center_on(self, wx: float, wy: float) -> None:
        w, h = self.winfo_width(), self.winfo_height()
        if w < 30 or h < 30:
            return
        rx, ry = self._apply_view_transform(wx, wy)
        rx0, ry0, rx1, ry1 = self._render_bounds()
        bw = max(rx1 - rx0, 1.0)
        bh = max(ry1 - ry0, 1.0)
        pad = 12
        base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
        base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
        base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
        base_sx = base_ox + (rx - rx0) * base_scale
        base_sy = base_oy + (ry1 - ry) * base_scale
        cx, cy = w / 2, h / 2
        self.pan_x = -(base_sx - cx) * self.zoom
        self.pan_y = -(base_sy - cy) * self.zoom


    def _reorient(self, mutate: Callable[[], None]) -> None:
        """Apply an orientation change while keeping the same world point at
        the canvas center. Common path for layer flip / mirror / rotate."""
        w, h = self.winfo_width(), self.winfo_height()
        wx_center = wy_center = None
        if w >= 30 and h >= 30:
            wx_center, wy_center = self._unproject(w / 2, h / 2)
        mutate()
        if wx_center is not None:
            self._center_on(wx_center, wy_center)
        self._redraw()


    def _redraw(self) -> None:
        if self._tab_closed or not self._tab_active:
            return          # hidden / closed tab; repainted when re-shown
        self.delete("all")
        w, h = self.winfo_width(), self.winfo_height()
        if w < 30 or h < 30:
            return
        dot_r = max(1.0, self.DOT_RADIUS * (self.zoom ** 0.4))

        # Traces render UNDER components so component outlines stay legible.
        if self._show_traces:
            self._draw_traces(w, h)

        is_inner = self._view_layer not in ("TOP", "BOTTOM")
        if is_inner:
            # Inner copper layer in view: components live on TOP/BOTTOM
            # only and aren't "on" this layer, but their outlines still
            # tell the user what they're looking under. Render every
            # component as a faint outline ghost — no fills, no labels,
            # no pins, no highlight/selection.
            for c in self._sorted_components:
                self._draw_ghost(c, w, h)
        else:
            for c in self._sorted_components:
                if c.layer != self._view_layer:
                    continue
                if c.refdes in self._highlight or c.refdes == self._selected_refdes:
                    continue
                self._draw_one(c, w, h, dot_r, mode="normal")

            for refdes in self._highlight:
                if refdes == self._selected_refdes:
                    continue
                c = self.board.components.get(refdes)
                if c and c.layer == self._view_layer:
                    self._draw_one(c, w, h, dot_r, mode="highlight")

            # All-pins overlay sits above the outlines and below the
            # selected component's own (brighter) pins.
            if self._all_pins_visible(w, h):
                self._draw_all_pins(w, h)

            self._draw_net_comps(w, h)
            self._draw_net_pins(w, h)

            if self._selected_refdes:
                c = self.board.components.get(self._selected_refdes)
                if c and c.layer == self._view_layer:
                    self._draw_one(c, w, h, dot_r, mode="selected")
                    self._draw_pins(c, w, h)

        if self._measure_mode:
            self.create_text(
                8, 8, text=self._measure_status_text(),
                anchor="nw", fill=THEME_STATUS_TEXT, font=("Segoe UI", 9),
            )

        # Measurement overlay sits on top of components and traces. Drawing
        # here (last in _redraw) keeps it on top after the canvas redraws.
        if self._measure_mode and (self._measure_pts or self._measure_hover):
            self._draw_measurement_overlay(w, h)


    def _draw_measurement_overlay(self, w: int, h: int) -> None:
        """Render the in-progress / completed measurement: endpoint dots,
        a connecting line, and a distance label at the line midpoint."""
        MEAS_COLOR = "#ffd24d"          # warm yellow, distinct from the red selection
        MEAS_OUTLINE = "#000000"
        DOT_R = 4

        def project(wxy: Tuple[float, float]) -> Tuple[float, float]:
            return self._project(wxy[0], wxy[1], w, h)

        # Compose the line from placed point(s) + hover preview.
        endpoints: List[Tuple[float, float]] = list(self._measure_pts)
        if len(endpoints) == 1 and self._measure_hover is not None:
            endpoints = endpoints + [self._measure_hover]

        # Draw endpoint dots first.
        for wxy in self._measure_pts:
            sx, sy = project(wxy)
            self.create_oval(sx - DOT_R, sy - DOT_R, sx + DOT_R, sy + DOT_R,
                             fill=MEAS_COLOR, outline=MEAS_OUTLINE, width=1)

        # Draw the connecting line + label only when we have two endpoints
        # (placed-placed, or placed-hover for the live preview).
        if len(endpoints) == 2:
            (x1, y1), (x2, y2) = endpoints
            sx1, sy1 = project((x1, y1))
            sx2, sy2 = project((x2, y2))
            # Black halo behind the colored line so it stays legible over
            # both light (component fills) and dark (board background) areas.
            self.create_line(sx1, sy1, sx2, sy2,
                             fill=MEAS_OUTLINE, width=4, capstyle="round")
            self.create_line(sx1, sy1, sx2, sy2,
                             fill=MEAS_COLOR, width=2, capstyle="round")
            # Hover-preview endpoint dot — drawn AFTER the line so it sits
            # on top, but smaller / hollow to differentiate from placed points.
            if len(self._measure_pts) == 1:
                self.create_oval(sx2 - DOT_R, sy2 - DOT_R,
                                 sx2 + DOT_R, sy2 + DOT_R,
                                 fill="", outline=MEAS_COLOR, width=2)
            # Distance label centred on the segment midpoint, offset slightly
            # perpendicular so it doesn't sit on top of the line.
            d_units = ((x2 - x1) ** 2 + (y2 - y1) ** 2) ** 0.5
            label = self._format_distance(d_units)
            mx, my = (sx1 + sx2) / 2, (sy1 + sy2) / 2
            # Perpendicular offset (12 px) — pick the side away from origin
            # so labels on different measurements don't collide.
            dx, dy = sx2 - sx1, sy2 - sy1
            seg_len = max((dx * dx + dy * dy) ** 0.5, 1.0)
            ox, oy = -dy / seg_len * 14, dx / seg_len * 14
            tx, ty = mx + ox, my + oy
            # Background pill for legibility.
            text_id = self.create_text(
                tx, ty, text=label, fill=MEAS_COLOR,
                font=("Segoe UI", 10, "bold"), anchor="center",
            )
            bbox = self.bbox(text_id)
            if bbox:
                bx0, by0, bx1, by1 = bbox
                pad = 3
                bg = self.create_rectangle(
                    bx0 - pad, by0 - pad, bx1 + pad, by1 + pad,
                    fill="#1a1a1a", outline=MEAS_COLOR, width=1,
                )
                # Restack so the text is on top of its background pill.
                self.tag_raise(text_id, bg)


    def _draw_ghost(self, c: Component, w: int, h: int) -> None:
        """Draw `c` as a faint outline only — used when an inner copper
        layer is in view. No fill, no label, no pin dots; the goal is
        just to give the user enough orientation to know which traces
        are running under which chip without distracting from the
        copper they're inspecting."""
        poly = self._component_polygon_screen(c, w, h)
        if poly is None:
            return
        x0p, y0p, x1p, y1p = self._bbox_of_points(poly)
        if x1p < -10 or x0p > w + 10 or y1p < -10 or y0p > h + 10:
            return
        if (x1p - x0p) < 2 and (y1p - y0p) < 2:
            return
        flat = [coord for pt in poly for coord in pt]
        self.create_polygon(
            *flat, fill="", outline=self.GHOST_OUTLINE, width=1.0,
        )


    def _draw_one(
        self, c: Component, w: int, h: int, dot_r: float, *, mode: str,
    ) -> None:
        layer_color = self.TOP_COLOR if c.layer == "TOP" else self.BOTTOM_COLOR
        if mode == "normal":
            fill, outline, outline_width = "", layer_color, 1.0
            label, label_color = False, ""
        elif mode == "highlight":
            fill, outline, outline_width = self.HIGHLIGHT, self.HIGHLIGHT_RING, 2.0
            label, label_color = True, THEME_LABEL_HIGHLIGHT
        elif mode == "selected":
            # No body fill — outline + label is the indicator. Lets the
            # trace overlay below stay visible through the chip body.
            # Step-highlighted chips keep their yellow fill.
            fill = self.HIGHLIGHT if c.refdes in self._highlight else ""
            outline, outline_width = self.SELECTED_OUTLINE, 2.0
            label, label_color = False, ""   # scaled label like any part
        else:
            return

        poly = self._component_polygon_screen(c, w, h)
        if poly:
            x0p, y0p, x1p, y1p = self._bbox_of_points(poly)
            if x1p < -10 or x0p > w + 10 or y1p < -10 or y0p > h + 10:
                return
            poly_w = x1p - x0p
            poly_h = y1p - y0p
            if poly_w >= 3 or poly_h >= 3:
                flat = [coord for pt in poly for coord in pt]
                # Auto-label big chips (>= 18 px on screen) even in normal
                # mode so sockets, BGAs, M.2/PCIe slots are findable at
                # any zoom.
                auto_fit = (fit_label_oriented(c.refdes, poly_w, poly_h)
                            if mode in ("normal", "selected") else None)
                auto_label = auto_fit is not None
                auto_size, auto_rot = auto_fit if auto_fit else (None, False)
                if mode == "normal" and max(poly_w, poly_h) >= 18:
                    # Slightly thicker outline so big chips stand out from
                    # the dot soup.
                    outline_width = 2.0
                self.create_polygon(
                    *flat, fill=fill or "", outline=outline, width=outline_width,
                )
                if label or auto_label:
                    text_color = (label_color if label_color
                                  else THEME_LABEL_TOP if c.layer == "TOP"
                                  else THEME_LABEL_BOTTOM)
                    # Tk: negative size = pixels (fit_label_font is in px).
                    font_size = 9 if label else -auto_size
                    if not label and auto_size >= LABEL_BIG_PX:
                        text_color = THEME_LABEL_BIG
                    self.create_text(
                        (x0p + x1p) / 2, (y0p + y1p) / 2,
                        text=c.refdes, anchor="center",
                        fill=text_color,
                        font=("Consolas", font_size, "bold"),
                        angle=90 if (not label and auto_rot) else 0,
                    )
                return

        sx, sy = self._project(c.x, c.y, w, h)
        if sx < -10 or sx > w + 10 or sy < -10 or sy > h + 10:
            return
        dot_fill = fill if fill else outline
        self.create_oval(
            sx - dot_r, sy - dot_r, sx + dot_r, sy + dot_r,
            fill=dot_fill, outline="",
        )
        if label:
            self.create_text(
                sx + dot_r + 4, sy, text=c.refdes, anchor="w",
                fill=label_color, font=("Consolas", 9, "bold"),
            )


    def _draw_traces(self, w: int, h: int) -> None:
        """Dispatch to the Skia raster renderer when available, else the
        slower tk.create_line path. Both render the same picture: dimmed
        all-traces in viewport + bright highlight for the selected net.
        """
        topo = getattr(self.board, "topology", None)
        if topo is None:
            return
        if _SKIA_AVAILABLE:
            self._draw_traces_skia(topo, w, h)
        else:
            self._draw_traces_tk(topo, w, h)


    @staticmethod
    def _hex_to_rgba(hex_color: str, alpha: int = 255) -> Tuple[int, int, int, int]:
        c = hex_color.lstrip("#")
        return int(c[0:2], 16), int(c[2:4], 16), int(c[4:6], 16), alpha


    def _draw_traces_skia(self, topo, w: int, h: int) -> None:
        """Skia-raster path. Renders into an off-screen RGBA numpy buffer
        (zero-copy back to numpy because Skia is told the buffer's
        memory directly), wraps the buffer as a PIL Image, hands that to
        Tk via PhotoImage, and blits a single canvas item. Worst case
        ~50-80 ms for ~13 k visible segments, vs ~3-5 s for the tk path."""
        # Lazily create / resize the surface to match canvas size.
        if (self._skia_buf is None
                or self._skia_buf.shape[0] != h
                or self._skia_buf.shape[1] != w):
            self._skia_buf = _np.zeros((h, w, 4), dtype=_np.uint8)
            self._skia_surface = _skia.Surface(
                self._skia_buf, _skia.ColorType.kRGBA_8888_ColorType,
            )
        canvas = self._skia_surface.getCanvas()
        # Clear to OPAQUE canvas BG. Traces draw on top with full alpha,
        # so the result is a fully opaque image we can ship as P6 PPM
        # (RGB only — no alpha). Avoids a 70-ms numpy composite step.
        bg_r, bg_g, bg_b, _ = self._hex_to_rgba(self.BG)
        canvas.clear(_skia.Color(bg_r, bg_g, bg_b, 255))

        rx0, ry0, rx1, ry1 = self._viewport_world(w, h)
        layer = self._view_layer
        sel_net_id: Optional[int] = None
        if self._selected_net:
            try:
                sel_net_id = topo.net_id_by_name(self._selected_net)
            except Exception:
                sel_net_id = None

        # Synthetic ratsnest topologies (no real routed-trace data; e.g.
        # CAD/BRD/FZ/PCB) are styled at 70 % alpha to convey "illustrative,
        # not actual routing", and cross-layer MST edges (`seg.dashed`)
        # render with a dashed paint via Skia's PathEffect. Real TVW
        # topology has no `is_synthetic`/`dashed` so all that branches
        # off cleanly.
        is_synthetic = getattr(topo, "is_synthetic", False)
        synth_alpha_scale = 0.7 if is_synthetic else 1.0

        # Phase A — dimmed all-traces on the *current* layer (zoom-gated,
        # viewport-culled). Other layers' background traces are not drawn:
        # rendering 13 k segments × N layers would overwhelm the display
        # and the user only needs the current layer's structural context.
        if self.zoom >= self.TRACE_DIMMED_ZOOM_THRESHOLD:
            r, g, b, a = self._hex_to_rgba(layer_color(layer, dim=True))
            a = int(a * synth_alpha_scale)
            paint = _skia.Paint()
            paint.setColor(_skia.Color(r, g, b, a))
            paint.setStrokeWidth(1.0)
            paint.setAntiAlias(False)
            # Dashed paint, only built for synthetic topologies. Skia's
            # PathEffect requires drawPath (drawLine ignores the effect),
            # which costs one Path allocation per dashed segment — but
            # the dashed set is the cross-layer minority of a ratsnest
            # (~10 % of edges); the bulk solid path keeps drawLine speed.
            paint_dashed: Optional["_skia.Paint"] = None
            if is_synthetic:
                paint_dashed = _skia.Paint()
                paint_dashed.setColor(_skia.Color(r, g, b, a))
                paint_dashed.setStrokeWidth(1.0)
                paint_dashed.setAntiAlias(False)
                paint_dashed.setStyle(_skia.Paint.Style.kStroke_Style)
                paint_dashed.setPathEffect(
                    _skia.DashPathEffect.Make([4.0, 4.0], 0.0))
            for seg in _segments_by_layer(topo).get(layer, ()):
                if sel_net_id is not None and seg.net_id == sel_net_id:
                    continue
                sx_min = seg.x1 if seg.x1 < seg.x2 else seg.x2
                sx_max = seg.x1 if seg.x1 > seg.x2 else seg.x2
                sy_min = seg.y1 if seg.y1 < seg.y2 else seg.y2
                sy_max = seg.y1 if seg.y1 > seg.y2 else seg.y2
                if sx_max < rx0 or sx_min > rx1: continue
                if sy_max < ry0 or sy_min > ry1: continue
                p0x, p0y = self._project(seg.x1, seg.y1, w, h)
                p1x, p1y = self._project(seg.x2, seg.y2, w, h)
                if paint_dashed is not None and getattr(seg, "dashed", False):
                    seg_path = _skia.Path()
                    seg_path.moveTo(p0x, p0y)
                    seg_path.lineTo(p1x, p1y)
                    canvas.drawPath(seg_path, paint_dashed)
                else:
                    canvas.drawLine(p0x, p0y, p1x, p1y, paint)

        # Phase B — selected-net highlight, spanning every layer the net
        # touches. Current-layer segments get the bright TRACE_HIGHLIGHT
        # (yellow); off-current-layer segments get the bright variant of
        # their layer's palette color so it's visually obvious which
        # layer a stretch of trace is on. The graph already fuses
        # cross-layer connectivity through vias (UF unions in
        # tvw_topology.py); we just stop filtering by layer here. For
        # synthetic ratsnest, dashed cross-layer edges keep their dash
        # style even when highlighted.
        if sel_net_id is not None:
            cached_id, cached_geom = self._geometry_net_cache
            if cached_id == sel_net_id:
                segs, polys = cached_geom
            else:
                try:
                    segs, polys = topo.geometry_on_net(sel_net_id)
                except Exception:
                    segs, polys = [], []
                self._geometry_net_cache = (sel_net_id, (segs, polys))

            # Cache one Paint per (layer, role, dashed) — the loop below
            # would otherwise allocate a Paint per segment.
            paint_cache: Dict[Tuple[str, str, bool], "_skia.Paint"] = {}

            def _paint_for(seg_layer: str, role: str,
                           dashed: bool = False) -> "_skia.Paint":
                key = (seg_layer, role, dashed)
                p = paint_cache.get(key)
                if p is not None:
                    return p
                p = _skia.Paint()
                if seg_layer == layer:
                    color_hex = self.TRACE_HIGHLIGHT
                else:
                    color_hex = layer_color(seg_layer, dim=False)
                rr, gg, bb, aa = self._hex_to_rgba(color_hex)
                p.setColor(_skia.Color(rr, gg, bb, aa))
                if role == "seg":
                    p.setStrokeWidth(2.0 if seg_layer == layer else 1.5)
                    p.setAntiAlias(True)
                    if dashed:
                        p.setStyle(_skia.Paint.Style.kStroke_Style)
                        p.setPathEffect(
                            _skia.DashPathEffect.Make([4.0, 4.0], 0.0))
                else:  # poly
                    p.setStrokeWidth(1.0)
                    p.setAntiAlias(True)
                    p.setStyle(_skia.Paint.Style.kStroke_Style)
                paint_cache[key] = p
                return p

            for seg in segs:
                p0x, p0y = self._project(seg.x1, seg.y1, w, h)
                p1x, p1y = self._project(seg.x2, seg.y2, w, h)
                if getattr(seg, "dashed", False):
                    seg_path = _skia.Path()
                    seg_path.moveTo(p0x, p0y)
                    seg_path.lineTo(p1x, p1y)
                    canvas.drawPath(
                        seg_path, _paint_for(seg.layer, "seg", dashed=True))
                else:
                    canvas.drawLine(
                        p0x, p0y, p1x, p1y, _paint_for(seg.layer, "seg"))
            for poly in polys:
                if len(poly.vertices) < 2:
                    continue
                path = _skia.Path()
                vx, vy = poly.vertices[0]
                px, py = self._project(vx, vy, w, h)
                path.moveTo(px, py)
                for vx, vy in poly.vertices[1:]:
                    px, py = self._project(vx, vy, w, h)
                    path.lineTo(px, py)
                canvas.drawPath(path, _paint_for(poly.layer, "poly"))

        # Phase C — via markers. Open cyan rings, viewport-culled,
        # zoom-gated. Vias bridge TOP↔BOTTOM by definition so we draw
        # them regardless of which layer is current — clicking one
        # flips the view to the other side. When the via belongs to
        # the selected net, fill with TRACE_HIGHLIGHT yellow so it
        # pops along the net trace. Synthetic ratsnest topologies
        # have no vias (empty list) so this loop is a no-op.
        if self.zoom >= self.TRACE_DIMMED_ZOOM_THRESHOLD:
            vias = getattr(topo, "vias", None) or []
            if vias:
                vr, vg, vb, _ = self._hex_to_rgba(self.VIA_COLOR)
                via_paint = _skia.Paint()
                via_paint.setColor(_skia.Color(vr, vg, vb, 255))
                via_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                via_paint.setStrokeWidth(self.VIA_MARKER_THICKNESS_PX)
                via_paint.setAntiAlias(True)
                # Highlight paint (filled) for vias on the selected net.
                hr, hg, hb, _ = self._hex_to_rgba(self.TRACE_HIGHLIGHT)
                via_paint_hl: Optional["_skia.Paint"] = None
                if sel_net_id is not None:
                    via_paint_hl = _skia.Paint()
                    via_paint_hl.setColor(_skia.Color(hr, hg, hb, 255))
                    via_paint_hl.setStyle(_skia.Paint.Style.kFill_Style)
                    via_paint_hl.setAntiAlias(True)
                rpx = self.VIA_MARKER_R_PX
                for v in vias:
                    if v.x < rx0 or v.x > rx1: continue
                    if v.y < ry0 or v.y > ry1: continue
                    sx, sy = self._project(v.x, v.y, w, h)
                    if (via_paint_hl is not None
                            and v.net_id == sel_net_id):
                        canvas.drawCircle(sx, sy, rpx - 0.5, via_paint_hl)
                    canvas.drawCircle(sx, sy, rpx, via_paint)

        self._skia_surface.flushAndSubmit()
        # Buffer is fully opaque (we cleared with opaque BG and drew opaque
        # traces). Strip alpha, ship as P6 PPM. tk.PhotoImage(data=...)
        # uses Tcl's C-side image loader (~10 ms vs ~2 s via ImageTk).
        rgb = _np.ascontiguousarray(self._skia_buf[:, :, :3])
        ppm = self._ppm_header_for(w, h) + rgb.tobytes()
        self._skia_photo = tk.PhotoImage(data=ppm, format="PPM")
        self.create_image(0, 0, image=self._skia_photo, anchor="nw")


    @staticmethod
    def _ppm_header_for(w: int, h: int) -> bytes:
        return f"P6 {w} {h} 255 ".encode("ascii")


    def _draw_traces_tk(self, topo, w: int, h: int) -> None:
        """Fallback path used when Skia / numpy / Pillow are unavailable.
        Identical output to the Skia path but goes through tk.create_line
        per segment — slow at high zoom levels.

        Synthetic ratsnest: dashed cross-layer edges use tk's `dash=(4, 4)`
        kwarg (free — handled inside Tcl). The 70 % alpha cue from the
        Skia path can't translate directly (tk colors are RGB-only), so
        we leave the color as-is here; users on this fallback tier
        already accept reduced fidelity.
        """
        rx0, ry0, rx1, ry1 = self._viewport_world(w, h)
        layer = self._view_layer
        sel_net_id: Optional[int] = None
        if self._selected_net:
            try:
                sel_net_id = topo.net_id_by_name(self._selected_net)
            except Exception:
                sel_net_id = None
        if self.zoom >= self.TRACE_DIMMED_ZOOM_THRESHOLD:
            dimmed_color = layer_color(layer, dim=True)
            for seg in _segments_by_layer(topo).get(layer, ()):
                if sel_net_id is not None and seg.net_id == sel_net_id:
                    continue
                sx_min = seg.x1 if seg.x1 < seg.x2 else seg.x2
                sx_max = seg.x1 if seg.x1 > seg.x2 else seg.x2
                sy_min = seg.y1 if seg.y1 < seg.y2 else seg.y2
                sy_max = seg.y1 if seg.y1 > seg.y2 else seg.y2
                if sx_max < rx0 or sx_min > rx1: continue
                if sy_max < ry0 or sy_min > ry1: continue
                p0x, p0y = self._project(seg.x1, seg.y1, w, h)
                p1x, p1y = self._project(seg.x2, seg.y2, w, h)
                if getattr(seg, "dashed", False):
                    self.create_line(p0x, p0y, p1x, p1y,
                                     fill=dimmed_color, width=1,
                                     dash=(4, 4))
                else:
                    self.create_line(p0x, p0y, p1x, p1y,
                                     fill=dimmed_color, width=1)
        if sel_net_id is not None:
            cached_id, cached_geom = self._geometry_net_cache
            if cached_id == sel_net_id:
                segs, polys = cached_geom
            else:
                try:
                    segs, polys = topo.geometry_on_net(sel_net_id)
                except Exception:
                    segs, polys = [], []
                self._geometry_net_cache = (sel_net_id, (segs, polys))

            # Cross-layer highlight: current layer = TRACE_HIGHLIGHT,
            # off-current layers = bright palette color for that layer.
            def _hl_for(seg_layer: str) -> str:
                return (self.TRACE_HIGHLIGHT if seg_layer == layer
                        else layer_color(seg_layer, dim=False))

            for seg in segs:
                p0x, p0y = self._project(seg.x1, seg.y1, w, h)
                p1x, p1y = self._project(seg.x2, seg.y2, w, h)
                if getattr(seg, "dashed", False):
                    self.create_line(
                        p0x, p0y, p1x, p1y,
                        fill=_hl_for(seg.layer),
                        width=2 if seg.layer == layer else 1,
                        dash=(4, 4),
                    )
                else:
                    self.create_line(
                        p0x, p0y, p1x, p1y,
                        fill=_hl_for(seg.layer),
                        width=2 if seg.layer == layer else 1,
                    )
            for poly in polys:
                pts: List[float] = []
                for vx, vy in poly.vertices:
                    px, py = self._project(vx, vy, w, h)
                    pts.append(px); pts.append(py)
                if len(pts) >= 4:
                    self.create_line(
                        *pts, fill=_hl_for(poly.layer), width=1,
                    )

        # Via markers. See `_draw_traces_skia` Phase C for the design
        # rationale; this is the simpler tk fallback. Open cyan ring
        # via create_oval. When on selected net, also draw a smaller
        # filled yellow disc inside.
        if self.zoom >= self.TRACE_DIMMED_ZOOM_THRESHOLD:
            vias = getattr(topo, "vias", None) or []
            if vias:
                rpx = self.VIA_MARKER_R_PX
                inner_r = max(1.0, rpx - 1.5)
                for v in vias:
                    if v.x < rx0 or v.x > rx1: continue
                    if v.y < ry0 or v.y > ry1: continue
                    sx, sy = self._project(v.x, v.y, w, h)
                    if sel_net_id is not None and v.net_id == sel_net_id:
                        self.create_oval(
                            sx - inner_r, sy - inner_r,
                            sx + inner_r, sy + inner_r,
                            fill=self.TRACE_HIGHLIGHT, outline="",
                        )
                    self.create_oval(
                        sx - rpx, sy - rpx, sx + rpx, sy + rpx,
                        outline=self.VIA_COLOR, width=1,
                    )


    def _draw_net_comps(self, w: int, h: int) -> None:
        """Every component with a pin on the selected net gets a yellow
        outline (no fill), like the old viewer."""
        for poly in self._net_visible_polys(w, h):
            flat = [v for pt in poly for v in pt]
            self.create_polygon(*flat, fill="", outline=self.NET_COMP_COLOR,
                                width=2)


    def _draw_net_pins(self, w: int, h: int) -> None:
        """Solid yellow dot on every pin of the selected net (any count),
        sized to its footprint's pad."""
        groups = self._net_pin_groups()
        if not groups:
            return
        ppu = self._px_per_unit(w, h)
        project = self._project
        oval = self.create_oval
        for pad_pitch, xs, ys in groups:
            r = self._net_pin_radius_px(pad_pitch, ppu)
            for x, y in zip(xs, ys):
                sx, sy = project(x, y, w, h)
                if sx < -r or sx > w + r or sy < -r or sy > h + r:
                    continue
                oval(sx - r, sy - r, sx + r, sy + r,
                     fill=self.NET_PIN_COLOR, outline="")


    def _draw_all_pins(self, w: int, h: int) -> None:
        """All-pins overlay (tk items). Components are culled by their
        cached world AABB against the viewport and by `_comp_pins_shown`
        (pitch + item budget) before any pin is projected; the selected
        component is skipped because `_draw_pins` draws its pins
        (brighter) right after."""
        entry = self._ensure_pin_index().get(self._view_layer)
        if not entry:
            return
        rx0, ry0, rx1, ry1 = self._viewport_world(w, h)
        ppu = self._px_per_unit(w, h)
        max_pins = self._overlay_budget(entry, w, h, ppu)[2]
        pin_floor = max(0.8, 1.2 * (self.zoom ** 0.35)) * 0.85
        pad_r = self._pad_radius_px
        color = self.ALL_PINS_COLOR
        project = self._project
        create_oval = self.create_oval
        selected = self._selected_refdes
        for c, shape, minx, miny, maxx, maxy, pitch, n in entry["comps"]:
            if maxx < rx0 or minx > rx1 or maxy < ry0 or miny > ry1:
                continue
            if c.refdes == selected or \
                    not self._comp_pins_shown(pitch, n, ppu, max_pins):
                continue
            pin_r = pad_r(self._pad_pitch(shape), ppu, pin_floor,
                          self.PAD_PITCH_FRAC_ALL)
            big = pin_r >= self.PAD_RING_MIN_R
            name_px = self._pad_name_px(shape, pin_r)
            theta = math.radians(c.rotation)
            ct, st = math.cos(theta), math.sin(theta)
            for pin_name, dx, dy in shape.pins:
                sx, sy = project(c.x + dx * ct - dy * st,
                                 c.y + dx * st + dy * ct, w, h)
                if sx < -2 or sx > w + 2 or sy < -2 or sy > h + 2:
                    continue
                if big:
                    create_oval(sx - pin_r, sy - pin_r, sx + pin_r, sy + pin_r,
                                fill="", outline=self.PAD_RING_COLOR, width=1)
                    if name_px:
                        self.create_text(
                            sx, sy, text=pin_name, fill=THEME_PIN_NAME,
                            font=("Consolas", -name_px, "bold"))
                else:
                    create_oval(sx - pin_r, sy - pin_r, sx + pin_r, sy + pin_r,
                                fill=color, outline="")


    def _draw_pins(self, c: Component, w: int, h: int) -> None:
        """Pads of the selected component, drawn exactly like every other
        part's pads (hollow ring + pin name) so numbers stay readable; only
        the clicked pin is marked, with a red ring."""
        shape = self.board.shapes.get(c.shape)
        if not shape:
            return
        theta = math.radians(c.rotation)
        ct, st = math.cos(theta), math.sin(theta)
        floor = max(0.8, 1.2 * (self.zoom ** 0.35))
        pin_r = self._pad_radius_px(self._pad_pitch(shape),
                                    self._px_per_unit(w, h), floor,
                                    self.PAD_PITCH_FRAC_ALL)
        ring = pin_r >= self.PAD_RING_MIN_R
        name_px = self._pad_name_px(shape, pin_r)
        for pin_name, dx, dy in shape.pins:
            sx, sy = self._project(c.x + dx * ct - dy * st,
                                   c.y + dx * st + dy * ct, w, h)
            if sx < -2 or sx > w + 2 or sy < -2 or sy > h + 2:
                continue
            chosen = pin_name == self._selected_pin
            if ring:
                self.create_oval(
                    sx - pin_r, sy - pin_r, sx + pin_r, sy + pin_r,
                    fill="", width=2 if chosen else 1,
                    outline=(self.SELECTED_PIN_COLOR if chosen
                             else self.PAD_RING_COLOR))
                if name_px:
                    self.create_text(
                        sx, sy, text=pin_name, fill=THEME_PIN_NAME,
                        font=("Consolas", -name_px, "bold"))
                    continue
            else:
                r = max(pin_r, 2.5) if not chosen else max(pin_r, 3.5)
                self.create_oval(
                    sx - r, sy - r, sx + r, sy + r, outline="",
                    fill=self.SELECTED_PIN_COLOR if chosen
                    else self.ALL_PINS_COLOR)
            if chosen:
                self.create_text(
                    sx + pin_r + 4, sy, text=pin_name, anchor="w",
                    fill=THEME_PIN_NAME, font=("Consolas", 10, "bold"))


    def _apply_zoom(self, cx: int, cy: int, factor_in: float) -> None:
        new_zoom = max(self.MIN_ZOOM, min(self.MAX_ZOOM, self.zoom * factor_in))
        factor = new_zoom / self.zoom
        if factor == 1.0:
            return
        canvas_cx = self.winfo_width() / 2
        canvas_cy = self.winfo_height() / 2
        self.pan_x = (cx - canvas_cx) * (1 - factor) + self.pan_x * factor
        self.pan_y = (cy - canvas_cy) * (1 - factor) + self.pan_y * factor
        self.zoom = new_zoom
        self._redraw()


    def _schedule_redraw(self) -> None:
        """Coalesce multiple state-change calls in the same Tk event into
        a single repaint. Mirrors BoardCanvasGL._schedule_redraw."""
        if self._redraw_pending:
            return
        self._redraw_pending = True
        self.after_idle(self._do_coalesced_redraw)


    def _do_coalesced_redraw(self) -> None:
        self._redraw_pending = False
        if self._tab_closed or not self._tab_active:
            return          # hidden tab / closed tab: repaint on re-show
        self._redraw()


    def _handle_click(self, cx: int, cy: int) -> None:
        # Measurement mode short-circuits component / pin selection. Two
        # points get captured; a third click resets and starts a new pair
        # (so users can measure repeatedly without leaving and re-entering
        # the mode).
        if self._measure_mode:
            wx, wy = self._unproject(cx, cy)
            if len(self._measure_pts) >= 2:
                self._measure_pts = [(wx, wy)]
                self._measure_hover = None
            else:
                self._measure_pts.append((wx, wy))
                if len(self._measure_pts) == 2:
                    self._measure_hover = None
            self._redraw()
            if self._on_measure_change:
                self._on_measure_change()
            return

        # Via punch-through and the "Always show pads" one-click pad
        # pick (nearest of the two wins; see CanvasCommon._click_via_or_
        # pad). Both run before the component pick: a via or a pad is a
        # small, deliberate target, so it beats the outline under the
        # cursor.
        if self._click_via_or_pad(cx, cy):
            return

        if self._selected_refdes:
            comp = self.board.components.get(self._selected_refdes)
            if comp and comp.layer == self._view_layer:
                shape = self.board.shapes.get(comp.shape)
                if shape:
                    pin = self._find_pin_at(comp, shape, cx, cy)
                    if pin:
                        if pin != self._selected_pin:
                            self._selected_pin = pin
                            self._redraw()
                            if self._on_pin_select:
                                self._on_pin_select(pin)
                        return

        refdes = self._find_component_at(cx, cy)
        if refdes is None:
            self._blank_click()
            return
        if refdes != self._selected_refdes:
            self._selected_refdes = refdes
            self._selected_pin = None
            self._redraw()
            if self._on_select:
                self._on_select(refdes)


# ----- GPU-accelerated board canvas (Tier 1) ------------------------------
#
# BoardCanvasGL replaces tk.Canvas with a pyopengltk OpenGLFrame and
# routes every draw call through a Skia GrDirectContext-backed surface.
# Trace overlays at 1920×1080 zoom 2.96 on Z490 (~13 k visible segments)
# render in ~3-7 ms with this path versus ~200 ms for the CPU+PPM path
# and ~10 s for the per-line tk.Canvas path.
#
# The class shares its public API with BoardCanvasCPU verbatim — same
# methods, same callback signatures, same properties. The app only
# touches the abstract API, so swapping backends is invisible to it.
#
# Only available when pyopengltk + PyOpenGL + Skia all import. The
# factory probes at startup and falls back to BoardCanvasCPU on any
# failure.


if _GL_AVAILABLE:
    class BoardCanvasGL(CanvasCommon, _OpenGLFrame):  # type: ignore[misc]
        """GPU-backed board renderer. Public API matches BoardCanvasCPU.

        Rendering pipeline (per redraw):
          1. Skia GL surface bound to the GrDirectContext.
          2. Clear to BG colour (opaque — we don't need alpha blending).
          3. Trace layer (dimmed all-segs as a single drawPath, then
             highlighted net's geometry via drawLine + drawPath).
          4. Component polygons (drawn via drawPath per component).
          5. Refdes labels (Skia drawTextBlob).
          6. Pin dots + selected-pin ring (Skia drawCircle).
          7. surface.flushAndSubmit() — pushes GPU work out.
          8. tkSwapBuffers() (called automatically by OpenGLFrame).

        Hit-testing reuses the same projection math the CPU class uses
        (copied not inherited so we keep tight ownership of state on the
        OpenGLFrame instance)."""

        # The all-pins overlay is one drawPoints per footprint here
        # (~2 ms for 17k pins), so the item budget that protects the
        # tk tier is raised to where it never limits in practice.
        ALL_PINS_MAX_VISIBLE = 250_000

        render_tier = "gl"


        def __init__(self, parent: tk.Misc, board: BoardModel, **kw):
            # OpenGLFrame doesn't accept bg/highlightthickness in the
            # same way; pass through the rest. Default to a sensible
            # initial size — the parent will resize it.
            kw.setdefault("width", 800)
            kw.setdefault("height", 600)
            super().__init__(parent, **kw)
            # Setting animate=0 means we don't run a redraw loop;
            # we redraw on demand from event bindings.
            self.animate = 0

            self.board = board
            self._highlight: Set[str] = set()
            self._selected_refdes: Optional[str] = None
            self._selected_pin: Optional[str] = None
            self._on_select: Optional[Callable[[Optional[str]], None]] = None
            self._on_layer_change: Optional[Callable[[str], None]] = None
            self._on_pin_select: Optional[Callable[[Optional[str]], None]] = None
            self._view_layer: str = "TOP"
            self._mirror_x: bool = False
            self._rotation_quadrant: int = 0
            self.zoom = 1.0
            self.pan_x = 0.0
            self.pan_y = 0.0
            self._drag_start: Optional[Tuple[int, int, float, float]] = None
            self._has_dragged = False
            self._show_traces: bool = False
            self._selected_net: Optional[str] = None
            self._on_traces_change: Optional[Callable[[bool], None]] = None
            # Measurement-tool state (mirrors BoardCanvasCPU). See that
            # class's __init__ for the field semantics — same shape, same
            # public API, just rendered via Skia instead of tk canvas items.
            self._measure_mode: bool = False
            self._measure_pts: List[Tuple[float, float]] = []
            self._measure_hover: Optional[Tuple[float, float]] = None
            self._on_measure_change: Optional[Callable[[], None]] = None

            # GL/Skia state — populated on first initgl() once the
            # OpenGL context is current.
            self._gl_ready = False
            self._grctx = None
            self._skia_surface = None
            self._skia_backend_target = None
            self._surface_w = 0
            self._surface_h = 0
            self._comp_arrays = None  # numpy cache built lazily
            self._typeface = None
            self._font_label = None
            self._font_pin = None
            self._font_status = None
            # Cached BG colour as a Skia Color so we don't recompute per
            # frame.
            self._bg_color = self._hex_to_skia(self.BG)
            # Pending redraw flag — coalesces multiple bursty events
            # (multiple <Configure> + <Expose> at startup) into a single
            # actual GL draw call via after_idle.
            self._redraw_scheduled = False
            # Selected-net geometry cache (mirrors BoardCanvasCPU). See
            # that class for cache invariants. Even on a GPU-backed
            # render, geometry_on_net itself runs on the CPU — caching
            # the (segs, polys) tuple skips a numpy mask + list-of-segs
            # rebuild every frame.
            self._geometry_net_cache: Tuple[
                Optional[int], Tuple[List[Any], List[Any]]
            ] = (None, ([], []))
            # Per-layer component count cache (mirrors BoardCanvasCPU).
            # The status bar reads this once per frame; previous code
            # ran a sum() over every component each redraw.
            self._comp_count_by_layer: Dict[str, int] = {}
            # "Always show pads" overlay (mirrors BoardCanvasCPU). The
            # GL tier additionally caches a world-space skia.Point list
            # per layer inside the index so a frame is one drawPoints.
            self._show_all_pins: bool = False
            self._pin_index: Optional[Dict[str, Dict[str, Any]]] = None

            self._compute_bounds()
            self._area_cache: Dict[str, float] = {}
            self._sorted_components: List[Component] = []
            self._reorder_components()

            # Same bindings as the CPU path. <Configure> is already
            # bound by the OpenGLFrame base for tkResize, but Tk
            # delivers all bound handlers, so adding ours is fine.
            self.bind("<Configure>", lambda e: self._on_configure())
            self.bind("<MouseWheel>", self._on_wheel)
            self.bind("<Button-4>", self._on_wheel_x11)
            self.bind("<Button-5>", self._on_wheel_x11)
            self.bind("<ButtonPress-1>", self._on_press)
            self.bind("<B1-Motion>", self._on_drag)
            self.bind("<ButtonRelease-1>", self._on_release)
            self.bind("<Motion>", self._on_motion)
            self.bind("<Leave>", lambda e: self._hide_hover(), add="+")


        def set_selected_net(self, net_name: Optional[str]) -> None:
            if net_name == self._selected_net:
                return
            self._selected_net = net_name
            self._schedule_redraw()     # net pins light up even with Traces off


        def toggle_traces(self) -> None:
            if not getattr(self.board, "topology_available", False):
                return
            self._show_traces = not self._show_traces
            if self._show_traces:
                # Force-build the topology now (3-6s) before any redraw
                # tries to read it — same UX the CPU path provides.
                try:
                    self.config(cursor="watch")
                    self.update_idletasks()
                    topo = self.board.topology
                    # Background SpatialHash warmup — see the matching
                    # block in BoardCanvasCPU.toggle_traces for the
                    # rationale and the race-safety argument.
                    ensure_spatial = getattr(topo, "_ensure_spatial", None)
                    if ensure_spatial is not None:
                        threading.Thread(
                            target=ensure_spatial, daemon=True,
                            name="topology-spatial-warmup",
                        ).start()
                finally:
                    self.config(cursor="")
            self._schedule_redraw()
            if self._on_traces_change:
                self._on_traces_change(self._show_traces)


        def set_board(self, board: BoardModel) -> None:
            self.board = board
            self._highlight = set()
            self._selected_refdes = None
            self._selected_pin = None
            self._selected_net = None
            self._net_pin_cache = None
            self._net_comp_cache = None
            self._show_traces = False
            self._area_cache = {}
            self._sorted_components = []
            # New topology object → drop the geometry-on-net cache. See
            # the BoardCanvasCPU.set_board comment for the rationale.
            self._geometry_net_cache = (None, ([], []))
            # And the per-layer component count cache, same reason.
            self._comp_count_by_layer = {}
            # And the memoized unit scale (mil vs centi-mil), same reason.
            self._units_per_mm_cache = None
            # And the all-pins index (user toggle itself survives).
            self._pin_index = None
            self._compute_bounds()
            self._reorder_components()
            self.zoom = 1.0
            self.pan_x = 0.0
            self.pan_y = 0.0
            self._view_layer = "TOP"
            self._mirror_x = False
            self._rotation_quadrant = 0
            self._schedule_redraw()
            if self._on_layer_change:
                self._on_layer_change(self._view_layer)
            if self._on_traces_change:
                self._on_traces_change(self._show_traces)


        def highlight(self, refdeses: List[str]) -> None:
            self._highlight = set(refdeses)
            if refdeses:
                first = self.board.components.get(refdeses[0])
                if first:
                    if first.layer != self._view_layer:
                        self.set_view_layer(first.layer)
                    if self.zoom > 1.5:
                        self._center_on(first.x, first.y)
            self._schedule_redraw()


        def select_refdes(
            self, refdes: Optional[str], center: bool = False,
        ) -> None:
            if refdes != self._selected_refdes:
                self._selected_pin = None
            if refdes:
                comp = self.board.components.get(refdes)
                if comp and comp.layer != self._view_layer:
                    self.set_view_layer(comp.layer)
            self._selected_refdes = refdes
            if center and refdes:
                comp = self.board.components.get(refdes)
                if comp:
                    self._center_on(comp.x, comp.y)
            self._schedule_redraw()


        def select_pin(
            self, pin_name: Optional[str], center: bool = False,
        ) -> None:
            if not self._selected_refdes:
                return
            self._selected_pin = pin_name
            if center and pin_name:
                comp = self.board.components.get(self._selected_refdes)
                if comp and comp.layer != self._view_layer:
                    self.set_view_layer(comp.layer)
                shape = self.board.shapes.get(comp.shape) if comp else None
                if comp and shape:
                    for name, dx, dy in shape.pins:
                        if name == pin_name:
                            theta = math.radians(comp.rotation)
                            ct, st = math.cos(theta), math.sin(theta)
                            wx = comp.x + dx * ct - dy * st
                            wy = comp.y + dx * st + dy * ct
                            if self.zoom < 8:
                                self.zoom = 12.0
                            self._center_on(wx, wy)
                            break
            self._schedule_redraw()
            if self._on_pin_select:
                self._on_pin_select(pin_name)


        def reset_view(self) -> None:
            self.zoom = 1.0
            self.pan_x = 0.0
            self.pan_y = 0.0
            self._schedule_redraw()

        # ---- internal helpers — geometry / projection --------------------
        # Same math as BoardCanvasCPU. Kept self-contained on this class
        # so the CPU class can move/refactor without breaking us.

        def _compute_bounds(self) -> None:
            xs = [c.x for c in self.board.components.values()]
            ys = [c.y for c in self.board.components.values()]
            if not xs or not ys:
                self.bounds = (0.0, 0.0, 1.0, 1.0)
                return
            self.bounds = (min(xs), min(ys), max(xs), max(ys))
            # Invalidate the cached numpy component arrays — they'll
            # be rebuilt on the next frame.
            self._comp_arrays = None


        def _reorder_components(self) -> None:
            def area_of(c: Component) -> float:
                cached = self._area_cache.get(c.refdes)
                if cached is not None:
                    return cached
                s = self.board.shapes.get(c.shape)
                if not s or not s.pins:
                    a = 0.0
                else:
                    x0, y0, x1, y1 = s.bbox()
                    a = (x1 - x0) * (y1 - y0)
                self._area_cache[c.refdes] = a
                return a
            self._sorted_components = sorted(
                self.board.components.values(),
                key=lambda c: -area_of(c),
            )
            # Invalidate the per-component numpy cache — its row
            # order is keyed off _sorted_components.
            self._comp_arrays = None


        def _projection_params(
            self, w: int, h: int,
        ) -> Tuple[float, float, float, float, float, float]:
            """Returns (rx0, ry1, base_scale, base_ox, base_oy, cx)
            cached pieces of the projection so per-segment hot-loops
            don't re-derive them every call. Pure function of the view
            state; cheap; called once per redraw."""
            rx0, ry0, rx1, ry1 = self._render_bounds()
            bw = max(rx1 - rx0, 1.0)
            bh = max(ry1 - ry0, 1.0)
            pad = 12
            base_scale = min(
                (w - 2 * pad) / bw, (h - 2 * pad) / bh,
            )
            base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
            base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
            return rx0, ry1, base_scale, base_ox, base_oy, 0.0


        def _project(
            self, x: float, y: float, w: int, h: int,
        ) -> Tuple[float, float]:
            # Hot path during a redraw: use the cached snapshot built
            # in `_make_proj_state` so each call is just arithmetic.
            proj = getattr(self, "_frame_proj", None)
            if proj is not None:
                (x0, x1c, cx_w, cy_w, mirror, quad,
                 rx0_, ry1_, base_scale, base_ox, base_oy,
                 cx_s, cy_s, zoom, pan_x, pan_y) = proj
                if mirror:
                    x = (x0 + x1c) - x
                if quad == 0:
                    rx, ry = x, y
                elif quad == 1:
                    rx, ry = cx_w + (y - cy_w), cy_w - (x - cx_w)
                elif quad == 2:
                    rx, ry = (2 * cx_w) - x, (2 * cy_w) - y
                else:
                    rx, ry = cx_w - (y - cy_w), cy_w + (x - cx_w)
                base_sx = base_ox + (rx - rx0_) * base_scale
                base_sy = base_oy + (ry1_ - ry) * base_scale
                sx = cx_s + (base_sx - cx_s) * zoom + pan_x
                sy = cy_s + (base_sy - cy_s) * zoom + pan_y
                return sx, sy
            # Cold path (hit-testing / unproject scaffolding) — full
            # recompute. Only called outside the redraw window.
            rx, ry = self._apply_view_transform(x, y)
            rx0_, ry0_, rx1_, ry1_ = self._render_bounds()
            bw = max(rx1_ - rx0_, 1.0)
            bh = max(ry1_ - ry0_, 1.0)
            pad = 12
            base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
            base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
            base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
            base_sx = base_ox + (rx - rx0_) * base_scale
            base_sy = base_oy + (ry1_ - ry) * base_scale
            cx, cy = w / 2, h / 2
            sx = cx + (base_sx - cx) * self.zoom + self.pan_x
            sy = cy + (base_sy - cy) * self.zoom + self.pan_y
            return sx, sy


        def _unproject(
            self, sx: float, sy: float,
        ) -> Tuple[float, float]:
            w, h = self.winfo_width(), self.winfo_height()
            cx, cy = w / 2, h / 2
            rx0_, ry0_, rx1_, ry1_ = self._render_bounds()
            bw = max(rx1_ - rx0_, 1.0)
            bh = max(ry1_ - ry0_, 1.0)
            pad = 12
            base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
            base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
            base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
            base_sx = (sx - cx - self.pan_x) / self.zoom + cx
            base_sy = (sy - cy - self.pan_y) / self.zoom + cy
            rx = (base_sx - base_ox) / base_scale + rx0_
            ry = ry1_ - (base_sy - base_oy) / base_scale
            return self._invert_view_transform(rx, ry)


        def _center_on(self, wx: float, wy: float) -> None:
            w, h = self.winfo_width(), self.winfo_height()
            if w < 30 or h < 30:
                return
            rx, ry = self._apply_view_transform(wx, wy)
            rx0_, ry0_, rx1_, ry1_ = self._render_bounds()
            bw = max(rx1_ - rx0_, 1.0)
            bh = max(ry1_ - ry0_, 1.0)
            pad = 12
            base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
            base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
            base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
            base_sx = base_ox + (rx - rx0_) * base_scale
            base_sy = base_oy + (ry1_ - ry) * base_scale
            cx, cy = w / 2, h / 2
            self.pan_x = -(base_sx - cx) * self.zoom
            self.pan_y = -(base_sy - cy) * self.zoom


        def _reorient(self, mutate: Callable[[], None]) -> None:
            w, h = self.winfo_width(), self.winfo_height()
            wx_center = wy_center = None
            if w >= 30 and h >= 30:
                wx_center, wy_center = self._unproject(w / 2, h / 2)
            mutate()
            if wx_center is not None:
                self._center_on(wx_center, wy_center)
            self._schedule_redraw()


        @staticmethod
        def _hex_to_skia(hex_color: str, alpha: int = 255):
            c = hex_color.lstrip("#")
            r = int(c[0:2], 16)
            g = int(c[2:4], 16)
            b = int(c[4:6], 16)
            return _skia.Color(r, g, b, alpha)

        # ---- GL lifecycle -------------------------------------------------

        def initgl(self) -> None:
            """Called by OpenGLFrame on first map and on every resize.
            Idempotent: only builds the GrDirectContext once. Resize
            handling is in `_ensure_surface`."""
            if self._tab_closed:
                return      # resources were released; never rebuild them
            w = max(self.winfo_width(), 1)
            h = max(self.winfo_height(), 1)
            _GL.glViewport(0, 0, w, h)
            r, g, b = (int(self.BG.lstrip("#")[i:i+2], 16) / 255.0
                       for i in (0, 2, 4))
            _GL.glClearColor(r, g, b, 1.0)
            if self._grctx is None:
                self._grctx = _skia.GrDirectContext.MakeGL()
                if self._grctx is None:
                    raise RuntimeError(
                        "Skia GrDirectContext.MakeGL returned None — "
                        "GL context not initialised correctly?"
                    )
                # Default Skia typeface — portable across platforms.
                # MakeFromName(None) gives whatever the OS provides.
                try:
                    self._typeface = _skia.Typeface.MakeFromName(
                        "", _skia.FontStyle.Bold(),
                    )
                except Exception:
                    self._typeface = _skia.Typeface()
                self._font_label = _skia.Font(self._typeface, 9.0)
                self._font_label.setEdging(_skia.Font.Edging.kAntiAlias)
                self._font_pin = _skia.Font(self._typeface, 10.0)
                self._font_pin.setEdging(_skia.Font.Edging.kAntiAlias)
                self._font_status = _skia.Font(self._typeface, 11.0)
                self._font_status.setEdging(_skia.Font.Edging.kAntiAlias)
                self._gl_ready = True


        def release_resources(self) -> None:
            """Free the Skia surface and GrDirectContext of this canvas
            before the widget is destroyed (tab close). The GL context is
            made current first so Skia can release its GPU objects
            cleanly; every step is best effort so a failure here can never
            block closing the tab. After this the canvas ignores redraws
            and `initgl` no longer rebuilds anything."""
            self._tab_active = False
            self._tab_closed = True
            grctx = self._grctx
            try:
                if grctx is not None:
                    self.tkMakeCurrent()
            except Exception:
                pass
            # Drop everything that refers to the context before abandoning
            # it: the surface wraps the context's backend target, and the
            # fonts / typeface are Skia objects too.
            self._skia_surface = None
            self._skia_backend_target = None
            self._font_label = None
            self._font_pin = None
            self._font_status = None
            self._typeface = None
            self._comp_arrays = None
            self._pin_index = None
            self._geometry_net_cache = (None, ([], []))
            self._grctx = None
            self._gl_ready = False
            if grctx is not None:
                try:
                    release = (getattr(grctx, "releaseResourcesAndAbandonContext",
                                       None)
                               or getattr(grctx, "abandonContext", None))
                    if release is not None:
                        release()
                except Exception:
                    traceback.print_exc()


        def _ensure_surface(self, w: int, h: int) -> None:
            """Create / resize the Skia surface so it wraps GL framebuffer
            0 (the default backbuffer that tkSwapBuffers presents). Using
            an off-screen FBO via Surface.MakeRenderTarget would render
            into an invisible buffer — pixels would be drawn correctly
            but never reach the screen. We instead build a Skia surface
            backed by FBO 0 directly so flushAndSubmit + tkSwapBuffers
            display the result. Origin is bottom-left because GL's
            default framebuffer is y-flipped relative to Skia's
            top-left convention."""
            if (self._skia_surface is not None
                    and self._surface_w == w
                    and self._surface_h == h):
                return
            from OpenGL.GL import GL_RGBA8
            fb_info = _skia.GrGLFramebufferInfo(0, GL_RGBA8)
            # Stash the backend target on self — Skia requires it to
            # outlive the surface that wraps it.
            self._skia_backend_target = _skia.GrBackendRenderTarget(
                w, h, 0, 8, fb_info,
            )
            self._skia_surface = _skia.Surface.MakeFromBackendRenderTarget(
                self._grctx, self._skia_backend_target,
                _skia.GrSurfaceOrigin.kBottomLeft_GrSurfaceOrigin,
                _skia.kRGBA_8888_ColorType, None,
            )
            if self._skia_surface is None:
                # GL surface creation failed despite MakeGL having
                # succeeded — leave us alive on a CPU raster surface
                # (will read back via PhotoImage in derived methods,
                # not handled here — visible degradation but no crash).
                self._skia_surface = _skia.Surface(w, h)
            self._surface_w = w
            self._surface_h = h


        def _schedule_redraw(self) -> None:
            """Coalesce multiple state-change calls in the same Tk
            event into a single GL frame."""
            if self._tab_closed:
                return
            if self._redraw_scheduled or not self._gl_ready:
                # If GL isn't up yet, the first <Map> / <Configure>
                # will trigger initgl + tkExpose anyway.
                if not self._gl_ready:
                    # Force a paint as soon as the widget is realised.
                    pass
                if self._redraw_scheduled:
                    return
            self._redraw_scheduled = True
            self.after_idle(self._do_redraw)


        def _do_redraw(self) -> None:
            self._redraw_scheduled = False
            if self._tab_closed or not self._tab_active:
                return      # hidden tab / closed tab: repaint on re-show
            if not self.winfo_ismapped():
                return
            try:
                # _display() in OpenGLFrame: makes context current,
                # calls redraw(), swaps buffers.
                self._display()
            except Exception:
                traceback.print_exc()


        def _on_configure(self) -> None:
            # OpenGLFrame.tkResize updates self.width/height and calls
            # initgl. We just need to re-build the Skia surface to the
            # new dimensions and schedule a redraw.
            self._skia_surface = None
            self._schedule_redraw()


        def redraw(self) -> None:
            """Per-frame draw. Called by OpenGLFrame after the GL
            context has been made current. We render into the Skia
            surface; OpenGLFrame.tkSwapBuffers() is called for us."""
            w, h = self.winfo_width(), self.winfo_height()
            if w < 4 or h < 4:
                return
            if not self._gl_ready:
                return
            self._ensure_surface(w, h)
            _GL.glViewport(0, 0, w, h)
            canvas = self._skia_surface.getCanvas()
            canvas.clear(self._bg_color)

            dot_r = max(1.0, self.DOT_RADIUS * (self.zoom ** 0.4))
            # Compute and cache the projection scalars once per frame.
            # Hot loops (component pass + trace pass) read off this
            # snapshot so they don't re-derive _render_bounds and the
            # base scale per primitive.
            self._frame_proj = self._make_proj_state(w, h)

            if self._show_traces:
                self._draw_traces_gl(canvas, w, h)

            self._draw_components_gl(canvas, w, h, dot_r)

            # All-pins overlay: above outlines, below the selected
            # component's brighter pins (same order as the CPU tier).
            if self._all_pins_visible(w, h):
                self._draw_all_pins_gl(canvas, w, h)

            self._draw_net_comps_gl(canvas, w, h)
            self._draw_net_pins_gl(canvas, w, h)

            if self._selected_refdes:
                c = self.board.components.get(self._selected_refdes)
                if c and c.layer == self._view_layer:
                    self._draw_pins_gl(canvas, c, w, h)

            self._draw_status_text(canvas, w, h)

            # Measurement overlay sits on top of everything. Drawing it
            # last in the paint pass mirrors what BoardCanvasCPU does at
            # the end of _redraw — keeps the line + label legible even
            # when it crosses dense trace areas.
            if self._measure_mode and (
                self._measure_pts or self._measure_hover
            ):
                self._draw_measurement_overlay_gl(canvas, w, h)

            self._skia_surface.flushAndSubmit()
            # Drop the per-frame projection cache so subsequent
            # hit-test / unproject calls don't pick up a stale view.
            self._frame_proj = None
            # Skia may have left GL state altered. Reset so the
            # subsequent SwapBuffers (Tk-driven) doesn't see stale
            # state. Cheap (~0.05 ms).
            try:
                self._grctx.resetContext()
            except Exception:
                pass


        def _make_proj_state(self, w: int, h: int):
            """Snapshot of all projection scalars used by hot loops.
            Returned as a flat tuple of plain floats so dict / attr
            lookup stays out of the inner code path."""
            x0, y0, x1, y1 = self.bounds
            cx_w = (x0 + x1) / 2
            cy_w = (y0 + y1) / 2
            mirror = (self._view_layer == "BOTTOM") ^ self._mirror_x
            quad = self._rotation_quadrant % 4
            rx0_, ry0_, rx1_, ry1_ = self._render_bounds()
            bw = max(rx1_ - rx0_, 1.0)
            bh = max(ry1_ - ry0_, 1.0)
            pad = 12
            base_scale = min((w - 2 * pad) / bw, (h - 2 * pad) / bh)
            base_ox = pad + (w - 2 * pad - bw * base_scale) / 2
            base_oy = pad + (h - 2 * pad - bh * base_scale) / 2
            return (x0, x1, cx_w, cy_w, bool(mirror), quad,
                    rx0_, ry1_, base_scale, base_ox, base_oy,
                    w / 2, h / 2, self.zoom, self.pan_x, self.pan_y)

        # ---- per-layer GL drawing ----------------------------------------

        def _ensure_comp_arrays(self) -> None:
            """Pre-compute per-component data once per board:
              - World-space polygon corners (numpy arrays, for the
                size-based per-frame classification + auto-labels).
              - World-space pre-built Skia Paths (one per layer)
                containing every component outline. Used to render
                the bulk of components in a single drawPath via
                canvas.concat(matrix).

            Y is negated at path-build time so the matrix from
            `_world_to_screen_matrix` works for both segments and
            components (both use the same world→screen affine).
            """
            if self._comp_arrays is not None:
                return
            comps = self._sorted_components
            n = len(comps)
            wx = _np.full((n, 4), _np.nan, dtype=_np.float32)
            wy = _np.full((n, 4), _np.nan, dtype=_np.float32)
            cx_arr = _np.empty(n, dtype=_np.float32)
            cy_arr = _np.empty(n, dtype=_np.float32)
            has_poly = _np.zeros(n, dtype=_np.bool_)
            layer_top = _np.zeros(n, dtype=_np.bool_)
            refdes = [None] * n
            world_size = _np.zeros(n, dtype=_np.float32)
            comp_path_top = _skia.Path()
            comp_path_bot = _skia.Path()
            for i, c in enumerate(comps):
                refdes[i] = c.refdes
                cx_arr[i] = c.x
                cy_arr[i] = c.y
                is_top = (c.layer == "TOP")
                layer_top[i] = is_top
                world = self._component_polygon_world(c)
                if world is not None:
                    has_poly[i] = True
                    xs = []
                    ys = []
                    for k, (px, py) in enumerate(world):
                        wx[i, k] = px
                        wy[i, k] = py
                        xs.append(px); ys.append(py)
                    world_size[i] = max(
                        max(xs) - min(xs), max(ys) - min(ys),
                    )
                    target = comp_path_top if is_top else comp_path_bot
                    target.moveTo(world[0][0], -world[0][1])
                    target.lineTo(world[1][0], -world[1][1])
                    target.lineTo(world[2][0], -world[2][1])
                    target.lineTo(world[3][0], -world[3][1])
                    target.close()
            self._comp_arrays = {
                "wx": wx, "wy": wy,
                "cx": cx_arr, "cy": cy_arr,
                "has_poly": has_poly,
                "layer_top": layer_top,
                "world_size": world_size,
                "refdes": refdes,
                "comp_path_top": comp_path_top,
                "comp_path_bot": comp_path_bot,
            }


        def _draw_components_gl(
            self, canvas, w: int, h: int, dot_r: float,
        ) -> None:
            """Draw all visible components into the Skia GL surface.
            Visual rules match BoardCanvasCPU._draw_one exactly.

            Optimisation: normal-mode components for the active layer
            are batched into TWO Skia paths (one per layer colour
            since this layer is always one of the two; we just bundle
            outlines for the active layer). The highlighted +
            selected components — rare — still get individual paths
            for fills + thicker outlines + labels. Auto-labels for
            big chips are emitted in a second per-component pass.
            """
            sel_refdes = self._selected_refdes
            highlight = self._highlight
            view_layer = self._view_layer

            top_color = self._hex_to_skia(self.TOP_COLOR)
            bot_color = self._hex_to_skia(self.BOTTOM_COLOR)
            highlight_fill = self._hex_to_skia(self.HIGHLIGHT)
            highlight_ring = self._hex_to_skia(self.HIGHLIGHT_RING)
            sel_outline = self._hex_to_skia(self.SELECTED_OUTLINE)
            label_top_fixed = self._hex_to_skia(THEME_LABEL_TOP)
            label_bot_fixed = self._hex_to_skia(THEME_LABEL_BOTTOM)
            label_highlight_color = self._hex_to_skia(THEME_LABEL_HIGHLIGHT)
            label_selected_color = self._hex_to_skia(THEME_LABEL_SELECTED)

            stroke_paint = _skia.Paint()
            stroke_paint.setStyle(_skia.Paint.Style.kStroke_Style)
            stroke_paint.setAntiAlias(True)
            stroke_paint.setStrokeWidth(1.0)

            stroke_paint_thick = _skia.Paint()
            stroke_paint_thick.setStyle(_skia.Paint.Style.kStroke_Style)
            stroke_paint_thick.setAntiAlias(True)
            stroke_paint_thick.setStrokeWidth(2.0)

            fill_paint = _skia.Paint()
            fill_paint.setStyle(_skia.Paint.Style.kFill_Style)
            fill_paint.setAntiAlias(True)

            text_paint = _skia.Paint()
            text_paint.setAntiAlias(True)

            # ---- Pass 1: bulk component outlines (matrix-transformed) ---
            # The pre-built world-space path contains every component
            # outline on this layer. Drawing it with canvas.concat(M)
            # is essentially a single GPU command — sub-millisecond
            # regardless of board size.
            #
            # Highlight/selected components and big-chip auto-labels
            # are handled in the next pass (per-frame projection so
            # the screen-pixel size threshold is exact).
            self._ensure_comp_arrays()
            arrs = self._comp_arrays
            (_, _, _, _, _, _, _, _, base_scale, _, _, _, _,
             zoom, _, _) = self._frame_proj
            effective_scale = base_scale * zoom

            view_is_inner = view_layer not in ("TOP", "BOTTOM")
            if view_is_inner:
                # Inner copper layer in view: components live on TOP/
                # BOTTOM only, so paint *both* outline paths in the
                # faint ghost colour and return early — no labels, no
                # highlight, no selection. Mirrors BoardCanvasCPU's
                # `_draw_ghost` ghost-only branch.
                ghost_paint = _skia.Paint()
                ghost_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                ghost_paint.setAntiAlias(True)
                ghost_paint.setColor(self._hex_to_skia(self.GHOST_OUTLINE))
                ghost_paint.setStrokeWidth(
                    1.0 / effective_scale if effective_scale > 1e-6 else 1.0
                )
                matrix = self._world_to_screen_matrix()
                canvas.save()
                canvas.concat(matrix)
                canvas.drawPath(arrs["comp_path_top"], ghost_paint)
                canvas.drawPath(arrs["comp_path_bot"], ghost_paint)
                canvas.restore()
                return

            world_comp_path = (arrs["comp_path_top"] if view_layer == "TOP"
                               else arrs["comp_path_bot"])
            stroke_paint.setColor(layer_color := (
                top_color if view_layer == "TOP" else bot_color
            ))
            # 1px on screen regardless of zoom (matrix scales strokes).
            stroke_paint.setStrokeWidth(
                1.0 / effective_scale if effective_scale > 1e-6 else 1.0
            )
            matrix = self._world_to_screen_matrix()
            canvas.save()
            canvas.concat(matrix)
            canvas.drawPath(world_comp_path, stroke_paint)
            canvas.restore()
            # Restore stroke width to 1.0 for the rest of the pipeline.
            stroke_paint.setStrokeWidth(1.0)

            # ---- Pass 2: big-chip auto-labels + dot fallback ------------
            # We still need per-frame screen-pixel data for these:
            #   - Auto-labels for chips with screen size >= 18 px
            #   - Dots for components whose polygon is < 3 px on screen
            # Both require knowing the projected size, so we fall
            # through the same vectorised projection but only build
            # the small Python tails (labels + dots).
            wx = arrs["wx"]; wy = arrs["wy"]
            has_poly = arrs["has_poly"]; layer_top = arrs["layer_top"]
            cx_w = arrs["cx"]; cy_w = arrs["cy"]
            refdes_list = arrs["refdes"]

            want_top = (view_layer == "TOP")
            mask = (layer_top == want_top)
            if highlight or sel_refdes:
                exclude = set(highlight)
                if sel_refdes:
                    exclude.add(sel_refdes)
                if exclude:
                    excl_mask = _np.array(
                        [r in exclude for r in refdes_list],
                        dtype=_np.bool_,
                    )
                    mask &= ~excl_mask

            idx = _np.flatnonzero(mask)
            dot_records_x: List[float] = []
            dot_records_y: List[float] = []
            big_chip_labels: List[Tuple[str, float, float, float, bool]] = []

            if idx.size > 0:
                wxv = wx[idx]
                wyv = wy[idx]
                flat_x = wxv.reshape(-1)
                flat_y = wyv.reshape(-1)
                nan_x = _np.isnan(flat_x)
                if nan_x.any():
                    cx_rep = _np.repeat(cx_w[idx], 4)
                    cy_rep = _np.repeat(cy_w[idx], 4)
                    flat_x = _np.where(nan_x, cx_rep, flat_x)
                    flat_y = _np.where(_np.isnan(flat_y), cy_rep, flat_y)
                psx, psy = self._project_arrays(flat_x, flat_y)
                psx = psx.reshape(-1, 4)
                psy = psy.reshape(-1, 4)
                cdx, cdy = self._project_arrays(cx_w[idx], cy_w[idx])
                pmin_x = psx.min(axis=1)
                pmax_x = psx.max(axis=1)
                pmin_y = psy.min(axis=1)
                pmax_y = psy.max(axis=1)
                poly_w_arr = pmax_x - pmin_x
                poly_h_arr = pmax_y - pmin_y
                onscreen = (
                    (pmax_x >= -10) & (pmin_x <= w + 10)
                    & (pmax_y >= -10) & (pmin_y <= h + 10)
                )
                draw_poly = (
                    has_poly[idx]
                    & onscreen
                    & ((poly_w_arr >= 3) | (poly_h_arr >= 3))
                )
                dot_only = onscreen & ~draw_poly
                # Cheap numpy pre-filter: smallest possible label is
                # LABEL_MIN_PX tall, so skip boxes that cannot fit one.
                big_mask = draw_poly & (
                    _np.maximum(poly_w_arr, poly_h_arr)
                    >= LABEL_MIN_PX / _LABEL_H_FRAC
                )

                idx_list = idx.tolist()
                if big_mask.any():
                    pmin_x_l = pmin_x.tolist()
                    pmax_x_l = pmax_x.tolist()
                    pmin_y_l = pmin_y.tolist()
                    pmax_y_l = pmax_y.tolist()
                    pw_l = poly_w_arr.tolist()
                    ph_l = poly_h_arr.tolist()
                    big_idx = _np.flatnonzero(big_mask).tolist()
                    for j in big_idx:
                        poly_w_v = pw_l[j]
                        poly_h_v = ph_l[j]
                        fit = fit_label_oriented(refdes_list[idx_list[j]],
                                                 poly_w_v, poly_h_v)
                        if fit is None:
                            continue
                        big_chip_labels.append((
                            refdes_list[idx_list[j]],
                            (pmin_x_l[j] + pmax_x_l[j]) / 2,
                            (pmin_y_l[j] + pmax_y_l[j]) / 2,
                            float(fit[0]), fit[1],
                        ))

                if dot_only.any():
                    cdx_l = cdx.tolist()
                    cdy_l = cdy.tolist()
                    dot_idx = _np.flatnonzero(dot_only).tolist()
                    for j in dot_idx:
                        sx = cdx_l[j]; sy = cdy_l[j]
                        if -10 <= sx <= w + 10 and -10 <= sy <= h + 10:
                            dot_records_x.append(sx)
                            dot_records_y.append(sy)

            # Dot-sized components — many small circles. The bulk
            # outline path drew them as 4-vertex squares; we still
            # add a small filled dot at the centre so very-small
            # parts have a visible "presence".
            if dot_records_x:
                fill_paint.setColor(layer_color)
                for sx, sy in zip(dot_records_x, dot_records_y):
                    canvas.drawCircle(sx, sy, dot_r, fill_paint)

            # Auto-labels for big chips — same colour as the original
            # CPU path (#9fb6ff / #ffaa9f) selected by the layer.
            if big_chip_labels:
                text_color = (label_top_fixed if view_layer == "TOP"
                              else label_bot_fixed)
                big_color = self._hex_to_skia(THEME_LABEL_BIG)
                # Group by (size, rotated, big) so each Font is built once.
                from collections import defaultdict
                groups: Dict[Tuple[float, bool],
                             List[Tuple[str, float, float]]] = defaultdict(list)
                for refdes, cx, cy, fs, rot in big_chip_labels:
                    groups[(round(fs), rot)].append((refdes, cx, cy))
                for (fs, rot), items in groups.items():
                    font = _skia.Font(self._typeface, float(fs))
                    font.setEdging(_skia.Font.Edging.kAntiAlias)
                    text_paint.setColor(big_color if fs >= LABEL_BIG_PX
                                        else text_color)
                    for refdes, cx, cy in items:
                        self._draw_text_centered(canvas, refdes, font,
                                                 text_paint, cx, cy, rot)

            # ---- Pass 2: highlighted components (rare, individual draw).
            for refdes in highlight:
                if refdes == sel_refdes:
                    continue
                c = self.board.components.get(refdes)
                if c and c.layer == view_layer:
                    self._draw_one_gl(
                        canvas, c, w, h, dot_r,
                        mode="highlight",
                        layer_color=(top_color if c.layer == "TOP"
                                     else bot_color),
                        fill_paint=fill_paint,
                        stroke_paint=stroke_paint,
                        text_paint=text_paint,
                        label_color=label_highlight_color,
                        highlight_fill=highlight_fill,
                        highlight_ring=highlight_ring,
                        sel_outline=sel_outline,
                    )

            # ---- Pass 3: selected component — top-most.
            if sel_refdes:
                c = self.board.components.get(sel_refdes)
                if c and c.layer == view_layer:
                    self._draw_one_gl(
                        canvas, c, w, h, dot_r,
                        mode="selected",
                        layer_color=(top_color if c.layer == "TOP"
                                     else bot_color),
                        fill_paint=fill_paint,
                        stroke_paint=stroke_paint,
                        text_paint=text_paint,
                        label_color=label_selected_color,
                        highlight_fill=highlight_fill,
                        highlight_ring=highlight_ring,
                        sel_outline=sel_outline,
                    )


        def _draw_one_gl(
            self, canvas, c: Component, w: int, h: int, dot_r: float,
            *, mode: str, layer_color, fill_paint, stroke_paint, text_paint,
            label_color, highlight_fill, highlight_ring, sel_outline,
        ) -> None:
            if mode == "normal":
                fill, outline, outline_width = None, layer_color, 1.0
                want_label = False
            elif mode == "highlight":
                fill = highlight_fill
                outline = highlight_ring
                outline_width = 2.0
                want_label = True
            else:  # selected
                # No body fill on a plain selection — outline + label
                # carries the indicator and the trace overlay below
                # stays visible. Step-highlighted components keep their
                # bright fill since the user is actively tracking them.
                fill = (highlight_fill if c.refdes in self._highlight
                        else None)
                outline = sel_outline
                outline_width = 2.0
                want_label = False

            poly = self._component_polygon_screen(c, w, h)
            if poly:
                x0p, y0p, x1p, y1p = self._bbox_of_points(poly)
                if x1p < -10 or x0p > w + 10 or y1p < -10 or y0p > h + 10:
                    return
                poly_w = x1p - x0p
                poly_h = y1p - y0p
                if poly_w >= 3 or poly_h >= 3:
                    auto_fit = (fit_label_oriented(c.refdes, poly_w, poly_h)
                                if mode in ("normal", "selected") else None)
                    auto_label = auto_fit is not None
                    auto_size, auto_rot = (auto_fit if auto_fit
                                           else (None, False))
                    if mode == "normal" and max(poly_w, poly_h) >= 18:
                        outline_width = 2.0
                    path = _skia.Path()
                    px, py = poly[0]
                    path.moveTo(px, py)
                    for px, py in poly[1:]:
                        path.lineTo(px, py)
                    path.close()
                    if fill is not None:
                        fill_paint.setColor(fill)
                        canvas.drawPath(path, fill_paint)
                    stroke_paint.setColor(outline)
                    stroke_paint.setStrokeWidth(outline_width)
                    canvas.drawPath(path, stroke_paint)
                    if want_label or auto_label:
                        if want_label:
                            text_color = label_color
                        else:
                            text_color = (self._hex_to_skia(THEME_LABEL_TOP)
                                          if c.layer == "TOP"
                                          else self._hex_to_skia(THEME_LABEL_BOTTOM))
                        font_size = 9.0 if want_label else float(auto_size)
                        if not want_label and auto_size >= LABEL_BIG_PX:
                            text_color = self._hex_to_skia(THEME_LABEL_BIG)
                        font = self._font_label
                        if abs(font.getSize() - font_size) > 0.5:
                            font = _skia.Font(self._typeface, font_size)
                            font.setEdging(_skia.Font.Edging.kAntiAlias)
                        text_paint.setColor(text_color)
                        self._draw_text_centered(
                            canvas, c.refdes, font, text_paint,
                            (x0p + x1p) / 2, (y0p + y1p) / 2,
                            rotated=bool(auto_rot and not want_label),
                        )
                    return

            # Fallback: tiny shape — render as a dot.
            sx, sy = self._project(c.x, c.y, w, h)
            if sx < -10 or sx > w + 10 or sy < -10 or sy > h + 10:
                return
            dot_color = fill if fill is not None else outline
            fill_paint.setColor(dot_color)
            canvas.drawCircle(sx, sy, dot_r, fill_paint)
            if want_label:
                text_paint.setColor(label_color)
                font = self._font_label
                # Anchor west; baseline-aligned manual offset.
                metrics = font.getMetrics()
                baseline = sy - (metrics.fAscent + metrics.fDescent) / 2
                blob = _skia.TextBlob.MakeFromString(c.refdes, font)
                canvas.drawTextBlob(
                    blob, sx + dot_r + 4, baseline, text_paint,
                )


        def _draw_text_centered(
            self, canvas, text: str, font, paint,
            cx: float, cy: float, rotated: bool = False,
        ) -> None:
            """Centre the text both horizontally and vertically. Skia
            measures by ascent/descent, so we shift cy by (asc+desc)/2.
            `rotated` draws it reading bottom-to-top about (cx, cy)."""
            blob = _skia.TextBlob.MakeFromString(text, font)
            try:
                width = font.measureText(text)
            except Exception:
                # Older skia binding — measure via advance widths.
                widths = font.getWidths(font.textToGlyphs(text))
                width = sum(widths)
            metrics = font.getMetrics()
            baseline = cy - (metrics.fAscent + metrics.fDescent) / 2
            if rotated:
                canvas.save()
                canvas.rotate(-90.0, cx, cy)
            canvas.drawTextBlob(
                blob, cx - width / 2, baseline, paint,
            )
            if rotated:
                canvas.restore()


        def _draw_net_comps_gl(self, canvas, w: int, h: int) -> None:
            """Yellow outline on every component of the selected net, as
            ONE Skia path (one draw call)."""
            if self._view_layer not in ("TOP", "BOTTOM"):
                return
            path = _skia.Path()
            any_poly = False
            for poly in self._net_visible_polys(w, h):
                path.moveTo(*poly[0])
                for px, py in poly[1:]:
                    path.lineTo(px, py)
                path.close()
                any_poly = True
            if not any_poly:
                return
            line = _skia.Paint()
            line.setAntiAlias(True)
            line.setStyle(_skia.Paint.Style.kStroke_Style)
            line.setStrokeWidth(2.0)
            line.setColor(self._hex_to_skia(self.NET_COMP_COLOR))
            canvas.drawPath(path, line)


        def _draw_net_pins_gl(self, canvas, w: int, h: int) -> None:
            """Every pin of the selected net as a solid yellow dot: one
            drawPoints call per footprint (so each uses its own pad
            size), however many pins the net has."""
            if self._view_layer not in ("TOP", "BOTTOM"):
                return
            groups = self._net_pin_groups()
            if not groups:
                return
            (_, _, _, _, _, _, _, _, base_scale, _, _, _, _,
             zoom, _, _) = self._frame_proj
            eff = base_scale * zoom
            if eff <= 1e-9:
                return
            ppu = self._px_per_unit(w, h)
            cache = getattr(self, "_net_pin_gl_cache", None)
            if cache is None or cache[0] is not self._net_pin_cache:
                pts_groups = [
                    (pp, [_skia.Point(x, -y) for x, y in zip(xs, ys)])
                    for pp, xs, ys in groups
                ]
                cache = (self._net_pin_cache, pts_groups)
                self._net_pin_gl_cache = cache
            paint = _skia.Paint()
            paint.setAntiAlias(True)
            paint.setColor(self._hex_to_skia(self.NET_PIN_COLOR))
            paint.setStyle(_skia.Paint.Style.kStroke_Style)
            paint.setStrokeCap(_skia.Paint.Cap.kRound_Cap)
            canvas.save()
            canvas.concat(self._world_to_screen_matrix())
            for pad_pitch, pts in cache[1]:
                r = self._net_pin_radius_px(pad_pitch, ppu)
                paint.setStrokeWidth(2.0 * r / eff)
                canvas.drawPoints(
                    _skia.Canvas.PointMode.kPoints_PointMode, pts, paint)
            canvas.restore()


        def _draw_all_pins_gl(self, canvas, w: int, h: int) -> None:
            """All-pins overlay as one Skia drawPoints call per footprint.

            The pin index buckets the layer's pins by shape; each
            bucket's coordinates are cached as world-space skia.Points
            (y negated, like the outline paths) and drawn under
            `_world_to_screen_matrix` with a round-capped stroke whose
            width is pre-divided by the effective scale so the dots stay
            pin_r px on screen at any zoom. Buckets that fail
            `_comp_pins_shown` at this zoom are skipped, exactly as the
            CPU tier skips those components. A few hundred drawPoints
            calls per frame at most (one per distinct footprint), no
            per-pin Python loop; Skia clips off-screen points."""
            entry = self._ensure_pin_index().get(self._view_layer)
            if not entry or not entry["xs"]:
                return
            (_, _, _, _, _, _, _, _, base_scale, _, _, _, _,
             zoom, _, _) = self._frame_proj
            effective_scale = base_scale * zoom
            if effective_scale <= 1e-9:
                return
            ppu = self._px_per_unit(w, h)
            max_pins = self._overlay_budget(entry, w, h, ppu)[2]
            pin_floor = max(0.8, 1.2 * (zoom ** 0.35)) * 0.85
            paint = _skia.Paint()
            paint.setAntiAlias(True)
            dot_col = self._hex_to_skia(self.ALL_PINS_COLOR)
            ring_col = self._hex_to_skia(self.PAD_RING_COLOR)
            bg_col = self._hex_to_skia(self.BG)
            paint.setColor(dot_col)
            paint.setStyle(_skia.Paint.Style.kStroke_Style)
            paint.setStrokeCap(_skia.Paint.Cap.kRound_Cap)
            canvas.save()
            canvas.concat(self._world_to_screen_matrix())
            big_shapes: Dict[str, float] = {}
            for group_name, group in entry["groups"].items():
                if not self._comp_pins_shown(group["pitch"], group["n"],
                                             ppu, max_pins):
                    continue
                pin_r = self._pad_radius_px(group["pad_pitch"], ppu, pin_floor,
                                            self.PAD_PITCH_FRAC_ALL)
                if pin_r >= self.PAD_NAME_MIN_R:
                    big_shapes[group_name] = pin_r      # ring + name pass
                    continue
                pts = group.get("gl_points")
                if pts is None:
                    pts = [_skia.Point(x, -y)
                           for x, y in zip(group["xs"], group["ys"])]
                    group["gl_points"] = pts
                if pin_r >= self.PAD_RING_MIN_R:
                    # Hollow ring = light disc with a background-coloured
                    # disc on top: two batched drawPoints, no per-pin loop.
                    paint.setColor(ring_col)
                    paint.setStrokeWidth(2.0 * pin_r / effective_scale)
                    canvas.drawPoints(
                        _skia.Canvas.PointMode.kPoints_PointMode, pts, paint)
                    paint.setColor(bg_col)
                    paint.setStrokeWidth(2.0 * (pin_r - 1.0) / effective_scale)
                    canvas.drawPoints(
                        _skia.Canvas.PointMode.kPoints_PointMode, pts, paint)
                    paint.setColor(dot_col)
                    continue
                paint.setStrokeWidth(2.0 * pin_r / effective_scale)
                pts = group.get("gl_points")
                if pts is None:
                    pts = [_skia.Point(x, -y)
                           for x, y in zip(group["xs"], group["ys"])]
                    group["gl_points"] = pts
                canvas.drawPoints(_skia.Canvas.PointMode.kPoints_PointMode,
                                  pts, paint)
            canvas.restore()
            if big_shapes:
                self._draw_named_pads_gl(canvas, w, h, entry, big_shapes)


        def _draw_named_pads_gl(self, canvas, w: int, h: int, entry,
                                big_shapes: Dict[str, float]) -> None:
            """Zoomed-in pads: white ring with the pin name inside (like
            the old viewer). Only runs when pads are >= PAD_NAME_MIN_R px,
            so only a modest number are on screen."""
            rx0, ry0, rx1, ry1 = self._viewport_world(w, h)
            ring = _skia.Paint()
            ring.setAntiAlias(True)
            ring.setStyle(_skia.Paint.Style.kStroke_Style)
            ring.setStrokeWidth(1.0)
            ring.setColor(self._hex_to_skia(self.PAD_RING_COLOR))
            text_paint = _skia.Paint()
            text_paint.setAntiAlias(True)
            text_paint.setColor(self._hex_to_skia(THEME_PIN_NAME))
            fonts: Dict[int, Any] = {}
            selected = self._selected_refdes
            for c, shape, minx, miny, maxx, maxy, _pitch, _n in entry["comps"]:
                r = big_shapes.get(c.shape)
                if r is None or c.refdes == selected:
                    continue
                if maxx < rx0 or minx > rx1 or maxy < ry0 or miny > ry1:
                    continue
                size = self._pad_name_px(shape, r)
                font = None
                if size:
                    font = fonts.get(size)
                    if font is None:
                        font = _skia.Font(self._typeface, float(size))
                        font.setEdging(_skia.Font.Edging.kAntiAlias)
                        fonts[size] = font
                theta = math.radians(c.rotation)
                ct, st = math.cos(theta), math.sin(theta)
                for pin_name, dx, dy in shape.pins:
                    sx, sy = self._project(c.x + dx * ct - dy * st,
                                           c.y + dx * st + dy * ct, w, h)
                    if sx < -r or sx > w + r or sy < -r or sy > h + r:
                        continue
                    canvas.drawCircle(sx, sy, r, ring)
                    if font is not None:
                        self._draw_text_centered(canvas, pin_name, font,
                                                 text_paint, sx, sy)


        def _draw_pins_gl(
            self, canvas, c: Component, w: int, h: int,
        ) -> None:
            """Pads of the selected component, drawn like every other
            part's pads (hollow ring + pin name); only the clicked pin is
            marked, with a red ring."""
            shape = self.board.shapes.get(c.shape)
            if not shape:
                return
            theta = math.radians(c.rotation)
            ct, st = math.cos(theta), math.sin(theta)
            floor = max(0.8, 1.2 * (self.zoom ** 0.35))
            pin_r = self._pad_radius_px(self._pad_pitch(shape),
                                        self._px_per_unit(w, h), floor,
                                        self.PAD_PITCH_FRAC_ALL)
            ring_on = pin_r >= self.PAD_RING_MIN_R
            name_px = self._pad_name_px(shape, pin_r)

            ring = _skia.Paint()
            ring.setAntiAlias(True)
            ring.setStyle(_skia.Paint.Style.kStroke_Style)
            ring.setStrokeWidth(1.0)
            ring.setColor(self._hex_to_skia(self.PAD_RING_COLOR))
            chosen_ring = _skia.Paint()
            chosen_ring.setAntiAlias(True)
            chosen_ring.setStyle(_skia.Paint.Style.kStroke_Style)
            chosen_ring.setStrokeWidth(2.0)
            chosen_ring.setColor(self._hex_to_skia(self.SELECTED_PIN_COLOR))
            dot = _skia.Paint()
            dot.setAntiAlias(True)
            label_paint = _skia.Paint()
            label_paint.setAntiAlias(True)
            label_paint.setColor(self._hex_to_skia(THEME_PIN_NAME))
            name_font = None
            if name_px:
                name_font = _skia.Font(self._typeface, float(name_px))
                name_font.setEdging(_skia.Font.Edging.kAntiAlias)

            for pin_name, dx, dy in shape.pins:
                sx, sy = self._project(c.x + dx * ct - dy * st,
                                       c.y + dx * st + dy * ct, w, h)
                if sx < -2 or sx > w + 2 or sy < -2 or sy > h + 2:
                    continue
                chosen = pin_name == self._selected_pin
                if ring_on:
                    canvas.drawCircle(sx, sy, pin_r,
                                      chosen_ring if chosen else ring)
                    if name_font is not None:
                        self._draw_text_centered(canvas, pin_name, name_font,
                                                 label_paint, sx, sy)
                        continue
                else:
                    r = max(pin_r, 2.5) if not chosen else max(pin_r, 3.5)
                    dot.setColor(self._hex_to_skia(
                        self.SELECTED_PIN_COLOR if chosen
                        else self.ALL_PINS_COLOR))
                    canvas.drawCircle(sx, sy, r, dot)
                if chosen:
                    blob = _skia.TextBlob.MakeFromString(
                        pin_name, self._font_pin)
                    metrics = self._font_pin.getMetrics()
                    baseline = sy - (metrics.fAscent + metrics.fDescent) / 2
                    canvas.drawTextBlob(blob, sx + pin_r + 4, baseline,
                                        label_paint)


        def _segments_arrays(self, topo):
            """Return numpy arrays for the topology's segments and one
            pre-built world-space Skia Path *per layer* containing every
            segment on that layer, cached on the topology object.

            Returns: dict with keys
                'x1','y1','x2','y2' : (N,) float32
                'net_id'             : (N,) int32
                'layer'              : (N,) object array of layer names
                'paths'              : Dict[str, skia.Path] keyed by layer
            Indexed identically to topo.segments.

            Building the world-space Paths takes ~5-10 ms once per
            board. With them cached, per-frame trace rendering becomes:
            apply view transform via canvas.concat() + drawPath() for
            the current layer. ~1-2 ms regardless of segment count.

            Multi-layer note: every layer gets its own Path. We no
            longer drop INNER_n segments on the floor; the renderer
            picks `paths[view_layer]` whatever the current layer is.
            """
            cache = getattr(topo, "_gl_seg_arrays", None)
            if cache is not None:
                return cache
            # Fast path: read directly from the topology's numpy
            # storage when present. Avoids materialising 43 K Segment
            # dataclass instances just to copy 6 fields out. Falls
            # back to the legacy list iteration for graphs without
            # `_seg_arrays` (cache-loaded from older format, GENCAD).
            seg_arr = getattr(topo, "_seg_arrays", None)
            layer_names = list(getattr(topo, "_layer_names", []) or [])
            if seg_arr is not None:
                # Cast int32 → float32 once with numpy (vectorised).
                x1 = seg_arr["x1"].astype(_np.float32, copy=True)
                y1 = seg_arr["y1"].astype(_np.float32, copy=True)
                x2 = seg_arr["x2"].astype(_np.float32, copy=True)
                y2 = seg_arr["y2"].astype(_np.float32, copy=True)
                net_id = seg_arr["net_id"].astype(_np.int32, copy=True)
                # `layer` is stored as uint8 indexed into `_layer_names`.
                # Map each byte to its name for the dict-keyed paths.
                layer_bytes = seg_arr["layer"]
                seg_layer = _np.empty(layer_bytes.shape[0], dtype=object)
                if layer_names:
                    n_names = len(layer_names)
                    lb_list = layer_bytes.tolist()
                    for i, b in enumerate(lb_list):
                        seg_layer[i] = (layer_names[b]
                                        if 0 <= b < n_names else "TOP")
                else:
                    # No layer table — assume the historical 2-layer
                    # encoding (0=TOP, 1=BOTTOM).
                    lb_list = layer_bytes.tolist()
                    for i, b in enumerate(lb_list):
                        seg_layer[i] = "TOP" if b == 0 else "BOTTOM"
                n = int(x1.shape[0])
            else:
                segs = topo.segments
                n = len(segs)
                x1 = _np.empty(n, dtype=_np.float32)
                y1 = _np.empty(n, dtype=_np.float32)
                x2 = _np.empty(n, dtype=_np.float32)
                y2 = _np.empty(n, dtype=_np.float32)
                net_id = _np.empty(n, dtype=_np.int32)
                seg_layer = _np.empty(n, dtype=object)
                for i, seg in enumerate(segs):
                    x1[i] = seg.x1
                    y1[i] = seg.y1
                    x2[i] = seg.x2
                    y2[i] = seg.y2
                    net_id[i] = seg.net_id
                    seg_layer[i] = seg.layer
            # Pre-build the world-space dimmed paths, one per layer.
            # We negate Y at build time so the Skia matrix is a pure
            # positive-scale transform — Skia's y grows down, board y
            # grows up.
            #
            # Synthetic ratsnest: split each layer into two paths,
            # `paths[layer]` (solid edges) and `paths_dashed[layer]`
            # (cross-layer edges drawn dashed). Two drawPath calls per
            # layer in the GL render — negligible cost vs. the single
            # call for real-trace topology, but keeps the dashed style
            # entirely on the cross-layer minority. Real TVW topology
            # has no `dashed` field so we skip the split there.
            # Detect dashed-edge column. Numpy fast path: read straight
            # from `_seg_arrays["dashed"]` if it's there. Dataclass
            # fallback (no `_seg_arrays`): scan the materialised list
            # for a `dashed` attribute. Real TVW topology has neither
            # so this all short-circuits to `has_dashed = False`.
            #
            # `_seg_arrays` is a dict-of-arrays in both TVW and the
            # synthetic ratsnest, so `in` is a simple key-membership
            # test, not a numpy structured-dtype lookup.
            dashed_arr = None
            if seg_arr is not None and "dashed" in seg_arr:
                dashed_arr = seg_arr["dashed"]
            elif seg_arr is None:
                # We came through the dataclass-materialisation branch
                # above; `segs` is in scope.
                if any(getattr(s, "dashed", False) for s in segs):
                    dashed_arr = _np.fromiter(
                        (1 if getattr(s, "dashed", False) else 0
                         for s in segs),
                        count=n, dtype=_np.uint8,
                    )
            has_dashed = (
                dashed_arr is not None and bool(dashed_arr.any())
            )
            paths: Dict[str, "_skia.Path"] = {}
            paths_dashed: Dict[str, "_skia.Path"] = {}
            x1_l = x1.tolist(); y1_l = y1.tolist()
            x2_l = x2.tolist(); y2_l = y2.tolist()
            if has_dashed:
                d_l = dashed_arr.tolist()
                for i in range(n):
                    ln = seg_layer[i]
                    bucket = paths_dashed if d_l[i] else paths
                    p = bucket.get(ln)
                    if p is None:
                        p = _skia.Path()
                        bucket[ln] = p
                    p.moveTo(x1_l[i], -y1_l[i])
                    p.lineTo(x2_l[i], -y2_l[i])
            else:
                for i in range(n):
                    ln = seg_layer[i]
                    p = paths.get(ln)
                    if p is None:
                        p = _skia.Path()
                        paths[ln] = p
                    p.moveTo(x1_l[i], -y1_l[i])
                    p.lineTo(x2_l[i], -y2_l[i])
            cache = {
                "x1": x1, "y1": y1, "x2": x2, "y2": y2,
                "net_id": net_id, "layer": seg_layer,
                "paths": paths,
                "paths_dashed": paths_dashed,
                "has_dashed": has_dashed,
            }
            try:
                topo._gl_seg_arrays = cache
            except Exception:
                pass
            return cache


        def _project_arrays(self, x: "_np.ndarray", y: "_np.ndarray"):
            """Vectorised version of `_project`. Takes float32 arrays
            of shape (N,) and returns (sx, sy) float32 arrays.
            Reads the cached `_frame_proj` snapshot so the dispatch
            cost is amortised across the entire frame."""
            (x0, x1c, cx_w, cy_w, mirror, quad,
             rx0_, ry1_, base_scale, base_ox, base_oy,
             cx_s, cy_s, zoom, pan_x, pan_y) = self._frame_proj
            if mirror:
                x = (x0 + x1c) - x
            if quad == 0:
                rx, ry = x, y
            elif quad == 1:
                rx = cx_w + (y - cy_w)
                ry = cy_w - (x - cx_w)
            elif quad == 2:
                rx = (2 * cx_w) - x
                ry = (2 * cy_w) - y
            else:
                rx = cx_w - (y - cy_w)
                ry = cy_w + (x - cx_w)
            base_sx = base_ox + (rx - rx0_) * base_scale
            base_sy = base_oy + (ry1_ - ry) * base_scale
            sx = cx_s + (base_sx - cx_s) * zoom + pan_x
            sy = cy_s + (base_sy - cy_s) * zoom + pan_y
            return sx.astype(_np.float32), sy.astype(_np.float32)


        def _world_to_screen_matrix(self):
            """Build the 3x3 affine that takes world (x, -y) -> screen.
            We negated y at path-build time so the matrix here is a
            pure positive-scale + translate (with the rotation+mirror
            blended in for the active orientation).

            Decomposition of self._project at the moment _frame_proj
            was built:
                (rx, ry) = view_xform(x, y)               [mirror+rotate]
                base_sx = base_ox + (rx - rx0_) * base_scale
                base_sy = base_oy + (ry1_ - ry) * base_scale
                sx = cx_s + (base_sx - cx_s) * zoom + pan_x
                sy = cy_s + (base_sy - cy_s) * zoom + pan_y

            The view_xform is itself an affine in (x, y), so the
            entire pipeline is a 3x3 affine.  We work it out in pieces
            and post-multiply.
            """
            (x0, x1c, cx_w, cy_w, mirror, quad,
             rx0_, ry1_, base_scale, base_ox, base_oy,
             cx_s, cy_s, zoom, pan_x, pan_y) = self._frame_proj

            # The path was built with y' = -y_world. Start by undoing
            # that: the matrix's inputs are (x_world, -y_world). To
            # recover (x_world, y_world) for the rest of the chain we
            # multiply input.y by -1 — i.e. our matrix is going to
            # treat input (X, Y) where Y = -y_world.
            # That means: y_world = -Y. We'll fold it in below.

            # ---- view_xform matrix M_view applied to (x, y_world) ----
            # We need a 3x3 matrix M_view that maps (x, y_world, 1) →
            # (rx, ry, 1).
            # Mirror flips x: x' = (x0+x1c) - x
            # Rotation:
            #   q=0:  rx=x',  ry=y_w
            #   q=1:  rx = cx_w + (y_w - cy_w),   ry = cy_w - (x' - cx_w)
            #   q=2:  rx = 2*cx_w - x',           ry = 2*cy_w - y_w
            #   q=3:  rx = cx_w - (y_w - cy_w),   ry = cy_w + (x' - cx_w)
            #
            # Combine with the mirror substitution x = (x0+x1c) - x',
            # but here we're going FORWARD: input is (x, y_world), so
            # x' = (x0+x1c) - x if mirror else x.
            #
            # Easier path: pick the full affine A, B, C, D, E, F such
            # that (rx, ry) = (A*x + B*y_world + C, D*x + E*y_world + F).
            if mirror:
                # x' = (x0+x1c) - x  →  use coefficient -1 on x and
                # constant (x0+x1c).
                xc = (x0 + x1c)
                if quad == 0:
                    A, B, C = -1.0, 0.0, xc
                    D, E, F = 0.0, 1.0, 0.0
                elif quad == 1:
                    A, B, C = 0.0, 1.0, cx_w - cy_w
                    D, E, F = 1.0, 0.0, cy_w - (xc - cx_w)
                elif quad == 2:
                    A, B, C = 1.0, 0.0, 2 * cx_w - xc
                    D, E, F = 0.0, -1.0, 2 * cy_w
                else:  # 3
                    A, B, C = 0.0, -1.0, cx_w + cy_w
                    D, E, F = -1.0, 0.0, cy_w + (xc - cx_w)
            else:
                if quad == 0:
                    A, B, C = 1.0, 0.0, 0.0
                    D, E, F = 0.0, 1.0, 0.0
                elif quad == 1:
                    A, B, C = 0.0, 1.0, cx_w - cy_w
                    D, E, F = -1.0, 0.0, cy_w + cx_w
                elif quad == 2:
                    A, B, C = -1.0, 0.0, 2 * cx_w
                    D, E, F = 0.0, -1.0, 2 * cy_w
                else:
                    A, B, C = 0.0, -1.0, cx_w + cy_w
                    D, E, F = 1.0, 0.0, cy_w - cx_w

            # ---- screen-space affine on top of (rx, ry) ----
            # base_sx = base_ox + (rx - rx0_) * base_scale
            # sx = cx_s + (base_sx - cx_s) * zoom + pan_x
            #    = cx_s + (base_ox - cx_s + (rx - rx0_) * base_scale) * zoom + pan_x
            # → linear coefficient on rx: base_scale * zoom
            # → constant: cx_s + (base_ox - cx_s - rx0_ * base_scale) * zoom + pan_x
            ax = base_scale * zoom
            const_sx = cx_s + (base_ox - cx_s - rx0_ * base_scale) * zoom + pan_x
            # base_sy = base_oy + (ry1_ - ry) * base_scale
            # sy = cy_s + (base_sy - cy_s) * zoom + pan_y
            # → linear coefficient on ry: -base_scale * zoom
            # → constant: cy_s + (base_oy - cy_s + ry1_ * base_scale) * zoom + pan_y
            ay = -base_scale * zoom
            const_sy = cy_s + (base_oy - cy_s + ry1_ * base_scale) * zoom + pan_y

            # Compose: input is (x, y_world). The path uses input
            # (x_path, y_path) where y_path = -y_world. So substitute
            # y_world = -y_path everywhere.
            # rx = A*x + B*y_world + C = A*x - B*y_path + C
            # ry = D*x + E*y_world + F = D*x - E*y_path + F
            # sx = ax * rx + const_sx = ax*A*x - ax*B*y_path + ax*C + const_sx
            # sy = ay * ry + const_sy = ay*D*x - ay*E*y_path + ay*F + const_sy
            scaleX = ax * A
            skewX  = -ax * B
            transX = ax * C + const_sx
            skewY  = ay * D
            scaleY = -ay * E
            transY = ay * F + const_sy
            return _skia.Matrix.MakeAll(
                scaleX, skewX, transX,
                skewY, scaleY, transY,
                0.0, 0.0, 1.0,
            )


        def _draw_traces_gl(self, canvas, w: int, h: int) -> None:
            """Render the trace overlay onto the GPU surface.

            Strategy:
              Phase A (dimmed all-traces): use a pre-built world-space
              Skia Path (cached on the topology) and let the GPU apply
              the view transform via canvas.concat(matrix). This skips
              all per-frame Python work and pushes a single drawPath
              taking ~1-2 ms regardless of segment count. Skia clips
              off-screen geometry inside the rasteriser.

              Phase B (highlight): the selected net's geometry is
              small (~10-200 segments). We project per-frame and
              build a fresh Path. Cost ~0.5 ms.

              The bright highlight overlaps the dim line cleanly
              because the highlight is wider (2px vs 1px) and AA so
              the overlap is invisible.
            """
            topo = getattr(self.board, "topology", None)
            if topo is None:
                return
            layer = self._view_layer
            sel_net_id: Optional[int] = None
            if self._selected_net:
                try:
                    sel_net_id = topo.net_id_by_name(self._selected_net)
                except Exception:
                    sel_net_id = None

            arrs = self._segments_arrays(topo)

            # Synthetic ratsnest cues (real TVW topology has no
            # `is_synthetic` so this all branches off cleanly).
            is_synthetic = getattr(topo, "is_synthetic", False)
            synth_alpha_scale = 0.7 if is_synthetic else 1.0
            paths_dashed = arrs.get("paths_dashed") or {}
            has_dashed = bool(arrs.get("has_dashed"))

            # ---- Phase A: dimmed all-traces (matrix-transformed) ---------
            # Only renders the *current* layer's pre-built world-space
            # path. Inner-layer views show the inner copper; on-screen
            # rendering of every layer's all-traces would be visually
            # overwhelming and isn't what the user is asking for.
            #
            # For synthetic ratsnest the layer's geometry is split into
            # `paths[layer]` (solid) and `paths_dashed[layer]` (dashed
            # cross-layer hints). One drawPath each, both under the
            # same world-to-screen matrix. The dashed path uses Skia's
            # PathEffect — a fixed-on-screen dash period rather than a
            # world-space one, since the matrix transform would
            # otherwise stretch the dashes at high zoom.
            paths = arrs["paths"]
            if (self.zoom >= self.TRACE_DIMMED_ZOOM_THRESHOLD
                    and (layer in paths or layer in paths_dashed)):
                base_color = self._hex_to_skia(layer_color(layer, dim=True))
                # Apply synthetic alpha modulation by reconstructing the
                # color with scaled A. _hex_to_skia returns an int; we
                # split / rebuild via SkColor's component layout.
                if is_synthetic:
                    a = (base_color >> 24) & 0xFF
                    rgb = base_color & 0x00FFFFFF
                    a = int(a * synth_alpha_scale)
                    base_color = (a << 24) | rgb
                paint = _skia.Paint()
                paint.setColor(base_color)
                paint.setStyle(_skia.Paint.Style.kStroke_Style)
                paint.setStrokeWidth(1.0)
                paint.setAntiAlias(False)
                # Stroke width scales WITH the matrix unless we use
                # `setStroke` mode that's matrix-independent. Skia
                # strokes are matrix-affected — at zoom 8.0 a 1px
                # stroke would render as 8px, which is wrong. We
                # compensate by setting the stroke width to 1/scale
                # so the on-screen stroke stays 1px.
                _, _, _, _, _, _, _, _, base_scale, _, _, _, _, zoom, _, _ = (
                    self._frame_proj
                )
                effective_scale = base_scale * zoom
                if effective_scale > 1e-6:
                    paint.setStrokeWidth(1.0 / effective_scale)
                matrix = self._world_to_screen_matrix()
                canvas.save()
                canvas.concat(matrix)
                if layer in paths:
                    canvas.drawPath(paths[layer], paint)
                if has_dashed and layer in paths_dashed:
                    # Dash period scaled to compensate the matrix —
                    # otherwise the dashes would render as e.g. 32 px
                    # at zoom 8.0. DashPathEffect.Make takes world-
                    # space lengths; divide the on-screen target
                    # (4 px) by the effective scale.
                    on_off = 4.0
                    if effective_scale > 1e-6:
                        on_off = 4.0 / effective_scale
                    dash_paint = _skia.Paint()
                    dash_paint.setColor(base_color)
                    dash_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                    dash_paint.setStrokeWidth(paint.getStrokeWidth())
                    dash_paint.setAntiAlias(False)
                    dash_paint.setPathEffect(
                        _skia.DashPathEffect.Make([on_off, on_off], 0.0))
                    canvas.drawPath(paths_dashed[layer], dash_paint)
                canvas.restore()

            # ---- Phase B: highlight for the selected net -----------------
            # Cross-layer: every layer the net touches gets rendered.
            # Current layer = bright TRACE_HIGHLIGHT (yellow), 2px.
            # Off-current layers = bright palette color for that layer,
            # 1.5px. The graph already fuses connectivity through vias
            # (UF unions in tvw_topology.py); we just stop filtering by
            # layer here and group by layer for color-coding.
            if sel_net_id is not None:
                cached_id, cached_geom = self._geometry_net_cache
                if cached_id == sel_net_id:
                    segs, polys = cached_geom
                else:
                    try:
                        segs, polys = topo.geometry_on_net(sel_net_id)
                    except Exception:
                        segs, polys = [], []
                    self._geometry_net_cache = (sel_net_id, (segs, polys))

                # Group segments by (layer, dashed). One drawPath per
                # bucket keeps batching efficient — ~1 paint+drawPath
                # per (layer, dashed) per frame. For real TVW topology
                # the dashed bucket stays empty and the loop reduces
                # to one drawPath per layer as before.
                segs_by_bucket: Dict[Tuple[str, bool], List] = {}
                for seg in segs:
                    key = (seg.layer, bool(getattr(seg, "dashed", False)))
                    segs_by_bucket.setdefault(key, []).append(seg)

                for (seg_layer, is_dashed), seg_list in segs_by_bucket.items():
                    is_current = (seg_layer == layer)
                    color_hex = (self.TRACE_HIGHLIGHT if is_current
                                 else layer_color(seg_layer, dim=False))
                    seg_paint = _skia.Paint()
                    seg_paint.setColor(self._hex_to_skia(color_hex))
                    seg_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                    seg_paint.setStrokeWidth(2.0 if is_current else 1.5)
                    seg_paint.setAntiAlias(True)
                    if is_dashed:
                        # Highlighted-net dashed segments: project-space
                        # dashing (4 px on / 4 px off) since the path is
                        # built in screen coords below, not world coords.
                        seg_paint.setPathEffect(
                            _skia.DashPathEffect.Make([4.0, 4.0], 0.0))

                    sx1l: List[float] = []
                    sy1l: List[float] = []
                    sx2l: List[float] = []
                    sy2l: List[float] = []
                    for seg in seg_list:
                        sx1l.append(seg.x1); sy1l.append(seg.y1)
                        sx2l.append(seg.x2); sy2l.append(seg.y2)
                    if not sx1l:
                        continue
                    a1x = _np.asarray(sx1l, dtype=_np.float32)
                    a1y = _np.asarray(sy1l, dtype=_np.float32)
                    a2x = _np.asarray(sx2l, dtype=_np.float32)
                    a2y = _np.asarray(sy2l, dtype=_np.float32)
                    p1x, p1y = self._project_arrays(a1x, a1y)
                    p2x, p2y = self._project_arrays(a2x, a2y)
                    seg_path = _skia.Path()
                    p1xl = p1x.tolist()
                    p1yl = p1y.tolist()
                    p2xl = p2x.tolist()
                    p2yl = p2y.tolist()
                    for i in range(len(p1xl)):
                        seg_path.moveTo(p1xl[i], p1yl[i])
                        seg_path.lineTo(p2xl[i], p2yl[i])
                    canvas.drawPath(seg_path, seg_paint)

                # Polylines: same per-layer grouping. Small in count.
                polys_by_layer: Dict[str, List] = {}
                for poly in polys:
                    if len(poly.vertices) < 2:
                        continue
                    polys_by_layer.setdefault(poly.layer, []).append(poly)
                for poly_layer, poly_list in polys_by_layer.items():
                    is_current = (poly_layer == layer)
                    color_hex = (self.TRACE_HIGHLIGHT if is_current
                                 else layer_color(poly_layer, dim=False))
                    poly_paint = _skia.Paint()
                    poly_paint.setColor(self._hex_to_skia(color_hex))
                    poly_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                    poly_paint.setStrokeWidth(1.0)
                    poly_paint.setAntiAlias(True)
                    poly_path = _skia.Path()
                    all_vx: List[float] = []
                    all_vy: List[float] = []
                    breaks: List[int] = []
                    for poly in poly_list:
                        breaks.append(len(all_vx))
                        for vx, vy in poly.vertices:
                            all_vx.append(vx)
                            all_vy.append(vy)
                    if not all_vx:
                        continue
                    avx = _np.asarray(all_vx, dtype=_np.float32)
                    avy = _np.asarray(all_vy, dtype=_np.float32)
                    psx, psy = self._project_arrays(avx, avy)
                    psxl = psx.tolist()
                    psyl = psy.tolist()
                    breakset = set(breaks)
                    for i in range(len(psxl)):
                        if i in breakset:
                            poly_path.moveTo(psxl[i], psyl[i])
                        else:
                            poly_path.lineTo(psxl[i], psyl[i])
                    canvas.drawPath(poly_path, poly_paint)

                # ---- Phase C: pin-stub auto-completion -----------------
                # TVW trace polylines terminate at via/pad-edge, not at
                # pad centres. After master-fp made pin centres precise
                # the residual gap (~50-500 file units, ~16-160 µm) is
                # visible at zoom. Draw a short highlight-coloured stub
                # from each pin-on-net to its nearest same-layer segment
                # endpoint, capped at 500 file units. That cap is well
                # under half-pitch for any common geometry (LGA1200
                # pitch ~2625, DDR4 ~2656, 0.4 mm IC ~1250), so the
                # stub cannot land on a neighbour pin; same-net
                # restriction means even worst-case it'd point to a
                # legitimate connection.
                PINSTUB_MAX_SQ = 500.0 * 500.0
                net_name = self._selected_net
                sigs = getattr(self.board, "signals", None)
                if (net_name and sigs and net_name in sigs
                        and segs):
                    ex_list: List[float] = []
                    ey_list: List[float] = []
                    for seg in segs:
                        if seg.layer != layer:
                            continue
                        ex_list.append(seg.x1); ey_list.append(seg.y1)
                        ex_list.append(seg.x2); ey_list.append(seg.y2)
                    if ex_list:
                        ex_arr = _np.asarray(ex_list, dtype=_np.float32)
                        ey_arr = _np.asarray(ey_list, dtype=_np.float32)
                        stub_paint = _skia.Paint()
                        # Pin stubs are *current-layer* only (they bridge
                        # a current-layer pin to a current-layer segment
                        # endpoint), so the bright TRACE_HIGHLIGHT colour
                        # is correct regardless of which layer is in view.
                        stub_paint.setColor(self._hex_to_skia(self.TRACE_HIGHLIGHT))
                        stub_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                        stub_paint.setStrokeWidth(2.0)
                        stub_paint.setAntiAlias(True)
                        stub_path = _skia.Path()
                        any_stub = False
                        for refdes, pin_name in sigs[net_name]:
                            comp = self.board.components.get(refdes)
                            if not comp or comp.layer != layer:
                                continue
                            shape = self.board.shapes.get(comp.shape)
                            if not shape or not shape.pins:
                                continue
                            pin_xy = next(
                                ((dx, dy) for nm, dx, dy in shape.pins
                                 if nm == pin_name),
                                None,
                            )
                            if pin_xy is None:
                                continue
                            theta_p = math.radians(comp.rotation)
                            ct_p = math.cos(theta_p)
                            st_p = math.sin(theta_p)
                            pdx, pdy = pin_xy
                            wx = comp.x + pdx * ct_p - pdy * st_p
                            wy = comp.y + pdx * st_p + pdy * ct_p
                            d2 = ((ex_arr - wx) ** 2
                                  + (ey_arr - wy) ** 2)
                            idx = int(_np.argmin(d2))
                            if float(d2[idx]) > PINSTUB_MAX_SQ:
                                continue
                            ex_w = float(ex_arr[idx])
                            ey_w = float(ey_arr[idx])
                            sx_pin, sy_pin = self._project(
                                wx, wy, w, h,
                            )
                            sx_end, sy_end = self._project(
                                ex_w, ey_w, w, h,
                            )
                            stub_path.moveTo(sx_end, sy_end)
                            stub_path.lineTo(sx_pin, sy_pin)
                            any_stub = True
                        if any_stub:
                            canvas.drawPath(stub_path, stub_paint)

            # ---- Phase D: via markers ---------------------------------
            # Open cyan rings at every via XY, viewport-culled. Vias
            # bridge TOP↔BOTTOM by definition so we draw them on every
            # layer view — clicking a via flips the active layer.
            # Drawn in screen space (per-frame project) rather than via
            # the matrix-concat trick used for the dimmed all-traces
            # path: vias are sparse (typically <2 % of pad count, tens
            # of thousands worst case), and culling + a single drawPath
            # of small ovals stays under 2 ms on a Z490 at zoom 8.
            #
            # Synthetic ratsnest topologies have no vias (`vias=[]`),
            # so the loop is a no-op there.
            if self.zoom >= self.TRACE_DIMMED_ZOOM_THRESHOLD:
                vias = getattr(topo, "vias", None) or []
                if vias:
                    rx0v, ry0v, rx1v, ry1v = self._viewport_world(w, h)
                    via_paint = _skia.Paint()
                    via_paint.setColor(self._hex_to_skia(self.VIA_COLOR))
                    via_paint.setStyle(_skia.Paint.Style.kStroke_Style)
                    via_paint.setStrokeWidth(self.VIA_MARKER_THICKNESS_PX)
                    via_paint.setAntiAlias(True)
                    # Highlight (yellow fill) for vias on selected net.
                    via_paint_hl: Optional["_skia.Paint"] = None
                    if sel_net_id is not None:
                        via_paint_hl = _skia.Paint()
                        via_paint_hl.setColor(
                            self._hex_to_skia(self.TRACE_HIGHLIGHT))
                        via_paint_hl.setStyle(_skia.Paint.Style.kFill_Style)
                        via_paint_hl.setAntiAlias(True)
                    rpx = self.VIA_MARKER_R_PX
                    inner_r = max(1.0, rpx - 1.0)
                    # Two passes — fills first (under the rings) so the
                    # cyan outline visually frames the yellow disc.
                    if via_paint_hl is not None:
                        for v in vias:
                            if v.x < rx0v or v.x > rx1v: continue
                            if v.y < ry0v or v.y > ry1v: continue
                            if v.net_id != sel_net_id: continue
                            sx, sy = self._project(v.x, v.y, w, h)
                            canvas.drawCircle(sx, sy, inner_r, via_paint_hl)
                    for v in vias:
                        if v.x < rx0v or v.x > rx1v: continue
                        if v.y < ry0v or v.y > ry1v: continue
                        sx, sy = self._project(v.x, v.y, w, h)
                        canvas.drawCircle(sx, sy, rpx, via_paint)


        def _draw_status_text(self, canvas, w: int, h: int) -> None:
            """Only the measurement readout; no command-hint line."""
            if not self._measure_mode:
                return
            paint = _skia.Paint()
            paint.setAntiAlias(True)
            paint.setColor(self._hex_to_skia(THEME_STATUS_TEXT))
            font = self._font_label
            blob = _skia.TextBlob.MakeFromString(
                self._measure_status_text(), font)
            metrics = font.getMetrics()
            canvas.drawTextBlob(blob, 8, 8 - metrics.fAscent, paint)


        def _draw_measurement_overlay_gl(
            self, canvas, w: int, h: int,
        ) -> None:
            """Skia equivalent of BoardCanvasCPU._draw_measurement_overlay.
            Draws endpoint dots, a halo+colored connecting line, and the
            distance label with a background pill on top of the GL frame."""
            MEAS_COLOR = self._hex_to_skia("#ffd24d")
            MEAS_OUTLINE = self._hex_to_skia("#000000")
            BG_COLOR = self._hex_to_skia("#1a1a1a")
            DOT_R = 4.0

            # Compose endpoints: placed pts plus the live hover (if any).
            endpoints: List[Tuple[float, float]] = list(self._measure_pts)
            if len(endpoints) == 1 and self._measure_hover is not None:
                endpoints = endpoints + [self._measure_hover]

            # Endpoint dots — placed pts get filled circles with a black
            # outline; the hover preview point (drawn separately below)
            # gets a hollow ring to differentiate.
            dot_fill = _skia.Paint()
            dot_fill.setAntiAlias(True)
            dot_fill.setColor(MEAS_COLOR)
            dot_fill.setStyle(_skia.Paint.kFill_Style)
            dot_outline = _skia.Paint()
            dot_outline.setAntiAlias(True)
            dot_outline.setColor(MEAS_OUTLINE)
            dot_outline.setStyle(_skia.Paint.kStroke_Style)
            dot_outline.setStrokeWidth(1.0)
            for wxy in self._measure_pts:
                sx, sy = self._project(wxy[0], wxy[1], w, h)
                canvas.drawCircle(sx, sy, DOT_R, dot_fill)
                canvas.drawCircle(sx, sy, DOT_R, dot_outline)

            # Line + label only when we have two endpoints.
            if len(endpoints) == 2:
                (x1, y1), (x2, y2) = endpoints
                sx1, sy1 = self._project(x1, y1, w, h)
                sx2, sy2 = self._project(x2, y2, w, h)
                halo = _skia.Paint()
                halo.setAntiAlias(True)
                halo.setColor(MEAS_OUTLINE)
                halo.setStyle(_skia.Paint.kStroke_Style)
                halo.setStrokeWidth(4.0)
                halo.setStrokeCap(_skia.Paint.kRound_Cap)
                line_paint = _skia.Paint()
                line_paint.setAntiAlias(True)
                line_paint.setColor(MEAS_COLOR)
                line_paint.setStyle(_skia.Paint.kStroke_Style)
                line_paint.setStrokeWidth(2.0)
                line_paint.setStrokeCap(_skia.Paint.kRound_Cap)
                canvas.drawLine(sx1, sy1, sx2, sy2, halo)
                canvas.drawLine(sx1, sy1, sx2, sy2, line_paint)

                # Hover-preview endpoint: hollow ring on top of the line.
                if len(self._measure_pts) == 1:
                    preview = _skia.Paint()
                    preview.setAntiAlias(True)
                    preview.setColor(MEAS_COLOR)
                    preview.setStyle(_skia.Paint.kStroke_Style)
                    preview.setStrokeWidth(2.0)
                    canvas.drawCircle(sx2, sy2, DOT_R, preview)

                # Label centred on segment midpoint, offset perpendicular.
                d_units = ((x2 - x1) ** 2 + (y2 - y1) ** 2) ** 0.5
                label = self._format_distance(d_units)
                mx, my = (sx1 + sx2) / 2, (sy1 + sy2) / 2
                dx, dy = sx2 - sx1, sy2 - sy1
                seg_len = max((dx * dx + dy * dy) ** 0.5, 1.0)
                ox, oy = -dy / seg_len * 14.0, dx / seg_len * 14.0
                tx, ty = mx + ox, my + oy

                # Measure the text to size the pill.
                font = self._font_label
                metrics = font.getMetrics()
                # Skia text widths via measureText (returns float).
                text_width = font.measureText(label)
                ascent = -metrics.fAscent
                descent = metrics.fDescent
                pad = 3.0
                # Place text baseline so the rendered glyph is centered on
                # (tx, ty); account for ascent/descent asymmetry.
                text_h = ascent + descent
                bx0 = tx - text_width / 2 - pad
                bx1 = tx + text_width / 2 + pad
                by0 = ty - text_h / 2 - pad
                by1 = ty + text_h / 2 + pad
                # Background pill.
                bg = _skia.Paint()
                bg.setAntiAlias(True)
                bg.setColor(BG_COLOR)
                bg.setStyle(_skia.Paint.kFill_Style)
                rect = _skia.Rect.MakeLTRB(bx0, by0, bx1, by1)
                canvas.drawRect(rect, bg)
                outline = _skia.Paint()
                outline.setAntiAlias(True)
                outline.setColor(MEAS_COLOR)
                outline.setStyle(_skia.Paint.kStroke_Style)
                outline.setStrokeWidth(1.0)
                canvas.drawRect(rect, outline)
                # Label glyphs on top.
                text_paint = _skia.Paint()
                text_paint.setAntiAlias(True)
                text_paint.setColor(MEAS_COLOR)
                blob = _skia.TextBlob.MakeFromString(label, font)
                # Baseline is at ty - text_h/2 + ascent (top of the cell
                # plus the ascent puts us at the baseline).
                baseline_y = by0 + pad + ascent
                canvas.drawTextBlob(
                    blob, tx - text_width / 2, baseline_y, text_paint,
                )


        def _apply_zoom(
            self, cx: int, cy: int, factor_in: float,
        ) -> None:
            new_zoom = max(
                self.MIN_ZOOM, min(self.MAX_ZOOM, self.zoom * factor_in),
            )
            factor = new_zoom / self.zoom
            if factor == 1.0:
                return
            canvas_cx = self.winfo_width() / 2
            canvas_cy = self.winfo_height() / 2
            self.pan_x = (cx - canvas_cx) * (1 - factor) + self.pan_x * factor
            self.pan_y = (cy - canvas_cy) * (1 - factor) + self.pan_y * factor
            self.zoom = new_zoom
            self._schedule_redraw()


        def _handle_click(self, cx: int, cy: int) -> None:
            # Measurement mode short-circuits component selection. Same
            # semantics as BoardCanvasCPU._handle_click — see that method's
            # docstring for the three-point capture behaviour.
            if self._measure_mode:
                wx, wy = self._unproject(cx, cy)
                if len(self._measure_pts) >= 2:
                    self._measure_pts = [(wx, wy)]
                    self._measure_hover = None
                else:
                    self._measure_pts.append((wx, wy))
                    if len(self._measure_pts) == 2:
                        self._measure_hover = None
                self._schedule_redraw()
                if self._on_measure_change:
                    self._on_measure_change()
                return

            # Via punch-through / one-click pad pick, nearest wins. See
            # BoardCanvasCPU._handle_click and CanvasCommon._click_via_or_pad.
            if self._click_via_or_pad(cx, cy):
                return

            if self._selected_refdes:
                comp = self.board.components.get(self._selected_refdes)
                if comp and comp.layer == self._view_layer:
                    shape = self.board.shapes.get(comp.shape)
                    if shape:
                        pin = self._find_pin_at(comp, shape, cx, cy)
                        if pin:
                            if pin != self._selected_pin:
                                self._selected_pin = pin
                                self._schedule_redraw()
                                if self._on_pin_select:
                                    self._on_pin_select(pin)
                            return
            refdes = self._find_component_at(cx, cy)
            if refdes is None:
                self._blank_click()
                return
            if refdes != self._selected_refdes:
                self._selected_refdes = refdes
                self._selected_pin = None
                self._schedule_redraw()
                if self._on_select:
                    self._on_select(refdes)


        def _on_motion(self, event: tk.Event) -> None:
            self._schedule_hover(event.x, event.y)
            if not self._measure_mode or len(self._measure_pts) != 1:
                return
            wx, wy = self._unproject(event.x, event.y)
            prev = self._measure_hover
            if prev is not None:
                w, h = self.winfo_width(), self.winfo_height()
                psx, psy = self._project(prev[0], prev[1], w, h)
                if abs(psx - event.x) < 0.5 and abs(psy - event.y) < 0.5:
                    return
            self._measure_hover = (wx, wy)
            self._schedule_redraw()
            if self._on_measure_change:
                self._on_measure_change()


        def set_measure_mode(self, on: bool) -> None:
            if self._measure_mode == on:
                return
            self._measure_mode = on
            self._measure_pts = []
            self._measure_hover = None
            self.config(cursor="crosshair" if on else "")
            self._schedule_redraw()
            if self._on_measure_change:
                self._on_measure_change()


        def clear_measurement(self) -> None:
            if not self._measure_pts and not self._measure_hover:
                return
            self._measure_pts = []
            self._measure_hover = None
            self._schedule_redraw()
            if self._on_measure_change:
                self._on_measure_change()

else:
    # Stub so callers can `BoardCanvasGL` reference cleanly even when
    # the GL stack is absent. The factory will skip this branch.
    BoardCanvasGL = None  # type: ignore[assignment,misc]


# ----- Render-tier factory ------------------------------------------------

if _GL_AVAILABLE:
    class _GLProbeFrame(_OpenGLFrame):  # type: ignore[misc,valid-type]
        """Minimal OpenGLFrame subclass used only by `_probe_gl_canvas`.
        Doesn't actually draw anything — just lets pyopengltk run its
        Map → CreateContext → initgl flow so we can confirm the GL
        stack is alive and Skia can build a GrDirectContext on top."""

        def __init__(self, *a, **kw):
            super().__init__(*a, **kw)
            self.animate = 0
            self.probe_initgl_ok = False
            self.probe_initgl_err: Optional[Exception] = None

        def initgl(self):
            try:
                _GL.glViewport(0, 0, max(self.winfo_width(), 1),
                               max(self.winfo_height(), 1))
                _GL.glClearColor(0.0, 0.0, 0.0, 1.0)
                self.probe_initgl_ok = True
            except Exception as e:  # pragma: no cover
                self.probe_initgl_err = e

        def redraw(self):
            # Stub — we don't paint anything in the probe.
            return
else:
    _GLProbeFrame = None  # type: ignore[assignment,misc]

def _probe_gl_canvas(verbose: bool = False) -> bool:
    """Try to construct an OpenGLFrame + Skia GrDirectContext on a
    hidden Toplevel. Returns True iff the GL stack is fully usable on
    this box. Always destroys the probe widget before returning.

    Run once at app startup, before the main UI is built. Failure
    here just downgrades to the CPU canvas — never raises.

    The GL widget needs to be MAPPED on screen for tkMap to fire and
    tkCreateContext to run. We use overrideredirect + off-screen
    geometry so the probe never appears to the user.
    """
    if not _GL_AVAILABLE or BoardCanvasGL is None or _GLProbeFrame is None:
        return False
    probe_root: Optional[tk.Toplevel] = None
    try:
        probe_root = tk.Toplevel()
        probe_root.overrideredirect(True)  # no titlebar, no decorations
        probe_root.geometry("16x16-200-200")  # off-screen
        frame = _GLProbeFrame(probe_root, width=16, height=16)
        frame.pack()
        probe_root.update_idletasks()
        # Pump events until the widget is mapped (Map → CreateContext
        # → initgl). Bounded poll so a stuck event-loop doesn't hang.
        deadline = time.time() + 1.5
        while not frame.context_created and time.time() < deadline:
            probe_root.update()
        if not frame.context_created or not frame.probe_initgl_ok:
            if verbose:
                print(f"probe: context_created={frame.context_created} "
                      f"initgl_ok={frame.probe_initgl_ok} "
                      f"err={frame.probe_initgl_err}")
            return False
        frame.tkMakeCurrent()
        grctx = _skia.GrDirectContext.MakeGL()
        ok = grctx is not None
        if not ok and verbose:
            print("probe: MakeGL returned None")
        if ok:
            info = _skia.ImageInfo.Make(
                16, 16, _skia.kRGBA_8888_ColorType,
                _skia.kPremul_AlphaType,
            )
            surf = _skia.Surface.MakeRenderTarget(
                grctx, _skia.Budgeted.kNo, info,
            )
            ok = surf is not None
            if not ok and verbose:
                print("probe: MakeRenderTarget returned None")
        return ok
    except Exception:
        if verbose:
            traceback.print_exc()
        return False
    finally:
        if probe_root is not None:
            try:
                probe_root.destroy()
            except Exception:
                pass

_GL_PROBE_RESULT: Optional[bool] = None


def _gl_probe_cached() -> bool:
    global _GL_PROBE_RESULT
    if _GL_PROBE_RESULT is None:
        _GL_PROBE_RESULT = _probe_gl_canvas()
    return _GL_PROBE_RESULT

def make_board_canvas(parent: tk.Misc, board: BoardModel, *,
                      force_cpu_env: str = "BOARDVIEWER_FORCE_CPU",
                      mode: str = "auto", **kw):
    """Pick the best available rendering backend at startup.

    Tier 1: Skia GL (pyopengltk OpenGLFrame). Probed by trying to
            create one and a GrDirectContext on a hidden Toplevel
            during the first call, with the result cached.
    Tier 2: Skia CPU + PPM (BoardCanvasCPU).
    Tier 3: tk.create_line fallback (BoardCanvasCPU when skia missing).

    Set the env var named by `force_cpu_env` (BOARDVIEWER_FORCE_CPU
    by default; the walker passes WALKER_FORCE_CPU) to 1 to skip
    Tier 1 entirely (useful when debugging GL renderer issues).

    `mode="cpu"` (the app's Settings > Graphics choice) skips Tier 1 too:
    no OpenGL context per tab, so it needs less memory.

    Returns a BoardCanvas-shaped widget either way. The widget reports
    its tier via .render_tier (str: 'gl' or 'cpu') for diagnostic /
    status-bar use.
    """
    force_cpu = (mode == "cpu" or os.environ.get(force_cpu_env, "").strip()
                 in ("1", "true", "yes"))
    if not force_cpu and _gl_probe_cached():
        try:
            widget = BoardCanvasGL(parent, board, **kw)  # type: ignore[misc]
            return widget
        except Exception:
            traceback.print_exc()
            # Fall through to CPU.
    cpu = BoardCanvasCPU(parent, board, **kw)
    cpu.render_tier = "cpu"  # type: ignore[attr-defined]
    return cpu

__all__ = [
    "BoardCanvasCPU",
    "BoardCanvasGL",
    "CanvasCommon",
    "available_layers_for",
    "layer_color",
    "make_board_canvas",
]
