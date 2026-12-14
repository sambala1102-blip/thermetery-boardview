# SPDX-License-Identifier: LGPL-3.0-or-later
# Copyright (C) 2026 Thermetery Technology LLC

"""
Boardview viewer — pan/zoom canvas + component & net browser.

Loads a boardview (.cad / .brd / .brd2 / .bv / .tvw / .fz / .pcb, or an
eM-Test Expert .asc directory set) and renders it in an interactive Tk
window. Drag to pan, mouse wheel to zoom,
Home or "Reset view" to fit-to-window. Click an IC to see its pins
and per-pin nets; click a row in the Net tab to jump to that pin
on the other side of the board (auto-flips layer).

Two render tiers, picked at startup based on what's installed:
  Tier 1 (BoardCanvasGL): pyopengltk + Skia GL backend  — sub-10 ms
                          frames at heavy zoom on 13k+ trace boards.
  Tier 2 (BoardCanvasCPU): tk.Canvas + optional Skia CPU surface for
                           the trace layer. Falls back to per-segment
                           tk lines if Skia/numpy aren't present.

Usage:
    python viewer.py [board_file]
"""

import argparse
import gc
import os
import traceback
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

import tkinter as tk
import webbrowser
from tkinter import filedialog, messagebox, simpledialog, ttk

from . import app_info, key_store, single_instance
from .parsers.boardview import BoardModel, parse as parse_board, FZKeyError
from .app_common import (ConfigStore, check_native_dlls,
                         surface_model_warnings)
from .board_canvas import available_layers_for, make_board_canvas
from .build_info import BUILD
from .runtime_paths import config_path, key_path
from .tab_bar import TabBar
from .ui_panels import AutocompleteEntry, ComponentInfoPanel, NetInfoPanel


# ----- Persisted config (last-used dir + recent file list) ----------------

_RECENT_LIMIT = 10
_config = ConfigStore(config_path)


def _load_config() -> Dict[str, Any]:
    return _config.load()


def _save_config(config: Dict[str, Any]) -> None:
    _config.save(config)


def _last_dir() -> Optional[str]:
    return _load_config().get("last_dir")


def _remember_dir(path: Path) -> None:
    config = _load_config()
    config["last_dir"] = str(path.parent if path.is_file() else path)
    _save_config(config)


def _remember_board_opened(board: Path) -> None:
    """Update last_dir and the recent list with one config read+write
    (opening a board previously loaded and rewrote the file twice)."""
    config = _load_config()
    config["last_dir"] = str(board.parent if board.is_file() else board)
    recent = [r for r in config.get("recent", []) if isinstance(r, str)]
    # Store the absolute form so the same board opened via a relative CLI
    # argument and via the file dialog is one recent entry, not two.
    s = str(board.resolve()) if board.exists() else str(board)
    if s in recent:
        recent.remove(s)
    recent.insert(0, s)
    config["recent"] = recent[:_RECENT_LIMIT]
    _save_config(config)


def _get_recent() -> List[str]:
    raw = _load_config().get("recent", [])
    return [r for r in raw if isinstance(r, str)]


def _add_recent(board: Path) -> None:
    config = _load_config()
    recent = [r for r in config.get("recent", []) if isinstance(r, str)]
    # Store the absolute form so the same board opened via a relative CLI
    # argument and via the file dialog is one recent entry, not two.
    s = str(board.resolve()) if board.exists() else str(board)
    if s in recent:
        recent.remove(s)
    recent.insert(0, s)
    config["recent"] = recent[:_RECENT_LIMIT]
    _save_config(config)


def _clear_recent_persisted() -> None:
    config = _load_config()
    config["recent"] = []
    _save_config(config)


INFO_PANEL_DEFAULT_W = 135
INFO_PANEL_MIN_W = 90


def clamp_info_panel_width(width: Any, total: int) -> int:
    """Width (px) for the right-hand Component/Net panel: the saved
    value (or the 135 px default), kept inside [90, 60% of window]."""
    try:
        w = int(width)
    except (TypeError, ValueError):
        w = INFO_PANEL_DEFAULT_W
    hi = max(INFO_PANEL_MIN_W, int(total * 0.6)) if total > 0 else w
    return max(INFO_PANEL_MIN_W, min(w, hi))


def _load_info_panel_width() -> int:
    return _load_config().get("info_panel_width_v2", INFO_PANEL_DEFAULT_W)


def _remember_info_panel_width(px: int) -> None:
    config = _load_config()
    config["info_panel_width_v2"] = int(px)
    _save_config(config)


def _load_show_all_pins() -> bool:
    """Persisted "Always show pads" toggle (config key `show_all_pins`).
    Default off."""
    return bool(_load_config().get("show_all_pins_v2", True))


def _load_graphics_mode() -> str:
    """"opengl" (fast, default) or "cpu" (light on memory)."""
    mode = str(_load_config().get("graphics_mode_v1", "opengl"))
    return mode if mode in ("opengl", "cpu") else "opengl"


def _remember_graphics_mode(mode: str) -> None:
    config = _load_config()
    config["graphics_mode_v1"] = mode
    _save_config(config)


def _load_tooltip_on() -> bool:
    return bool(_load_config().get("tooltip_on_v1", True))


def _remember_tooltip_on(on: bool) -> None:
    config = _load_config()
    config["tooltip_on_v1"] = bool(on)
    _save_config(config)


def _remember_show_all_pins(on: bool) -> None:
    config = _load_config()
    config["show_all_pins_v2"] = bool(on)
    _save_config(config)


# File-dialog filter list. Single source of truth for File > Open and
# the startup launcher's Browse button (the launcher used to carry a
# shorter copy that lacked *.asc).
_BOARD_FILETYPES = [
    ("Boardview", "*.cad *.brd *.brd2 *.bv *.bdv *.tvw *.fz *.pcb *.asc"),
    ("GENCAD", "*.cad"),
    ("OpenBoardView ASCII", "*.brd *.brd2 *.bv"),
    ("Teboview", "*.tvw"),
    ("Allegro Extracta (ASRock / ASUS)", "*.fz"),
    ("XZZPCB (MSI / repair shops)", "*.pcb"),
    ("eM-Test Expert ICT set (pick any member)", "*.asc"),
    ("BDV (eM-Test Expert, single file)", "*.bdv"),
    ("All files", "*.*"),
]

# ----- Per-board tab ------------------------------------------------------

def _path_key(path: Path) -> str:
    """Identity of a board file for "is it already open?" checks."""
    return os.path.normcase(os.path.abspath(str(path)))


