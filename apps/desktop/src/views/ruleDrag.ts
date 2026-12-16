function findScrollContainer(list: HTMLElement, view: Window): HTMLElement | null {
  const content = typeof list.closest === "function" ? list.closest<HTMLElement>(".content") : null;
  if (content) return content;
  let current = list.parentElement ?? null;
  while (current) {
    if (
      typeof current.scrollHeight === "number"
      && typeof current.clientHeight === "number"
      && current.scrollHeight > current.clientHeight
    ) {
      const overflowY = typeof view.getComputedStyle === "function"
        ? view.getComputedStyle(current).overflowY
        : "auto";
      if (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") {
        return current;
      }
    }
    current = current.parentElement ?? null;
  }
  return null;
}

export function bindRuleDrag(list: HTMLElement, reorder: (from: number, to: number) => void) {
  const doc = list.ownerDocument;
  const view = doc.defaultView!;
  let cancel: (() => void) | undefined;

  list.addEventListener("pointerdown", (start) => {
    if (cancel || !start.isPrimary || start.button !== 0 || start.ctrlKey) return;
    const handle = (start.target as Element).closest<HTMLElement>(".drag-handle");
    if (!handle) return;
    const cards = Array.from(list.querySelectorAll<HTMLElement>(":scope > .rule-card"));
    const source = handle.closest<HTMLElement>(".rule-card")!;
    const from = cards.indexOf(source);
    if (from < 0 || cards.length < 2) return;

    const id = start.pointerId;
    start.preventDefault();
    handle.setPointerCapture(id);
    const session = new AbortController();
    const options = { signal: session.signal, capture: true };
    let point = start;
    let highlighted: HTMLElement | undefined;
    let frame: number | undefined;
    const scrollContainer = findScrollContainer(list, view);

    // Capture routes events back to the handle even over other cards. Hit-test
    // the viewport again on release, including when no move event arrived.
    function hit(event: PointerEvent) {
      const node = doc.elementFromPoint(event.clientX, event.clientY);
      const card = node?.closest<HTMLElement>(".rule-card");
      return card && card !== source && cards.includes(card) ? card : undefined;
    }

    function highlight() {
      const next = hit(point);
      if (highlighted === next) return;
      highlighted?.classList.remove("drop-here");
      highlighted = next;
      highlighted?.classList.add("drop-here");
    }

    function scroll() {
      frame = undefined;
      const y = point.clientY;
      // The sticky save bar covers the bottom of a dirty list.
      const footer = list.nextElementSibling?.getBoundingClientRect();
      const bounds = list.getBoundingClientRect();
      if (scrollContainer) {
        const containerRect = scrollContainer.getBoundingClientRect();
        const top = containerRect.top;
        const containerBottom = containerRect.bottom;
        const bottom = footer?.height ? Math.min(containerBottom, footer.top) : containerBottom;
        const maxScrollTop = Math.max(0, scrollContainer.scrollHeight - scrollContainer.clientHeight);
        const canScrollUp = scrollContainer.scrollTop > 0 && bounds.top < top;
        const canScrollDown = scrollContainer.scrollTop < maxScrollTop && bounds.bottom > bottom;
        const dy = y < top + 40 && canScrollUp ? -12 : y > bottom - 40 && canScrollDown ? 12 : 0;
        if (!dy) return;
        const before = scrollContainer.scrollTop;
        const next = Math.max(0, Math.min(maxScrollTop, before + dy));
        if (next === before) return;
        scrollContainer.scrollTop = next;
      } else {
        const bottom = footer?.height ? Math.min(view.innerHeight, footer.top) : view.innerHeight;
        const dy = y < 40 && bounds.top < 0 ? -12 : y > bottom - 40 && bounds.bottom > bottom ? 12 : 0;
        if (!dy) return;
        view.scrollBy(0, dy);
      }
      highlight();
      frame = view.requestAnimationFrame(scroll);
    }

    const finish = () => {
      session.abort();
      if (frame !== undefined) view.cancelAnimationFrame(frame);
      highlighted?.classList.remove("drop-here");
      source.classList.remove("dragging");
      if (handle.hasPointerCapture(id)) handle.releasePointerCapture(id);
      cancel = undefined;
    };
    cancel = finish;
    const interrupt = (event: PointerEvent) => {
      if (event.pointerId === id) finish();
    };
    handle.addEventListener("lostpointercapture", interrupt, options);
    view.addEventListener("pointercancel", interrupt, options);
    view.addEventListener("blur", finish, { signal: session.signal });
    view.addEventListener("keydown", (event) => {
      if (event.key === "Escape") finish();
    }, options);
    view.addEventListener("pointermove", (event) => {
      if (event.pointerId !== id) return;
      if (point === start && Math.hypot(event.clientX - start.clientX, event.clientY - start.clientY) < 4) return;
      point = event;
      source.classList.add("dragging");
      highlight();
      if (frame === undefined) frame = view.requestAnimationFrame(scroll);
    }, options);
    view.addEventListener("pointerup", (event) => {
      if (event.pointerId !== id) return;
      const target = hit(event);
      finish();
      if (target) reorder(from, cards.indexOf(target));
    }, options);
  });
  return () => cancel?.();
}
