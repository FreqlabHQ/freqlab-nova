// Which rows of a long, fixed-row-height list to draw: the ones in view and a few either
// side. A plugin folder holds hundreds to thousands of entries.
import { type RefObject, useCallback, useLayoutEffect, useRef, useState } from "react";

/** Lists up to this long draw every row. */
const WINDOWED_ABOVE = 200;
/** Rows drawn beyond each edge of the view, so a scroll or an arrow key lands on a row
 * that is already there. */
const OVERSCAN = 8;
/** `--nhk-row-height` in styles.css, for a list whose style can't be read. */
const DEFAULT_ROW_HEIGHT = 26;

export type RowWindow = {
  /** For the scrolling element that holds the rows. */
  list: RefObject<HTMLDivElement | null>;
  /** The rows to draw: `start` up to, not including, `end`. */
  start: number;
  end: number;
  /** Space to leave for the rows before `start` and from `end` on, in pixels. */
  before: number;
  after: number;
  /** Scrolls row `index` into view, so it is drawn by the next render. */
  reveal: (index: number) => void;
};

type View = { top: number; height: number; rowHeight: number };

/**
 * The rows of `count` to draw in the scrolling element given `list`. Its rows must all be
 * `--nhk-row-height` tall. A list of up to `WINDOWED_ABOVE` rows draws them all.
 */
export function useRowWindow(count: number): RowWindow {
  const list = useRef<HTMLDivElement>(null);
  const windowed = count > WINDOWED_ABOVE;
  const [view, setView] = useState<View>({ top: 0, height: 0, rowHeight: DEFAULT_ROW_HEIGHT });

  const measure = useCallback(() => {
    const element = list.current;
    if (!element) return;
    const { scrollTop: top, clientHeight: height } = element;
    setView((shown) => (shown.top === top && shown.height === height ? shown : { ...shown, top, height }));
  }, []);

  useLayoutEffect(() => {
    const element = list.current;
    if (!windowed || !element) return;
    const rowHeight = parseFloat(getComputedStyle(element).getPropertyValue("--nhk-row-height"));
    if (rowHeight > 0) setView((shown) => (shown.rowHeight === rowHeight ? shown : { ...shown, rowHeight }));
    measure();
    element.addEventListener("scroll", measure, { passive: true });
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => {
      element.removeEventListener("scroll", measure);
      observer.disconnect();
    };
  }, [windowed, measure]);

  const { rowHeight } = view;
  const reveal = useCallback(
    (index: number) => {
      const element = list.current;
      if (!element) return;
      const top = index * rowHeight;
      const bottom = top + rowHeight;
      if (top < element.scrollTop) element.scrollTop = top;
      else if (bottom > element.scrollTop + element.clientHeight) element.scrollTop = bottom - element.clientHeight;
      measure();
    },
    [rowHeight, measure],
  );

  if (!windowed) return { list, start: 0, end: count, before: 0, after: 0, reveal };
  const start = Math.min(count, Math.max(0, Math.floor(view.top / rowHeight) - OVERSCAN));
  const end = Math.min(count, Math.ceil((view.top + view.height) / rowHeight) + OVERSCAN);
  return { list, start, end, before: start * rowHeight, after: (count - end) * rowHeight, reveal };
}