class BoardTab(ttk.Frame):
    """One open board: toolbar (search, layer, toggles), Component / Net
    panels, the canvas and a status bar. Every tab owns its own widgets
    and canvas, so zoom, pan, layer, selection and the two search boxes
    are fully independent between tabs. Window-level things (menu, tab
    strip, key bindings, file opening) live in `ViewerApp`."""

    def __init__(self, master: tk.Misc, app: "ViewerApp", board: BoardModel,
                 board_path: Optional[Path] = None):
        super().__init__(master)
        self.app = app
        self.board = board
        self.board_path = board_path

        self._pin_to_net: Dict[Tuple[str, str], str] = {}
        self._build_pin_to_net()

        self._build_ui()

        self.canvas.set_select_callback(self._on_canvas_select)
        self.canvas.set_layer_change_callback(self._on_canvas_layer_change)
        self.canvas.set_pin_select_callback(self._on_canvas_pin_select)
        self.canvas.set_blank_click_callback(self._on_canvas_blank_click)
        self.canvas.set_measure_change_callback(self._on_measure_change)

        self._count_board_layers()
        # Restore the persisted "Always show pads" toggle (default off).
        # After _count_board_layers: it refreshes the status bar.
        self._set_show_all_pins(_load_show_all_pins(), persist=False)
        self._set_tooltip(_load_tooltip_on(), persist=False)
        self._update_status()

        # Drag-drop wiring goes last so the canvas exists. Failure to set
        # up DnD is non-fatal (see ViewerApp._enable_drag_and_drop).
        self.app.register_drop_target(self.canvas)

    # ----- identity / lifecycle ---------------------------------------------

    @property
    def display_name(self) -> str:
        return self.board_path.name if self.board_path else "Untitled"

    @property
    def path_key(self) -> Optional[str]:
        return _path_key(self.board_path) if self.board_path else None

    def set_active(self, active: bool) -> None:
        """Hidden tabs stop painting; the shown tab repaints."""
        self.canvas.set_active(active)

    def shutdown(self) -> None:
        """Release GPU resources, then destroy the tab's widgets. Called
        when the tab is closed."""
        try:
            self.canvas.release_resources()
        except Exception:
            traceback.print_exc()
        self.destroy()

    def _push_menu_state(self) -> None:
        """The View menu's two check items are shared by all tabs, so only
        the current tab may write them."""
        app = self.app
        if getattr(app, "current_tab", None) is not self:
            return
        app._mirror_var.set(self.canvas.is_mirrored)
        app._pads_var.set(self.canvas.show_all_pins)
        tip_var = getattr(app, "_tooltip_var", None)
        if tip_var is not None:
            tip_var.set(self.canvas.hover_enabled)

    def _build_pin_to_net(self) -> None:
        self._pin_to_net = {}
        for net, nodes in self.board.signals.items():
            for refdes, pin in nodes:
                self._pin_to_net[(refdes, pin)] = net

    def net_for_pin(self, refdes: str, pin: str) -> Optional[str]:
        return self._pin_to_net.get((refdes, pin))

    def _build_ui(self) -> None:
        # Toolbar with search
        toolbar = ttk.Frame(self, padding=(8, 4))
        toolbar.pack(fill="x")

        ttk.Label(toolbar, text="Component:").pack(side="left", padx=(0, 4))
        self.comp_search = AutocompleteEntry(
            toolbar,
            get_candidates=self._comp_candidates,
            on_submit=self._on_component_search_pick,
            placeholder="(refdes)",
            width=15,
        )
        self.comp_search.pack(side="left", padx=(0, 12))

        ttk.Label(toolbar, text="Net:").pack(side="left", padx=(0, 4))
        self.net_search = AutocompleteEntry(
            toolbar,
            get_candidates=self._net_candidates,
            on_submit=self._on_net_search_pick,
            placeholder="(net name)",
            width=18,
        )
        self.net_search.pack(side="left", padx=(0, 12))

        # Layer selector. On 2-layer boards (most TVW mobos / all GENCAD /
        # BRD / XZZ files) only TOP and BOTTOM are listed and the dropdown
        # is functionally identical to the old toggle button. On multi-
        # layer boards (GPU PCBs once their topology is built) INNER_1..N
        # appear too. The values list is rebuilt on layer-change so the
        # first time the user enables traces and the topology populates
        # the layer table, the inner layers appear automatically.
        self.layer_combo = ttk.Combobox(toolbar, state="readonly", width=11,
                                        values=["TOP", "BOTTOM"])
        self.layer_combo.set("TOP")
        self.layer_combo.bind("<<ComboboxSelected>>", self._on_layer_combo_pick)
        self.layer_combo.pack(side="right", padx=(4, 0))
        ttk.Label(toolbar, text="Layer:").pack(side="right", padx=(4, 4))
        # Traces start OFF (canvas builds topology on first enable, which
        # is a 3-6 s scan we don't want to pay on every load). The button
        # label is auto-corrected by `_on_traces_change` whenever the
        # canvas flips state — so it only needs to start matching that
        # initial OFF state.
        self.traces_btn = ttk.Button(toolbar, text="Traces: OFF",
                                     command=self._toggle_traces, width=14)
        self.traces_btn.pack(side="right", padx=(4, 0))
        # Measurement-mode toggle. Label tracks `_measure_mode` via
        # `_on_measure_change` (also wired to `_update_status` for the
        # in-canvas readout). Width matched to the traces button so the
        # two side-by-side toggles read as a unit.
        self.measure_btn = ttk.Button(toolbar, text="Measure: OFF",
                                      command=self._toggle_measure, width=14)
        self.measure_btn.pack(side="right", padx=(4, 0))
        # "Always show pads" toggle, same style as Traces / Measure.
        # Label tracks canvas.show_all_pins via `_sync_pads_widgets`.
        # Narrower than its neighbours (the label is shorter); at high
        # DPI the toolbar can still outgrow the default 1500 px window,
        # which `_fit_window_to_toolbar` corrects once the toolbar has
        # its requested size.
        self.pads_btn = ttk.Button(toolbar, text="Pads: OFF",
                                   command=self._toggle_show_all_pins,
                                   width=10)
        self.pads_btn.pack(side="right", padx=(4, 0))
        self.tooltip_btn = ttk.Button(toolbar, text="Tooltip: ON",
                                      command=self._toggle_tooltip,
                                      width=12)
        self.tooltip_btn.pack(side="right", padx=(4, 0))
        self.toolbar = toolbar
        self.reset_btn = ttk.Button(toolbar, text="Reset view",
                                    command=lambda: self.canvas.reset_view())
        self.reset_btn.pack(side="right", padx=(4, 0))
        # Rotation buttons. canvas.rotate(steps) is screen-CCW so positive
        # `steps` is counter-clockwise; negative is clockwise. The arrow
        # glyphs (↺ / ↻) render reliably on Tk's default Windows / Linux /
        # macOS fonts. Packed in reverse visual order — first packed sits
        # rightmost on the side="right" stack, so to get the visual layout
        # "Rotate↺  Rotate↻  Reset view ..." we pack CW first, then CCW.
        self.rotate_cw_btn = ttk.Button(
            toolbar, text="Rotate ↻", width=10,
            command=lambda: self.canvas.rotate(-1))
        self.rotate_cw_btn.pack(side="right", padx=(4, 0))
        self.rotate_ccw_btn = ttk.Button(
            toolbar, text="Rotate ↺", width=10,
            command=lambda: self.canvas.rotate(1))
        self.rotate_ccw_btn.pack(side="right", padx=(4, 0))
        # Mirror toggle, same ON/OFF style as Traces / Measure / Pads. ON
        # means the view is drawn mirrored right now, so it reads ON on
        # BOTTOM (automatic flip) until the user turns it off; see
        # `_sync_mirror_widgets`. Packed after the rotate buttons so it
        # lands on their left, the same order as the Android toolbar.
        self.mirror_btn = ttk.Button(toolbar, text="Mirror: OFF",
                                     command=self._toggle_mirror, width=11)
        self.mirror_btn.pack(side="right", padx=(4, 0))

        # Status bar. Packed before the paned layout so it always keeps
        # its row when the window is small.
        self.status = ttk.Label(
            self, text="", anchor="w", relief="sunken", padding=(6, 2),
        )
        self.status.pack(fill="x", side="bottom")

        # Main paned layout: left = board canvas, right = info tabs
        # (Component / Net). The canvas takes all extra space; the info
        # panel keeps the width the user dragged it to.
        paned = ttk.Panedwindow(self, orient="horizontal")
        paned.pack(fill="both", expand=True, padx=4, pady=4)
        self._paned = paned

        canvas_frame = ttk.Frame(paned)
        paned.add(canvas_frame, weight=1)
        self.canvas = make_board_canvas(
            canvas_frame, self.board,
            mode="cpu" if _load_graphics_mode() == "cpu" else "auto")
        self.canvas.pack(fill="both", expand=True)

        # The panel must NOT take its width from the tree columns inside
        # (that made it ~300 px): fix the requested width and stop
        # propagation, so the pane starts at the saved/default width.
        self._info_w = clamp_info_panel_width(_load_info_panel_width(), 0)
        info_frame = ttk.Frame(paned, width=self._info_w, height=100)
        info_frame.pack_propagate(False)
        paned.add(info_frame, weight=0)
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

        self._sash_placed = False
        paned.bind("<Configure>", self._place_sash, add="+")
        paned.bind("<Map>", self._place_sash, add="+")
        self.after(300, self._place_sash)
        self.after(1000, self._place_sash)
        paned.bind("<ButtonRelease-1>", self._save_sash, add="+")
        self.canvas.set_traces_change_callback(self._on_traces_change)

    def _place_sash(self, _event=None) -> None:
        """Put the sash so the info panel has its saved width. Runs on
        <Configure> until the paned window has a real width."""
        if self._sash_placed:
            return
        total = self._paned.winfo_width()
        if total < 200 or not self._paned.winfo_ismapped():
            return
        self._sash_placed = True
        width = clamp_info_panel_width(self._info_w, total)
        try:
            self._paned.sashpos(0, total - width)
        except tk.TclError:
            self._sash_placed = False

    def _save_sash(self, _event=None) -> None:
        if not self._sash_placed:
            return
        try:
            total = self._paned.winfo_width()
            width = clamp_info_panel_width(total - self._paned.sashpos(0),
                                           total)
        except tk.TclError:
            return
        if width != self._info_w:
            self._info_w = width
            _remember_info_panel_width(width)

    # ----- search callbacks -------------------------------------------------

    def _comp_candidates(self, query: str) -> List[str]:
        q = query.strip().upper()
        if not q:
            return sorted(self.board.components.keys())
        out_prefix: List[str] = []
        out_substr: List[str] = []
        for refdes in self.board.components:
            up = refdes.upper()
            if up.startswith(q):
                out_prefix.append(refdes)
            elif q in up:
                out_substr.append(refdes)
        out_prefix.sort()
        out_substr.sort()
        return (out_prefix + out_substr)[:200]

    def _net_candidates(self, query: str) -> List[str]:
        q = query.strip().upper()
        if not q:
            return sorted(self.board.signals.keys())
        out_prefix: List[str] = []
        out_substr: List[str] = []
        for net in self.board.signals:
            up = net.upper()
            if up.startswith(q):
                out_prefix.append(net)
            elif q in up:
                out_substr.append(net)
        out_prefix.sort()
        out_substr.sort()
        return (out_prefix + out_substr)[:200]

    def _on_component_search_pick(self, refdes: str) -> None:
        if refdes not in self.board.components:
            return
        self.canvas.select_refdes(refdes, center=True)
        self.comp_panel.show_component(refdes)
        self.info_tabs.select(self.comp_panel)
        self._update_status()

    def _on_net_search_pick(self, net: str) -> None:
        if net not in self.board.signals:
            return
        self.canvas.set_selected_net(net)
        self.net_panel.show_net(net)
        self.info_tabs.select(self.net_panel)
        self._update_status()

    # ----- canvas → app callbacks -------------------------------------------

    def _on_canvas_select(self, refdes: Optional[str]) -> None:
        if refdes:
            # The picked part's name goes into the Component box.
            self.comp_search.set_text(refdes)
            self.comp_panel.show_component(refdes)
            self.info_tabs.select(self.comp_panel)
        else:
            self.comp_panel.show_placeholder()
        self._update_status()

    def _on_canvas_blank_click(self) -> None:
        """Click on empty board: the canvas has cleared the selection and
        all highlights; clear the info panels and both search boxes too
        and give the keyboard back to the board."""
        self.comp_panel.show_placeholder()
        self.net_panel.show_placeholder()
        self.comp_search.clear()
        self.net_search.clear()
        try:
            self.canvas.focus_set()
        except tk.TclError:
            pass
        self._update_status()

    def _on_canvas_layer_change(self, layer: str) -> None:
        self._sync_layer_widgets(layer)
        self._update_status()

    def _on_layer_combo_pick(self, _event=None) -> None:
        """Toolbar Combobox callback — push selection into the canvas."""
        new_layer = self.layer_combo.get()
        if new_layer and new_layer != self.canvas.view_layer:
            self.canvas.set_view_layer(new_layer)
        self._update_status()

    def _on_canvas_pin_select(self, pin: Optional[str]) -> None:
        refdes = self.canvas.selected_refdes
        self.comp_panel.highlight_pin(pin)
        if refdes and pin:
            net = self.net_for_pin(refdes, pin)
            if net:
                # ...and the picked pin's net name goes into the Net box.
                self.net_search.set_text(net)
                self.canvas.set_selected_net(net)
                self.net_panel.show_net(net, focus_pin=(refdes, pin))
            else:
                self.canvas.set_selected_net(None)
                self.net_panel.show_placeholder()
        self._update_status()

    def _on_traces_change(self, on: bool) -> None:
        self.traces_btn.config(text=f"Traces: {'ON' if on else 'OFF'}")
        # First trace-enable on a multi-layer board builds the topology,
        # which is when `_layer_names` becomes readable. Re-sync so the
        # dropdown picks up newly-available INNER_n entries.
        self._sync_layer_widgets(self.canvas.view_layer)

    # ----- info panels → app callbacks --------------------------------------

    def _on_comp_panel_pin_pick(self, pin: str) -> None:
        self.canvas.select_pin(pin, center=True)

    def _on_net_panel_jump(self, refdes: str, pin: str) -> None:
        """Net-tab row click: centre the canvas on that pin (auto-flipping
        layer), update the Component panel in the background, and STAY
        on the Net tab with the jumped row highlighted — so the user can
        walk every node of a net without clicking back to the Net tab
        each time. (`select_pin` fires `_on_canvas_pin_select`, whose
        `show_net` call takes the same-net no-rebuild path, so the list
        keeps its scroll position.)"""
        comp = self.board.components.get(refdes)
        if comp and comp.layer != self.canvas.view_layer:
            self.canvas.set_view_layer(comp.layer)
        self.canvas.select_refdes(refdes, center=False)
        self.canvas.select_pin(pin, center=True)
        self.comp_panel.show_component(refdes)
        self.comp_panel.highlight_pin(pin)
        self.net_panel.focus_pin(refdes, pin)
        self.info_tabs.select(self.net_panel)
        self._update_status()

    # ----- view actions -----------------------------------------------------

    def _toggle_layer(self) -> None:
        """Cycle through every available layer (TOP, BOTTOM, then any
        INNER_n that the trace topology has decoded). On 2-layer boards
        this is just the old TOP↔BOTTOM flip; on multi-layer GPU PCBs
        it walks through INNER_1, INNER_2, ... after BOTTOM and wraps."""
        layers = available_layers_for(self.canvas.board)
        if not layers:
            return
        try:
            i = layers.index(self.canvas.view_layer)
        except ValueError:
            i = -1
        new_layer = layers[(i + 1) % len(layers)]
        self.canvas.set_view_layer(new_layer)
        self._sync_layer_widgets(new_layer)
        self._update_status()

    def _toggle_top_bottom(self) -> None:
        """Space bar: flip between TOP and BOTTOM (from an inner layer
        go to TOP)."""
        new_layer = "BOTTOM" if self.canvas.view_layer == "TOP" else "TOP"
        self.canvas.set_view_layer(new_layer)
        self._sync_layer_widgets(new_layer)
        self._update_status()

    def _sync_layer_widgets(self, layer: str) -> None:
        """Refresh the toolbar layer dropdown / button label after a
        layer change. Called from both the L-key cycle and any callback
        path that might mutate `view_layer` (component-pick auto-flip,
        net-jump auto-flip, board reload). Also refreshes the Mirror
        widgets: moving onto or off BOTTOM flips the effective mirror."""
        self._sync_mirror_widgets()
        if hasattr(self, "layer_combo") and self.layer_combo is not None:
            layers = available_layers_for(self.canvas.board)
            current_values = list(self.layer_combo["values"])
            if current_values != layers:
                self.layer_combo["values"] = layers
            if self.layer_combo.get() != layer:
                self.layer_combo.set(layer)

    def _toggle_traces(self) -> None:
        # Button text and the layer-dropdown refresh both happen in
        # `_on_traces_change` (wired via `set_traces_change_callback`),
        # which the canvas fires after `toggle_traces()` flips state.
        # No explicit button update needed here — and the previous
        # explicit version called `show_traces()` which is a @property,
        # not a method, so it raised TypeError on every press of T.
        self.canvas.toggle_traces()

    def _toggle_measure(self) -> None:
        """Enter or leave measurement mode. Component selection clears
        on entry so the new mode-cursor is unambiguous; mode exits with
        another M press or via Esc.

        Button text + status bar both update from `_on_measure_change`
        which the canvas fires after `set_measure_mode()` flips state."""
        on = not self.canvas.measure_mode
        if on:
            # Drop any active component / pin selection so the cursor
            # change to crosshair is the unambiguous mode signal.
            self.canvas._selected_refdes = None
            self.canvas._selected_pin = None
        self.canvas.set_measure_mode(on)

    def _on_measure_change(self) -> None:
        """Canvas callback: keep the toolbar Measure button label and the
        status-bar readout in sync with `canvas.measure_mode` and the
        current measurement points. Fired on mode toggle, point placed,
        hover moved, and clear."""
        self.measure_btn.config(
            text=f"Measure: {'ON' if self.canvas.measure_mode else 'OFF'}",
        )
        self._update_status()

    def _on_escape(self) -> None:
        """Esc: in measure mode, clear placed points (mode stays on so
        the user can immediately start a new measurement); otherwise no-op."""
        if self.canvas.measure_mode:
            self.canvas.clear_measurement()

    # ----- Mirror ------------------------------------------------------------

    def _rotate_cw(self) -> None:
        """R key: rotate the view 90 degrees clockwise."""
        self.canvas.rotate(-1)

    def _toggle_mirror(self) -> None:
        """M key / toolbar button / View menu: flip the view left-right."""
        self.canvas.toggle_mirror_x()
        self._sync_mirror_widgets()
        self._update_status()

    def _sync_mirror_widgets(self) -> None:
        on = self.canvas.is_mirrored
        if hasattr(self, "mirror_btn"):
            self.mirror_btn.config(text=f"Mirror: {'ON' if on else 'OFF'}")
        self._push_menu_state()

    # ----- "Always show pads" -----------------------------------------------

    def _toggle_show_all_pins(self) -> None:
        """P key / toolbar button / View menu: flip the all-pins overlay."""
        self._set_show_all_pins(not self.canvas.show_all_pins)

    def _set_show_all_pins(self, on: bool, *, persist: bool = True) -> None:
        """Apply the toggle to the canvas, mirror it on the toolbar button
        and View-menu check, and persist it (unless restoring from config)."""
        self.canvas.set_show_all_pins(on)
        self._sync_pads_widgets()
        if persist:
            _remember_show_all_pins(on)
        self._update_status()

    def _toggle_tooltip(self) -> None:
        self._set_tooltip(not self.canvas.hover_enabled)

    def _set_tooltip(self, on: bool, *, persist: bool = True) -> None:
        self.canvas.set_hover_enabled(on)
        if hasattr(self, "tooltip_btn"):
            self.tooltip_btn.config(text=f"Tooltip: {'ON' if on else 'OFF'}")
        if persist:
            _remember_tooltip_on(on)
        self._push_menu_state()

    def _sync_pads_widgets(self) -> None:
        on = self.canvas.show_all_pins
        if hasattr(self, "pads_btn"):
            self.pads_btn.config(text=f"Pads: {'ON' if on else 'OFF'}")
        self._push_menu_state()

    # ----- status -----------------------------------------------------------

    def _count_board_layers(self) -> None:
        """Cache the TOP-side component count for the status bar.
        _update_status fires on nearly every interaction and previously
        re-scanned all components each time."""
        self._n_top_components = sum(
            1 for c in self.board.components.values() if c.layer == "TOP")

    def _update_status(self) -> None:
        n_comp = len(self.board.components)
        n_net = len(self.board.signals)
        n_top = self._n_top_components
        n_bot = n_comp - n_top
        layer = self.canvas.view_layer
        # Synthetic-ratsnest cue: when traces are on AND the active
        # topology is the synthetic MST (no real routed-trace data on
        # this board), tag the layer label so the user never mistakes
        # the straight-line illustration for actual routing.
        layer_label = layer
        if self.canvas.show_traces:
            topo = getattr(self.board, "_topology", None)
            if topo is not None and getattr(topo, "is_synthetic", False):
                layer_label = f"{layer} (ratsnest)"
        sel = self.canvas.selected_refdes
        pin = self.canvas.selected_pin
        bits = [
            f"layer: {layer_label}",
            f"components: {n_comp} ({n_top} TOP / {n_bot} BOTTOM)",
            f"nets: {n_net}",
            f"renderer: {getattr(self.canvas, 'render_tier', 'cpu').upper()}",
        ]
        if sel:
            bits.append(f"selected: {sel}" + (f" pin {pin}" if pin else ""))
        if self.canvas.show_all_pins:
            bits.append("pads: always shown")
        # Measurement readout. Three states:
        #   * mode on, 0 pts placed     -> "measure: click first point"
        #   * mode on, 1 pt + hover     -> "measure: <distance> (preview)"
        #   * mode on, 2 pts            -> "measure: <distance>"
        if self.canvas.measure_mode:
            d = self.canvas.measurement_distance_units()
            if d is not None:
                bits.append(
                    f"measure: {self.canvas._format_distance(d)}")
            else:
                d_prev = self.canvas.measurement_distance_preview_units()
                if d_prev is not None:
                    bits.append(
                        f"measure: {self.canvas._format_distance(d_prev)}"
                        " (preview)")
                else:
                    bits.append("measure: click first point")
        self.status.config(text="   ".join(bits))


