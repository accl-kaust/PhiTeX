// The pages' scrollbars, drawn (viewer/STYLE.md, Scrollbars): the stage
// stays the scroll container (the wheel, touch, the keys and a screen
// reader scroll it as before), only the browser's own bars are hidden
// (print.ts: scrollbar-width none), and ours are drawn over its edges,
// as VS Code's editor does. The vertical one is a track along the right
// edge with the marks in it (the problems' places, the diff's changes, the
// review's notes: panel.ts drawScrollMarks), each at the fraction of the
// scroll its place is at, and a translucent thumb over them, so a mark in
// the thumb is a place in view. The horizontal one (pages wider than the
// stage) is the same thumb along the bottom, no marks; the two never meet
// (the corner is neither's).
//
// - The thumb: the view's share of the scroll (at least MIN px), moved by
//   a transform once a frame as the stage scrolls (no layout); dragged with
//   the pointer captured; a press on the track pages toward it, held, pages
//   on until the thumb reaches the pointer (Shift: the thumb jumps there).
// - The wheel over a bar scrolls the stage, as over the pages.
// - Measured (sizes, whether each axis scrolls) only when the stage or its
//   contents change size (ResizeObserver: a zoom, a resize, pages streamed
//   in), never per frame.
// - aria-hidden: the stage is what a screen reader and the keys scroll.

/** The thumb's least length, in px (a 500-page document's would be a sliver). */
const MIN = 24;

/** One axis's bar: its element, thumb, and what was measured. */
interface Axis {
  bar: HTMLElement;
  thumb: HTMLElement;
  /** Whether the stage scrolls along it, the bar shown. */
  can: boolean;
  shown: boolean;
  /** The scroll's length and the view's (scrollHeight, clientHeight); the track's and the thumb's, in px. */
  total: number;
  view: number;
  track: number;
  len: number;
  /** The thumb's place along the track as last drawn. */
  at: number;
}

const reduced = () => typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

export class ScrollBars {
  private stage: HTMLElement;
  private box: HTMLElement;
  private y: Axis;
  private x: Axis;
  /** Whether the vertical bar stays for its marks with nothing to scroll (marks: shown even then, without a thumb). */
  private marked = false;
  private frame = 0;
  /** A click the browser sends after a press it already answered (a mark under the thumb, tapped): not answered twice. */
  private swallow = 0;

  /**
   * `stage` the scroller; `box` the element the bars are placed in (the
   * stage's own box: .stagebox), holding `.sbar.v` and `.sbar.h`;
   * `content` what the stage scrolls (its size changing moves the
   * thumbs); `moved` told after each measure (the marks' places depend on
   * the content's height); `held` elements whose classes can hold an axis
   * still (overflow hidden: the window's sheet up) with no change of size.
   */
  constructor(stage: HTMLElement, box: HTMLElement, content: HTMLElement, moved?: () => void, held: HTMLElement[] = []) {
    this.stage = stage;
    this.box = box;
    const axis = (sel: string): Axis => {
      const bar = box.querySelector<HTMLElement>(sel)!;
      return { bar, thumb: bar.querySelector<HTMLElement>(".sthumb")!, can: false, shown: false, total: 0, view: 0, track: 0, len: 0, at: 0 };
    };
    this.y = axis(".sbar.v");
    this.x = axis(".sbar.h");
    stage.addEventListener("scroll", () => this.soon(), { passive: true });
    if (typeof ResizeObserver === "function") {
      const ro = new ResizeObserver(() => (this.measure(), moved?.()));
      ro.observe(stage);
      ro.observe(content);
    }
    // (an axis held still or let go with no size changing (Fit's width: overflow-x hidden, taken off as a zoom's pages
    // were already laid out; the opening's sheet up, then down): measured again at the next frame)
    if (typeof MutationObserver === "function") {
      const mo = new MutationObserver(() => this.measureSoon());
      for (const el of [stage, ...held]) mo.observe(el, { attributes: true, attributeFilter: ["class"] });
    }
    for (const a of [this.y, this.x]) this.wire(a, a === this.y);
    this.measure();
  }

  /** Whether the vertical track stays shown for marks when nothing scrolls. */
  marks(any: boolean): void {
    if (any === this.marked) return;
    this.marked = any;
    this.measure();
  }

  /** The bars' sizes measured again: whether each axis scrolls, the track's and the thumb's lengths. */
  measure(): void {
    const s = this.stage;
    // (an axis held still (overflow hidden: Fit's width, the opening's sheet up) has no bar, whatever its content's size)
    const cs = getComputedStyle(s);
    const y = this.y, x = this.x;
    y.total = s.scrollHeight;
    y.view = s.clientHeight;
    x.total = s.scrollWidth;
    x.view = s.clientWidth;
    y.can = y.total > y.view + 1 && cs.overflowY !== "hidden";
    x.can = x.total > x.view + 1 && cs.overflowX !== "hidden";
    y.shown = y.can || this.marked;
    x.shown = x.can;
    y.bar.hidden = !y.shown;
    x.bar.hidden = !x.shown;
    y.bar.classList.toggle("still", !y.can);
    // (both: each stops short of the other's corner)
    this.box.classList.toggle("sb-both", y.shown && x.shown);
    for (const a of [y, x]) {
      if (!a.shown) continue;
      a.track = a === y ? a.bar.clientHeight : a.bar.clientWidth;
      a.len = a.can ? Math.min(a.track, Math.max(MIN, (a.track * a.view) / a.total)) : 0;
      a.thumb.style[a === y ? "height" : "width"] = `${a.len}px`;
    }
    this.draw();
  }

