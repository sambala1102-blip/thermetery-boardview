# SPDX-License-Identifier: LGPL-3.0-or-later
# Copyright (C) 2026 Thermetery Technology LLC

"""
Document-style tab strip for the viewer (PDF-reader look).

Two layers, so the behaviour is testable without a display:

  * `TabModel` and the `layout_tabs` / `ellipsize` / `ensure_visible`
    helpers are pure Python: the ordered list of tabs, which one is
    current, and the geometry maths.
  * `TabBar` is a thin `tk.Canvas` that draws the model and turns mouse
    input into the `on_select` / `on_close` callbacks.

The bar does not know what a tab *is*: keys are opaque hashables (the
viewer passes its `BoardTab` frames). The owner is the controller: a click
on a tab only reports it through `on_select`, and the owner decides what
to show. Closing works the same way: `on_close(key)` is a request, and the
owner calls `remove_tab(key)` when it really closes the tab.
"""

import tkinter as tk
from tkinter import font as tkfont
from typing import Any, Callable, Hashable, List, Optional, Sequence, Tuple


# ----- pure model / geometry ---------------------------------------------

class TabModel:
    """Ordered tabs plus the current selection. Keys are opaque and unique;
    the title is display text only."""

    def __init__(self) -> None:
        self._keys: List[Hashable] = []
        self._titles: dict = {}
        self._current: Optional[Hashable] = None

    # -- queries
    def __len__(self) -> int:
        return len(self._keys)

    def __contains__(self, key: Hashable) -> bool:
        return key in self._titles

    @property
    def keys(self) -> List[Hashable]:
        return list(self._keys)

    @property
    def current(self) -> Optional[Hashable]:
        return self._current

    def index(self, key: Hashable) -> int:
        return self._keys.index(key)

    def title(self, key: Hashable) -> str:
        return self._titles[key]

    # -- mutation
    def add(self, key: Hashable, title: str, *, after_current: bool = True,
            at_start: bool = False) -> int:
        """Insert `key` (to the right of the current tab when asked and
        possible, else at the end). Does not change the selection."""
        if key in self._titles:
            raise ValueError("duplicate tab key")
        if at_start:
            pos = 0
        elif after_current and self._current is not None:
            pos = self._keys.index(self._current) + 1
        else:
            pos = len(self._keys)
        self._keys.insert(pos, key)
        self._titles[key] = title
        return pos

    def set_title(self, key: Hashable, title: str) -> None:
        if key not in self._titles:
            raise KeyError(key)
        self._titles[key] = title

    def select(self, key: Hashable) -> None:
        if key not in self._titles:
            raise KeyError(key)
        self._current = key

    def remove(self, key: Hashable) -> Optional[Hashable]:
        """Remove `key` and return the key that is current afterwards (None
        when the model is now empty). Removing the current tab selects its
        right neighbour, or its left one when it was last; removing any
        other tab leaves the selection alone."""
        pos = self._keys.index(key)
        del self._keys[pos]
        del self._titles[key]
        if key == self._current:
            if not self._keys:
                self._current = None
            else:
                self._current = self._keys[min(pos, len(self._keys) - 1)]
        return self._current

    def step(self, delta: int) -> Optional[Hashable]:
        """Key `delta` places from the current tab, wrapping around."""
        if not self._keys:
            return None
        if self._current is None:
            return self._keys[0]
        pos = self._keys.index(self._current)
        return self._keys[(pos + delta) % len(self._keys)]