class HomeTab(ttk.Frame):
    """"Recent Files" page. Shown when the last board tab is closed, so the
    program stays open (closing this page then quits). It offers the same
    list as the startup launcher; opening an entry replaces this page with
    the board's own tab."""

    display_name = "Recent Files"
    board = None
    board_path = None
    canvas = None
    path_key = None
    toolbar = None

    def __init__(self, parent: tk.Misc, app: "ViewerApp") -> None:
        super().__init__(parent)
        self.app = app
        self._rows: List[Tuple[Path, bool]] = []
        ttk.Label(self, text="Recent Files", foreground="#666666",
                  font=("Segoe UI", 11)).pack(anchor="w", padx=14,
                                              pady=(12, 6))
        frame = ttk.Frame(self)
        frame.pack(fill="both", expand=True, padx=14)
        self.tree = ttk.Treeview(frame, columns=("folder",),
                                 show="tree headings", selectmode="browse")
        self.tree.heading("#0", text="File")
        self.tree.heading("folder", text="Folder")
        self.tree.column("#0", width=420, stretch=False, anchor="w")
        self.tree.column("folder", width=420, stretch=True, anchor="w")
        self.tree.tag_configure("missing", foreground="#9a9a9a")
        sb = ttk.Scrollbar(frame, orient="vertical", command=self.tree.yview)
        self.tree.config(yscrollcommand=sb.set)
        sb.pack(side="right", fill="y")
        self.tree.pack(side="left", fill="both", expand=True)
        self.tree.bind("<Double-1>", self._on_double_click)
        self.tree.bind("<Return>", lambda _e: self._open_selected())
        bar = ttk.Frame(self)
        bar.pack(fill="x", padx=14, pady=10)
        ttk.Button(bar, text="Browse\u2026",
                   command=app._menu_open_board).pack(side="left")
        self.refresh()

    def refresh(self) -> None:
        self._rows = _launcher_rows(_get_recent())
        self.tree.delete(*self.tree.get_children())
        first_ok = None
        for i, (path, exists) in enumerate(self._rows):
            iid = str(i)
            self.tree.insert(
                "", "end", iid=iid,
                text=path.name if exists else f"{path.name}  (missing)",
                values=(str(path.parent),),
                tags=() if exists else ("missing",))
            if exists and first_ok is None:
                first_ok = iid
        if first_ok is not None:
            self.tree.selection_set(first_ok)
            self.tree.focus(first_ok)

    def _on_double_click(self, event) -> None:
        if self.tree.identify_region(event.x, event.y) not in ("tree", "cell"):
            return
        iid = self.tree.identify_row(event.y)
        if iid:
            self.tree.selection_set(iid)
            self._open_selected()

    def _open_selected(self) -> None:
        sel = self.tree.selection()
        if not sel:
            return
        try:
            path, exists = self._rows[int(sel[0])]
        except (ValueError, IndexError):
            return
        if not exists:
            messagebox.showwarning(
                "File not found",
                f"{path}\n\nThis recent entry no longer exists.")
            return
        self.app.open_board_path(path)

    # The slots ViewerApp calls on every tab.
    def set_active(self, on: bool) -> None:
        if on:
            self.refresh()

    def _push_menu_state(self) -> None:
        pass

    def shutdown(self) -> None:
        self.destroy()