  private measuring = 0;
  private measureSoon(): void {
    if (this.measuring) return;
    this.measuring = requestAnimationFrame(() => ((this.measuring = 0), this.measure()));
  }

  /** The thumbs moved to the scroll, at the next frame. */
  private soon(): void {
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => ((this.frame = 0), this.draw()));
  }

  /** Where the thumb is along its track for a scroll of `pos`. */
  private thumbAt(a: Axis, pos: number): number {
    const room = a.total - a.view;
    return room > 0 ? ((a.track - a.len) * Math.max(0, Math.min(room, pos))) / room : 0;
  }

  /** The scroll that puts the thumb at `at`. */
  private scrollFor(a: Axis, at: number): number {
    const free = a.track - a.len;
    return free > 0 ? (at * (a.total - a.view)) / free : 0;
  }

  private draw(): void {
    for (const a of [this.y, this.x]) {
      if (!a.shown || !a.can) continue;
      const v = a === this.y;
      a.at = this.thumbAt(a, v ? this.stage.scrollTop : this.stage.scrollLeft);
      a.thumb.style.transform = v ? `translateY(${a.at}px)` : `translateX(${a.at}px)`;
    }
  }

  private scrollTo(a: Axis, pos: number, smooth = false): void {
    const v = a === this.y;
    this.stage.scrollTo({ [v ? "top" : "left"]: pos, behavior: smooth && !reduced() ? "smooth" : "auto" });
  }

  /** A bar's pointer and wheel. */
  private wire(a: Axis, v: boolean): void {
    const bar = a.bar;
    const along = (e: { clientX: number; clientY: number }) => {
      const r = bar.getBoundingClientRect();
      return v ? e.clientY - r.top : e.clientX - r.left;
    };
    // (the wheel over a bar: the stage's, as over the pages; Ctrl's is the page's zoom, left to it)
    bar.addEventListener(
      "wheel",
      (e) => {
        if (e.ctrlKey) return;
        e.preventDefault();
        const k = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? a.view : 1;
        this.stage.scrollBy({ left: e.deltaX * k, top: e.deltaY * k });
      },
      { passive: false },
    );
    bar.addEventListener("click", (e) => e.isTrusted && performance.now() < this.swallow && (e.stopPropagation(), e.preventDefault()), true);
    bar.addEventListener("pointerdown", (e) => {
      if (e.button !== 0 || !a.can) return;
      const at = along(e);
      const mark = (e.target as HTMLElement).closest?.(".smarks i") as HTMLElement | null;
      const onThumb = at >= a.at && at <= a.at + a.len;
      // (a mark beside the thumb: its own click, the place it marks)
      if (mark && !onThumb) return;
      e.preventDefault();
      bar.setPointerCapture(e.pointerId);
      const done = () => {
        bar.classList.remove("drag");
        bar.onpointermove = bar.onpointerup = bar.onpointercancel = bar.onlostpointercapture = null;
        clearTimeout(hold);
      };
      let hold: ReturnType<typeof setTimeout> | undefined;
      if (onThumb || e.shiftKey) {
        // (Shift: the thumb's middle jumps to the pointer, then dragged from there)
        if (!onThumb) {
          this.scrollTo(a, this.scrollFor(a, at - a.len / 2));
          a.at = Math.max(0, Math.min(a.track - a.len, at - a.len / 2));
        }
        const from = at, start = a.at;
        let moved = false;
        bar.classList.add("drag");
        bar.onpointermove = (m) => {
          const d = along(m) - from;
          if (Math.abs(d) > 2) moved = true;
          this.scrollTo(a, this.scrollFor(a, start + d));
        };
        bar.onpointerup = () => {
          done();
          // (a mark under the thumb tapped, not dragged: the mark's click)
          if (!moved && mark) {
            this.swallow = performance.now() + 400;
            mark.dispatchEvent(new MouseEvent("click", { bubbles: true, composed: true }));
          }
        };
        bar.onpointercancel = bar.onlostpointercapture = done;
        return;
      }
      // (the track: a page toward the pointer; held, a page more each beat until the thumb is under it, as the browser's own)
      let to = v ? this.stage.scrollTop : this.stage.scrollLeft;
      let point = at;
      const dir = at < a.at ? -1 : 1;
      const page = () => {
        const tAt = this.thumbAt(a, to);
        if (dir < 0 ? point >= tAt : point <= tAt + a.len) return false;
        to = Math.max(0, Math.min(a.total - a.view, to + dir * Math.max(a.view * 0.875, a.view - 40)));
        this.scrollTo(a, to, true);
        return true;
      };
      page();
      const beat = () => (hold = setTimeout(() => page() && beat(), 60));
      hold = setTimeout(() => page() && beat(), 350);
      bar.onpointermove = (m) => (point = along(m));
      bar.onpointerup = bar.onpointercancel = bar.onlostpointercapture = done;
    });
  }
}