def layout_tabs(count: int, avail: int, min_w: int, max_w: int) -> int:
    """Width of every tab: share the room equally, but never wider than
    `max_w` nor narrower than `min_w` (beyond that the strip scrolls)."""
    if count <= 0:
        return max_w
    return max(min_w, min(max_w, avail // count))


def ensure_visible(offset: int, index: int, tab_w: int, avail: int,
                   count: int) -> int:
    """Scroll offset (in px) that keeps tab `index` fully inside a strip
    `avail` px wide, also clamped to the scrollable range."""
    total = tab_w * count
    max_off = max(0, total - avail)
    left = index * tab_w
    right = left + tab_w
    if left < offset:
        offset = left
    elif right > offset + avail:
        offset = right - avail
    return max(0, min(offset, max_off))


def ellipsize(text: str, max_px: int, measure: Callable[[str], int]) -> str:
    """Shorten `text` with a trailing ellipsis so that `measure(result)` is
    at most `max_px` (binary search over the kept prefix)."""
    if max_px <= 0:
        return ""
    if measure(text) <= max_px:
        return text
    ell = "…"
    if measure(ell) > max_px:
        return ""
    lo, hi = 0, len(text)
    while lo < hi:
        mid = (lo + hi + 1) // 2
        if measure(text[:mid].rstrip() + ell) <= max_px:
            lo = mid
        else:
            hi = mid - 1
    return text[:lo].rstrip() + ell


# ----- widget --------------------------------------------------------------

class TabBar(tk.Canvas):
    """Tab strip drawn on a canvas: file name + close button per tab, the
    current tab drawn raised. Left click selects, the cross (or a middle
    click) asks to close, the wheel scrolls when the tabs overflow."""

    HEIGHT = 30
    MIN_TAB_W = 90
    MAX_TAB_W = 220
    CLOSE_W = 22          # width of the close-button hit area
    PAD_X = 10

    BAR_BG = "#d6d9de"
    TAB_BG = "#e6e8ec"
    TAB_HOVER_BG = "#f0f1f4"
    TAB_SEL_BG = "#ffffff"
    ACCENT = "#d9a400"
    BORDER = "#b4b8bf"
    TEXT = "#202124"
    TEXT_DIM = "#4a4d52"
    CLOSE_FG = "#5f6368"
    CLOSE_HOVER_BG = "#cfd2d8"
    CLOSE_HOVER_FG = "#b42318"

    def __init__(self, master: tk.Misc,
                 on_select: Callable[[Any], None],
                 on_close: Callable[[Any], None]) -> None:
        super().__init__(master, height=self.HEIGHT, highlightthickness=0,
                         bd=0, bg=self.BAR_BG)
        self.model = TabModel()
        self._on_select = on_select
        self._on_close = on_close
        self._pinned: set = set()
        self._offset = 0
        self._hover: Optional[Tuple[int, bool]] = None   # (index, on_close)
        self._press: Optional[Tuple[int, bool]] = None
        self._draw_pending = False
        self._reveal = False       # scroll the current tab into view on draw
        self._destroyed = False
        self._font = tkfont.nametofont("TkDefaultFont")

        self.bind("<Configure>", lambda e: self._schedule_draw())
        self.bind("<ButtonPress-1>", self._on_press)
        self.bind("<ButtonRelease-1>", self._on_release)
        self.bind("<ButtonRelease-2>", self._on_middle_release)
        self.bind("<Motion>", self._on_motion)
        self.bind("<Leave>", self._on_leave)
        self.bind("<MouseWheel>", self._on_wheel)
        self.bind("<Destroy>", self._on_destroy)

    # ---- public API (the owner drives these) ----

    def keys(self) -> List[Any]:
        return self.model.keys

    @property
    def current(self) -> Optional[Any]:
        return self.model.current

    def add_tab(self, key: Any, title: str, *, after_current: bool = True,
                at_start: bool = False, pinned: bool = False) -> None:
        """`pinned` tabs show no close button and ignore close requests."""
        self.model.add(key, title, after_current=after_current,
                       at_start=at_start)
        if pinned:
            self._pinned.add(key)
        self._schedule_draw()

    def select_tab(self, key: Any) -> None:
        """Make `key` current and scroll it into view. Does NOT call
        `on_select` (that is only for user clicks)."""
        self.model.select(key)
        self._reveal = True
        self._schedule_draw()

    def remove_tab(self, key: Any) -> Optional[Any]:
        """Drop the tab and return the key that should now be shown (the
        model's neighbour rule), or None when no tabs are left. The bar
        marks that key current; the owner must show it."""
        new_current = self.model.remove(key)
        self._hover = None
        self._press = None
        if new_current is None:
            self._offset = 0
        self._reveal = True
        self._schedule_draw()
        return new_current

    def set_title(self, key: Any, title: str) -> None:
        self.model.set_title(key, title)
        self._schedule_draw()

    def step(self, delta: int) -> Optional[Any]:
        """Key `delta` tabs away from the current one (wraps); the owner
        selects it."""
        return self.model.step(delta)

    # ---- geometry ----

    def _avail(self) -> int:
        return max(1, self.winfo_width())

    def _tab_w(self) -> int:
        return layout_tabs(len(self.model), self._avail(),
                           self.MIN_TAB_W, self.MAX_TAB_W)

    def _clamp_offset(self) -> None:
        total = self._tab_w() * len(self.model)
        self._offset = max(0, min(self._offset, max(0, total - self._avail())))

    def _scroll_to(self, key: Any) -> None:
        self._offset = ensure_visible(self._offset, self.model.index(key),
                                      self._tab_w(), self._avail(),
                                      len(self.model))

    def _hit(self, x: int, y: int) -> Optional[Tuple[int, bool]]:
        """(tab index, over its close button) at the point, or None."""
        n = len(self.model)
        if n == 0 or y < 0 or y >= self.HEIGHT:
            return None
        tab_w = self._tab_w()
        idx = (x + self._offset) // tab_w
        if idx < 0 or idx >= n:
            return None
        right = (idx + 1) * tab_w - self._offset
        if self.model.keys[idx] in self._pinned:
            return idx, False
        return idx, x >= right - self.CLOSE_W - 4

    # ---- events ----

    def _on_press(self, event: tk.Event) -> None:
        hit = self._hit(event.x, event.y)
        self._press = hit
        if hit is None:
            return
        idx, on_close = hit
        key = self.model.keys[idx]
        if not on_close and key != self.model.current:
            self.model.select(key)
            self._schedule_draw()
            self._on_select(key)

    def _on_release(self, event: tk.Event) -> None:
        press, self._press = self._press, None
        hit = self._hit(event.x, event.y)
        # A close only counts when press and release are on the same
        # cross, so dragging off the button cancels it.
        if (press is not None and hit is not None and press == hit
                and hit[1]):
            self._on_close(self.model.keys[hit[0]])

    def _on_middle_release(self, event: tk.Event) -> None:
        hit = self._hit(event.x, event.y)
        if hit is not None and self.model.keys[hit[0]] not in self._pinned:
            self._on_close(self.model.keys[hit[0]])

    def _on_motion(self, event: tk.Event) -> None:
        hit = self._hit(event.x, event.y)
        if hit != self._hover:
            self._hover = hit
            self._schedule_draw()

    def _on_leave(self, _event: tk.Event) -> None:
        if self._hover is not None:
            self._hover = None
            self._schedule_draw()

    def _on_wheel(self, event: tk.Event) -> None:
        total = self._tab_w() * len(self.model)
        if total <= self._avail():
            return
        self._offset -= int(event.delta / 120 * (self._tab_w() // 2))
        self._clamp_offset()
        self._schedule_draw()

    def _on_destroy(self, event: tk.Event) -> None:
        if event.widget is self:
            self._destroyed = True

    # ---- drawing ----

    def _schedule_draw(self) -> None:
        if self._draw_pending or self._destroyed:
            return
        self._draw_pending = True
        self.after_idle(self._draw)

    def _draw(self) -> None:
        self._draw_pending = False
        if self._destroyed:
            return
        self.delete("all")
        w = self._avail()
        h = self.HEIGHT
        self._clamp_offset()
        # Reveal the current tab once the strip has a real width (before
        # it is mapped winfo_width() is 1 and the maths would be bogus).
        if (self._reveal and w > 1 and self.model.current is not None):
            self._scroll_to(self.model.current)
            self._reveal = False
        tab_w = self._tab_w()
        # Baseline under the strip; the current tab is drawn over it.
        self.create_line(0, h - 1, w, h - 1, fill=self.BORDER)
        for idx, key in enumerate(self.model.keys):
            x0 = idx * tab_w - self._offset
            x1 = x0 + tab_w
            if x1 < 0 or x0 > w:
                continue
            selected = key == self.model.current
            hovered = self._hover is not None and self._hover[0] == idx
            if selected:
                bg = self.TAB_SEL_BG
            elif hovered:
                bg = self.TAB_HOVER_BG
            else:
                bg = self.TAB_BG
            top = 2 if selected else 4
            self.create_rectangle(x0, top, x1, h, fill=bg,
                                  outline=self.BORDER)
            if selected:
                # Cover the baseline so the tab opens into the content
                # below, and mark it with the accent line on top.
                self.create_line(x0 + 1, h - 1, x1, h - 1, fill=bg)
                self.create_line(x0 + 1, top + 1, x1, top + 1,
                                 fill=self.ACCENT, width=2)
            pinned = key in self._pinned
            avail_text = tab_w - self.PAD_X - (
                0 if pinned else self.CLOSE_W) - 6
            label = ellipsize(self.model.title(key), avail_text,
                              self._font.measure)
            self.create_text(x0 + self.PAD_X, (h + top) // 2 + 1,
                             text=label, anchor="w", font=self._font,
                             fill=self.TEXT if selected else self.TEXT_DIM)
            if pinned:
                continue
            cx = x1 - self.CLOSE_W // 2 - 4
            cy = (h + top) // 2 + 1
            close_hot = (hovered and self._hover is not None
                         and self._hover[1])
            if close_hot:
                self.create_oval(cx - 8, cy - 8, cx + 8, cy + 8,
                                 fill=self.CLOSE_HOVER_BG, outline="")
            self.create_text(cx, cy - 1, text="×", font=self._font,
                             fill=self.CLOSE_HOVER_FG if close_hot
                             else self.CLOSE_FG)


__all__: Sequence[str] = [
    "TabModel", "TabBar", "layout_tabs", "ensure_visible", "ellipsize",
]