# ----- Main app -----------------------------------------------------------

class ViewerApp(tk.Tk):
    """The window: menu, tab strip and the stack of `BoardTab`s. Opening a
    board always adds a tab (or jumps to it when it is already open);
    the Recent Files page is the permanent first tab; closing the last
    board switches to it instead of quitting."""

    def __init__(self, board: BoardModel, board_path: Optional[Path] = None):
        super().__init__()
        self.title(self._title_for(board_path))
        self.geometry("1500x900")

        self.current_tab: Optional[BoardTab] = None
        self._single_instance = None
        self._poll_job = None
        self._opening = False
        # How tabs are swapped: "raise" (default) stacks every tab in one
        # grid cell and raises the chosen one, so a tab's GL canvas never
        # gets unmapped; "forget" removes hidden tabs from the grid
        # instead. Switchable at run time (env var) in case one of them
        # misbehaves on some graphics driver.
        mode = os.environ.get("BOARDVIEW_TAB_SWITCH", "raise").strip().lower()
        self._tab_switch_mode = mode if mode in ("raise", "forget") else "raise"
        # View-menu check items, shared by all tabs (the current tab writes
        # them; see BoardTab._push_menu_state).
        self._pads_var = tk.BooleanVar(value=True)
        self._tooltip_var = tk.BooleanVar(value=True)
        self._mirror_var = tk.BooleanVar(value=False)

        self._build_menu()
        self.tab_bar = TabBar(self, on_select=self._on_tab_bar_select,
                              on_close=self.close_tab)
        self.tab_bar.pack(fill="x")
        self.tab_host = ttk.Frame(self)
        self.tab_host.pack(fill="both", expand=True)
        self.tab_host.grid_rowconfigure(0, weight=1)
        self.tab_host.grid_columnconfigure(0, weight=1)

        for keys, action in (
            (("l", "L"), BoardTab._toggle_layer),
            (("t", "T"), BoardTab._toggle_traces),
            (("d", "D"), BoardTab._toggle_measure),
            (("p", "P"), BoardTab._toggle_show_all_pins),
            (("i", "I"), BoardTab._toggle_tooltip),
            (("m", "M"), BoardTab._toggle_mirror),
            (("r", "R"), BoardTab._rotate_cw),
            (("<Escape>",), BoardTab._on_escape),
        ):
            for key in keys:
                self.bind(key, lambda e, a=action: self._safe(
                    lambda: self._on_tab(a)))
        self.bind_all("<space>", self._on_space_key, add="+")
        # A toolbar button that kept focus would also "click" on Space;
        # Space is the TOP/BOTTOM key, so replace that class binding.
        for cls in ("TButton", "Button", "TCheckbutton", "Checkbutton",
                    "Treeview", "TNotebook"):
            self.bind_class(cls, "<space>", self._on_space_key)
        self.bind("<Home>", lambda e: self._safe(
            lambda: self._on_tab(lambda t: t.canvas.reset_view())))
        self.bind("<Control-o>", lambda e: self._menu_open_board())
        self.bind("<Control-O>", lambda e: self._menu_open_board())
        self.bind("<Control-q>", lambda e: self._quit_app())
        self.bind("<Control-Q>", lambda e: self._quit_app())
        for key in ("<Control-w>", "<Control-W>", "<Control-F4>"):
            self.bind(key, lambda e: self._close_current())
        for key, delta in (("<Control-Tab>", 1), ("<Control-Next>", 1),
                           ("<Control-Shift-Tab>", -1),
                           ("<Control-Prior>", -1)):
            self.bind(key, lambda e, d=delta: self._cycle_tab(d))
            # ttk.Notebook (the Component / Net switcher) has its own
            # handlers for these keys and would swallow them once the user
            # clicked one of its tabs; route them to the tab strip too.
            self.bind_class("TNotebook", key,
                            lambda e, d=delta: self._cycle_tab(d))
        # Hidden tabs stay mapped (only covered), so keyboard traversal
        # could move focus into one of their widgets; pull it back.
        self.bind_all("<FocusIn>", self._on_focus_in, add="+")
        self.protocol("WM_DELETE_WINDOW", self._on_close_window)

        self._dnd_ready = self._enable_drag_and_drop()

        self._ensure_home()
        self.add_board_tab(board, board_path)
        self._fit_window_to_toolbar()
        if board_path:
            _add_recent(board_path)
        self._rebuild_recent_menu()

    # Boardview extensions accepted by `parse_board()`. Single source of
    # truth shared between the menu picker and the drop handler.
    BOARD_EXTS = (".cad", ".brd", ".brd2", ".bv", ".bdv", ".tvw", ".fz", ".pcb", ".asc")

    # ----- views onto the current tab ---------------------------------------

    @property
    def board(self) -> Optional[BoardModel]:
        return self.current_tab.board if self.current_tab else None

    @property
    def board_path(self) -> Optional[Path]:
        return self.current_tab.board_path if self.current_tab else None

    @property
    def canvas(self):
        return self.current_tab.canvas if self.current_tab else None

    _TEXT_WIDGET_CLASSES = ("Entry", "TEntry", "TCombobox", "Text",
                            "Spinbox", "TSpinbox", "Listbox")

    def _on_space_key(self, event) -> Optional[str]:
        """Space = TOP/BOTTOM, except while typing in a text field."""
        try:
            w = self.focus_get()
            if w is None or w.winfo_toplevel() is not self:
                return None
            if w.winfo_class() in self._TEXT_WIDGET_CLASSES and \
                    str(w.cget("state")) != "readonly":
                return None
        except (tk.TclError, KeyError):
            return None
        self._safe(lambda: self._on_tab(BoardTab._toggle_top_bottom))
        return "break"

    def _on_tab(self, action: Callable[["BoardTab"], None]) -> None:
        """Run `action(tab)` on the current tab, if there is one."""
        tab = self.current_tab
        if isinstance(tab, BoardTab):
            action(tab)

    # ----- tabs -------------------------------------------------------------

    def add_board_tab(self, board: BoardModel,
                      board_path: Optional[Path]) -> "BoardTab":
        """Create a tab for an already-parsed board, put it right of the
        current tab and show it."""
        try:
            tab = BoardTab(self.tab_host, self, board, board_path)
        except Exception:
            # A half-built tab would stay as an invisible child; remove it.
            known = set(self.tab_bar.keys())
            for child in self.tab_host.winfo_children():
                if child not in known:
                    child.destroy()
            raise
        tab.grid(row=0, column=0, sticky="nsew")
        self.tab_bar.add_tab(tab, tab.display_name)
        self.select_tab(tab)
        return tab

    def _on_graphics_choice(self) -> None:
        """Settings > Graphics: remember the choice. A board's renderer is
        fixed when its tab is created, so it applies to boards opened from
        now on (close and reopen a tab to switch it)."""
        mode = self._graphics_var.get()
        _remember_graphics_mode(mode)
        name = "OpenGL (fast)" if mode == "opengl" else "CPU (light)"
        messagebox.showinfo(
            "Graphics",
            f"Graphics mode: {name}.\n\nIt applies to boards you open from "
            "now on. To switch a board that is already open, close its tab "
            "and open the file again.", parent=self)

    def _home_tabs(self) -> List["HomeTab"]:
        return [t for t in self.tab_bar.keys() if isinstance(t, HomeTab)]

    def _ensure_home(self) -> "HomeTab":
        """The Recent Files page is always the first tab (it has no close
        button). Created on first use."""
        home = self._home_tabs()
        if home:
            return home[0]
        tab = HomeTab(self.tab_host, self)
        tab.grid(row=0, column=0, sticky="nsew")
        self.tab_bar.add_tab(tab, tab.display_name, at_start=True,
                             pinned=True)
        return tab

    def _show_home(self) -> None:
        self.select_tab(self._ensure_home())

    def _find_tab(self, path: Path) -> Optional["BoardTab"]:
        key = _path_key(path)
        for tab in self.tab_bar.keys():
            if tab.path_key == key:
                return tab
        return None

    def select_tab(self, tab: "BoardTab") -> None:
        if tab is self.current_tab:
            return
        previous = self.current_tab
        self.current_tab = tab
        self.tab_bar.select_tab(tab)
        if previous is not None:
            previous.set_active(False)
            if self._tab_switch_mode == "forget":
                previous.grid_remove()
        if self._tab_switch_mode == "forget":
            tab.grid()
        tab.tkraise()
        tab.set_active(True)
        self.title(self._title_for(tab.board_path))
        tab._push_menu_state()
        # Focus may still sit in a widget of the tab just hidden (e.g. its
        # search box); that would also make `_is_typing` swallow shortcuts.
        try:
            if tab.canvas is not None:
                tab.canvas.focus_set()
        except tk.TclError:
            pass

    def _on_focus_in(self, event: tk.Event) -> None:
        """Keep keyboard focus out of tabs that are not shown."""
        current = self.current_tab
        if current is None:
            return
        path = str(event.widget)
        for other in self.tab_bar.keys():
            if other is current:
                continue
            prefix = str(other)
            if path == prefix or path.startswith(prefix + "."):
                self.after_idle(self._refocus_current)
                return

    def _refocus_current(self) -> None:
        tab = self.current_tab
        if tab is None or tab.canvas is None:
            return
        try:
            tab.canvas.focus_set()
        except tk.TclError:
            pass

    def _on_tab_bar_select(self, tab: "BoardTab") -> None:
        """The user clicked a tab (the strip already marked it current)."""
        self.select_tab(tab)

    def close_tab(self, tab: "BoardTab") -> None:
        """Close one board tab; closing the last board shows the always
        present Recent Files page. Closing the window quits."""
        if tab not in self.tab_bar.model:
            return
        if isinstance(tab, HomeTab):
            return                     # the Recent Files page stays
        if sum(1 for t in self.tab_bar.keys()
               if not isinstance(t, HomeTab)) <= 1:
            # Last board closed: go to Recent Files (never quit).
            self._show_home()
        was_current = tab is self.current_tab
        replacement = self.tab_bar.remove_tab(tab)
        if was_current:
            self.current_tab = None
            if replacement is not None:
                self.select_tab(replacement)
        tab.shutdown()
        gc.collect()      # a closed board can be hundreds of MB

    def _close_current(self) -> str:
        if self.current_tab is not None:
            self.close_tab(self.current_tab)
        return "break"

    def _cycle_tab(self, delta: int) -> str:
        key = self.tab_bar.step(delta)
        if key is not None:
            self.select_tab(key)
        return "break"

    # ----- shutdown ---------------------------------------------------------

    def _begin_shutdown(self) -> None:
        """Stop accepting files from other launches. Done first so a file
        opened while we exit starts a new viewer instead of vanishing into
        this one."""
        instance, self._single_instance = self._single_instance, None
        if self._poll_job is not None:
            try:
                self.after_cancel(self._poll_job)
            except tk.TclError:
                pass
            self._poll_job = None
        if instance is not None:
            instance.close()

    def _quit_app(self) -> None:
        self._begin_shutdown()
        self.quit()

    def _on_close_window(self) -> None:
        self._begin_shutdown()
        self.destroy()

    # ----- files opened from outside (Explorer double-click) ----------------

    def attach_single_instance(self, instance) -> None:
        """Start serving files that other launches forward to this window."""
        self._single_instance = instance
        self._poll_job = self.after(100, self._poll_single_instance)

    def _poll_single_instance(self) -> None:
        self._poll_job = None
        instance = self._single_instance
        if instance is None:
            return
        try:
            if not self._opening:
                paths = instance.poll()
                if paths is not None:
                    self._open_forwarded(paths)
        finally:
            if self._single_instance is not None:
                self._poll_job = self.after(150, self._poll_single_instance)

    def _open_forwarded(self, paths: List[str]) -> None:
        self._opening = True
        try:
            self._bring_to_front()
            for raw in paths:
                try:
                    self.open_board_path(Path(raw))
                except Exception:
                    # One bad file must not drop the rest of the batch.
                    traceback.print_exc()
        finally:
            self._opening = False

    def _bring_to_front(self) -> None:
        try:
            self.deiconify()          # restores a minimised window
            self.lift()
            self.attributes("-topmost", True)
            self.after(120, lambda: self.attributes("-topmost", False))
            self.focus_force()
        except tk.TclError:
            pass

    # ----- drag and drop ----------------------------------------------------

    def _enable_drag_and_drop(self) -> bool:
        """Activate tkinterdnd2 on the Tk root. Canvases register
        themselves afterwards via `register_drop_target`.

        Optional dependency: a colleague who hasn't run
        `pip install tkinterdnd2` still gets a working viewer, just
        without the drop affordance. The hint goes to stderr (visible
        on CLI launches) so it doesn't spam a popup."""
        try:
            from tkinterdnd2 import TkinterDnD
        except ImportError:
            import sys
            print(
                "[viewer] tkinterdnd2 not installed -- drag/drop disabled. "
                "Install with: pip install tkinterdnd2",
                file=sys.stderr,
            )
            return False
        try:
            # Activates the tkdnd Tcl extension on the existing Tk
            # interpreter. Pass the WIDGET (self), not self.tk — the
            # _require helper indexes off widget.tk internally.
            TkinterDnD._require(self)
        except Exception as exc:
            import sys
            print(
                f"[viewer] tkdnd activation failed -- drag/drop disabled "
                f"({exc.__class__.__name__}: {exc})",
                file=sys.stderr,
            )
            return False
        return True

    def register_drop_target(self, widget: tk.Misc) -> None:
        """Make `widget` accept dropped boardview files (no-op when
        drag-drop is unavailable)."""
        if not self._dnd_ready:
            return
        try:
            from tkinterdnd2 import DND_FILES
            widget.drop_target_register(DND_FILES)
            widget.dnd_bind("<<Drop>>", self._on_board_drop)
        except Exception as exc:
            import sys
            print(f"[viewer] drop target registration failed ({exc})",
                  file=sys.stderr)

    def _parse_drop_data(self, data: str) -> List[Path]:
        """Convert raw `event.data` (a Tcl-list-encoded string of paths)
        into Path objects. tkdnd brace-quotes paths with spaces; using
        tk.splitlist handles that correctly where naive `.split()`
        would corrupt them."""
        try:
            raw = self.tk.splitlist(data)
        except Exception:
            raw = data.split()
        return [Path(p) for p in raw]

    def _on_board_drop(self, event) -> None:
        """Drop handler for the board canvas. Every dropped file whose
        extension is a known boardview format opens in its own tab.
        Wrong-type drops show a friendly hint instead of silently failing."""
        paths = self._parse_drop_data(event.data)
        matches = [p for p in paths if p.suffix.lower() in self.BOARD_EXTS]
        if not matches:
            messagebox.showinfo(
                "Not a boardview",
                "Drop a boardview file here. Supported extensions:\n\n  "
                + "  ".join(self.BOARD_EXTS),
            )
            return
        for path in matches:
            self.open_board_path(path)

    @staticmethod
    def _title_for(path: Optional[Path]) -> str:
        stamp = f"  [build {BUILD}]" if BUILD != "dev" else ""
        if path:
            return f"Boardviewer — {path.name}{stamp}"
        return f"Boardviewer{stamp}"

    def _is_typing(self) -> bool:
        focus = self.focus_get()
        if not isinstance(focus, (tk.Entry, ttk.Entry, tk.Text)):
            return False
        # ttk.Combobox subclasses ttk.Entry, so the isinstance check above
        # matches it. In readonly state it doesn't accept typed text — it
        # only does prefix-match navigation. Single-char shortcuts (L, T,
        # M) MUST still fire when the layer dropdown has focus, otherwise
        # users get the "T does nothing after I clicked the dropdown"
        # symptom on multi-layer boards.
        if isinstance(focus, ttk.Combobox):
            try:
                if str(focus.cget("state")) == "readonly":
                    return False
            except tk.TclError:
                pass
        return True

    def _safe(self, action: Callable[[], None]) -> None:
        if self._is_typing():
            return
        action()

    def _build_menu(self) -> None:
        menubar = tk.Menu(self)
        file_menu = tk.Menu(menubar, tearoff=False)
        file_menu.add_command(label="Open boardview…",
                              command=self._menu_open_board, accelerator="Ctrl+O")
        self.recent_menu = tk.Menu(file_menu, tearoff=False)
        file_menu.add_cascade(label="Open recent", menu=self.recent_menu)
        file_menu.add_separator()
        file_menu.add_command(label="Close tab",
                              command=self._close_current, accelerator="Ctrl+W")
        file_menu.add_separator()
        file_menu.add_command(label="Quit", command=self._quit_app,
                              accelerator="Ctrl+Q")
        menubar.add_cascade(label="File", menu=file_menu)

        view_menu = tk.Menu(menubar, tearoff=False)
        view_menu.add_command(
            label="Reset view (Home)",
            command=lambda: self._on_tab(lambda t: t.canvas.reset_view()))
        view_menu.add_command(
            label="Cycle layer (L)",
            command=lambda: self._on_tab(BoardTab._toggle_layer))
        view_menu.add_command(
            label="Toggle traces (T)",
            command=lambda: self._on_tab(BoardTab._toggle_traces))
        view_menu.add_command(
            label="Toggle measure (M)",
            command=lambda: self._on_tab(BoardTab._toggle_measure))
        # "Always show pads": pin dots for every component on the viewed
        # layer, and any pad is a one-click component+pin pick. The
        # BooleanVar mirrors the current tab's canvas.show_all_pins (kept
        # in sync by `BoardTab._sync_pads_widgets`); the menu entry itself
        # drives the toggle.
        view_menu.add_checkbutton(label="Always show pads", accelerator="P",
                                  variable=self._pads_var,
                                  command=self._on_pads_menu_pick)
        view_menu.add_checkbutton(
            label="Tooltip on hover", accelerator="I",
            variable=self._tooltip_var,
            command=lambda: self._on_tab(
                lambda t: t._set_tooltip(bool(self._tooltip_var.get()))))
        view_menu.add_separator()
        # "Mirror view": flips the board left-right. The check shows what
        # is drawn now, so on BOTTOM (which mirrors automatically, as if
        # the board were turned over) it is ticked, and unticking it shows
        # the bottom side without the flip. Kept in sync by
        # `BoardTab._sync_mirror_widgets`, which `_sync_layer_widgets`
        # calls on every layer change.
        view_menu.add_checkbutton(
            label="Mirror view", accelerator="M",
            variable=self._mirror_var,
            command=lambda: self._on_tab(BoardTab._toggle_mirror))
        view_menu.add_command(
            label="Rotate 90°  CCW",
            command=lambda: self._on_tab(lambda t: t.canvas.rotate(1)))
        view_menu.add_command(
            label="Rotate 90°  CW", accelerator="R",
            command=lambda: self._on_tab(lambda t: t.canvas.rotate(-1)))
        menubar.add_cascade(label="View", menu=view_menu)

        settings_menu = tk.Menu(menubar, tearoff=False)
        self._graphics_var = tk.StringVar(value=_load_graphics_mode())
        gfx_menu = tk.Menu(settings_menu, tearoff=False)
        gfx_menu.add_radiobutton(
            label="OpenGL (fast, more memory)", value="opengl",
            variable=self._graphics_var, command=self._on_graphics_choice)
        gfx_menu.add_radiobutton(
            label="CPU (light, less memory)", value="cpu",
            variable=self._graphics_var, command=self._on_graphics_choice)
        settings_menu.add_cascade(label="Graphics", menu=gfx_menu)
        settings_menu.add_separator()
        settings_menu.add_command(label="Decryption keys…",
                                  command=self._open_key_manager)
        menubar.add_cascade(label="Settings", menu=settings_menu)

        help_menu = tk.Menu(menubar, tearoff=False)
        help_menu.add_command(label="Report an issue…",
                              command=self._report_issue)
        help_menu.add_separator()
        help_menu.add_command(label="About", command=self._show_about)
        menubar.add_cascade(label="Help", menu=help_menu)

        self.config(menu=menubar)

    def _on_pads_menu_pick(self) -> None:
        # The checkbutton has already flipped its BooleanVar; push that
        # state into the current tab's canvas (and the config file).
        on = bool(self._pads_var.get())
        self._on_tab(lambda t: t._set_show_all_pins(on))

    def _rebuild_recent_menu(self) -> None:
        self.recent_menu.delete(0, "end")
        recent = _get_recent()
        if not recent:
            self.recent_menu.add_command(label="(no recent files)", state="disabled")
            return
        for path_str in recent:
            label = Path(path_str).name
            self.recent_menu.add_command(
                label=label,
                command=lambda p=path_str: self.open_board_path(Path(p)),
            )
        self.recent_menu.add_separator()
        self.recent_menu.add_command(
            label="Clear recent",
            command=lambda: (_clear_recent_persisted(), self._rebuild_recent_menu()),
        )

    # ----- file open --------------------------------------------------------

    def _menu_open_board(self) -> None:
        path = filedialog.askopenfilename(
            title="Open boardview",
            filetypes=_BOARD_FILETYPES,
            initialdir=_last_dir() or ".",
        )
        if not path:
            return
        self.open_board_path(Path(path))

    def open_board_path(self, path: Path, key=None) -> Optional["BoardTab"]:
        """Open `path` in a new tab, or switch to its tab when it is
        already open. Returns the tab, or None when loading failed or was
        cancelled."""
        existing = self._find_tab(path)
        if existing is not None:
            self.select_tab(existing)
            return existing
        try:
            board = parse_board(path, key=key)
        except FZKeyError as exc:
            # ASUS (RC6) .fz with a missing or bad key - prompt and retry.
            board = self._load_with_key_prompt(path, fmt="fz",
                                               initial_error=exc)
            if board is None:
                return None
        except Exception as exc:
            messagebox.showerror("Could not load boardview",
                                 f"{path}\n\n{exc}")
            return None
        # XZZPCB loads even without a key, but only the cleartext sections.
        # Offer to supply one so the encrypted part/pin records come in too.
        if getattr(board, "key_required", False):
            better = self._load_with_key_prompt(path, fmt="xzz")
            if better is not None:
                board = better
        _remember_board_opened(path)
        try:
            tab = self.add_board_tab(board, path)
        except Exception as exc:
            traceback.print_exc()
            messagebox.showerror("Could not open boardview",
                                 f"{path}\n\n{exc}")
            return None
        surface_model_warnings(board, parent=self)
        self._rebuild_recent_menu()
        return tab

    def _load_with_key_prompt(self, path: Path, *, fmt: str,
                              initial_error=None):
        """Prompt for a decryption key and re-parse `path` with it. Returns a
        BoardModel on success, or None if the user cancels or gives up.
        `fmt` is "fz" (ASUS, 44 hex words) or "xzz" (16 hex digits)."""
        nl = chr(10)
        if fmt == "fz":
            title = "ASUS FZ key required"
            ask = (f"{path.name} is an RC6-encrypted ASUS .fz file and no key "
                   f"was found ({key_path('fz')} or the FZ_KEY env var)."
                   + nl + nl + "Paste the FZKey (44 x 32-bit hex words):")
        else:
            title = "XZZ key required"
            ask = (f"{path.name} is DES-encrypted and no valid key was found "
                   f"({key_path('xzz')} or the XZZPCB_KEY env var)."
                   + nl + nl + "Paste the XZZ key (16 hex digits):")
        prompt = (str(initial_error) + nl + nl + ask
                  if initial_error is not None else ask)
        for _ in range(3):
            entered = simpledialog.askstring(title, prompt, parent=self)
            if not entered or not entered.strip():
                return None
            entered = entered.strip()
            try:
                board = parse_board(path, key=entered)
            except FZKeyError as exc:
                prompt = f"That key did not work - {exc}" + nl + nl + ask
                continue
            except Exception as exc:
                messagebox.showerror("Could not load boardview",
                                     f"{path}{nl}{nl}{exc}", parent=self)
                return None
            if getattr(board, "key_required", False):
                # XZZ: the key parsed but failed its parity check.
                prompt = ("That key did not validate (parity check failed)."
                          + nl + nl + ask)
                continue
            self._maybe_save_key(fmt, entered)
            return board
        messagebox.showwarning(
            title,
            ("Giving up after several attempts - the board cannot open "
             "without a valid key.") if fmt == "fz" else
            ("Giving up after several attempts - opening without the "
             "encrypted records."),
            parent=self)
        return None

    def _maybe_save_key(self, fmt: str, entered: str) -> None:
        """Offer to persist a working key locally so the user is not asked
        again. Opt-in; declining keeps the key for this session only."""
        nl = chr(10)
        destination = key_path(fmt)
        if not messagebox.askyesno(
                "Remember this key?",
                f"The key worked. Save it to {destination} so you are not "
                f"asked again?" + nl + nl
                + "Official releases never contain keys. This is a plaintext local "
                + "file; remove data/private before sharing a portable app folder.",
                parent=self):
            return
        try:
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_text(entered + nl, encoding="utf-8")
            messagebox.showinfo("Key saved",
                                f"Saved to {destination.resolve()}",
                                parent=self)
        except OSError as exc:
            messagebox.showwarning(
                "Could not save key",
                f"{exc}" + nl + nl + "The key still works for this session.",
                parent=self)

    def _fit_window_to_toolbar(self) -> None:
        """Widen the initial window when the toolbar's requested width
        exceeds it (pack never wraps, so the last-packed buttons, Mirror
        first and then Rotate, would be squeezed or clipped). At 200 % DPI
        the toolbar needs ~1630 px against the 1500 px default (about
        1510 px before the Mirror button was added). Capped at the screen
        width; deliberately NOT a minsize, so small screens can still
        shrink the window."""
        tab = self.current_tab
        toolbar = getattr(tab, "toolbar", None)
        if toolbar is None:
            return
        self.update_idletasks()
        need = toolbar.winfo_reqwidth() + 2 * 4  # side margins
        try:
            cur_w, cur_h = (int(v) for v in
                            self.geometry().split("+")[0].split("x"))
        except ValueError:
            return
        if need <= cur_w:
            return
        new_w = min(need, max(cur_w, self.winfo_screenwidth() - 40))
        if new_w > cur_w:
            self.geometry(f"{new_w}x{cur_h}")

    # ----- about ------------------------------------------------------------

    def _current_board_format(self) -> Optional[str]:
        path = getattr(self, "board_path", None)
        if not path:
            return None
        return Path(path).suffix.lstrip(".").lower() or None

    def _report_issue(self) -> None:
        webbrowser.open(app_info.issue_url(self._current_board_format()))

    def _show_about(self) -> None:
        existing = getattr(self, "_about", None)
        if existing is not None and existing.winfo_exists():
            existing.lift()
            existing.focus_set()
            return
        self._about = AboutDialog(self,
                                  board_format=self._current_board_format())

    def _open_key_manager(self) -> None:
        # Reuse a single instance so repeated menu clicks just refocus it.
        existing = getattr(self, "_key_manager", None)
        if existing is not None and existing.winfo_exists():
            existing.lift()
            existing.focus_set()
            return
        self._key_manager = KeyManagerDialog(self)


# Decryption-key slots shown in the key manager: (format, title, hint).


# Decryption-key slots shown in the key manager: (format, title, hint).
_KEY_MANAGER_SLOTS = (
    ("fz", "ASUS  ·  .fz  (RC6)",
     "Paste the FZKey — 44 × 32-bit hex words. Fully verified here."),
    ("xzz", "XZZ  ·  .pcb  (DES)",
     "Paste the XZZ key (hex). Confirmed only by opening a board."),
)

_STATUS_COLORS = {
    "good": "#1a7f37",
    "warn": "#9a6700",
    "bad": "#b42318",
    "neutral": "#555555",
}


class AboutDialog(tk.Toplevel):
    """Help → About: version, copyright, LGPL notice, and links to the
    repository and GitHub's new-issue page (pre-filled with version / OS /
    board format). Desktop counterpart of the mobile renderer's About
    overlay; strings come from :mod:`app_info`."""

    LINK_COLOR = "#1a6fd1"

    def __init__(self, master: tk.Misc, board_format: Optional[str] = None
                 ) -> None:
        super().__init__(master)
        self.title(f"About {app_info.APP_NAME}")
        self.transient(master)
        self.resizable(False, False)
        self._board_format = board_format
        self._build()
        self.protocol("WM_DELETE_WINDOW", self.destroy)
        self.bind("<Escape>", lambda _e: self.destroy())
        self.update_idletasks()
        self.grab_set()

    def _link(self, parent: tk.Misc, text: str,
              url_fn: Callable[[], str]) -> ttk.Label:
        lbl = ttk.Label(parent, text=text, foreground=self.LINK_COLOR,
                        cursor="hand2", font=("TkDefaultFont", 10, "underline"))
        lbl.bind("<Button-1>", lambda _e: webbrowser.open(url_fn()))
        return lbl

    def _build(self) -> None:
        outer = ttk.Frame(self, padding=16)
        outer.pack(fill="both", expand=True)

        ttk.Label(outer, text=app_info.APP_NAME,
                  font=("TkDefaultFont", 14, "bold")).pack(anchor="w")
        version = ttk.Entry(outer, width=48)
        version.insert(0, f"Version {app_info.build_description()}")
        version.configure(state="readonly")   # selectable for bug reports
        version.pack(anchor="w", pady=(2, 8))

        ttk.Label(
            outer, wraplength=460, justify="left",
            text=("PCB boardview viewer: parts, pins, nets and traces for "
                  "TVW, FZ, XZZPCB, GENCAD, BRD and eM-Test ASC boards."),
        ).pack(anchor="w")

        links = ttk.Frame(outer)
        links.pack(anchor="w", pady=(10, 10))
        self._link(links, "Report an issue on GitHub",
                   lambda: app_info.issue_url(self._board_format)
                   ).pack(anchor="w")
        self._link(links, "Source code on GitHub",
                   lambda: app_info.REPO_URL).pack(anchor="w", pady=(4, 0))

        ttk.Separator(outer).pack(fill="x", pady=(0, 8))
        ttk.Label(outer, text=f"{app_info.COPYRIGHT}. Licensed under the "
                              f"{app_info.LICENSE_NAME}.",
                  wraplength=460, justify="left").pack(anchor="w")
        ttk.Label(outer, text=app_info.LICENSE_NOTICE, wraplength=460,
                  justify="left", foreground="#777777").pack(
                      anchor="w", pady=(6, 4))
        self._link(outer, "GNU LGPL v3.0 text",
                   lambda: app_info.LICENSE_URL).pack(anchor="w")

        buttons = ttk.Frame(outer)
        buttons.pack(fill="x", pady=(12, 0))
        ttk.Button(buttons, text="Close", command=self.destroy).pack(
            side="right")


class KeyManagerDialog(tk.Toplevel):
    """Standalone decryption-key manager (Settings → Decryption keys…).

    Desktop counterpart of the Android key screen: provision the ASUS ``.fz``
    (RC6) and XZZ ``.pcb`` (DES) keys up front — paste or load from a file,
    validate offline, save, or clear — without needing to open a board first.
    Keys persist to the same plaintext files the open flow reads (each slot
    shows its exact on-disk path), and validation is shared with the Android
    bridge via :mod:`key_store`.
    """

    def __init__(self, master: tk.Misc) -> None:
        super().__init__(master)
        self.title("Decryption keys")
        self.transient(master)
        self.resizable(False, False)
        self._texts: Dict[str, tk.Text] = {}
        self._statuses: Dict[str, ttk.Label] = {}
        self._build()
        self._refresh_all()
        self.protocol("WM_DELETE_WINDOW", self.destroy)
        self.update_idletasks()
        self.grab_set()

    # ----- construction ----------------------------------------------------

    def _build(self) -> None:
        outer = ttk.Frame(self, padding=12)
        outer.pack(fill="both", expand=True)

        ttk.Label(
            outer, wraplength=540, justify="left",
            text=("Decryption keys are stored only on this computer and "
                  "supplied automatically when you open an encrypted board."),
        ).pack(anchor="w")
        ttk.Label(
            outer, wraplength=540, justify="left", foreground="#777777",
            text=("Official releases never contain keys. Each key is a "
                  "plaintext file; remove the private folder before sharing a "
                  "portable app folder."),
        ).pack(anchor="w", pady=(2, 10))

        for fmt, title, hint in _KEY_MANAGER_SLOTS:
            self._build_slot(outer, fmt, title, hint)

        buttons = ttk.Frame(outer)
        buttons.pack(fill="x", pady=(2, 0))
        ttk.Button(buttons, text="Close", command=self.destroy).pack(side="right")

    def _build_slot(self, parent: tk.Misc, fmt: str, title: str,
                    hint: str) -> None:
        frame = ttk.LabelFrame(parent, text=title, padding=10)
        frame.pack(fill="x", pady=(0, 10))

        ttk.Label(frame, text=hint, wraplength=520,
                  justify="left").pack(anchor="w")
        ttk.Label(frame, text=f"Stored at:  {key_path(fmt)}", wraplength=520,
                  justify="left", foreground="#777777").pack(anchor="w",
                                                             pady=(1, 6))

        text = tk.Text(frame, height=3, width=68, wrap="word",
                       font="TkFixedFont")
        text.pack(fill="x")
        self._texts[fmt] = text

        status = ttk.Label(frame, text="", wraplength=520, justify="left")
        status.pack(anchor="w", pady=(6, 6))
        self._statuses[fmt] = status

        row = ttk.Frame(frame)
        row.pack(fill="x")
        ttk.Button(row, text="Load file…",
                   command=lambda: self._load_file(fmt)).pack(side="left")
        ttk.Button(row, text="Validate",
                   command=lambda: self._validate(fmt)).pack(side="left",
                                                             padx=(6, 0))
        ttk.Button(row, text="Save",
                   command=lambda: self._save(fmt)).pack(side="left",
                                                         padx=(6, 0))
        ttk.Button(row, text="Clear",
                   command=lambda: self._clear(fmt)).pack(side="left",
                                                          padx=(6, 0))

    # ----- helpers ---------------------------------------------------------

    def _get(self, fmt: str) -> str:
        return self._texts[fmt].get("1.0", "end").strip()

    def _set(self, fmt: str, value: str) -> None:
        widget = self._texts[fmt]
        widget.delete("1.0", "end")
        if value:
            widget.insert("1.0", value)

    def _set_status(self, fmt: str, message: str, kind: str) -> None:
        self._statuses[fmt].configure(text=message,
                                      foreground=_STATUS_COLORS[kind])

    def _refresh_all(self) -> None:
        for fmt, _title, _hint in _KEY_MANAGER_SLOTS:
            saved = key_store.read_key(fmt)
            if saved:
                self._set(fmt, saved)
                self._set_status(fmt, "Saved on this computer.", "good")
            else:
                self._set_status(fmt, "Not set.", "neutral")

    # ----- actions ---------------------------------------------------------

    def _load_file(self, fmt: str) -> None:
        path = filedialog.askopenfilename(
            parent=self, title="Choose a key file",
            filetypes=[("Text / key files", "*.txt *.key"),
                       ("All files", "*.*")])
        if not path:
            return
        try:
            text = Path(path).read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            messagebox.showwarning("Could not read file", str(exc), parent=self)
            return
        self._set(fmt, text.strip())
        self._validate(fmt)

    def _validate(self, fmt: str) -> str:
        text = self._get(fmt)
        if not text:
            self._set_status(fmt, "Not set.", "neutral")
            return "empty"
        status, message = key_store.validate_key_text(fmt, text)
        kind = {"valid": "good", "unverified": "warn"}.get(status, "bad")
        self._set_status(fmt, message, kind)
        return status

    def _save(self, fmt: str) -> None:
        text = self._get(fmt)
        if not text:
            messagebox.showinfo("Nothing to save",
                                "Paste or load a key first.", parent=self)
            return
        status = self._validate(fmt)
        if not key_store.is_savable(status):
            messagebox.showwarning(
                "Not saved",
                "The key is not well-formed, so it was not saved.",
                parent=self)
            return
        try:
            dest = key_store.write_key(fmt, text)
        except OSError as exc:
            messagebox.showwarning("Could not save key", str(exc), parent=self)
            return
        self._set_status(fmt, f"Saved to {dest}.", "good")

    def _clear(self, fmt: str) -> None:
        had = key_store.clear_key(fmt)
        self._set(fmt, "")
        self._set_status(fmt, "Cleared." if had else "Not set.", "neutral")


# ----- Startup launcher ---------------------------------------------------

_LAUNCHER_TITLE = "Thermetery Boardviewer"


def _launcher_rows(recent: List[str]) -> List[Tuple[Path, bool]]:
    """(path, exists) for each recent entry, in recent order. Pure helper
    so the launcher's row model is testable without a display."""
    rows: List[Tuple[Path, bool]] = []
    for item in recent:
        p = Path(item)
        try:
            exists = p.is_file()
        except OSError:
            exists = False
        rows.append((p, exists))
    return rows


class StartupLauncher:
    """Small window shown at startup when no board path was given and
    the recent list is non-empty: a "Recent boards" list (file name +
    folder column, missing files greyed out), Open selected / Browse… /
    Quit. Double-click or Enter opens the highlighted entry; Escape or
    the window close button quits. Built straight on a `tk.Tk` root the
    caller owns and destroys before `ViewerApp` (a second `tk.Tk`) is
    created."""

    def __init__(self, root: tk.Tk, recent: List[str]):
        self.root = root
        self.result: Optional[Path] = None
        self._rows = _launcher_rows(recent)
        root.title(_LAUNCHER_TITLE)
        root.minsize(560, 320)
        root.protocol("WM_DELETE_WINDOW", self._quit)
        self._build()
        self._center()

    def _build(self) -> None:
        outer = ttk.Frame(self.root, padding=12)
        outer.pack(fill="both", expand=True)
        ttk.Label(outer, text=_LAUNCHER_TITLE,
                  font=("Segoe UI", 13, "bold")).pack(anchor="w")
        ttk.Label(outer, foreground="#666666",
                  text="Recent boards — double-click or press Enter to open, "
                       "Browse… for another file.").pack(anchor="w",
                                                         pady=(0, 8))
        tree_frame = ttk.Frame(outer)
        tree_frame.pack(fill="both", expand=True)
        self.tree = ttk.Treeview(tree_frame, columns=("folder",),
                                 show="tree headings", selectmode="browse",
                                 height=10)
        self.tree.heading("#0", text="File")
        self.tree.heading("folder", text="Folder")
        self.tree.column("#0", width=320, stretch=False, anchor="w")
        self.tree.column("folder", width=380, stretch=True, anchor="w")
        self.tree.tag_configure("missing", foreground="#9a9a9a")
        sb = ttk.Scrollbar(tree_frame, orient="vertical",
                           command=self.tree.yview)
        self.tree.config(yscrollcommand=sb.set)
        sb.pack(side="right", fill="y")
        self.tree.pack(side="left", fill="both", expand=True)
        first_ok: Optional[str] = None
        for i, (path, exists) in enumerate(self._rows):
            iid = str(i)
            self.tree.insert(
                "", "end", iid=iid,
                text=path.name if exists else f"{path.name}  (missing)",
                values=(str(path.parent),),
                tags=() if exists else ("missing",),
            )
            if exists and first_ok is None:
                first_ok = iid
        if first_ok is not None:
            self.tree.selection_set(first_ok)
            self.tree.focus(first_ok)
        # Double-click opens only when it lands on a row: a double-click
        # on a heading (resizing a column) or on the blank area below
        # the rows must not launch the preselected board.
        self.tree.bind("<Double-1>", self._on_tree_double_click)
        # Enter opens the selection from the list; on a focused button
        # it activates THAT button (ttk buttons only react to Space by
        # default, so Tab-to-Quit + Enter would otherwise open a board).
        self.root.bind("<Return>", self._on_return)
        self.root.bind("<Escape>", lambda e: self._quit())

        buttons = ttk.Frame(outer)
        buttons.pack(fill="x", pady=(10, 0))
        self.quit_btn = ttk.Button(buttons, text="Quit", command=self._quit)
        self.quit_btn.pack(side="right")
        self.browse_btn = ttk.Button(buttons, text="Browse…",
                                     command=self._browse)
        self.browse_btn.pack(side="right", padx=(0, 6))
        self.open_btn = ttk.Button(buttons, text="Open selected",
                                   command=self._open_selected)
        self.open_btn.pack(side="right", padx=(0, 6))
        self.tree.focus_set()

    def _on_return(self, event=None) -> None:
        focus = self.root.focus_get()
        if isinstance(focus, ttk.Button):
            focus.invoke()
            return
        self._open_selected()

    def _on_tree_double_click(self, event) -> None:
        if self.tree.identify_region(event.x, event.y) not in ("tree", "cell"):
            return
        iid = self.tree.identify_row(event.y)
        if not iid:
            return
        self.tree.selection_set(iid)
        self._open_selected()

    def _center(self) -> None:
        self.root.update_idletasks()
        w = max(self.root.winfo_reqwidth(), 560)
        h = max(self.root.winfo_reqheight(), 320)
        x = max(0, (self.root.winfo_screenwidth() - w) // 2)
        y = max(0, (self.root.winfo_screenheight() - h) // 3)
        self.root.geometry(f"{w}x{h}+{x}+{y}")

    def selected_row(self) -> Optional[Tuple[Path, bool]]:
        sel = self.tree.selection()
        if not sel:
            return None
        try:
            return self._rows[int(sel[0])]
        except (ValueError, IndexError):
            return None

    def _open_selected(self) -> None:
        row = self.selected_row()
        if row is None:
            return
        path, exists = row
        if not exists:
            messagebox.showwarning(
                "File not found",
                f"{path}\n\nThis recent entry no longer exists. Pick "
                "another board or use Browse….", parent=self.root)
            return
        self._finish(path)

    def _browse(self) -> None:
        picked = filedialog.askopenfilename(
            parent=self.root, title="Open boardview",
            filetypes=_BOARD_FILETYPES, initialdir=_last_dir() or ".",
        )
        if picked:
            self._finish(Path(picked))

    def _finish(self, path: Path) -> None:
        self.result = path
        self.root.quit()

    def _quit(self) -> None:
        self.result = None
        self.root.quit()

    def run(self) -> Optional[Path]:
        self.root.deiconify()
        self.root.lift()
        self.root.focus_force()
        # Keyboard focus on the list once the window is mapped, so
        # Up/Down walk the entries and Enter opens straight away.
        self.root.after_idle(self.tree.focus_set)
        self.root.mainloop()
        return self.result


def _pick_startup_board() -> Optional[Path]:
    """Startup board picker for `main()` when no path was given.

    Shows the recent-boards launcher when the config has a recent list;
    otherwise falls straight through to the file dialog as before. The
    temporary `tk.Tk` root is destroyed before returning so `ViewerApp`
    (itself a `tk.Tk`) starts on a clean interpreter."""
    recent = _get_recent()
    root = tk.Tk()
    root.withdraw()
    try:
        if not recent:
            picked = filedialog.askopenfilename(
                title="Open boardview",
                filetypes=_BOARD_FILETYPES,
                initialdir=_last_dir() or ".",
            )
            return Path(picked) if picked else None
        return StartupLauncher(root, recent).run()
    finally:
        root.destroy()


class _StartupKeyPrompt(tk.Tk):
    """Temporary dialog owner before the viewer window exists."""

    _load_with_key_prompt = ViewerApp._load_with_key_prompt
    _maybe_save_key = ViewerApp._maybe_save_key


def _prompt_for_startup_key(path: Path, *, fmt: str, initial_error=None):
    root = _StartupKeyPrompt()
    root.withdraw()
    try:
        return root._load_with_key_prompt(path, fmt=fmt,
                                          initial_error=initial_error)
    finally:
        root.destroy()


def _load_startup_board(path: Path, key=None, *, smoke_test=False):
    try:
        board = parse_board(path, key=key)
    except FZKeyError as exc:
        if smoke_test:
            raise
        return _prompt_for_startup_key(path, fmt="fz", initial_error=exc)
    if not smoke_test and getattr(board, "key_required", False):
        better = _prompt_for_startup_key(path, fmt="xzz")
        if better is not None:
            board = better
    return board


def _pending_forwarded(instance) -> List[Path]:
    """Files other launches forwarded to this (still starting) viewer."""
    if instance is None:
        return []
    return [Path(p) for p in (instance.poll() or [])]


def main() -> None:
    # Print a one-time perf warning if any of the native DLLs are missing.
    # Cheap (a couple of LoadLibrary attempts) and visible *before* the
    # user opens a board, so they can decide whether to wait or rebuild.
    check_native_dlls("viewer")

    ap = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    ap.add_argument("boards", nargs="*", metavar="board",
                    help="Path(s) to boardview file(s) "
                         "(.cad/.brd/.brd2/.bv/.bdv/.tvw/.fz/.pcb/.asc); each one opens "
                         "in its own tab. If omitted you'll be prompted.")
    ap.add_argument("--smoke-test", action="store_true",
                    help="Initialize and exit (no mainloop)")
    ap.add_argument("--key", default=None,
                    help="Decryption key for an encrypted board when the "
                         "local key file is missing: ASUS .fz wants 44 hex "
                         "words, XZZ .pcb wants 16 hex digits. Also settable "
                         "via the FZ_KEY / XZZPCB_KEY environment variables.")
    args = ap.parse_args()

    board_paths: List[Path] = [Path(p) for p in args.boards]

    # One viewer window per user (Windows). If a viewer is already running,
    # hand it these files (or just ask it to come to the front) and exit;
    # it opens each file in a new tab. Otherwise this process becomes the
    # viewer and listens for later launches. Skipped for --smoke-test.
    instance = None
    if not args.smoke_test and single_instance.enabled():
        instance = single_instance.SingleInstance.for_current_user()
        forwarded = [os.path.abspath(str(p)) for p in board_paths]
        if not instance.claim(forwarded):
            return
        if not instance.active:
            instance = None     # pipe unusable: run as a normal window

    if not board_paths:
        if args.smoke_test:
            ap.error("--smoke-test requires a board path")
        # Recent-boards launcher (falls back to the file dialog when
        # the recent list is empty). Destroys its own tk root first.
        picked = _pick_startup_board()
        if picked is None:
            # The launcher was cancelled; files other launches forwarded
            # meanwhile were already acknowledged, so open those instead
            # of dropping them.
            pending = _pending_forwarded(instance)
            if not pending:
                if instance is not None:
                    instance.close()
                return
            board_paths = pending
        else:
            _remember_dir(picked)
            board_paths = [picked]
    board_path = board_paths[0]

    try:
        board = _load_startup_board(board_path, key=args.key,
                                    smoke_test=args.smoke_test)
    except FZKeyError as exc:
        import sys
        print(f"[viewer] {exc}", file=sys.stderr)
        print("[viewer] Supply it with --key, set FZ_KEY in the environment, "
              "or open the file from the GUI to be prompted.", file=sys.stderr)
        sys.exit(2)

    if board is None:  # The user cancelled the key dialog.
        pending = _pending_forwarded(instance)
        if pending:
            board_paths = pending
            board_path = board_paths[0]
            board = _load_startup_board(board_path, key=args.key)
        if board is None:
            if instance is not None:
                instance.close()
            return
    app = ViewerApp(board, board_path=board_path)
    if args.smoke_test:
        app.update_idletasks()
        app.update()
        n_top = sum(1 for c in board.components.values() if c.layer == "TOP")
        n_bot = sum(1 for c in board.components.values() if c.layer == "BOTTOM")
        print("Viewer initialized OK")
        print(f"  board:        {board_path}")
        print(f"  components:   {len(board.components)} ({n_top} TOP / {n_bot} BOTTOM)")
        print(f"  nets:         {len(board.signals)}")
        print(f"  pin->net:     {len(app.current_tab._pin_to_net)} entries")
        print(f"  initial view: {app.canvas.view_layer}")
        print(f"  tabs:         {len(app.tab_bar.keys())}")
        warnings = getattr(board, "warnings", None) or []
        if warnings:
            print(f"  parser warnings: {len(warnings)}")
            for w in warnings:
                print(f"    - {w}")
        app.destroy()
        return
    # Boards beyond the first (several files on the command line) open as
    # further tabs once the window is up.
    for extra in board_paths[1:]:
        app.after_idle(lambda p=extra: app.open_board_path(p, key=args.key))
    if instance is not None:
        app.attach_single_instance(instance)
    # Defer the warning dialog to after_idle so it appears once the
    # main window has rendered — popping it before mainloop() makes
    # it appear on top of an empty window, which looks broken.
    app.after_idle(lambda: surface_model_warnings(board, parent=app))
    try:
        app.mainloop()
    finally:
        if instance is not None:
            instance.close()


if __name__ == "__main__":
    main()
